//! Production HTTP server entrypoint with `--addr`, systemd socket activation
//! (`LISTEN_FDS=1`), scale-to-zero idle shutdown (`BIFROST_IDLE_TIMEOUT`), and
//! graceful SIGINT/SIGTERM drain.

use crate::error::Error;
use axum::ServiceExt;
use axum::extract::Request;
use axum::response::Response;
use std::convert::Infallible;
use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::task::{Context, Poll};
use std::time::Duration;
use tokio::net::TcpListener;
use tokio::sync::Notify;
use tower::Service;

/// Resolves listen address from `--addr <addr>` CLI flag, `BIFROST_ADDR` env,
/// or default `127.0.0.1:8080`. Go-style `:port` shorthand is normalized to
/// `0.0.0.0:port` so `tokio::net::TcpListener::bind` accepts it.
pub fn resolve_listen_addr() -> String {
    let env_addr = std::env::var("BIFROST_ADDR").ok();
    resolve_listen_addr_from(std::env::args().skip(1), env_addr.as_deref())
}

fn resolve_listen_addr_from<I, S>(args: I, env_addr: Option<&str>) -> String
where
    I: IntoIterator<Item = S>,
    S: AsRef<str>,
{
    let mut args = args.into_iter();
    while let Some(arg) = args.next() {
        let arg = arg.as_ref();
        if arg == "--addr" || arg == "-addr" {
            if let Some(val) = args.next()
                && !val.as_ref().trim().is_empty()
            {
                return normalize_listen_addr(val.as_ref());
            }
        } else if let Some(val) = arg
            .strip_prefix("--addr=")
            .or_else(|| arg.strip_prefix("-addr="))
            && !val.trim().is_empty()
        {
            return normalize_listen_addr(val);
        }
    }
    env_addr
        .map(str::trim)
        .filter(|v| !v.is_empty())
        .map(normalize_listen_addr)
        .unwrap_or_else(|| "127.0.0.1:8080".to_string())
}

fn normalize_listen_addr(raw: &str) -> String {
    let trimmed = raw.trim();
    if let Some(port) = trimmed.strip_prefix(':')
        && !port.is_empty()
        && !port.contains(':')
    {
        return format!("0.0.0.0:{port}");
    }
    trimmed.to_string()
}

/// Parses Go-style duration strings (`500ms`, `30s`, `5m`, `1h`) for `BIFROST_IDLE_TIMEOUT`.
pub fn parse_duration(raw: &str) -> Option<Duration> {
    let s = raw.trim();
    if s.is_empty() {
        return None;
    }
    let (num_str, mult_ms): (&str, u64) = if let Some(n) = s.strip_suffix("ms") {
        (n, 1)
    } else if let Some(n) = s.strip_suffix('s') {
        (n, 1_000)
    } else if let Some(n) = s.strip_suffix('m') {
        (n, 60_000)
    } else {
        let n = s.strip_suffix('h')?;
        (n, 3_600_000)
    };
    let val: f64 = num_str.trim().parse().ok()?;
    if !val.is_finite() || val <= 0.0 {
        return None;
    }
    let ms = (val * mult_ms as f64).round() as u64;
    if ms == 0 {
        return None;
    }
    Some(Duration::from_millis(ms))
}

#[cfg(unix)]
fn inherited_listener() -> Option<TcpListener> {
    use std::os::fd::FromRawFd;

    if std::env::var("LISTEN_FDS").ok().as_deref() != Some("1") {
        return None;
    }
    if let Ok(pid_str) = std::env::var("LISTEN_PID")
        && !pid_str.is_empty()
        && pid_str != std::process::id().to_string()
    {
        return None;
    }
    // SAFETY: systemd passes the first activated socket at FD 3 when LISTEN_FDS=1.
    let std_listener = unsafe { std::net::TcpListener::from_raw_fd(3) };
    std_listener.set_nonblocking(true).ok()?;
    TcpListener::from_std(std_listener).ok()
}

#[cfg(not(unix))]
fn inherited_listener() -> Option<TcpListener> {
    None
}

struct IdleTracker {
    in_flight: AtomicUsize,
    activity: Notify,
}

impl IdleTracker {
    fn new() -> Arc<Self> {
        Arc::new(Self {
            in_flight: AtomicUsize::new(0),
            activity: Notify::new(),
        })
    }

    fn enter(self: &Arc<Self>) -> IdleGuard {
        self.in_flight.fetch_add(1, Ordering::Relaxed);
        self.activity.notify_waiters();
        IdleGuard(Arc::clone(self))
    }

    async fn wait_for_idle(&self, timeout: Duration) {
        loop {
            let sleep = tokio::time::sleep(timeout);
            let notified = self.activity.notified();
            let timed_out = race_two(sleep, notified).await;
            if timed_out && self.in_flight.load(Ordering::Relaxed) == 0 {
                return;
            }
        }
    }
}

struct IdleGuard(Arc<IdleTracker>);

impl Drop for IdleGuard {
    fn drop(&mut self) {
        self.0.in_flight.fetch_sub(1, Ordering::Relaxed);
        self.0.activity.notify_waiters();
    }
}

#[derive(Clone)]
struct TrackedService<S> {
    inner: S,
    tracker: Arc<IdleTracker>,
}

impl<S> Service<Request> for TrackedService<S>
where
    S: Service<Request, Response = Response, Error = Infallible> + Clone + Send + 'static,
    S::Future: Send + 'static,
{
    type Response = Response;
    type Error = Infallible;
    type Future = Pin<Box<dyn Future<Output = Result<Response, Infallible>> + Send>>;

    fn poll_ready(&mut self, cx: &mut Context<'_>) -> Poll<Result<(), Self::Error>> {
        self.inner.poll_ready(cx)
    }

    fn call(&mut self, req: Request) -> Self::Future {
        let guard = self.tracker.enter();
        let fut = self.inner.call(req);
        Box::pin(async move {
            let _guard = guard;
            fut.await
        })
    }
}

/// Serves an `axum::Router` or [`crate::markdown::ResolveMarkdown`] service with
/// `--addr` / `BIFROST_ADDR`, systemd socket activation (`LISTEN_FDS=1`),
/// `BIFROST_IDLE_TIMEOUT` scale-to-zero, and graceful SIGINT/SIGTERM shutdown.
pub async fn serve<S>(service: S) -> Result<(), Error>
where
    S: Service<Request, Response = Response, Error = Infallible> + Clone + Send + 'static,
    S::Future: Send + 'static,
{
    let listener = match inherited_listener() {
        Some(l) => {
            eprintln!("bifrost listening on inherited systemd socket");
            l
        }
        None => {
            let addr = resolve_listen_addr();
            let l = TcpListener::bind(&addr).await?;
            eprintln!("bifrost listening on http://{addr}");
            l
        }
    };

    let idle_timeout = std::env::var("BIFROST_IDLE_TIMEOUT")
        .ok()
        .and_then(|v| parse_duration(&v));

    if let Some(timeout) = idle_timeout {
        let tracker = IdleTracker::new();
        let tracked = TrackedService {
            inner: service,
            tracker: Arc::clone(&tracker),
        };
        axum::serve(listener, tracked.into_make_service())
            .with_graceful_shutdown(async move {
                let is_idle = !race_two(shutdown_signal(), tracker.wait_for_idle(timeout)).await;
                if is_idle {
                    eprintln!("bifrost idle timeout reached; shutting down");
                }
            })
            .await?;
    } else {
        axum::serve(listener, service.into_make_service())
            .with_graceful_shutdown(shutdown_signal())
            .await?;
    }
    Ok(())
}

async fn shutdown_signal() {
    let ctrl_c = async {
        let _ = tokio::signal::ctrl_c().await;
    };
    #[cfg(unix)]
    let terminate = async {
        if let Ok(mut sig) =
            tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())
        {
            sig.recv().await;
        }
    };
    #[cfg(not(unix))]
    let terminate = std::future::pending::<()>();

    let _ = race_two(ctrl_c, terminate).await;
}

/// Polls two futures concurrently and returns `true` if `a` finished first or `false` if `b` did.
async fn race_two<A: Future, B: Future>(a: A, b: B) -> bool {
    let mut a = std::pin::pin!(a);
    let mut b = std::pin::pin!(b);
    std::future::poll_fn(|cx| {
        if a.as_mut().poll(cx).is_ready() {
            Poll::Ready(true)
        } else if b.as_mut().poll(cx).is_ready() {
            Poll::Ready(false)
        } else {
            Poll::Pending
        }
    })
    .await
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_go_style_durations() {
        assert_eq!(parse_duration("500ms"), Some(Duration::from_millis(500)));
        assert_eq!(parse_duration("30s"), Some(Duration::from_secs(30)));
        assert_eq!(parse_duration("5m"), Some(Duration::from_secs(300)));
        assert_eq!(parse_duration("2h"), Some(Duration::from_secs(7200)));
        assert_eq!(parse_duration("0s"), None);
        assert_eq!(parse_duration("-5s"), None);
        assert_eq!(parse_duration("invalid"), None);
    }

    #[test]
    fn normalizes_go_shorthand_listen_addr() {
        assert_eq!(normalize_listen_addr(":8080"), "0.0.0.0:8080");
        assert_eq!(normalize_listen_addr(" :3000 "), "0.0.0.0:3000");
        assert_eq!(normalize_listen_addr("0.0.0.0:8080"), "0.0.0.0:8080");
        assert_eq!(normalize_listen_addr("127.0.0.1:9000"), "127.0.0.1:9000");
        assert_eq!(normalize_listen_addr("[::]:8080"), "[::]:8080");
        assert_eq!(normalize_listen_addr("::1"), "::1");
        assert_eq!(normalize_listen_addr(":"), ":");
    }

    #[test]
    fn resolves_listen_addr_from_flags_env_or_default() {
        let empty: [&str; 0] = [];
        assert_eq!(resolve_listen_addr_from(empty, None), "127.0.0.1:8080");
        assert_eq!(resolve_listen_addr_from(empty, Some("")), "127.0.0.1:8080");
        assert_eq!(
            resolve_listen_addr_from(empty, Some(":8080")),
            "0.0.0.0:8080"
        );
        assert_eq!(
            resolve_listen_addr_from(["--addr", ":4000"], Some("127.0.0.1:8080")),
            "0.0.0.0:4000"
        );
        assert_eq!(
            resolve_listen_addr_from(["-addr=:5000"], Some(":8080")),
            "0.0.0.0:5000"
        );
    }
}
