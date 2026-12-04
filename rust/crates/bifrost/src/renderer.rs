#[cfg(feature = "dev")]
use bytes::BufMut;
use bytes::{Bytes, BytesMut};
#[cfg(feature = "dev")]
use http_body_util::{BodyExt, Full};
#[cfg(feature = "dev")]
use hyper::Request;
#[cfg(feature = "dev")]
use hyper_util::rt::TokioIo;
use std::future::Future;
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, Instant};
use tokio::io::{AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::net::UnixStream;
use tokio::process::{Child, Command};
use tokio::sync::{Mutex, OnceCell, Semaphore, mpsc};

const FRAME_HEAD: u8 = 1;
const FRAME_BODY: u8 = 2;
const FRAME_DONE: u8 = 3;
const FRAME_ERROR: u8 = 4;
const MAX_FRAME_BYTES: usize = 16 << 20;
const RESTART_COOLDOWN: Duration = Duration::from_secs(1);
const PERMITS_PER_WORKER: usize = 4;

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
    /// Fast-path for single-buffer SSR (Svelte 5 and single-chunk renders).
    Buffered { head: Bytes, body: Bytes },
    /// Progressive streaming path for multi-chunk SSR (e.g. React Suspense).
    Stream {
        head: Bytes,
        body: mpsc::Receiver<Result<Bytes, RenderError>>,
    },
}

/// Callback invoked when renderer queue admission finishes or rejects on overload.
pub type QueueCallback = Arc<dyn Fn(Duration, Option<&str>) + Send + Sync>;

/// Core SSR engine interface. Production uses [`BunIpcRenderer`], development
/// uses [`ViteDevRenderer`], and future engines (e.g. in-process V8/QuickJS)
/// can plug behind the same trait without changing HTTP handlers.
pub trait Renderer: Send + Sync {
    fn render<'a>(
        &'a self,
        req: RenderRequest<'a>,
    ) -> Pin<Box<dyn Future<Output = Result<RenderOutput, RenderError>> + Send + 'a>>;

    /// Renders a request while reporting renderer queue admission timing and errors.
    /// The default implementation delegates to [`Renderer::render`] with zero wait.
    fn render_with_queue<'a>(
        &'a self,
        req: RenderRequest<'a>,
        on_queue: Option<QueueCallback>,
    ) -> Pin<Box<dyn Future<Output = Result<RenderOutput, RenderError>> + Send + 'a>> {
        Box::pin(async move {
            let res = self.render(req).await;
            if let Some(cb) = on_queue {
                match &res {
                    Err(RenderError::Overloaded) => cb(Duration::ZERO, Some("renderer overloaded")),
                    _ => cb(Duration::ZERO, None),
                }
            }
            res
        })
    }

    fn health<'a>(&'a self) -> Pin<Box<dyn Future<Output = Result<(), RenderError>> + Send + 'a>>;
}

// ---------------------------------------------------------------------------
// Production: BunIpcRenderer (auto-restart, bounded queue wait, cancel-safe,
// shared-socket attach, compiled binary mode, buffered + streaming output)
// ---------------------------------------------------------------------------

struct PooledConn {
    reader: BufReader<UnixStream>,
}

#[derive(Clone)]
struct SpawnSpec {
    executable: String,
    args: Vec<String>,
    work_dir: PathBuf,
}

struct WorkerState {
    socket: PathBuf,
    _child: Option<Child>,
    idle: Vec<PooledConn>,
    last_restart: Option<Instant>,
}

struct BunWorker {
    idx: usize,
    spawn: Option<SpawnSpec>,
    gate: Arc<Semaphore>,
    state: Mutex<WorkerState>,
}

impl BunWorker {
    async fn start(spawn: SpawnSpec, idx: usize) -> Result<Self, String> {
        let (socket, child) = Self::spawn_process(&spawn, idx).await?;
        Ok(Self {
            idx,
            spawn: Some(spawn),
            gate: Arc::new(Semaphore::new(PERMITS_PER_WORKER)),
            state: Mutex::new(WorkerState {
                socket,
                _child: Some(child),
                idle: Vec::with_capacity(PERMITS_PER_WORKER),
                last_restart: None,
            }),
        })
    }

    async fn attach(socket: PathBuf) -> Result<Self, String> {
        Self::wait_healthy_socket(&socket).await?;
        Ok(Self {
            idx: 0,
            spawn: None,
            gate: Arc::new(Semaphore::new(PERMITS_PER_WORKER)),
            state: Mutex::new(WorkerState {
                socket,
                _child: None,
                idle: Vec::with_capacity(PERMITS_PER_WORKER),
                last_restart: None,
            }),
        })
    }

    async fn spawn_process(spawn: &SpawnSpec, idx: usize) -> Result<(PathBuf, Child), String> {
        static SEQ: AtomicUsize = AtomicUsize::new(0);
        let seq = SEQ.fetch_add(1, Ordering::Relaxed);
        let pid = std::process::id();
        let socket = std::env::temp_dir().join(format!("bifrost-rs-{pid}-{idx}-{seq}.sock"));
        let _ = std::fs::remove_file(&socket);

        let mut cmd = Command::new(&spawn.executable);
        cmd.args(&spawn.args)
            .current_dir(&spawn.work_dir)
            .env("BIFROST_SOCKET", &socket)
            .kill_on_drop(true);
        let child = cmd
            .spawn()
            .map_err(|e| format!("spawn renderer worker {}: {e}", spawn.executable))?;

        if let Err(err) = Self::wait_healthy_socket(&socket).await {
            let _ = std::fs::remove_file(&socket);
            return Err(err);
        }
        Ok((socket, child))
    }

    async fn ping_socket(socket: &Path) -> Result<(), RenderError> {
        let mut stream = UnixStream::connect(socket)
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

    async fn wait_healthy_socket(socket: &Path) -> Result<(), String> {
        let deadline = Instant::now() + Duration::from_secs(10);
        let mut delay_ms = 1u64;
        while Instant::now() < deadline {
            if Self::ping_socket(socket).await.is_ok() {
                return Ok(());
            }
            tokio::time::sleep(Duration::from_millis(delay_ms)).await;
            delay_ms = (delay_ms + 1).min(5);
        }
        Err(format!(
            "renderer worker did not become healthy on {socket:?}"
        ))
    }

    async fn ping(&self) -> Result<(), RenderError> {
        let socket = self.state.lock().await.socket.clone();
        Self::ping_socket(&socket).await
    }

    async fn acquire_conn(&self) -> Result<PooledConn, RenderError> {
        let socket = {
            let mut guard = self.state.lock().await;
            if let Some(conn) = guard.idle.pop() {
                return Ok(conn);
            }
            guard.socket.clone()
        };
        let stream = UnixStream::connect(&socket)
            .await
            .map_err(|e| RenderError::Transport(e.to_string()))?;
        Ok(PooledConn {
            reader: BufReader::with_capacity(16 * 1024, stream),
        })
    }

    async fn release_conn(&self, conn: PooledConn) {
        let mut guard = self.state.lock().await;
        if guard.idle.len() < 8 {
            guard.idle.push(conn);
        }
    }

    /// Recovers after a transport failure: drops pooled connections and, for
    /// self-managed workers, spawns a replacement process (rate-limited).
    async fn recover(&self) {
        let mut guard = self.state.lock().await;
        guard.idle.clear();
        let Some(ref spawn) = self.spawn else {
            return;
        };
        if let Some(last) = guard.last_restart
            && last.elapsed() < RESTART_COOLDOWN
        {
            return;
        }
        guard.last_restart = Some(Instant::now());
        let old_socket = guard.socket.clone();
        guard._child = None; // kill_on_drop terminates crashed/wedged process
        let _ = std::fs::remove_file(&old_socket);
        if let Ok((new_socket, new_child)) = Self::spawn_process(spawn, self.idx).await {
            guard.socket = new_socket;
            guard._child = Some(new_child);
        }
    }

    async fn render_with_permit(
        self: &Arc<Self>,
        permit: tokio::sync::OwnedSemaphorePermit,
        encoded_req: &[u8],
    ) -> Result<RenderOutput, RenderError> {
        // If this future is dropped mid-render (client disconnect / cancellation),
        // `conn` is dropped immediately, closing the Unix socket and triggering
        // Bun's AbortController without returning a dirty socket to the idle pool.
        let mut conn = match self.acquire_conn().await {
            Ok(c) => c,
            Err(err) => {
                self.recover().await;
                return Err(err);
            }
        };

        if let Err(e) = conn.reader.get_mut().write_all(encoded_req).await {
            drop(conn);
            self.recover().await;
            return Err(RenderError::Transport(e.to_string()));
        }

        let mut head = Bytes::new();
        let mut first_body: Option<Bytes> = None;
        let mut hdr = [0u8; 5];

        loop {
            if let Err(e) = conn.reader.read_exact(&mut hdr).await {
                drop(conn);
                self.recover().await;
                return Err(RenderError::Transport(e.to_string()));
            }
            let kind = hdr[0];
            let size = u32::from_be_bytes([hdr[1], hdr[2], hdr[3], hdr[4]]) as usize;
            if size > MAX_FRAME_BYTES {
                drop(conn);
                self.recover().await;
                return Err(RenderError::Transport("frame exceeds limit".into()));
            }
            let payload = if size > 0 {
                let mut buf = BytesMut::zeroed(size);
                if let Err(e) = conn.reader.read_exact(&mut buf).await {
                    drop(conn);
                    self.recover().await;
                    return Err(RenderError::Transport(e.to_string()));
                }
                buf.freeze()
            } else {
                Bytes::new()
            };

            match kind {
                FRAME_HEAD => {
                    head = payload;
                }
                FRAME_BODY => {
                    if first_body.is_none() {
                        first_body = Some(payload);
                    } else {
                        // Second body chunk arrived: switch seamlessly to progressive streaming
                        // while holding `permit` until FRAME_DONE or receiver drop.
                        let (tx, rx) = mpsc::channel(16);
                        let first = first_body.take().unwrap();
                        let _ = tx.send(Ok(first)).await;
                        let _ = tx.send(Ok(payload)).await;
                        let worker = Arc::clone(self);
                        tokio::spawn(async move {
                            let _permit = permit;
                            let mut hdr = [0u8; 5];
                            loop {
                                if tx.is_closed() {
                                    // Downstream HTTP client disconnected: drop socket to abort Bun.
                                    return;
                                }
                                if let Err(e) = conn.reader.read_exact(&mut hdr).await {
                                    let _ =
                                        tx.send(Err(RenderError::Transport(e.to_string()))).await;
                                    drop(conn);
                                    worker.recover().await;
                                    return;
                                }
                                let kind = hdr[0];
                                let size =
                                    u32::from_be_bytes([hdr[1], hdr[2], hdr[3], hdr[4]]) as usize;
                                if size > MAX_FRAME_BYTES {
                                    let _ = tx
                                        .send(Err(RenderError::Transport(
                                            "frame exceeds limit".into(),
                                        )))
                                        .await;
                                    drop(conn);
                                    worker.recover().await;
                                    return;
                                }
                                let payload = if size > 0 {
                                    let mut buf = BytesMut::zeroed(size);
                                    if let Err(e) = conn.reader.read_exact(&mut buf).await {
                                        let _ = tx
                                            .send(Err(RenderError::Transport(e.to_string())))
                                            .await;
                                        drop(conn);
                                        worker.recover().await;
                                        return;
                                    }
                                    buf.freeze()
                                } else {
                                    Bytes::new()
                                };
                                match kind {
                                    FRAME_BODY => {
                                        if tx.send(Ok(payload)).await.is_err() {
                                            return;
                                        }
                                    }
                                    FRAME_DONE => {
                                        worker.release_conn(conn).await;
                                        return;
                                    }
                                    FRAME_ERROR => {
                                        let msg = String::from_utf8_lossy(&payload).into_owned();
                                        worker.release_conn(conn).await;
                                        let _ = tx.send(Err(RenderError::Remote(msg))).await;
                                        return;
                                    }
                                    other => {
                                        drop(conn);
                                        worker.recover().await;
                                        let _ = tx
                                            .send(Err(RenderError::Transport(format!(
                                                "unknown frame kind {other}"
                                            ))))
                                            .await;
                                        return;
                                    }
                                }
                            }
                        });
                        return Ok(RenderOutput::Stream { head, body: rx });
                    }
                }
                FRAME_DONE => {
                    self.release_conn(conn).await;
                    drop(permit);
                    return Ok(RenderOutput::Buffered {
                        head,
                        body: first_body.unwrap_or_default(),
                    });
                }
                FRAME_ERROR => {
                    let msg = String::from_utf8_lossy(&payload).into_owned();
                    self.release_conn(conn).await;
                    drop(permit);
                    return Err(RenderError::Remote(msg));
                }
                other => {
                    drop(conn);
                    self.recover().await;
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
        if self.spawn.is_some()
            && let Ok(guard) = self.state.try_lock()
        {
            let _ = std::fs::remove_file(&guard.socket);
        }
    }
}

pub struct BunIpcRenderer {
    workers: Vec<Arc<OnceCell<Arc<BunWorker>>>>,
    spawn: Option<SpawnSpec>,
    next: AtomicUsize,
    queue_gate: Semaphore,
    queue_wait: Duration,
}

impl BunIpcRenderer {
    /// Starts `concurrency` isolated Bun workers running `script` (`--host-bun`).
    pub async fn start(
        bun_bin: &str,
        script: &Path,
        work_dir: &Path,
        concurrency: usize,
        max_queue: usize,
    ) -> Result<Self, String> {
        Self::start_command(
            bun_bin,
            vec![script.to_string_lossy().into_owned()],
            work_dir,
            concurrency,
            max_queue,
            Duration::from_secs(2),
        )
        .await
    }

    /// Starts `concurrency` isolated compiled renderer binaries (`--embed-bun`).
    pub async fn start_binary(
        binary: &Path,
        work_dir: &Path,
        concurrency: usize,
        max_queue: usize,
    ) -> Result<Self, String> {
        Self::start_command(
            &binary.to_string_lossy(),
            Vec::new(),
            work_dir,
            concurrency,
            max_queue,
            Duration::from_secs(2),
        )
        .await
    }

    /// Attaches to an externally supervised Bun renderer listening on `socket`
    /// (`BIFROST_RENDERER_SOCKET`). Caps concurrency to 1 worker.
    pub async fn attach_socket(
        socket: impl Into<PathBuf>,
        max_queue: usize,
    ) -> Result<Self, String> {
        let worker = Arc::new(BunWorker::attach(socket.into()).await?);
        let cell = Arc::new(OnceCell::new());
        let _ = cell.set(worker);
        Ok(Self {
            workers: vec![cell],
            spawn: None,
            next: AtomicUsize::new(0),
            queue_gate: Semaphore::new(1 + max_queue),
            queue_wait: Duration::from_secs(2),
        })
    }

    pub async fn start_command(
        executable: &str,
        args: Vec<String>,
        work_dir: &Path,
        concurrency: usize,
        max_queue: usize,
        queue_wait: Duration,
    ) -> Result<Self, String> {
        let count = concurrency.max(1);
        let spec = SpawnSpec {
            executable: executable.to_string(),
            args,
            work_dir: work_dir.to_path_buf(),
        };
        // Eager-1 boot: start worker 0 immediately for fastest cold start and half idle RAM;
        // additional workers (1..count) scale up automatically on first saturation.
        let first = Arc::new(BunWorker::start(spec.clone(), 0).await?);
        let mut workers = Vec::with_capacity(count);
        let cell0 = Arc::new(OnceCell::new());
        let _ = cell0.set(first);
        workers.push(cell0);
        for _ in 1..count {
            workers.push(Arc::new(OnceCell::new()));
        }
        Ok(Self {
            workers,
            spawn: Some(spec),
            next: AtomicUsize::new(0),
            queue_gate: Semaphore::new(count + max_queue),
            queue_wait,
        })
    }
}

fn write_json_payload_into(buf: &mut Vec<u8>, req: &RenderRequest<'_>) -> Result<(), RenderError> {
    let props = if req.props_json.is_empty() {
        b"{}"
    } else {
        req.props_json
    };
    buf.extend_from_slice(br#"{"entry":"#);
    if !req.entry.bytes().any(|b| b == b'"' || b == b'\\' || b < 0x20) {
        buf.push(b'"');
        buf.extend_from_slice(req.entry.as_bytes());
        buf.push(b'"');
    } else {
        let quoted_entry =
            serde_json::to_string(req.entry).map_err(|e| RenderError::Transport(e.to_string()))?;
        buf.extend_from_slice(quoted_entry.as_bytes());
    }
    buf.extend_from_slice(br#","props":"#);
    buf.extend_from_slice(props);
    if req.head_only {
        buf.extend_from_slice(br#","headOnly":true"#);
    }
    buf.push(b'}');
    Ok(())
}

#[cfg(feature = "dev")]
fn encode_json_payload(req: &RenderRequest<'_>) -> Result<Vec<u8>, RenderError> {
    let mut buf = Vec::with_capacity(32 + req.entry.len() + req.props_json.len());
    write_json_payload_into(&mut buf, req)?;
    Ok(buf)
}

fn encode_framed_request(req: &RenderRequest<'_>) -> Result<Vec<u8>, RenderError> {
    let mut buf = Vec::with_capacity(40 + req.entry.len() + req.props_json.len());
    buf.extend_from_slice(&[0u8; 4]);
    write_json_payload_into(&mut buf, req)?;
    let len = (buf.len() - 4) as u32;
    buf[..4].copy_from_slice(&len.to_be_bytes());
    Ok(buf)
}

impl Renderer for BunIpcRenderer {
    fn render<'a>(
        &'a self,
        req: RenderRequest<'a>,
    ) -> Pin<Box<dyn Future<Output = Result<RenderOutput, RenderError>> + Send + 'a>> {
        self.render_with_queue(req, None)
    }

    fn render_with_queue<'a>(
        &'a self,
        req: RenderRequest<'a>,
        on_queue: Option<QueueCallback>,
    ) -> Pin<Box<dyn Future<Output = Result<RenderOutput, RenderError>> + Send + 'a>> {
        Box::pin(async move {
            // Bounded wait up to `queue_wait` (default 2s) before returning Overloaded (503).
            let q_start = on_queue.as_ref().map(|_| Instant::now());
            let _q_permit = match self.queue_gate.try_acquire() {
                Ok(permit) => {
                    if let Some(cb) = on_queue {
                        cb(q_start.map(|s| s.elapsed()).unwrap_or_default(), None);
                    }
                    permit
                }
                Err(_) => match tokio::time::timeout(self.queue_wait, self.queue_gate.acquire())
                    .await
                {
                    Ok(Ok(permit)) => {
                        if let Some(cb) = on_queue {
                            cb(q_start.map(|s| s.elapsed()).unwrap_or_default(), None);
                        }
                        permit
                    }
                    _ => {
                        if let Some(cb) = on_queue {
                            cb(
                                q_start.map(|s| s.elapsed()).unwrap_or_default(),
                                Some("renderer overloaded"),
                            );
                        }
                        return Err(RenderError::Overloaded);
                    }
                },
            };
            let encoded = encode_framed_request(&req)?;
            let count = self.workers.len();
            let start = self.next.fetch_add(1, Ordering::Relaxed) % count;

            // 1. Idle-first across already-running workers (0 locks, single atomic load).
            let mut first_unbooted: Option<usize> = None;
            for offset in 0..count {
                let idx = (start + offset) % count;
                if let Some(worker) = self.workers[idx].get() {
                    if let Ok(permit) = Arc::clone(&worker.gate).try_acquire_owned() {
                        return worker.render_with_permit(permit, &encoded).await;
                    }
                } else if first_unbooted.is_none() {
                    first_unbooted = Some(idx);
                }
            }

            // 2. All running workers are busy: scale up an unbooted worker on demand.
            if let (Some(idx), Some(spec)) = (first_unbooted, &self.spawn) {
                let cell = &self.workers[idx];
                let worker = cell
                    .get_or_try_init(|| async move {
                        BunWorker::start(spec.clone(), idx)
                            .await
                            .map(Arc::new)
                            .map_err(RenderError::Transport)
                    })
                    .await?;
                let permit = Arc::clone(&worker.gate)
                    .acquire_owned()
                    .await
                    .map_err(|_| RenderError::Transport("worker closed".into()))?;
                return worker.render_with_permit(permit, &encoded).await;
            }

            // 3. All workers booted and busy: await next permit on round-robin target.
            let worker = self.workers[start]
                .get()
                .expect("at least worker 0 is booted");
            let permit = Arc::clone(&worker.gate)
                .acquire_owned()
                .await
                .map_err(|_| RenderError::Transport("worker closed".into()))?;
            worker.render_with_permit(permit, &encoded).await
        })
    }

    fn health<'a>(&'a self) -> Pin<Box<dyn Future<Output = Result<(), RenderError>> + Send + 'a>> {
        Box::pin(async move {
            for slot in &self.workers {
                if let Some(worker) = slot.get() {
                    worker.ping().await?;
                }
            }
            Ok(())
        })
    }
}

// ---------------------------------------------------------------------------
// Development: ViteDevRenderer (HTTP/1.1 over Unix socket to dev_runtime.ts)
// ---------------------------------------------------------------------------

#[cfg(feature = "dev")]
pub struct ViteDevRenderer {
    socket: PathBuf,
    gate: Semaphore,
}

#[cfg(feature = "dev")]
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

#[cfg(feature = "dev")]
fn decode_frames(mut raw: &[u8]) -> Result<RenderOutput, RenderError> {
    let mut head = Bytes::new();
    let mut body = BytesMut::new();
    while raw.len() >= 5 {
        let kind = raw[0];
        let size = u32::from_be_bytes([raw[1], raw[2], raw[3], raw[4]]) as usize;
        raw = &raw[5..];
        if size > MAX_FRAME_BYTES || raw.len() < size {
            return Err(RenderError::Transport(
                "truncated dev renderer frame".into(),
            ));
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

#[cfg(feature = "dev")]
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

    fn health<'a>(&'a self) -> Pin<Box<dyn Future<Output = Result<(), RenderError>> + Send + 'a>> {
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
