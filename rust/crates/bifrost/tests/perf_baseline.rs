use axum::body::Body;
use axum::http::{Request, StatusCode};
use bifrost::app_router::PageAccumulator;
use bifrost::{Bifrost, PageData, RenderError, RenderOutput, RenderRequest, Renderer};
use bytes::Bytes;
use http_body_util::BodyExt;
use include_dir::{Dir, DirEntry, File};
use serde::Serialize;
use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;
use std::time::{Duration, Instant};
use tokio::sync::mpsc;
use tower::ServiceExt;

#[derive(Serialize)]
struct LayoutA {
    site_name: &'static str,
    locale: &'static str,
    nav_count: usize,
}

#[derive(Serialize)]
struct LayoutB {
    section: &'static str,
    breadcrumbs: &'static [&'static str],
}

#[derive(Serialize)]
struct PageProps {
    title: &'static str,
    slug: &'static str,
    views: u64,
}

fn manifest_dir() -> &'static Dir<'static> {
    const MANIFEST_JSON: &[u8] = br#"{
      "schema": 5,
      "specHash": "22cf7ced2c1e5cdc5e0de4332794eed3440df190f6416449270ebbee5b631d37",
      "buildId": "benchbuild123456",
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

struct FastBufferedRenderer;
impl Renderer for FastBufferedRenderer {
    fn render<'a>(
        &'a self,
        _req: RenderRequest<'a>,
    ) -> Pin<Box<dyn Future<Output = Result<RenderOutput, RenderError>> + Send + 'a>> {
        Box::pin(async {
            Ok(RenderOutput::Buffered {
                head: Bytes::from_static(b"<title>Bench</title>"),
                body: Bytes::from_static(b"<main>hello world</main>"),
            })
        })
    }
    fn health<'a>(&'a self) -> Pin<Box<dyn Future<Output = Result<(), RenderError>> + Send + 'a>> {
        Box::pin(async { Ok(()) })
    }
}

struct FastStreamRenderer;
impl Renderer for FastStreamRenderer {
    fn render<'a>(
        &'a self,
        _req: RenderRequest<'a>,
    ) -> Pin<Box<dyn Future<Output = Result<RenderOutput, RenderError>> + Send + 'a>> {
        Box::pin(async {
            let (tx, rx) = mpsc::channel(4);
            tokio::spawn(async move {
                let _ = tx.send(Ok(Bytes::from_static(b"<main>chunk1-"))).await;
                let _ = tx.send(Ok(Bytes::from_static(b"chunk2</main>"))).await;
            });
            Ok(RenderOutput::Stream {
                head: Bytes::from_static(b"<title>Stream</title>"),
                body: rx,
            })
        })
    }
    fn health<'a>(&'a self) -> Pin<Box<dyn Future<Output = Result<(), RenderError>> + Send + 'a>> {
        Box::pin(async { Ok(()) })
    }
}

#[test]
fn bench_page_accumulator_merge_3_loaders() {
    let iters: usize = if std::env::var("BIFROST_BENCH").is_ok() {
        50_000
    } else {
        100
    };
    let params = vec![("slug", serde_json::Value::String("hello-world".into()))];
    let start = Instant::now();
    let mut total_bytes = 0usize;
    for _ in 0..iters {
        let mut acc = PageAccumulator::new();
        acc.merge(Ok(LayoutA {
            site_name: "Bifrost",
            locale: "en-US",
            nav_count: 12,
        }))
        .unwrap();
        acc.merge(Ok(LayoutB {
            section: "blog",
            breadcrumbs: &["home", "blog", "post"],
        }))
        .unwrap();
        acc.merge(Ok(PageProps {
            title: "Hello World",
            slug: "hello-world",
            views: 42_000,
        }))
        .unwrap();
        let page = acc
            .into_loaded_page("/blog/hello-world", Some("ref=hn"), &params, 0)
            .unwrap();
        total_bytes += page.props_json.len();
    }
    let elapsed = start.elapsed();
    let ns_per_op = elapsed.as_nanos() as f64 / iters as f64;
    println!(
        "[bench] page_accumulator_3_loaders: {:.1} ns/op ({iters} iters, {total_bytes} B)",
        ns_per_op
    );
    assert!(total_bytes > 0);
}

#[tokio::test]
async fn bench_swr_cache_hit() {
    let iters: usize = if std::env::var("BIFROST_BENCH").is_ok() {
        10_000
    } else {
        50
    };
    let app = Bifrost::builder()
        .framework("svelte")
        .assets(manifest_dir())
        .renderer(Arc::new(FastBufferedRenderer))
        .server("/", "pages/home.svelte", |_req| async {
            Ok(PageData::new(PageProps {
                title: "Cached",
                slug: "home",
                views: 1,
            }))
        })
        .with_cache("public, s-maxage=60, stale-while-revalidate=30")
        .build()
        .await
        .unwrap();
    let router = app.router();
    // Warm cache
    let warm = router
        .clone()
        .oneshot(Request::builder().uri("/").body(Body::empty()).unwrap())
        .await
        .unwrap();
    assert_eq!(warm.status(), StatusCode::OK);

    let start = Instant::now();
    for _ in 0..iters {
        let resp = router
            .clone()
            .oneshot(Request::builder().uri("/").body(Body::empty()).unwrap())
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::OK);
    }
    let elapsed = start.elapsed();
    let ns_per_op = elapsed.as_nanos() as f64 / iters as f64;
    println!(
        "[bench] swr_cache_hit: {:.1} ns/op ({iters} iters)",
        ns_per_op
    );
}

#[tokio::test]
async fn bench_streaming_last_byte_with_slow_response_hook() {
    let hook_delay = Duration::from_millis(30);
    let hook_called = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let hc = Arc::clone(&hook_called);
    let app = Bifrost::builder()
        .framework("svelte")
        .assets(manifest_dir())
        .renderer(Arc::new(FastStreamRenderer))
        .on_response(move |_ev| {
            std::thread::sleep(hook_delay);
            hc.store(true, std::sync::atomic::Ordering::SeqCst);
        })
        .server("/", "pages/home.svelte", |_req| async {
            Ok(PageData::new(PageProps {
                title: "Stream",
                slug: "home",
                views: 1,
            }))
        })
        .build()
        .await
        .unwrap();

    let start = Instant::now();
    let resp = app
        .router()
        .oneshot(Request::builder().uri("/").body(Body::empty()).unwrap())
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    let mut body = resp.into_body();
    let mut collected = Vec::new();
    let mut last_data_elapsed = Duration::ZERO;
    while let Some(frame) = body.frame().await {
        let frame = frame.unwrap();
        if let Some(data) = frame.data_ref() {
            collected.extend_from_slice(data);
            last_data_elapsed = start.elapsed();
        }
    }
    let total_elapsed = start.elapsed();
    let html = String::from_utf8(collected).unwrap();
    assert!(html.contains("chunk1-chunk2"));
    assert!(hook_called.load(std::sync::atomic::Ordering::SeqCst));
    println!(
        "[bench] streaming_last_data_frame_ms: {:.2} ms (total_stream_end_ms: {:.2} ms, hook_sleep=30ms)",
        last_data_elapsed.as_secs_f64() * 1000.0,
        total_elapsed.as_secs_f64() * 1000.0
    );
    assert!(
        last_data_elapsed < Duration::from_millis(15),
        "last HTML frame should not wait on 30ms post-response hook (took {:?})",
        last_data_elapsed
    );
}

#[tokio::test]
async fn bench_concurrent_layout_and_page_loaders() {
    let delay = Duration::from_millis(20);
    let seq_start = Instant::now();
    let mut seq_acc = PageAccumulator::new();
    tokio::time::sleep(delay).await;
    seq_acc.merge(Ok(LayoutA { site_name: "Bifrost", locale: "en", nav_count: 3 })).unwrap();
    tokio::time::sleep(delay).await;
    seq_acc.merge(Ok(LayoutB { section: "blog", breadcrumbs: &["home"] })).unwrap();
    tokio::time::sleep(delay).await;
    seq_acc.merge(Ok(PageProps { title: "Post", slug: "p", views: 1 })).unwrap();
    let _ = seq_acc.into_loaded_page("/blog/p", None, &[], 0).unwrap();
    let seq_ms = seq_start.elapsed().as_secs_f64() * 1000.0;

    let par_start = Instant::now();
    let f1 = async {
        tokio::time::sleep(delay).await;
        Ok(LayoutA { site_name: "Bifrost", locale: "en", nav_count: 3 })
    };
    let f2 = async {
        tokio::time::sleep(delay).await;
        Ok(LayoutB { section: "blog", breadcrumbs: &["home"] })
    };
    let f3 = async {
        tokio::time::sleep(delay).await;
        Ok(PageProps { title: "Post", slug: "p", views: 1 })
    };
    let (r1, r2, r3) = bifrost::tokio::join!(f1, f2, f3);
    let mut par_acc = PageAccumulator::new();
    par_acc.merge(r1).unwrap();
    par_acc.merge(r2).unwrap();
    par_acc.merge(r3).unwrap();
    let page = par_acc.into_loaded_page("/blog/p", None, &[], 0).unwrap();
    let par_ms = par_start.elapsed().as_secs_f64() * 1000.0;

    println!(
        "[bench] 3_loaders_20ms_each: sequential={:.2} ms vs join!={:.2} ms ({:.2}x speedup)",
        seq_ms,
        par_ms,
        seq_ms / par_ms
    );
    assert!(par_ms < seq_ms * 0.65);
    assert!(!page.props_json.is_empty());
}
