use axum::body::Body;
use axum::http::{HeaderMap, HeaderName, HeaderValue, Method, Request, StatusCode};
use bifrost::protocol::{RouteSpec, make_build_spec};
use bifrost::{Bifrost, Ctx, LoaderError, PageData, RenderError, RenderOutput, RenderRequest, Renderer};
use bytes::Bytes;
use http_body_util::BodyExt;
use include_dir::{Dir, DirEntry, File};
use serde::Deserialize;
use std::collections::BTreeMap;
use std::future::Future;
use std::path::PathBuf;
use std::pin::Pin;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use tokio::sync::mpsc;
use tower::ServiceExt;

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct ConformanceSpec {
    name: String,
    #[serde(default)]
    #[allow(dead_code)]
    description: String,
    #[serde(default)]
    known_failure: Vec<String>,
    setup: ConformanceSetup,
    steps: Vec<ConformanceStep>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct ConformanceSetup {
    #[serde(default = "default_kind")]
    kind: String,
    #[serde(default = "default_pattern")]
    pattern: String,
    #[serde(default)]
    navigation: bool,
    #[serde(default)]
    cache_control: String,
    #[serde(default = "default_renderer")]
    renderer: String,
    #[serde(default = "default_head")]
    head: String,
    #[serde(default = "default_body")]
    body: String,
    #[serde(default)]
    loader: Option<ConformanceLoader>,
    #[serde(default = "default_asset_path")]
    asset_path: String,
    #[serde(default = "default_asset_body")]
    asset_body: String,
    #[serde(default)]
    asset_hash: String,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
struct ConformanceLoader {
    #[serde(default)]
    props: serde_json::Map<String, serde_json::Value>,
    #[serde(default)]
    echo_header: String,
    #[serde(default)]
    status: Option<u16>,
    #[serde(default)]
    headers: BTreeMap<String, String>,
    #[serde(default)]
    error: String,
    #[serde(default)]
    not_found: bool,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct ConformanceStep {
    request: ConformanceRequest,
    expect: ConformanceExpect,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct ConformanceRequest {
    #[serde(default = "default_method")]
    method: String,
    path: String,
    #[serde(default)]
    headers: BTreeMap<String, String>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct ConformanceExpect {
    status: u16,
    #[serde(default)]
    headers_exact: BTreeMap<String, String>,
    #[serde(default)]
    headers_contains: BTreeMap<String, String>,
    #[serde(default)]
    headers_absent: Vec<String>,
    #[serde(default)]
    body_contains: Vec<String>,
    #[serde(default)]
    body_not_contains: Vec<String>,
    #[serde(default)]
    body_empty: Option<bool>,
    #[serde(default)]
    loader_calls: Option<usize>,
    #[serde(default)]
    render_calls: Option<usize>,
}

fn default_kind() -> String {
    "server".into()
}
fn default_pattern() -> String {
    "/".into()
}
fn default_renderer() -> String {
    "buffered".into()
}
fn default_head() -> String {
    "<title>Spec</title>".into()
}
fn default_body() -> String {
    "<main>hello</main>".into()
}
fn default_asset_path() -> String {
    "dist/app.js".into()
}
fn default_asset_body() -> String {
    "console.log('spec');".into()
}
fn default_method() -> String {
    "GET".into()
}

struct ConformanceRenderer {
    mode: String,
    head: Bytes,
    body: Bytes,
    render_calls: Arc<AtomicUsize>,
}

impl Renderer for ConformanceRenderer {
    fn render<'a>(
        &'a self,
        _req: RenderRequest<'a>,
    ) -> Pin<Box<dyn Future<Output = Result<RenderOutput, RenderError>> + Send + 'a>> {
        self.render_calls.fetch_add(1, Ordering::SeqCst);
        let mode = self.mode.clone();
        let head = self.head.clone();
        let body = self.body.clone();
        Box::pin(async move {
            match mode.as_str() {
                "overloaded" => Err(RenderError::Overloaded),
                "error" => Err(RenderError::Remote("super-secret-stacktrace".into())),
                "stream" => {
                    let (tx, rx) = mpsc::channel(4);
                    let mid = body.len() / 2;
                    let p1 = body.slice(..mid);
                    let p2 = body.slice(mid..);
                    tokio::spawn(async move {
                        let _ = tx.send(Ok(p1)).await;
                        let _ = tx.send(Ok(p2)).await;
                    });
                    Ok(RenderOutput::Stream { head, body: rx })
                }
                _ => Ok(RenderOutput::Buffered { head, body }),
            }
        })
    }

    fn health<'a>(&'a self) -> Pin<Box<dyn Future<Output = Result<(), RenderError>> + Send + 'a>> {
        Box::pin(async { Ok(()) })
    }
}

fn leak_manifest_dir(
    pattern: &str,
    kind: &str,
    navigation: bool,
    asset_path: &str,
    asset_body: &str,
    asset_hash: &str,
) -> &'static Dir<'static> {
    let (_, spec_hash) = make_build_spec(
        "svelte",
        vec![RouteSpec {
            pattern: pattern.to_string(),
            view: "pages/spec.svelte".to_string(),
            kind: kind.to_string(),
            framework: String::new(),
            navigation,
        }],
    )
    .unwrap();

    let hash = if asset_hash.is_empty() {
        "conformancehash123456".to_string()
    } else {
        asset_hash.to_string()
    };

    let server_view = if kind == "client" {
        serde_json::Value::Null
    } else {
        serde_json::json!({ "entry": { "path": "ssr/spec.js", "hash": "", "size": 0 } })
    };

    let manifest_json = serde_json::json!({
        "schema": 5,
        "specHash": spec_hash,
        "buildId": "conformance123456",
        "views": [{
            "id": "v1",
            "client": { "entry": { "path": asset_path, "hash": hash, "size": asset_body.len() } },
            "server": server_view
        }],
        "routes": [{
            "pattern": pattern,
            "kind": kind,
            "viewId": "v1"
        }],
        "clientFiles": [{
            "path": asset_path,
            "hash": hash,
            "size": asset_body.len()
        }]
    })
    .to_string();

    let manifest_bytes: &'static [u8] = Box::leak(manifest_json.into_bytes().into_boxed_slice());
    let asset_bytes: &'static [u8] =
        Box::leak(asset_body.as_bytes().to_vec().into_boxed_slice());
    let asset_path_static: &'static str = Box::leak(asset_path.to_string().into_boxed_str());

    let asset_file = File::new(asset_path_static, asset_bytes);
    let manifest_file = File::new("manifest.json", manifest_bytes);

    let root_entries: &'static [DirEntry<'static>] = if let Some((dir_name, _)) =
        asset_path_static.split_once('/')
    {
        let sub_entries: &'static [DirEntry<'static>] =
            Box::leak(vec![DirEntry::File(asset_file)].into_boxed_slice());
        let sub_dir = Dir::new(dir_name, sub_entries);
        Box::leak(vec![DirEntry::File(manifest_file), DirEntry::Dir(sub_dir)].into_boxed_slice())
    } else {
        Box::leak(vec![DirEntry::File(manifest_file), DirEntry::File(asset_file)].into_boxed_slice())
    };
    Box::leak(Box::new(Dir::new("", root_entries)))
}

async fn run_conformance_spec_rust(spec: &ConformanceSpec) -> Result<(), String> {
    let loader_calls = Arc::new(AtomicUsize::new(0));
    let render_calls = Arc::new(AtomicUsize::new(0));

    let assets = leak_manifest_dir(
        &spec.setup.pattern,
        &spec.setup.kind,
        spec.setup.navigation,
        &spec.setup.asset_path,
        &spec.setup.asset_body,
        &spec.setup.asset_hash,
    );

    let renderer = Arc::new(ConformanceRenderer {
        mode: spec.setup.renderer.clone(),
        head: Bytes::from(spec.setup.head.clone()),
        body: Bytes::from(spec.setup.body.clone()),
        render_calls: Arc::clone(&render_calls),
    });

    let mut builder = Bifrost::builder()
        .framework("svelte")
        .assets(assets)
        .renderer(renderer);

    match spec.setup.kind.as_str() {
        "server" => {
            if let Some(cfg) = spec.setup.loader.clone() {
                let lc = Arc::clone(&loader_calls);
                builder = builder.server(&spec.setup.pattern, "pages/spec.svelte", move |req| {
                    let cfg = cfg.clone();
                    let lc = Arc::clone(&lc);
                    async move {
                        lc.fetch_add(1, Ordering::SeqCst);
                        if !cfg.error.is_empty() {
                            return Err(LoaderError::internal(cfg.error));
                        }
                        if cfg.not_found {
                            return Err(LoaderError::not_found("not found"));
                        }
                        let ctx = Ctx::from_request(&req, std::collections::HashMap::new());
                        let mut props = cfg.props.clone();
                        if !cfg.echo_header.is_empty() {
                            let val = ctx.header(&cfg.echo_header).unwrap_or("").to_string();
                            props.insert("header".into(), serde_json::Value::String(val));
                        }
                        let mut pd = PageData::new(serde_json::Value::Object(props));
                        if let Some(code) = cfg.status {
                            pd = pd.status(StatusCode::from_u16(code).unwrap());
                        }
                        if !cfg.headers.is_empty() {
                            let mut hmap = HeaderMap::new();
                            for (k, v) in &cfg.headers {
                                let name = HeaderName::from_bytes(k.as_bytes()).unwrap();
                                let val = HeaderValue::from_str(v).unwrap();
                                hmap.append(name, val);
                            }
                            pd = pd.headers(hmap);
                        }
                        Ok(pd)
                    }
                });
            } else {
                builder = builder.server_page(&spec.setup.pattern, "pages/spec.svelte");
            }
            if spec.setup.navigation {
                builder = builder.with_navigation();
            }
            if !spec.setup.cache_control.is_empty() {
                builder = builder.with_cache(&spec.setup.cache_control);
            }
        }
        "client" => {
            builder = builder.client(&spec.setup.pattern, "pages/spec.svelte");
        }
        other => return Err(format!("unsupported setup kind {other:?}")),
    }

    let app = builder.build().await.map_err(|e| format!("build: {e}"))?;
    let svc = app.resolve_markdown(app.router());

    for (step_idx, step) in spec.steps.iter().enumerate() {
        let method = Method::from_bytes(step.request.method.as_bytes())
            .map_err(|e| format!("step {step_idx}: invalid method: {e}"))?;
        let mut req_builder = Request::builder().method(method).uri(&step.request.path);
        for (k, v) in &step.request.headers {
            req_builder = req_builder.header(k.as_str(), v.as_str());
        }
        let req = req_builder
            .body(Body::empty())
            .map_err(|e| format!("step {step_idx}: build request: {e}"))?;

        let resp = svc
            .clone()
            .oneshot(req)
            .await
            .map_err(|e| format!("step {step_idx}: oneshot: {e}"))?;

        let status = resp.status().as_u16();
        let headers = resp.headers().clone();
        let body_bytes = resp
            .into_body()
            .collect()
            .await
            .map_err(|e| format!("step {step_idx}: collect body: {e}"))?
            .to_bytes();
        let body = String::from_utf8_lossy(&body_bytes);

        if status != step.expect.status {
            return Err(format!(
                "step {step_idx}: status = {status}, want {} (body={body:?})",
                step.expect.status
            ));
        }

        for (k, want) in &step.expect.headers_exact {
            let joined = join_header(&headers, k);
            if joined != *want {
                return Err(format!(
                    "step {step_idx}: header {k:?} = {joined:?}, want exact {want:?}"
                ));
            }
        }
        for (k, sub) in &step.expect.headers_contains {
            let joined = join_header(&headers, k);
            if !joined.to_lowercase().contains(&sub.to_lowercase()) {
                return Err(format!(
                    "step {step_idx}: header {k:?} = {joined:?} does not contain {sub:?}"
                ));
            }
        }
        for k in &step.expect.headers_absent {
            let name = HeaderName::from_bytes(k.as_bytes()).unwrap();
            if headers.contains_key(&name) {
                return Err(format!("step {step_idx}: header {k:?} expected absent"));
            }
        }
        for sub in &step.expect.body_contains {
            if !body.contains(sub.as_str()) {
                return Err(format!(
                    "step {step_idx}: body does not contain {sub:?} (body={body:?})"
                ));
            }
        }
        for sub in &step.expect.body_not_contains {
            if body.contains(sub.as_str()) {
                return Err(format!(
                    "step {step_idx}: body unexpectedly contains {sub:?}"
                ));
            }
        }
        if let Some(want_empty) = step.expect.body_empty {
            let is_empty = body_bytes.is_empty();
            if is_empty != want_empty {
                return Err(format!(
                    "step {step_idx}: body_empty = {is_empty}, want {want_empty} (len={})",
                    body_bytes.len()
                ));
            }
        }
        if let Some(want_lc) = step.expect.loader_calls {
            let got = loader_calls.load(Ordering::SeqCst);
            if got != want_lc {
                return Err(format!(
                    "step {step_idx}: loader_calls = {got}, want {want_lc}"
                ));
            }
        }
        if let Some(want_rc) = step.expect.render_calls {
            let got = render_calls.load(Ordering::SeqCst);
            if got != want_rc {
                return Err(format!(
                    "step {step_idx}: render_calls = {got}, want {want_rc}"
                ));
            }
        }
    }

    Ok(())
}

fn join_header(headers: &HeaderMap, key: &str) -> String {
    let Ok(name) = HeaderName::from_bytes(key.as_bytes()) else {
        return String::new();
    };
    headers
        .get_all(&name)
        .iter()
        .filter_map(|v| v.to_str().ok())
        .collect::<Vec<_>>()
        .join(", ")
}

#[tokio::test]
async fn conformance_specs() {
    let specs_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../../specs/conformance");
    let mut files: Vec<PathBuf> = std::fs::read_dir(&specs_dir)
        .unwrap_or_else(|e| panic!("read {}: {e}", specs_dir.display()))
        .filter_map(|e| e.ok().map(|e| e.path()))
        .filter(|p| p.extension().and_then(|s| s.to_str()) == Some("json"))
        .collect();
    files.sort();
    assert!(
        !files.is_empty(),
        "no conformance specs found in {}",
        specs_dir.display()
    );

    let mut passed = 0usize;
    let mut known_failed = 0usize;
    for path in files {
        let raw = std::fs::read_to_string(&path)
            .unwrap_or_else(|e| panic!("read {}: {e}", path.display()));
        let spec: ConformanceSpec = serde_json::from_str(&raw)
            .unwrap_or_else(|e| panic!("strict schema parse {}: {e}", path.display()));
        assert!(!spec.name.is_empty(), "{}: missing name", path.display());

        let is_known_failure = spec.known_failure.iter().any(|k| k == "rust");
        let res = run_conformance_spec_rust(&spec).await;
        if is_known_failure {
            if res.is_ok() {
                panic!(
                    "STRICT RATCHET: spec {:?} is marked known_failure for \"rust\" but now PASSES; remove \"rust\" from known_failure in {}",
                    spec.name,
                    path.display()
                );
            }
            known_failed += 1;
        } else if let Err(err) = res {
            panic!("conformance spec {:?} failed: {err}", spec.name);
        } else {
            passed += 1;
        }
    }
    eprintln!(
        "[conformance/rust] passed={passed}, known_failure={known_failed}"
    );
}
