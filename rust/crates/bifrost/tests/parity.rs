use axum::Router;
use axum::body::Body;
use axum::http::{HeaderValue, Request, StatusCode, header};
use axum::middleware;
use axum::routing::get;
use bifrost::{
    AppPlugin, AppRegistry, Bifrost, BunIpcRenderer, Error, PageData, RenderError, RenderOutput,
    RenderRequest, Renderer,
};
use bytes::Bytes;
use http_body_util::BodyExt;
use include_dir::{Dir, DirEntry, File};
use serde::Serialize;
use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::UnixListener;
use tokio::sync::mpsc;
use tower::ServiceExt;

#[derive(Serialize)]
struct SimpleProps {
    hello: &'static str,
}

enum MockMode {
    Stream,
    Overloaded,
    Fail,
}

struct MockRenderer {
    mode: MockMode,
}

impl Renderer for MockRenderer {
    fn render<'a>(
        &'a self,
        _req: RenderRequest<'a>,
    ) -> Pin<Box<dyn Future<Output = Result<RenderOutput, RenderError>> + Send + 'a>> {
        Box::pin(async move {
            match self.mode {
                MockMode::Stream => {
                    let (tx, rx) = mpsc::channel(4);
                    tokio::spawn(async move {
                        let _ = tx.send(Ok(Bytes::from_static(b"<main>chunk1-"))).await;
                        let _ = tx.send(Ok(Bytes::from_static(b"chunk2</main>"))).await;
                    });
                    Ok(RenderOutput::Stream {
                        head: Bytes::from_static(b"<title>Streamed</title>"),
                        body: rx,
                    })
                }
                MockMode::Overloaded => Err(RenderError::Overloaded),
                MockMode::Fail => Err(RenderError::Remote("boom".into())),
            }
        })
    }

    fn health<'a>(&'a self) -> Pin<Box<dyn Future<Output = Result<(), RenderError>> + Send + 'a>> {
        Box::pin(async { Ok(()) })
    }
}

fn manifest_dir_for_single_server_route() -> &'static Dir<'static> {
    // Spec hash for: {"schema":5,"framework":"svelte","routes":[{"pattern":"/","view":"pages/home.svelte","kind":"server"}]}
    const MANIFEST_JSON: &[u8] = br#"{
      "schema": 5,
      "specHash": "22cf7ced2c1e5cdc5e0de4332794eed3440df190f6416449270ebbee5b631d37",
      "buildId": "testbuild12345678",
      "views": [{
        "id": "v1",
        "client": { "entry": { "path": "dist/app.js", "hash": "", "size": 0 } },
        "server": { "entry": { "path": "ssr/app.js", "hash": "", "size": 0 } }
      }],
      "routes": [{
        "pattern": "/",
        "kind": "server",
        "viewId": "v1"
      }],
      "clientFiles": [{
        "path": "dist/app.js",
        "hash": "",
        "size": 10
      }]
    }"#;
    const MANIFEST_FILE: File<'static> = File::new("manifest.json", MANIFEST_JSON);
    const ASSET_FILE: File<'static> = File::new("dist/app.js", b"console.log");
    static DIST_ENTRIES: &[DirEntry<'static>] = &[DirEntry::File(ASSET_FILE)];
    const DIST_DIR: Dir<'static> = Dir::new("dist", DIST_ENTRIES);
    static ROOT_ENTRIES: &[DirEntry<'static>] =
        &[DirEntry::File(MANIFEST_FILE), DirEntry::Dir(DIST_DIR)];
    static ROOT: Dir<'static> = Dir::new("", ROOT_ENTRIES);
    &ROOT
}

#[tokio::test]
async fn streaming_ssr_hooks_and_asset_headers() {
    let (_, hash) = bifrost::protocol::make_build_spec(
        "svelte",
        vec![bifrost::protocol::RouteSpec {
            pattern: "/".into(),
            view: "pages/home.svelte".into(),
            kind: "server".into(),
            framework: String::new(),
            navigation: false,
        }],
    )
    .unwrap();
    assert_eq!(
        hash,
        "22cf7ced2c1e5cdc5e0de4332794eed3440df190f6416449270ebbee5b631d37"
    );

    let load_calls = Arc::new(AtomicUsize::new(0));
    let render_calls = Arc::new(AtomicUsize::new(0));
    let lc = Arc::clone(&load_calls);
    let rc = Arc::clone(&render_calls);

    let app = Bifrost::builder()
        .framework("svelte")
        .assets(manifest_dir_for_single_server_route())
        .renderer(Arc::new(MockRenderer {
            mode: MockMode::Stream,
        }))
        .on_load(move |ev| {
            assert_eq!(ev.pattern, "/");
            assert!(ev.error.is_none());
            lc.fetch_add(1, Ordering::Relaxed);
        })
        .on_render(move |ev| {
            assert_eq!(ev.pattern, "/");
            assert!(ev.error.is_none());
            rc.fetch_add(1, Ordering::Relaxed);
        })
        .asset_headers(|headers, _is_public| {
            headers.insert("x-custom-asset", HeaderValue::from_static("ok"));
        })
        .server("/", "pages/home.svelte", |_req| async {
            Ok(PageData::new(SimpleProps { hello: "stream" }))
        })
        .build()
        .await
        .unwrap();

    let resp = app
        .router()
        .oneshot(Request::builder().uri("/").body(Body::empty()).unwrap())
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    let body = resp.into_body().collect().await.unwrap().to_bytes();
    let html = String::from_utf8(body.to_vec()).unwrap();
    assert!(html.contains("<title>Streamed</title>"));
    assert!(html.contains("<main>chunk1-chunk2</main>"));
    assert!(html.contains(r#"{"hello":"stream"}"#));
    assert_eq!(load_calls.load(Ordering::Relaxed), 1);
    assert_eq!(render_calls.load(Ordering::Relaxed), 1);

    let asset_resp = app
        .router()
        .oneshot(
            Request::builder()
                .uri("/_bifrost/dist/app.js")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(asset_resp.status(), StatusCode::OK);
    assert_eq!(asset_resp.headers().get("x-custom-asset").unwrap(), "ok");
}

#[tokio::test]
async fn overloaded_returns_503_with_retry_after_and_custom_error_handler_works() {
    let busy_app = Bifrost::builder()
        .framework("svelte")
        .assets(manifest_dir_for_single_server_route())
        .renderer(Arc::new(MockRenderer {
            mode: MockMode::Overloaded,
        }))
        .server_page("/", "pages/home.svelte")
        .build()
        .await
        .unwrap();

    let resp = busy_app
        .router()
        .oneshot(Request::builder().uri("/").body(Body::empty()).unwrap())
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::SERVICE_UNAVAILABLE);
    assert_eq!(resp.headers().get(header::RETRY_AFTER).unwrap(), "1");

    let err_app = Bifrost::builder()
        .framework("svelte")
        .assets(manifest_dir_for_single_server_route())
        .renderer(Arc::new(MockRenderer {
            mode: MockMode::Fail,
        }))
        .on_error(|pattern, msg| {
            axum::response::Response::builder()
                .status(StatusCode::BAD_GATEWAY)
                .body(Body::from(format!("custom:{pattern}:{msg}")))
                .unwrap()
        })
        .server_page("/", "pages/home.svelte")
        .build()
        .await
        .unwrap();

    let err_resp = err_app
        .router()
        .oneshot(Request::builder().uri("/").body(Body::empty()).unwrap())
        .await
        .unwrap();
    assert_eq!(err_resp.status(), StatusCode::BAD_GATEWAY);
    let text = String::from_utf8(
        err_resp
            .into_body()
            .collect()
            .await
            .unwrap()
            .to_bytes()
            .to_vec(),
    )
    .unwrap();
    assert!(text.contains("custom:/:"));
}

#[tokio::test]
async fn trailing_slash_redirects_308() {
    let router = Router::new()
        .route("/about", get(|| async { "ok" }))
        .layer(middleware::from_fn(bifrost::redirect_trailing_slash));

    let resp = router
        .oneshot(
            Request::builder()
                .uri("/about/?tab=team")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::PERMANENT_REDIRECT);
    assert_eq!(
        resp.headers().get(header::LOCATION).unwrap(),
        "/about?tab=team"
    );
}

#[tokio::test]
async fn shared_socket_attach_speaks_framed_protocol_and_streams_multi_chunk() {
    let sock = std::env::temp_dir().join(format!(
        "bifrost-rs-attach-test-{}.sock",
        std::process::id()
    ));
    let _ = std::fs::remove_file(&sock);
    let listener = UnixListener::bind(&sock).unwrap();

    let server = tokio::spawn(async move {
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
                        // Health ping -> DONE
                        let _ = stream.write_all(&[3, 0, 0, 0, 0]).await;
                        continue;
                    }
                    let mut req_buf = vec![0u8; len];
                    if stream.read_exact(&mut req_buf).await.is_err() {
                        break;
                    }
                    // Send HEAD + 2 BODY chunks + DONE
                    let write_frame = |kind: u8, data: &[u8]| {
                        let mut f = Vec::with_capacity(5 + data.len());
                        f.push(kind);
                        f.extend_from_slice(&(data.len() as u32).to_be_bytes());
                        f.extend_from_slice(data);
                        f
                    };
                    let _ = stream
                        .write_all(&write_frame(1, b"<title>IPC</title>"))
                        .await;
                    let _ = stream.write_all(&write_frame(2, b"<p>part1-")).await;
                    let _ = stream.write_all(&write_frame(2, b"part2</p>")).await;
                    let _ = stream.write_all(&write_frame(3, b"")).await;
                }
            });
        }
    });

    let renderer = BunIpcRenderer::attach_socket(&sock, 8).await.unwrap();
    renderer.health().await.unwrap();

    let out = renderer
        .render(RenderRequest {
            entry: "ssr/app.js",
            props_json: b"{}",
            head_only: false,
        })
        .await
        .unwrap();

    match out {
        RenderOutput::Stream { head, mut body } => {
            assert_eq!(head, Bytes::from_static(b"<title>IPC</title>"));
            let mut full = Vec::new();
            while let Some(chunk) = body.recv().await {
                full.extend_from_slice(&chunk.unwrap());
            }
            assert_eq!(full, b"<p>part1-part2</p>");
        }
        RenderOutput::Buffered { .. } => panic!("expected streaming output for multi-chunk render"),
    }

    server.abort();
    let _ = std::fs::remove_file(&sock);
}

struct MetricsPlugin {
    name: &'static str,
    queue_calls: Arc<AtomicUsize>,
    response_bytes: Arc<AtomicUsize>,
    response_status: Arc<AtomicUsize>,
}

impl AppPlugin for MetricsPlugin {
    fn name(&self) -> &str {
        self.name
    }

    fn register(&self, registry: &mut AppRegistry) -> Result<(), Error> {
        let qc = Arc::clone(&self.queue_calls);
        let rb = Arc::clone(&self.response_bytes);
        let rs = Arc::clone(&self.response_status);
        registry
            .on_queue(move |_ev| {
                qc.fetch_add(1, Ordering::SeqCst);
            })
            .on_response(move |ev| {
                rb.store(ev.bytes, Ordering::SeqCst);
                rs.store(ev.status as usize, Ordering::SeqCst);
            })
            .merge_router(Router::new().route("/_plugin/ping", get(|| async { "pong" })));
        registry.asset_headers(|headers, _is_public| {
            headers.insert("x-plugin-asset", HeaderValue::from_static("yes"));
        })?;
        Ok(())
    }
}

#[tokio::test]
async fn app_plugin_queue_response_hooks_and_validation() {
    let queue_calls = Arc::new(AtomicUsize::new(0));
    let response_bytes = Arc::new(AtomicUsize::new(0));
    let response_status = Arc::new(AtomicUsize::new(0));

    let app = Bifrost::builder()
        .framework("svelte")
        .assets(manifest_dir_for_single_server_route())
        .renderer(Arc::new(MockRenderer {
            mode: MockMode::Stream,
        }))
        .use_plugin(MetricsPlugin {
            name: "metrics",
            queue_calls: Arc::clone(&queue_calls),
            response_bytes: Arc::clone(&response_bytes),
            response_status: Arc::clone(&response_status),
        })
        .server("/", "pages/home.svelte", |_req| async {
            Ok(PageData::new(SimpleProps { hello: "plugin" }))
        })
        .build()
        .await
        .unwrap();

    let router = app.router();

    // Plugin-merged route works
    let ping = router
        .clone()
        .oneshot(
            Request::builder()
                .uri("/_plugin/ping")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(ping.status(), StatusCode::OK);
    let ping_body = ping.into_body().collect().await.unwrap().to_bytes();
    assert_eq!(&ping_body[..], b"pong");

    // Asset header from plugin applies
    let asset = router
        .clone()
        .oneshot(
            Request::builder()
                .uri("/_bifrost/dist/app.js")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(asset.headers().get("x-plugin-asset").unwrap(), "yes");

    // Streaming SSR fires queue + response hooks with exact streamed bytes
    let page = router
        .oneshot(Request::builder().uri("/").body(Body::empty()).unwrap())
        .await
        .unwrap();
    assert_eq!(page.status(), StatusCode::OK);
    let body = page.into_body().collect().await.unwrap().to_bytes();
    assert_eq!(queue_calls.load(Ordering::SeqCst), 1);
    assert_eq!(response_status.load(Ordering::SeqCst), 200);
    assert_eq!(response_bytes.load(Ordering::SeqCst), body.len());

    // Duplicate plugin name is rejected
    let dup = Bifrost::builder()
        .framework("svelte")
        .assets(manifest_dir_for_single_server_route())
        .renderer(Arc::new(MockRenderer {
            mode: MockMode::Stream,
        }))
        .use_plugin(MetricsPlugin {
            name: "dup",
            queue_calls: Arc::new(AtomicUsize::new(0)),
            response_bytes: Arc::new(AtomicUsize::new(0)),
            response_status: Arc::new(AtomicUsize::new(0)),
        })
        .use_plugin(MetricsPlugin {
            name: "dup",
            queue_calls: Arc::new(AtomicUsize::new(0)),
            response_bytes: Arc::new(AtomicUsize::new(0)),
            response_status: Arc::new(AtomicUsize::new(0)),
        })
        .server("/", "pages/home.svelte", |_req| async {
            Ok(PageData::new(SimpleProps { hello: "dup" }))
        })
        .build()
        .await;
    assert!(dup.is_err());
}

#[tokio::test]
async fn dynamic_cache_fn_overrides_cache_control_per_request() {
    let app = Bifrost::builder()
        .framework("svelte")
        .assets(manifest_dir_for_single_server_route())
        .renderer(Arc::new(MockRenderer {
            mode: MockMode::Stream,
        }))
        .server("/", "pages/home.svelte", |_req| async {
            Ok(PageData::new(SimpleProps { hello: "cache" }))
        })
        .with_cache("public, max-age=10")
        .with_cache_fn(|req| {
            if req.headers().contains_key("x-private") {
                Some("private, no-store".to_string())
            } else {
                None
            }
        })
        .build()
        .await
        .unwrap();

    let router = app.router();

    let public_resp = router
        .clone()
        .oneshot(Request::builder().uri("/").body(Body::empty()).unwrap())
        .await
        .unwrap();
    assert_eq!(
        public_resp.headers().get(header::CACHE_CONTROL).unwrap(),
        "public, max-age=10"
    );

    let private_resp = router
        .oneshot(
            Request::builder()
                .uri("/")
                .header("x-private", "1")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(
        private_resp.headers().get(header::CACHE_CONTROL).unwrap(),
        "private, no-store"
    );
}

struct BufferedMockRenderer;

impl Renderer for BufferedMockRenderer {
    fn render<'a>(
        &'a self,
        _req: RenderRequest<'a>,
    ) -> Pin<Box<dyn Future<Output = Result<RenderOutput, RenderError>> + Send + 'a>> {
        Box::pin(async {
            Ok(RenderOutput::Buffered {
                head: Bytes::from_static(b"<title>Cached</title>"),
                body: Bytes::from_static(b"<main>hello cached ssr</main>"),
            })
        })
    }

    fn health<'a>(&'a self) -> Pin<Box<dyn Future<Output = Result<(), RenderError>> + Send + 'a>> {
        Box::pin(async { Ok(()) })
    }
}

#[tokio::test]
async fn public_cache_control_caches_ssr_and_bypasses_cookie_and_auth() {
    let loader_hits = Arc::new(AtomicUsize::new(0));
    let lh = Arc::clone(&loader_hits);

    let app = Bifrost::builder()
        .framework("svelte")
        .assets(manifest_dir_for_single_server_route())
        .renderer(Arc::new(BufferedMockRenderer))
        .server("/", "pages/home.svelte", move |_req| {
            let lh = Arc::clone(&lh);
            async move {
                lh.fetch_add(1, Ordering::SeqCst);
                Ok(PageData::new(SimpleProps { hello: "cached" }))
            }
        })
        .with_cache("public, s-maxage=60, stale-while-revalidate=30")
        .build()
        .await
        .unwrap();

    let router = app.router();

    // 1st request populates cache
    let r1 = router
        .clone()
        .oneshot(Request::builder().uri("/").body(Body::empty()).unwrap())
        .await
        .unwrap();
    assert_eq!(r1.status(), StatusCode::OK);
    assert_eq!(loader_hits.load(Ordering::SeqCst), 1);

    // 2nd anonymous request hits cache (loader NOT called again)
    let r2 = router
        .clone()
        .oneshot(Request::builder().uri("/").body(Body::empty()).unwrap())
        .await
        .unwrap();
    assert_eq!(r2.status(), StatusCode::OK);
    assert_eq!(loader_hits.load(Ordering::SeqCst), 1);

    // Request with Cookie bypasses cache
    let r3 = router
        .clone()
        .oneshot(
            Request::builder()
                .uri("/")
                .header(header::COOKIE, "session=abc")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(r3.status(), StatusCode::OK);
    assert_eq!(loader_hits.load(Ordering::SeqCst), 2);

    // Request with Authorization bypasses cache
    let r4 = router
        .oneshot(
            Request::builder()
                .uri("/")
                .header(header::AUTHORIZATION, "Bearer tok")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(r4.status(), StatusCode::OK);
    assert_eq!(loader_hits.load(Ordering::SeqCst), 3);
}
