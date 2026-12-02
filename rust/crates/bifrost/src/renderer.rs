use bytes::{BufMut, Bytes, BytesMut};
use http_body_util::{BodyExt, Full};
use hyper::Request;
use hyper_util::rt::TokioIo;
use std::future::Future;
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};
use tokio::io::{AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::net::UnixStream;
use tokio::process::{Child, Command};
use tokio::sync::{Mutex, Semaphore};

const FRAME_HEAD: u8 = 1;
const FRAME_BODY: u8 = 2;
const FRAME_DONE: u8 = 3;
const FRAME_ERROR: u8 = 4;
const MAX_FRAME_BYTES: usize = 16 << 20;

#[derive(Debug)]
pub enum RenderError {
    Overloaded,
    Transport(String),
    Remote(String),
}

impl std::fmt::Display for RenderError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Overloaded => f.write_str("renderer overloaded"),
            Self::Transport(msg) => write!(f, "renderer transport: {msg}"),
            Self::Remote(msg) => write!(f, "renderer error: {msg}"),
        }
    }
}

impl std::error::Error for RenderError {}

pub struct RenderRequest<'a> {
    pub entry: &'a str,
    pub props_json: &'a [u8],
    pub head_only: bool,
}

pub enum RenderOutput {
    /// Fast-path for single-buffer SSR (ideal for Svelte 5 string rendering).
    Buffered { head: Bytes, body: Bytes },
}

/// Core SSR engine interface. Production uses [`BunIpcRenderer`], development
/// uses [`ViteDevRenderer`], and future engines (e.g. in-process V8/QuickJS)
/// can plug behind the same trait without changing HTTP handlers.
pub trait Renderer: Send + Sync {
    fn render<'a>(
        &'a self,
        req: RenderRequest<'a>,
    ) -> Pin<Box<dyn Future<Output = Result<RenderOutput, RenderError>> + Send + 'a>>;

    fn health<'a>(
        &'a self,
    ) -> Pin<Box<dyn Future<Output = Result<(), RenderError>> + Send + 'a>>;
}

// ---------------------------------------------------------------------------
// Production: BunIpcRenderer (length-prefixed binary frames over Unix socket)
// ---------------------------------------------------------------------------

struct PooledConn {
    reader: BufReader<UnixStream>,
    payload: Vec<u8>,
}

struct BunWorker {
    socket: PathBuf,
    _child: Mutex<Child>,
    gate: Semaphore,
    idle: Mutex<Vec<PooledConn>>,
}

impl BunWorker {
    async fn start(
        bun_bin: &str,
        script: &Path,
        work_dir: &Path,
        idx: usize,
    ) -> Result<Self, String> {
        let pid = std::process::id();
        let socket = std::env::temp_dir().join(format!("bifrost-rs-{pid}-{idx}.sock"));
        let _ = std::fs::remove_file(&socket);

        let child = Command::new(bun_bin)
            .arg(script)
            .current_dir(work_dir)
            .env("BIFROST_SOCKET", &socket)
            .kill_on_drop(true)
            .spawn()
            .map_err(|e| format!("spawn bun worker: {e}"))?;

        let worker = Self {
            socket,
            _child: Mutex::new(child),
            gate: Semaphore::new(1),
            idle: Mutex::new(Vec::with_capacity(4)),
        };
        worker.wait_healthy().await?;
        Ok(worker)
    }

    async fn ping(&self) -> Result<(), RenderError> {
        let mut stream = UnixStream::connect(&self.socket)
            .await
            .map_err(|e| RenderError::Transport(e.to_string()))?;
        stream
            .write_all(&[0u8; 4])
            .await
            .map_err(|e| RenderError::Transport(e.to_string()))?;
        let mut hdr = [0u8; 5];
        stream
            .read_exact(&mut hdr)
            .await
            .map_err(|e| RenderError::Transport(e.to_string()))?;
        if hdr[0] != FRAME_DONE {
            return Err(RenderError::Transport(format!(
                "unexpected health frame {}",
                hdr[0]
            )));
        }
        Ok(())
    }

    async fn wait_healthy(&self) -> Result<(), String> {
        let deadline = Instant::now() + Duration::from_secs(10);
        while Instant::now() < deadline {
            if self.ping().await.is_ok() {
                return Ok(());
            }
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        Err(format!(
            "bun worker did not become healthy on {:?}",
            self.socket
        ))
    }

    async fn acquire_conn(&self) -> Result<PooledConn, RenderError> {
        if let Some(conn) = self.idle.lock().await.pop() {
            return Ok(conn);
        }
        let stream = UnixStream::connect(&self.socket)
            .await
            .map_err(|e| RenderError::Transport(e.to_string()))?;
        Ok(PooledConn {
            reader: BufReader::with_capacity(16 * 1024, stream),
            payload: Vec::with_capacity(16 * 1024),
        })
    }

    async fn release_conn(&self, mut conn: PooledConn) {
        if conn.payload.capacity() > 256 * 1024 {
            conn.payload = Vec::new();
        }
        let mut guard = self.idle.lock().await;
        if guard.len() < 8 {
            guard.push(conn);
        }
    }

    async fn render(&self, encoded_req: &[u8]) -> Result<RenderOutput, RenderError> {
        let _permit = self
            .gate
            .acquire()
            .await
            .map_err(|_| RenderError::Transport("worker closed".into()))?;

        let mut conn = self.acquire_conn().await?;
        conn.reader
            .get_mut()
            .write_all(encoded_req)
            .await
            .map_err(|e| RenderError::Transport(e.to_string()))?;

        let mut head = Bytes::new();
        let mut body = BytesMut::new();
        let mut hdr = [0u8; 5];

        loop {
            conn.reader
                .read_exact(&mut hdr)
                .await
                .map_err(|e| RenderError::Transport(e.to_string()))?;
            let kind = hdr[0];
            let size = u32::from_be_bytes([hdr[1], hdr[2], hdr[3], hdr[4]]) as usize;
            if size > MAX_FRAME_BYTES {
                return Err(RenderError::Transport("frame exceeds limit".into()));
            }
            conn.payload.resize(size, 0);
            if size > 0 {
                conn.reader
                    .read_exact(&mut conn.payload)
                    .await
                    .map_err(|e| RenderError::Transport(e.to_string()))?;
            }
            match kind {
                FRAME_HEAD => {
                    head = Bytes::copy_from_slice(&conn.payload);
                }
                FRAME_BODY => {
                    body.put_slice(&conn.payload);
                }
                FRAME_DONE => {
                    self.release_conn(conn).await;
                    return Ok(RenderOutput::Buffered {
                        head,
                        body: body.freeze(),
                    });
                }
                FRAME_ERROR => {
                    let msg = String::from_utf8_lossy(&conn.payload).into_owned();
                    self.release_conn(conn).await;
                    return Err(RenderError::Remote(msg));
                }
                other => {
                    return Err(RenderError::Transport(format!(
                        "unknown frame kind {other}"
                    )));
                }
            }
        }
    }
}

impl Drop for BunWorker {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.socket);
    }
}

pub struct BunIpcRenderer {
    workers: Vec<Arc<BunWorker>>,
    next: AtomicUsize,
    queue_gate: Semaphore,
}

impl BunIpcRenderer {
    pub async fn start(
        bun_bin: &str,
        script: &Path,
        work_dir: &Path,
        concurrency: usize,
        max_queue: usize,
    ) -> Result<Self, String> {
        let count = concurrency.max(1);
        let mut workers = Vec::with_capacity(count);
        for idx in 0..count {
            workers.push(Arc::new(
                BunWorker::start(bun_bin, script, work_dir, idx).await?,
            ));
        }
        Ok(Self {
            workers,
            next: AtomicUsize::new(0),
            queue_gate: Semaphore::new(count + max_queue),
        })
    }
}

fn encode_json_payload(req: &RenderRequest<'_>) -> Result<Vec<u8>, RenderError> {
    let quoted_entry = serde_json::to_string(req.entry)
        .map_err(|e| RenderError::Transport(e.to_string()))?;
    let props = if req.props_json.is_empty() {
        b"{}"
    } else {
        req.props_json
    };
    let mut buf = Vec::with_capacity(32 + quoted_entry.len() + props.len());
    buf.extend_from_slice(br#"{"entry":"#);
    buf.extend_from_slice(quoted_entry.as_bytes());
    buf.extend_from_slice(br#","props":"#);
    buf.extend_from_slice(props);
    if req.head_only {
        buf.extend_from_slice(br#","headOnly":true"#);
    }
    buf.push(b'}');
    Ok(buf)
}

fn encode_framed_request(req: &RenderRequest<'_>) -> Result<Vec<u8>, RenderError> {
    let json = encode_json_payload(req)?;
    let mut buf = Vec::with_capacity(4 + json.len());
    buf.extend_from_slice(&(json.len() as u32).to_be_bytes());
    buf.extend_from_slice(&json);
    Ok(buf)
}

impl Renderer for BunIpcRenderer {
    fn render<'a>(
        &'a self,
        req: RenderRequest<'a>,
    ) -> Pin<Box<dyn Future<Output = Result<RenderOutput, RenderError>> + Send + 'a>> {
        Box::pin(async move {
            let _q_permit = self
                .queue_gate
                .try_acquire()
                .map_err(|_| RenderError::Overloaded)?;
            let encoded = encode_framed_request(&req)?;
            let idx = self.next.fetch_add(1, Ordering::Relaxed) % self.workers.len();
            self.workers[idx].render(&encoded).await
        })
    }

    fn health<'a>(
        &'a self,
    ) -> Pin<Box<dyn Future<Output = Result<(), RenderError>> + Send + 'a>> {
        Box::pin(async move {
            for worker in &self.workers {
                worker.ping().await?;
            }
            Ok(())
        })
    }
}

// ---------------------------------------------------------------------------
// Development: ViteDevRenderer (HTTP/1.1 over Unix socket to dev_runtime.ts)
// ---------------------------------------------------------------------------

pub struct ViteDevRenderer {
    socket: PathBuf,
    gate: Semaphore,
}

impl ViteDevRenderer {
    pub async fn attach(socket: impl Into<PathBuf>) -> Result<Self, String> {
        let renderer = Self {
            socket: socket.into(),
            gate: Semaphore::new(1),
        };
        let deadline = Instant::now() + Duration::from_secs(10);
        while Instant::now() < deadline {
            if renderer.health().await.is_ok() {
                return Ok(renderer);
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        Err(format!(
            "vite dev bridge did not become healthy on {:?}",
            renderer.socket
        ))
    }

    async fn send_http(
        &self,
        req: Request<Full<Bytes>>,
    ) -> Result<hyper::Response<hyper::body::Incoming>, RenderError> {
        let stream = UnixStream::connect(&self.socket)
            .await
            .map_err(|e| RenderError::Transport(e.to_string()))?;
        let io = TokioIo::new(stream);
        let (mut sender, conn) = hyper::client::conn::http1::handshake(io)
            .await
            .map_err(|e| RenderError::Transport(e.to_string()))?;
        tokio::spawn(async move {
            let _ = conn.await;
        });
        sender
            .send_request(req)
            .await
            .map_err(|e| RenderError::Transport(e.to_string()))
    }
}

fn decode_frames(mut raw: &[u8]) -> Result<RenderOutput, RenderError> {
    let mut head = Bytes::new();
    let mut body = BytesMut::new();
    while raw.len() >= 5 {
        let kind = raw[0];
        let size = u32::from_be_bytes([raw[1], raw[2], raw[3], raw[4]]) as usize;
        raw = &raw[5..];
        if size > MAX_FRAME_BYTES || raw.len() < size {
            return Err(RenderError::Transport("truncated dev renderer frame".into()));
        }
        let payload = &raw[..size];
        raw = &raw[size..];
        match kind {
            FRAME_HEAD => head = Bytes::copy_from_slice(payload),
            FRAME_BODY => body.put_slice(payload),
            FRAME_DONE => {
                return Ok(RenderOutput::Buffered {
                    head,
                    body: body.freeze(),
                });
            }
            FRAME_ERROR => {
                return Err(RenderError::Remote(
                    String::from_utf8_lossy(payload).into_owned(),
                ));
            }
            other => {
                return Err(RenderError::Transport(format!(
                    "unknown dev frame kind {other}"
                )));
            }
        }
    }
    Err(RenderError::Transport(
        "dev renderer stream ended without DONE".into(),
    ))
}

impl Renderer for ViteDevRenderer {
    fn render<'a>(
        &'a self,
        req: RenderRequest<'a>,
    ) -> Pin<Box<dyn Future<Output = Result<RenderOutput, RenderError>> + Send + 'a>> {
        Box::pin(async move {
            let _permit = self
                .gate
                .acquire()
                .await
                .map_err(|_| RenderError::Transport("dev bridge closed".into()))?;
            let body = encode_json_payload(&req)?;
            let http_req = Request::builder()
                .method("POST")
                .uri("http://bifrost/render")
                .header("host", "bifrost")
                .header("content-type", "application/json")
                .body(Full::new(Bytes::from(body)))
                .map_err(|e| RenderError::Transport(e.to_string()))?;
            let resp = self.send_http(http_req).await?;
            let bytes = resp
                .into_body()
                .collect()
                .await
                .map_err(|e| RenderError::Transport(e.to_string()))?
                .to_bytes();
            decode_frames(&bytes)
        })
    }

    fn health<'a>(
        &'a self,
    ) -> Pin<Box<dyn Future<Output = Result<(), RenderError>> + Send + 'a>> {
        Box::pin(async move {
            let http_req = Request::builder()
                .method("GET")
                .uri("http://bifrost/health")
                .header("host", "bifrost")
                .body(Full::new(Bytes::new()))
                .map_err(|e| RenderError::Transport(e.to_string()))?;
            let resp = self.send_http(http_req).await?;
            if resp.status().is_success() {
                Ok(())
            } else {
                Err(RenderError::Transport(format!(
                    "dev bridge health {}",
                    resp.status()
                )))
            }
        })
    }
}
