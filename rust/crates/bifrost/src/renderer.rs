use crate::circuit_breaker::{BinomialBreaker, BinomialBreakerConfig};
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
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::time::{Duration, Instant};
use tokio::io::{AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::net::UnixStream;
use tokio::process::{Child, Command};
use tokio::sync::{Mutex, Notify, OnceCell, Semaphore, mpsc};

const FRAME_HEAD: u8 = 1;
const FRAME_BODY: u8 = 2;
const FRAME_DONE: u8 = 3;
const FRAME_ERROR: u8 = 4;
const MAX_FRAME_BYTES: usize = 16 << 20;
const RESTART_COOLDOWN: Duration = Duration::from_secs(1);
const RESTART_WINDOW: Duration = Duration::from_secs(60);
const MAX_RESTARTS_PER_WINDOW: usize = 5;
const RSS_CHECK_INTERVAL: Duration = Duration::from_secs(5);
const PERMITS_PER_WORKER: usize = 4;

/// Reads a child process's resident set size (RSS) in bytes on Linux via `/proc/<pid>/statm`.
#[cfg(target_os = "linux")]
pub fn read_process_rss_bytes(pid: u32) -> Option<usize> {
    let raw = std::fs::read_to_string(format!("/proc/{pid}/statm")).ok()?;
    let pages: usize = raw.split_whitespace().nth(1)?.parse().ok()?;
    Some(pages.saturating_mul(4096))
}

#[cfg(not(target_os = "linux"))]
pub fn read_process_rss_bytes(_pid: u32) -> Option<usize> {
    None
}

fn default_max_worker_rss_bytes() -> Option<usize> {
    std::env::var("BIFROST_MAX_WORKER_RSS_MB")
        .ok()
        .and_then(|v| v.trim().parse::<usize>().ok())
        .filter(|&mb| mb > 0)
        .map(|mb| mb.saturating_mul(1024 * 1024))
}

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

/// Point-in-time autoscaling pressure snapshot computed from queueing theory's
/// offered load per slot via Little's Law:
/// `pressure = (busy_slots / capacity) * (arrivals / max(admissions, 1))`.
///
/// Unlike raw occupancy (which caps at `1.0`), `pressure` keeps climbing above `1.0`
/// once admission control begins rejecting requests (`503`), giving autoscalers an
/// unbounded signal of real demand.
#[derive(Debug, Clone, Copy, Default)]
pub struct PressureSnapshot {
    pub capacity: usize,
    pub busy_slots: usize,
    pub arrivals: u64,
    pub admissions: u64,
    pub rejected: u64,
    pub pressure: f64,
}

/// Lock-free 2-bucket sliding-window (1s per bucket) tracker for Little's Law
/// offered-load pressure.
pub(crate) struct PressureTracker {
    capacity: usize,
    origin: Instant,
    busy_slots: AtomicUsize,
    /// Current active second index since `origin`.
    cur_sec: AtomicU64,
    cur_arrivals: AtomicU64,
    cur_admissions: AtomicU64,
    cur_rejected: AtomicU64,
    prev_arrivals: AtomicU64,
    prev_admissions: AtomicU64,
    prev_rejected: AtomicU64,
}

impl PressureTracker {
    pub(crate) fn new(capacity: usize) -> Arc<Self> {
        Arc::new(Self {
            capacity: capacity.max(1),
            origin: Instant::now(),
            busy_slots: AtomicUsize::new(0),
            cur_sec: AtomicU64::new(0),
            cur_arrivals: AtomicU64::new(0),
            cur_admissions: AtomicU64::new(0),
            cur_rejected: AtomicU64::new(0),
            prev_arrivals: AtomicU64::new(0),
            prev_admissions: AtomicU64::new(0),
            prev_rejected: AtomicU64::new(0),
        })
    }

    fn rotate_if_needed(&self) {
        let now_sec = self.origin.elapsed().as_secs();
        let prev = self.cur_sec.load(Ordering::Relaxed);
        if now_sec <= prev {
            return;
        }
        if self
            .cur_sec
            .compare_exchange(prev, now_sec, Ordering::AcqRel, Ordering::Relaxed)
            .is_ok()
        {
            if now_sec == prev + 1 {
                self.prev_arrivals
                    .store(self.cur_arrivals.swap(0, Ordering::Relaxed), Ordering::Relaxed);
                self.prev_admissions.store(
                    self.cur_admissions.swap(0, Ordering::Relaxed),
                    Ordering::Relaxed,
                );
                self.prev_rejected
                    .store(self.cur_rejected.swap(0, Ordering::Relaxed), Ordering::Relaxed);
            } else {
                self.prev_arrivals.store(0, Ordering::Relaxed);
                self.prev_admissions.store(0, Ordering::Relaxed);
                self.prev_rejected.store(0, Ordering::Relaxed);
                self.cur_arrivals.store(0, Ordering::Relaxed);
                self.cur_admissions.store(0, Ordering::Relaxed);
                self.cur_rejected.store(0, Ordering::Relaxed);
            }
        }
    }

    pub(crate) fn record_arrival(&self) {
        self.rotate_if_needed();
        self.cur_arrivals.fetch_add(1, Ordering::Relaxed);
    }

    pub(crate) fn record_admission(&self) {
        self.rotate_if_needed();
        self.cur_admissions.fetch_add(1, Ordering::Relaxed);
    }

    pub(crate) fn record_rejection(&self) {
        self.rotate_if_needed();
        self.cur_rejected.fetch_add(1, Ordering::Relaxed);
    }

    pub(crate) fn inc_busy(&self) {
        self.busy_slots.fetch_add(1, Ordering::Relaxed);
    }

    pub(crate) fn dec_busy(&self) {
        self.busy_slots.fetch_sub(1, Ordering::Relaxed);
    }

    pub(crate) fn snapshot(&self) -> PressureSnapshot {
        self.rotate_if_needed();
        let busy = self.busy_slots.load(Ordering::Relaxed);
        let arrivals =
            self.cur_arrivals.load(Ordering::Relaxed) + self.prev_arrivals.load(Ordering::Relaxed);
        let admissions = self.cur_admissions.load(Ordering::Relaxed)
            + self.prev_admissions.load(Ordering::Relaxed);
        let rejected =
            self.cur_rejected.load(Ordering::Relaxed) + self.prev_rejected.load(Ordering::Relaxed);
        let occupancy = busy as f64 / self.capacity as f64;
        let ratio = if arrivals == 0 {
            1.0
        } else {
            arrivals as f64 / admissions.max(1) as f64
        };
        let pressure = if busy > 0 {
            occupancy * ratio
        } else if rejected > 0 {
            arrivals as f64 / self.capacity as f64
        } else {
            0.0
        };
        PressureSnapshot {
            capacity: self.capacity,
            busy_slots: busy,
            arrivals,
            admissions,
            rejected,
            pressure,
        }
    }
}

struct SlotGuard {
    _permit: tokio::sync::OwnedSemaphorePermit,
    pressure: Arc<PressureTracker>,
    slot_released: Arc<Notify>,
}

impl Drop for SlotGuard {
    fn drop(&mut self) {
        self.pressure.dec_busy();
        self.slot_released.notify_one();
    }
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

    /// Returns a point-in-time autoscaling pressure snapshot for this renderer.
    fn pressure(&self) -> PressureSnapshot {
        PressureSnapshot::default()
    }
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
    child: Option<Child>,
    idle: Vec<PooledConn>,
    last_restart: Option<Instant>,
    restart_times: Vec<Instant>,
    last_rss_check: Option<Instant>,
}

struct BunWorker {
    idx: usize,
    spawn: Option<SpawnSpec>,
    gate: Arc<Semaphore>,
    permits: usize,
    breaker: BinomialBreaker,
    max_rss_bytes: Option<usize>,
    state: Mutex<WorkerState>,
}

impl BunWorker {
    async fn start(
        spawn: SpawnSpec,
        idx: usize,
        breaker_cfg: BinomialBreakerConfig,
        max_rss_bytes: Option<usize>,
    ) -> Result<Self, String> {
        let (socket, child) = Self::spawn_process(&spawn, idx).await?;
        Ok(Self {
            idx,
            spawn: Some(spawn),
            gate: Arc::new(Semaphore::new(PERMITS_PER_WORKER)),
            permits: PERMITS_PER_WORKER,
            breaker: BinomialBreaker::new(breaker_cfg),
            max_rss_bytes,
            state: Mutex::new(WorkerState {
                socket,
                child: Some(child),
                idle: Vec::with_capacity(PERMITS_PER_WORKER),
                last_restart: None,
                restart_times: Vec::with_capacity(MAX_RESTARTS_PER_WINDOW),
                last_rss_check: None,
            }),
        })
    }

    async fn attach_with_permits(
        socket: PathBuf,
        permits: usize,
        breaker_cfg: BinomialBreakerConfig,
    ) -> Result<Self, String> {
        Self::wait_healthy_socket(&socket).await?;
        let p = permits.max(1);
        Ok(Self {
            idx: 0,
            spawn: None,
            gate: Arc::new(Semaphore::new(p)),
            permits: p,
            breaker: BinomialBreaker::new(breaker_cfg),
            max_rss_bytes: None,
            state: Mutex::new(WorkerState {
                socket,
                child: None,
                idle: Vec::with_capacity(p),
                last_restart: None,
                restart_times: Vec::new(),
                last_rss_check: None,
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
        let mut needs_recycle = false;
        {
            let mut guard = self.state.lock().await;
            if guard.idle.len() < 8 {
                guard.idle.push(conn);
            }
            let child_pid = guard.child.as_ref().and_then(|c| c.id());
            if let (Some(limit), Some(pid)) = (self.max_rss_bytes, child_pid)
                && guard
                    .last_rss_check
                    .map(|t| t.elapsed() >= RSS_CHECK_INTERVAL)
                    .unwrap_or(true)
            {
                guard.last_rss_check = Some(Instant::now());
                if let Some(rss) = read_process_rss_bytes(pid)
                    && rss > limit
                {
                    needs_recycle = true;
                }
            }
        }
        if needs_recycle {
            self.recycle_gracefully().await;
        }
    }

    /// Gracefully recycles an oversized Bun worker once all other in-flight permits
    /// drain (non-blocking if another request is still using this worker).
    async fn recycle_gracefully(&self) {
        let Some(ref spawn) = self.spawn else {
            return;
        };
        // Only recycle when no other renders are currently executing on this worker
        // (1 permit is still held by our caller, so `permits - 1` must be available).
        let needed = self.permits.saturating_sub(1);
        let Ok(_drained) = self.gate.try_acquire_many(needed as u32) else {
            return;
        };
        let mut guard = self.state.lock().await;
        guard.idle.clear();
        if let Ok((new_socket, new_child)) = Self::spawn_process(spawn, self.idx).await {
            let old_socket = std::mem::replace(&mut guard.socket, new_socket);
            guard.child = Some(new_child);
            let _ = std::fs::remove_file(&old_socket);
        }
    }

    /// Recovers after a transport failure: drops pooled connections and, for
    /// self-managed workers, spawns a replacement process (cooldown + 5/60s cap).
    async fn recover(&self) {
        let mut guard = self.state.lock().await;
        guard.idle.clear();
        let Some(ref spawn) = self.spawn else {
            return;
        };
        let now = Instant::now();
        if let Some(last) = guard.last_restart
            && now.duration_since(last) < RESTART_COOLDOWN
        {
            return;
        }
        guard
            .restart_times
            .retain(|t| now.duration_since(*t) < RESTART_WINDOW);
        if guard.restart_times.len() >= MAX_RESTARTS_PER_WINDOW {
            return;
        }
        guard.last_restart = Some(now);
        guard.restart_times.push(now);
        let old_socket = guard.socket.clone();
        guard.child = None; // kill_on_drop terminates crashed/wedged process
        let _ = std::fs::remove_file(&old_socket);
        if let Ok((new_socket, new_child)) = Self::spawn_process(spawn, self.idx).await {
            guard.socket = new_socket;
            guard.child = Some(new_child);
        }
    }

    async fn render_with_permit(
        self: &Arc<Self>,
        permit: SlotGuard,
        encoded_req: &[u8],
    ) -> Result<RenderOutput, RenderError> {
        // If this future is dropped mid-render (client disconnect / cancellation),
        // `conn` is dropped immediately, closing the Unix socket and triggering
        // Bun's AbortController without returning a dirty socket to the idle pool.
        let mut conn = match self.acquire_conn().await {
            Ok(c) => c,
            Err(err) => {
                self.breaker.record_failure(err.to_string());
                self.recover().await;
                return Err(err);
            }
        };

        if let Err(e) = conn.reader.get_mut().write_all(encoded_req).await {
            let msg = e.to_string();
            drop(conn);
            self.breaker.record_failure(&msg);
            self.recover().await;
            return Err(RenderError::Transport(msg));
        }

        let mut head = Bytes::new();
        let mut first_body: Option<Bytes> = None;
        let mut hdr = [0u8; 5];

        loop {
            if let Err(e) = conn.reader.read_exact(&mut hdr).await {
                let msg = e.to_string();
                drop(conn);
                self.breaker.record_failure(&msg);
                self.recover().await;
                return Err(RenderError::Transport(msg));
            }
            let kind = hdr[0];
            let size = u32::from_be_bytes([hdr[1], hdr[2], hdr[3], hdr[4]]) as usize;
            if size > MAX_FRAME_BYTES {
                // Isolate per-request protocol violation: drop only this stream so
                // concurrent renders on the same Bun worker keep running unaffected.
                drop(conn);
                drop(permit);
                return Err(RenderError::Remote("renderer frame exceeds limit".into()));
            }
            let payload = if size > 0 {
                let mut buf = BytesMut::zeroed(size);
                if let Err(e) = conn.reader.read_exact(&mut buf).await {
                    let msg = e.to_string();
                    drop(conn);
                    self.breaker.record_failure(&msg);
                    self.recover().await;
                    return Err(RenderError::Transport(msg));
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
                                    let msg = e.to_string();
                                    let _ = tx.send(Err(RenderError::Transport(msg.clone()))).await;
                                    drop(conn);
                                    worker.breaker.record_failure(&msg);
                                    worker.recover().await;
                                    return;
                                }
                                let kind = hdr[0];
                                let size =
                                    u32::from_be_bytes([hdr[1], hdr[2], hdr[3], hdr[4]]) as usize;
                                if size > MAX_FRAME_BYTES {
                                    let _ = tx
                                        .send(Err(RenderError::Remote(
                                            "renderer frame exceeds limit".into(),
                                        )))
                                        .await;
                                    drop(conn);
                                    return;
                                }
                                let payload = if size > 0 {
                                    let mut buf = BytesMut::zeroed(size);
                                    if let Err(e) = conn.reader.read_exact(&mut buf).await {
                                        let msg = e.to_string();
                                        let _ =
                                            tx.send(Err(RenderError::Transport(msg.clone()))).await;
                                        drop(conn);
                                        worker.breaker.record_failure(&msg);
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
                                        worker.breaker.record_success();
                                        worker.release_conn(conn).await;
                                        return;
                                    }
                                    FRAME_ERROR => {
                                        let msg = String::from_utf8_lossy(&payload).into_owned();
                                        worker.breaker.record_success();
                                        worker.release_conn(conn).await;
                                        let _ = tx.send(Err(RenderError::Remote(msg))).await;
                                        return;
                                    }
                                    other => {
                                        let msg = format!("unknown frame kind {other}");
                                        drop(conn);
                                        worker.breaker.record_failure(&msg);
                                        worker.recover().await;
                                        let _ = tx.send(Err(RenderError::Transport(msg))).await;
                                        return;
                                    }
                                }
                            }
                        });
                        return Ok(RenderOutput::Stream { head, body: rx });
                    }
                }
                FRAME_DONE => {
                    self.breaker.record_success();
                    self.release_conn(conn).await;
                    drop(permit);
                    return Ok(RenderOutput::Buffered {
                        head,
                        body: first_body.unwrap_or_default(),
                    });
                }
                FRAME_ERROR => {
                    let msg = String::from_utf8_lossy(&payload).into_owned();
                    self.breaker.record_success();
                    self.release_conn(conn).await;
                    drop(permit);
                    return Err(RenderError::Remote(msg));
                }
                other => {
                    let msg = format!("unknown frame kind {other}");
                    drop(conn);
                    self.breaker.record_failure(&msg);
                    self.recover().await;
                    return Err(RenderError::Transport(msg));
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
    slot_released: Arc<Notify>,
    pressure: Arc<PressureTracker>,
    breaker_cfg: BinomialBreakerConfig,
    max_rss_bytes: Option<usize>,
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
        Self::attach_sockets(
            vec![socket.into()],
            PERMITS_PER_WORKER,
            max_queue,
            Duration::from_secs(2),
        )
        .await
    }

    /// Attaches to one or more pre-running Unix sockets with explicit per-worker
    /// slot count and queue wait deadline (useful for multi-worker topologies and
    /// deterministic saturation testing).
    pub async fn attach_sockets(
        sockets: Vec<PathBuf>,
        permits_per_worker: usize,
        max_queue: usize,
        queue_wait: Duration,
    ) -> Result<Self, String> {
        Self::attach_sockets_with_breaker(
            sockets,
            permits_per_worker,
            max_queue,
            queue_wait,
            BinomialBreakerConfig::default(),
        )
        .await
    }

    pub async fn attach_sockets_with_breaker(
        sockets: Vec<PathBuf>,
        permits_per_worker: usize,
        max_queue: usize,
        queue_wait: Duration,
        breaker_cfg: BinomialBreakerConfig,
    ) -> Result<Self, String> {
        if sockets.is_empty() {
            return Err("attach_sockets requires at least one socket".into());
        }
        let permits = permits_per_worker.max(1);
        let mut workers = Vec::with_capacity(sockets.len());
        for sock in sockets {
            let worker =
                Arc::new(BunWorker::attach_with_permits(sock, permits, breaker_cfg).await?);
            let cell = Arc::new(OnceCell::new());
            let _ = cell.set(worker);
            workers.push(cell);
        }
        let total_slots = workers.len() * permits;
        Ok(Self {
            workers,
            spawn: None,
            next: AtomicUsize::new(0),
            queue_gate: Semaphore::new(total_slots + max_queue),
            queue_wait,
            slot_released: Arc::new(Notify::new()),
            pressure: PressureTracker::new(total_slots),
            breaker_cfg,
            max_rss_bytes: None,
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
        let breaker_cfg = BinomialBreakerConfig::default();
        let max_rss_bytes = default_max_worker_rss_bytes();
        // Eager-1 boot: start worker 0 immediately for fastest cold start and half idle RAM;
        // additional workers (1..count) scale up automatically on first saturation.
        let first =
            Arc::new(BunWorker::start(spec.clone(), 0, breaker_cfg, max_rss_bytes).await?);
        let mut workers = Vec::with_capacity(count);
        let cell0 = Arc::new(OnceCell::new());
        let _ = cell0.set(first);
        workers.push(cell0);
        for _ in 1..count {
            workers.push(Arc::new(OnceCell::new()));
        }
        let total_slots = count * PERMITS_PER_WORKER;
        Ok(Self {
            workers,
            spawn: Some(spec),
            next: AtomicUsize::new(0),
            queue_gate: Semaphore::new(total_slots + max_queue),
            queue_wait,
            slot_released: Arc::new(Notify::new()),
            pressure: PressureTracker::new(total_slots),
            breaker_cfg,
            max_rss_bytes,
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
            self.pressure.record_arrival();
            let q_start = Instant::now();
            let deadline = q_start + self.queue_wait;

            // 0. Bounded admission queue gate.
            let _q_permit = match self.queue_gate.try_acquire() {
                Ok(permit) => permit,
                Err(_) => {
                    let rem = deadline.saturating_duration_since(Instant::now());
                    match tokio::time::timeout(rem, self.queue_gate.acquire()).await {
                        Ok(Ok(permit)) => permit,
                        _ => {
                            self.pressure.record_rejection();
                            if let Some(cb) = on_queue {
                                cb(q_start.elapsed(), Some("renderer overloaded"));
                            }
                            return Err(RenderError::Overloaded);
                        }
                    }
                }
            };

            let encoded = encode_framed_request(&req)?;
            let count = self.workers.len();
            let start = self.next.fetch_add(1, Ordering::Relaxed) % count;

            // Acquire a slot on ANY available worker before `deadline` (eliminates
            // head-of-line blocking behind a single slow worker).
            let (worker, raw_permit) = loop {
                // Register notification BEFORE scanning workers so a concurrent drop
                // cannot race past us.
                let notified = self.slot_released.notified();
                tokio::pin!(notified);
                notified.as_mut().enable();

                // 1. Idle-first across already-running healthy workers (0 locks).
                let mut first_unbooted: Option<usize> = None;
                let mut found: Option<(Arc<BunWorker>, tokio::sync::OwnedSemaphorePermit)> = None;
                let mut any_allowed = false;
                let mut last_breaker_cause: Option<String> = None;
                for offset in 0..count {
                    let idx = (start + offset) % count;
                    if let Some(worker) = self.workers[idx].get() {
                        match worker.breaker.allow() {
                            Ok(_) => {
                                any_allowed = true;
                                if let Ok(permit) = Arc::clone(&worker.gate).try_acquire_owned() {
                                    found = Some((Arc::clone(worker), permit));
                                    break;
                                }
                            }
                            Err(cause) => {
                                last_breaker_cause = Some(cause);
                            }
                        }
                    } else if first_unbooted.is_none() {
                        first_unbooted = Some(idx);
                    }
                }
                if let Some(pair) = found {
                    break pair;
                }

                // 2. All running workers are busy or open: lazily scale up an unbooted worker.
                if let (Some(idx), Some(spec)) = (first_unbooted, &self.spawn) {
                    let cell = &self.workers[idx];
                    let bcfg = self.breaker_cfg;
                    let max_rss = self.max_rss_bytes;
                    let worker = cell
                        .get_or_try_init(|| async move {
                            BunWorker::start(spec.clone(), idx, bcfg, max_rss)
                                .await
                                .map(Arc::new)
                                .map_err(RenderError::Transport)
                        })
                        .await?;
                    if let Ok(permit) = Arc::clone(&worker.gate).try_acquire_owned() {
                        break (Arc::clone(worker), permit);
                    }
                    continue;
                }

                // 2b. Every booted worker has an open circuit breaker: fail fast while
                // preserving the true underlying root cause.
                if !any_allowed {
                    let cause = last_breaker_cause
                        .unwrap_or_else(|| "renderer dependency unhealthy".to_string());
                    return Err(RenderError::Transport(format!(
                        "renderer circuit open (last error: {cause})"
                    )));
                }

                // 3. All workers booted and busy: await ANY worker releasing a slot
                // up to the remaining `deadline`.
                let rem = deadline.saturating_duration_since(Instant::now());
                if rem.is_zero() || tokio::time::timeout(rem, notified).await.is_err() {
                    self.pressure.record_rejection();
                    if let Some(cb) = on_queue {
                        cb(q_start.elapsed(), Some("renderer overloaded"));
                    }
                    return Err(RenderError::Overloaded);
                }
            };

            self.pressure.record_admission();
            self.pressure.inc_busy();
            if let Some(cb) = on_queue {
                cb(q_start.elapsed(), None);
            }
            let guard = SlotGuard {
                _permit: raw_permit,
                pressure: Arc::clone(&self.pressure),
                slot_released: Arc::clone(&self.slot_released),
            };
            worker.render_with_permit(guard, &encoded).await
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

    fn pressure(&self) -> PressureSnapshot {
        self.pressure.snapshot()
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
