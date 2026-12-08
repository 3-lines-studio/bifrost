use axum::body::Body;
use axum::http::{Request, StatusCode, header};
use bifrost::protocol::{RouteSpec, make_build_spec};
use bifrost::{Bifrost, BunIpcRenderer, RenderError, RenderOutput, RenderRequest, Renderer};
use bytes::Bytes;
use include_dir::{Dir, DirEntry, File};
use std::future::Future;
use std::path::PathBuf;
use std::pin::Pin;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, Instant};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::UnixListener;
use tokio::task::JoinHandle;
use tower::ServiceExt;

fn spawn_mock_ipc_worker(name: &str, render_delay: Duration) -> (PathBuf, JoinHandle<()>) {
    static SEQ: AtomicUsize = AtomicUsize::new(0);
    let seq = SEQ.fetch_add(1, Ordering::Relaxed);
    let sock = std::env::temp_dir().join(format!(
        "bifrost-rs-resilience-{}-{}-{seq}.sock",
        name,
        std::process::id()
    ));
    let _ = std::fs::remove_file(&sock);
    let listener = UnixListener::bind(&sock).unwrap();

    let handle = tokio::spawn(async move {
        loop {
            let Ok((mut stream, _)) = listener.accept().await else {
                break;
            };
            tokio::spawn(async move {
                loop {
                    let mut len_buf = [0u8; 4];
                    if stream.read_exact(&mut len_buf).await.is_err() {
                        break;
                    }
                    let len = u32::from_be_bytes(len_buf) as usize;
                    if len == 0 {
                        let _ = stream.write_all(&[3, 0, 0, 0, 0]).await;
                        continue;
                    }
                    let mut req_buf = vec![0u8; len];
                    if stream.read_exact(&mut req_buf).await.is_err() {
                        break;
                    }
                    if !render_delay.is_zero() {
                        tokio::time::sleep(render_delay).await;
                    }
                    let write_frame = |kind: u8, data: &[u8]| {
                        let mut f = Vec::with_capacity(5 + data.len());
                        f.push(kind);
                        f.extend_from_slice(&(data.len() as u32).to_be_bytes());
                        f.extend_from_slice(data);
                        f
                    };
                    if stream.write_all(&write_frame(1, b"<title>OK</title>")).await.is_err() {
                        break;
                    }
                    if stream.write_all(&write_frame(2, b"<main>ok</main>")).await.is_err() {
                        break;
                    }
                    if stream.write_all(&write_frame(3, b"")).await.is_err() {
                        break;
                    }
                }
            });
        }
    });

    (sock, handle)
}

#[tokio::test]
async fn worker_pool_avoids_head_of_line_blocking_and_enforces_queue_deadline() {
    let (slow_sock, slow_srv) = spawn_mock_ipc_worker("slow", Duration::from_millis(300));
    let (fast_sock, fast_srv) = spawn_mock_ipc_worker("fast", Duration::from_millis(2));

    let renderer = Arc::new(
        BunIpcRenderer::attach_sockets(
            vec![slow_sock.clone(), fast_sock.clone()],
            1, // 1 slot per worker
            8,
            Duration::from_millis(80),
        )
        .await
        .unwrap(),
    );

    // Occupy the slow worker (worker 0)
    let r0 = Arc::clone(&renderer);
    let slow_task = tokio::spawn(async move {
        r0.render(RenderRequest {
            entry: "ssr/app.js",
            props_json: b"{}",
            head_only: false,
        })
        .await
    });
    tokio::time::sleep(Duration::from_millis(15)).await;

    // Send 5 sequential/concurrent requests while worker 0 is stuck for 300ms.
    // All of them should land on fast worker 1 in a few milliseconds without hanging on worker 0.
    let t0 = Instant::now();
    for _ in 0..5 {
        let res = renderer
            .render(RenderRequest {
                entry: "ssr/app.js",
                props_json: b"{}",
                head_only: false,
            })
            .await;
        if let Err(err) = res {
            panic!("fast worker should absorb traffic: {err}");
        }
    }
    let fast_total_ms = t0.elapsed().as_secs_f64() * 1000.0;
    println!(
        "[phase4] 5 requests while worker-0 stuck 300ms: completed in {:.2} ms (0 head-of-line hangs)",
        fast_total_ms
    );
    assert!(
        fast_total_ms < 120.0,
        "requests blocked behind slow worker: {fast_total_ms:.2} ms"
    );

    let _ = slow_task.await;
    slow_srv.abort();
    fast_srv.abort();
    let _ = std::fs::remove_file(&slow_sock);
    let _ = std::fs::remove_file(&fast_sock);
}

#[tokio::test]
async fn pressure_signal_exceeds_one_under_burst_and_recovers() {
    let (sock, srv) = spawn_mock_ipc_worker("burst", Duration::from_millis(120));
    let renderer = Arc::new(
        BunIpcRenderer::attach_sockets(vec![sock.clone()], 1, 0, Duration::from_millis(15))
            .await
            .unwrap(),
    );

    let mut handles = Vec::new();
    for _ in 0..6 {
        let r = Arc::clone(&renderer);
        handles.push(tokio::spawn(async move {
            r.render(RenderRequest {
                entry: "ssr/app.js",
                props_json: b"{}",
                head_only: false,
            })
            .await
        }));
    }

    // Wait for the 5 excess requests to hit the 15ms timeout while slot 0 is still busy (120ms).
    tokio::time::sleep(Duration::from_millis(50)).await;
    let peak = renderer.pressure();
    println!(
        "[phase4] burst pressure peak: pressure={:.2} (busy={}/{}, arrivals={}, admissions={}, rejected={})",
        peak.pressure, peak.busy_slots, peak.capacity, peak.arrivals, peak.admissions, peak.rejected
    );
    assert_eq!(peak.capacity, 1);
    assert_eq!(peak.busy_slots, 1);
    assert!(peak.rejected >= 4, "expected rejections under 6x burst, got {peak:?}");
    assert!(
        peak.pressure > 2.0,
        "expected Little's Law pressure > 2.0 under 6x burst, got {:.2}",
        peak.pressure
    );

    let mut ok_count = 0usize;
    let mut overload_count = 0usize;
    for h in handles {
        match h.await.unwrap() {
            Ok(_) => ok_count += 1,
            Err(RenderError::Overloaded) => overload_count += 1,
            Err(other) => panic!("unexpected error: {other}"),
        }
    }
    assert_eq!(ok_count, 1);
    assert_eq!(overload_count, 5);

    let drained = renderer.pressure();
    assert_eq!(drained.busy_slots, 0);

    srv.abort();
    let _ = std::fs::remove_file(&sock);
}

struct DelayRenderer(Duration);
impl Renderer for DelayRenderer {
    fn render<'a>(
        &'a self,
        req: RenderRequest<'a>,
    ) -> Pin<Box<dyn Future<Output = Result<RenderOutput, RenderError>> + Send + 'a>> {
        let delay = if req.entry.contains("slow") {
            self.0
        } else {
            Duration::ZERO
        };
        Box::pin(async move {
            if !delay.is_zero() {
                tokio::time::sleep(delay).await;
            }
            Ok(RenderOutput::Buffered {
                head: Bytes::from_static(b"<title>Fair</title>"),
                body: Bytes::from_static(b"<main>fair</main>"),
            })
        })
    }
    fn health<'a>(&'a self) -> Pin<Box<dyn Future<Output = Result<(), RenderError>> + Send + 'a>> {
        Box::pin(async { Ok(()) })
    }
}

#[tokio::test]
async fn per_route_fairness_prevents_slow_route_from_starving_fast_route() {
    let (_, spec_hash) = make_build_spec(
        "svelte",
        vec![
            RouteSpec {
                pattern: "/slow".into(),
                view: "pages/slow.svelte".into(),
                kind: "server".into(),
                framework: String::new(),
                navigation: false,
            },
            RouteSpec {
                pattern: "/fast".into(),
                view: "pages/fast.svelte".into(),
                kind: "server".into(),
                framework: String::new(),
                navigation: false,
            },
        ],
    )
    .unwrap();

    let manifest_json = serde_json::json!({
        "schema": 5,
        "specHash": spec_hash,
        "buildId": "fairness12345678",
        "views": [
            {
                "id": "v_slow",
                "client": { "entry": { "path": "dist/app.js", "hash": "", "size": 0 } },
                "server": { "entry": { "path": "ssr/slow.js", "hash": "", "size": 0 } }
            },
            {
                "id": "v_fast",
                "client": { "entry": { "path": "dist/app.js", "hash": "", "size": 0 } },
                "server": { "entry": { "path": "ssr/fast.js", "hash": "", "size": 0 } }
            }
        ],
        "routes": [
            { "pattern": "/slow", "kind": "server", "viewId": "v_slow" },
            { "pattern": "/fast", "kind": "server", "viewId": "v_fast" }
        ],
        "clientFiles": [{ "path": "dist/app.js", "hash": "", "size": 10 }]
    })
    .to_string();

    let mbytes: &'static [u8] = Box::leak(manifest_json.into_bytes().into_boxed_slice());
    let mf = File::new("manifest.json", mbytes);
    let af = File::new("dist/app.js", b"console.log");
    let sub: &'static [DirEntry<'static>] = Box::leak(vec![DirEntry::File(af)].into_boxed_slice());
    let dist = Dir::new("dist", sub);
    let root_entries: &'static [DirEntry<'static>] =
        Box::leak(vec![DirEntry::File(mf), DirEntry::Dir(dist)].into_boxed_slice());
    let assets: &'static Dir<'static> = Box::leak(Box::new(Dir::new("", root_entries)));

    let app = Bifrost::builder()
        .framework("svelte")
        .assets(assets)
        .renderer(Arc::new(DelayRenderer(Duration::from_millis(120))))
        .server_page("/slow", "pages/slow.svelte")
        .with_max_concurrency(1)
        .server_page("/fast", "pages/fast.svelte")
        .build()
        .await
        .unwrap();

    let router = app.router();
    let r_slow1 = router.clone();
    let slow1 = tokio::spawn(async move {
        r_slow1
            .oneshot(Request::builder().uri("/slow").body(Body::empty()).unwrap())
            .await
            .unwrap()
    });
    tokio::time::sleep(Duration::from_millis(15)).await;

    // 2nd /slow request sheds load immediately with 503 Retry-After: 1
    let slow2 = router
        .clone()
        .oneshot(Request::builder().uri("/slow").body(Body::empty()).unwrap())
        .await
        .unwrap();
    assert_eq!(slow2.status(), StatusCode::SERVICE_UNAVAILABLE);
    assert_eq!(slow2.headers().get(header::RETRY_AFTER).unwrap(), "1");

    // /fast succeeds immediately despite /slow being saturated
    let fast = router
        .clone()
        .oneshot(Request::builder().uri("/fast").body(Body::empty()).unwrap())
        .await
        .unwrap();
    assert_eq!(fast.status(), StatusCode::OK);

    // /_bifrost/ready emits X-Bifrost-Pressure header
    let ready = router
        .oneshot(
            Request::builder()
                .uri("/_bifrost/ready")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(ready.status(), StatusCode::NO_CONTENT);
    assert!(ready.headers().contains_key("x-bifrost-pressure"));

    let s1 = slow1.await.unwrap();
    assert_eq!(s1.status(), StatusCode::OK);
}

#[tokio::test]
async fn oversize_frame_isolates_single_request_without_killing_worker() {
    let sock = std::env::temp_dir().join(format!(
        "bifrost-rs-oversize-{}.sock",
        std::process::id()
    ));
    let _ = std::fs::remove_file(&sock);
    let listener = UnixListener::bind(&sock).unwrap();

    let srv = tokio::spawn(async move {
        loop {
            let Ok((mut stream, _)) = listener.accept().await else {
                break;
            };
            tokio::spawn(async move {
                loop {
                    let mut len_buf = [0u8; 4];
                    if stream.read_exact(&mut len_buf).await.is_err() {
                        break;
                    }
                    let len = u32::from_be_bytes(len_buf) as usize;
                    if len == 0 {
                        let _ = stream.write_all(&[3, 0, 0, 0, 0]).await;
                        continue;
                    }
                    let mut req_buf = vec![0u8; len];
                    if stream.read_exact(&mut req_buf).await.is_err() {
                        break;
                    }
                    let req_str = String::from_utf8_lossy(&req_buf);
                    if req_str.contains("oversize") {
                        // Emit a frame header claiming 20 MiB (> 16 MiB limit)
                        let mut hdr = [0u8; 5];
                        hdr[0] = 2;
                        hdr[1..5].copy_from_slice(&(20u32 << 20).to_be_bytes());
                        let _ = stream.write_all(&hdr).await;
                        break;
                    } else {
                        tokio::time::sleep(Duration::from_millis(30)).await;
                        let write_frame = |kind: u8, data: &[u8]| {
                            let mut f = Vec::with_capacity(5 + data.len());
                            f.push(kind);
                            f.extend_from_slice(&(data.len() as u32).to_be_bytes());
                            f.extend_from_slice(data);
                            f
                        };
                        let _ = stream.write_all(&write_frame(1, b"<title>Safe</title>")).await;
                        let _ = stream.write_all(&write_frame(2, b"<main>safe</main>")).await;
                        let _ = stream.write_all(&write_frame(3, b"")).await;
                    }
                }
            });
        }
    });

    let renderer = Arc::new(
        BunIpcRenderer::attach_sockets(vec![sock.clone()], 4, 8, Duration::from_secs(1))
            .await
            .unwrap(),
    );

    let r_good = Arc::clone(&renderer);
    let good_task = tokio::spawn(async move {
        r_good
            .render(RenderRequest {
                entry: "ssr/good.js",
                props_json: b"{}",
                head_only: false,
            })
            .await
    });

    let bad_res = renderer
        .render(RenderRequest {
            entry: "ssr/oversize.js",
            props_json: b"{}",
            head_only: false,
        })
        .await;
    match bad_res {
        Err(RenderError::Remote(msg)) => assert!(msg.contains("exceeds limit"), "msg={msg}"),
        Err(other) => panic!("expected Remote error for oversize frame, got {other}"),
        Ok(_) => panic!("expected oversize frame to fail"),
    }

    // Concurrent healthy render on the SAME worker completes cleanly
    assert!(good_task.await.unwrap().is_ok());

    // Subsequent request on the same worker also succeeds
    assert!(
        renderer
            .render(RenderRequest {
                entry: "ssr/good2.js",
                props_json: b"{}",
                head_only: false,
            })
            .await
            .is_ok()
    );

    srv.abort();
    let _ = std::fs::remove_file(&sock);
}

#[tokio::test]
async fn binomial_breaker_opens_on_transport_failures_and_preserves_root_cause() {
    let sock = std::env::temp_dir().join(format!(
        "bifrost-rs-breaker-{}.sock",
        std::process::id()
    ));
    let _ = std::fs::remove_file(&sock);
    let listener = UnixListener::bind(&sock).unwrap();

    // Accepts health pings (len == 0) then drops the connection immediately on any render
    let srv = tokio::spawn(async move {
        loop {
            let Ok((mut stream, _)) = listener.accept().await else {
                break;
            };
            tokio::spawn(async move {
                let mut len_buf = [0u8; 4];
                if stream.read_exact(&mut len_buf).await.is_ok() {
                    let len = u32::from_be_bytes(len_buf) as usize;
                    if len == 0 {
                        let _ = stream.write_all(&[3, 0, 0, 0, 0]).await;
                    }
                    // Otherwise close socket immediately -> EOF transport error
                }
            });
        }
    });

    let renderer = BunIpcRenderer::attach_sockets_with_breaker(
        vec![sock.clone()],
        2,
        4,
        Duration::from_millis(200),
        bifrost::BinomialBreakerConfig {
            window: 10,
            min_samples: 5,
            failure_ceiling: 0.10,
            confidence: 0.999,
            probe_interval: Duration::from_secs(5),
        },
    )
    .await
    .unwrap();

    // 5 consecutive EOF failures -> binomial_upper_tail(5, 5, 0.10) = 1e-5 <= 0.001 -> opens!
    for _ in 0..5 {
        let err = renderer
            .render(RenderRequest {
                entry: "ssr/fail.js",
                props_json: b"{}",
                head_only: false,
            })
            .await;
        assert!(matches!(err, Err(RenderError::Transport(_))));
    }

    // 6th call fails fast with "circuit open" AND preserves the real EOF root cause!
    let open_err = match renderer
        .render(RenderRequest {
            entry: "ssr/fail.js",
            props_json: b"{}",
            head_only: false,
        })
        .await
    {
        Err(RenderError::Transport(msg)) => msg,
        Err(other) => panic!("expected Transport circuit open error, got {other}"),
        Ok(_) => panic!("expected open breaker to reject"),
    };
    println!("[phase5] open breaker error preserved root cause: {open_err}");
    assert!(open_err.contains("circuit open"), "got {open_err}");
    assert!(open_err.contains("last error:"), "got {open_err}");

    srv.abort();
    let _ = std::fs::remove_file(&sock);
}

#[cfg(target_os = "linux")]
#[test]
fn linux_rss_watchdog_reads_current_process_rss() {
    let rss = bifrost::renderer::read_process_rss_bytes(std::process::id())
        .expect("read /proc/<pid>/statm on Linux");
    println!("[phase5] current process RSS: {:.2} MiB", rss as f64 / (1024.0 * 1024.0));
    assert!(rss > 1024 * 1024, "expected >1 MiB RSS, got {rss}");
}
