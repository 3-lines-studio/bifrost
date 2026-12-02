use crate::dochtml::{escape_script_json, Shell, ASSET_PREFIX, DEV_PREFIX};
use crate::error::{Error, LoaderError};
use crate::markdown::{accepts_markdown, html_to_markdown, MarkdownMatcher, MarkdownRequested};
use crate::protocol::{DocumentAttributes, FileRef, Manifest, RuntimeLimits, SCHEMA};
use crate::renderer::{
    BunIpcRenderer, RenderError, RenderOutput, RenderRequest, Renderer, ViteDevRenderer,
};
use axum::body::Body;
use axum::extract::{Path as AxumPath, Request, State};
use axum::http::{header, HeaderMap, HeaderValue, Method, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::{any, get};
use axum::Router;
use bytes::Bytes;
use flate2::write::GzEncoder;
use flate2::Compression;
use http_body_util::{BodyExt, Full};
use hyper_util::rt::TokioIo;
use include_dir::Dir;
use serde::Serialize;
use std::collections::HashMap;
use std::future::Future;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::sync::Arc;
use tokio::net::TcpStream;

const DEFAULT_CACHE_CONTROL: &str = "private, no-cache, no-store, max-age=0, must-revalidate";
pub const NAVIGATION_MEDIA_TYPE: &str = "application/vnd.bifrost.navigation+json";

pub struct LoadedPage {
    pub props_json: Vec<u8>,
    pub document: DocumentAttributes,
    pub status: StatusCode,
    pub headers: HeaderMap,
    pub error_fallbacks: usize,
}

pub type BoxLoader = Arc<
    dyn Fn(Request) -> Pin<Box<dyn Future<Output = Result<LoadedPage, LoaderError>> + Send>>
        + Send
        + Sync,
>;

#[derive(Clone)]
pub enum RouteKind {
    Server {
        loader: Option<BoxLoader>,
        cache_control: Option<String>,
        navigation: bool,
    },
    Static,
    Client,
}

#[derive(Clone)]
pub struct RouteDecl {
    pub pattern: String,
    pub view: String,
    pub kind: RouteKind,
}

#[derive(Clone)]
struct PreparedVariant {
    data: Bytes,
    etag: HeaderValue,
    encoding: Option<HeaderValue>,
}

#[derive(Clone)]
struct PreparedArtifact {
    content_type: HeaderValue,
    identity: PreparedVariant,
    br: Option<PreparedVariant>,
    gzip: Option<PreparedVariant>,
}

impl PreparedArtifact {
    fn from_dir(
        dir: &Dir<'static>,
        file: &FileRef,
        encoded_map: &HashMap<&str, Vec<(&str, &FileRef)>>,
        content_type: &str,
    ) -> Result<Self, Error> {
        let raw = dir
            .get_file(&file.path)
            .ok_or_else(|| Error::new(format!("missing embedded artifact {}", file.path)))?
            .contents();
        let identity = PreparedVariant {
            data: Bytes::from_static(raw),
            etag: HeaderValue::from_str(&format!("\"{}\"", file.hash))
                .map_err(|e| Error::new(e.to_string()))?,
            encoding: None,
        };
        let mut br = None;
        let mut gzip = None;
        if let Some(variants) = encoded_map.get(file.path.as_str()) {
            for (enc, ref_file) in variants {
                if let Some(f) = dir.get_file(&ref_file.path) {
                    let v = PreparedVariant {
                        data: Bytes::from_static(f.contents()),
                        etag: HeaderValue::from_str(&format!("\"{}-{}\"", ref_file.hash, enc))
                            .map_err(|e| Error::new(e.to_string()))?,
                        encoding: Some(
                            HeaderValue::from_str(enc).map_err(|e| Error::new(e.to_string()))?,
                        ),
                    };
                    match *enc {
                        "br" => br = Some(v),
                        "gzip" => gzip = Some(v),
                        _ => {}
                    }
                }
            }
        }
        Ok(Self {
            content_type: HeaderValue::from_str(content_type)
                .map_err(|e| Error::new(e.to_string()))?,
            identity,
            br,
            gzip,
        })
    }

    fn select(&self, accept_encoding: &str) -> &PreparedVariant {
        if !accept_encoding.is_empty() {
            if let Some(ref br) = self.br {
                if accept_encoding.contains("br") {
                    return br;
                }
            }
            if let Some(ref gz) = self.gzip {
                if accept_encoding.contains("gzip") {
                    return gz;
                }
            }
        }
        &self.identity
    }
}

fn accepts_gzip(headers: &HeaderMap) -> bool {
    headers
        .get(header::ACCEPT_ENCODING)
        .and_then(|v| v.to_str().ok())
        .map(|s| {
            s.split(',').any(|part| {
                let mut iter = part.split(';').map(str::trim);
                let Some(enc) = iter.next() else {
                    return false;
                };
                if !enc.eq_ignore_ascii_case("gzip") {
                    return false;
                }
                for param in iter {
                    if let Some((k, v)) = param.split_once('=') {
                        if k.trim().eq_ignore_ascii_case("q") {
                            return v.trim().parse::<f64>().map(|q| q > 0.0).unwrap_or(false);
                        }
                    }
                }
                true
            })
        })
        .unwrap_or(false)
}

fn gzip_bytes(data: &[u8]) -> Option<Bytes> {
    let mut encoder = GzEncoder::new(Vec::with_capacity(data.len() / 2), Compression::new(3));
    encoder.write_all(data).ok()?;
    let compressed = encoder.finish().ok()?;
    Some(Bytes::from(compressed))
}

fn serve_artifact(
    artifact: &PreparedArtifact,
    req_headers: &HeaderMap,
    cache_control: &'static str,
) -> Response {
    let ae = req_headers
        .get(header::ACCEPT_ENCODING)
        .and_then(|v| v.to_str().ok())
        .unwrap_or("");
    let variant = artifact.select(ae);

    if let Some(inm) = req_headers
        .get(header::IF_NONE_MATCH)
        .and_then(|v| v.to_str().ok())
    {
        if inm == "*" || inm == variant.etag.to_str().unwrap_or("") {
            return Response::builder()
                .status(StatusCode::NOT_MODIFIED)
                .header(header::ETAG, variant.etag.clone())
                .header(header::VARY, "Accept-Encoding")
                .body(Body::empty())
                .unwrap();
        }
    }

    let mut builder = Response::builder()
        .status(StatusCode::OK)
        .header(header::CONTENT_TYPE, artifact.content_type.clone())
        .header(header::CACHE_CONTROL, cache_control)
        .header(header::ETAG, variant.etag.clone())
        .header(header::VARY, "Accept-Encoding")
        .header(header::CONTENT_LENGTH, variant.data.len());
    if let Some(ref enc) = variant.encoding {
        builder = builder.header(header::CONTENT_ENCODING, enc.clone());
    }
    builder.body(Body::from(variant.data.clone())).unwrap()
}

#[derive(Serialize)]
struct NavigationPage<'a> {
    build: &'a str,
    view: &'a str,
    props: &'a serde_json::value::RawValue,
    document: &'a DocumentAttributes,
    head: &'a str,
}

struct ServerRouteState {
    renderer: Arc<dyn Renderer>,
    entry: String,
    shell: Shell,
    loader: Option<BoxLoader>,
    cache_control: String,
    limits: RuntimeLimits,
    navigation_view: Option<String>,
    navigation_build: Option<String>,
}

async fn handle_server_route(
    State(state): State<Arc<ServerRouteState>>,
    req: Request,
) -> Response {
    let is_head = req.method() == Method::HEAD;
    let want_gzip = !is_head && accepts_gzip(req.headers());
    let accept_header = req
        .headers()
        .get(header::ACCEPT)
        .and_then(|v| v.to_str().ok())
        .unwrap_or("");
    let is_navigation = state.navigation_view.is_some()
        && req.method() == Method::GET
        && accept_header == NAVIGATION_MEDIA_TYPE;
    let is_markdown =
        req.extensions().get::<MarkdownRequested>().is_some() || accepts_markdown(accept_header);

    let loaded = match &state.loader {
        Some(loader) => match loader(req).await {
            Ok(page) => page,
            Err(err) => return err.into_response(),
        },
        None => LoadedPage {
            props_json: b"{}".to_vec(),
            document: DocumentAttributes {
                lang: "en".into(),
                ..Default::default()
            },
            status: StatusCode::OK,
            headers: HeaderMap::new(),
            error_fallbacks: 0,
        },
    };

    if loaded.props_json.len() > state.limits.max_props_bytes {
        return (StatusCode::INTERNAL_SERVER_ERROR, "page props exceed limit").into_response();
    }
    let safe_json = escape_script_json(&loaded.props_json);

    let render_req = RenderRequest {
        entry: &state.entry,
        props_json: &safe_json,
        head_only: is_navigation,
    };

    match state.renderer.render(render_req).await {
        Ok(RenderOutput::Buffered { head, body }) => {
            if head.len() > state.limits.max_head_bytes {
                return (
                    StatusCode::INTERNAL_SERVER_ERROR,
                    "renderer head exceeds limit",
                )
                    .into_response();
            }

            if is_markdown {
                let html_str = String::from_utf8_lossy(&body);
                let md = match html_to_markdown(&html_str) {
                    Ok(m) => m,
                    Err(e) => return (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()).into_response(),
                };
                return Response::builder()
                    .status(loaded.status)
                    .header(header::CONTENT_TYPE, "text/markdown; charset=utf-8")
                    .header(header::CACHE_CONTROL, state.cache_control.as_str())
                    .header(header::VARY, "Accept")
                    .header(header::CONTENT_LENGTH, md.len())
                    .body(Body::from(md))
                    .unwrap();
            }

            if is_navigation {
                let props_str = match std::str::from_utf8(&safe_json) {
                    Ok(s) => s,
                    Err(e) => {
                        return (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()).into_response()
                    }
                };
                let raw_props = match serde_json::value::RawValue::from_string(props_str.to_string())
                {
                    Ok(r) => r,
                    Err(e) => {
                        return (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()).into_response()
                    }
                };
                let head_str = String::from_utf8_lossy(&head);
                let payload = NavigationPage {
                    build: state.navigation_build.as_deref().unwrap_or(""),
                    view: state.navigation_view.as_deref().unwrap_or(""),
                    props: &raw_props,
                    document: &loaded.document,
                    head: &head_str,
                };
                let json = match serde_json::to_vec(&payload) {
                    Ok(j) => Bytes::from(j),
                    Err(e) => {
                        return (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()).into_response()
                    }
                };
                return build_encoded_response(
                    loaded.status,
                    NAVIGATION_MEDIA_TYPE,
                    "no-store",
                    &loaded.headers,
                    json,
                    want_gzip,
                );
            }

            let html = state
                .shell
                .render_buffered(&head, &body, &safe_json, &loaded.document);
            build_encoded_response(
                loaded.status,
                "text/html; charset=utf-8",
                state.cache_control.as_str(),
                &loaded.headers,
                html,
                want_gzip,
            )
        }
        Err(RenderError::Overloaded) => {
            (StatusCode::SERVICE_UNAVAILABLE, "renderer busy").into_response()
        }
        Err(err) => {
            if loaded.error_fallbacks > 0 {
                let is_dev = std::env::var("BIFROST_DEV_DIR")
                    .map(|v| !v.is_empty())
                    .unwrap_or(false);
                let message = if is_dev {
                    err.to_string()
                } else {
                    "Internal Server Error".to_string()
                };
                for level in (0..loaded.error_fallbacks).rev() {
                    let mut map: serde_json::Map<String, serde_json::Value> =
                        serde_json::from_slice(&safe_json).unwrap_or_default();
                    map.remove("__bifrostNotFound");
                    map.insert(
                        "__bifrostError".into(),
                        serde_json::Value::String(message.clone()),
                    );
                    map.insert(
                        "__bifrostErrorLevel".into(),
                        serde_json::Value::Number((level as u64).into()),
                    );
                    let Ok(err_raw) = serde_json::to_vec(&map) else {
                        break;
                    };
                    let err_safe = escape_script_json(&err_raw);
                    let fallback_req = RenderRequest {
                        entry: &state.entry,
                        props_json: &err_safe,
                        head_only: false,
                    };
                    if let Ok(RenderOutput::Buffered { head, body }) =
                        state.renderer.render(fallback_req).await
                    {
                        let html = state.shell.render_buffered(
                            &head,
                            &body,
                            &err_safe,
                            &loaded.document,
                        );
                        return build_encoded_response(
                            StatusCode::INTERNAL_SERVER_ERROR,
                            "text/html; charset=utf-8",
                            state.cache_control.as_str(),
                            &HeaderMap::new(),
                            html,
                            want_gzip,
                        );
                    }
                }
            }
            (StatusCode::INTERNAL_SERVER_ERROR, err.to_string()).into_response()
        }
    }
}

fn build_encoded_response(
    status: StatusCode,
    content_type: &'static str,
    cache_control: &str,
    extra_headers: &HeaderMap,
    payload: Bytes,
    want_gzip: bool,
) -> Response {
    let (body, gzipped) = if want_gzip {
        match gzip_bytes(&payload) {
            Some(gz) => (gz, true),
            None => (payload, false),
        }
    } else {
        (payload, false)
    };
    let mut builder = Response::builder()
        .status(status)
        .header(header::CONTENT_TYPE, content_type)
        .header(header::CACHE_CONTROL, cache_control)
        .header(
            header::VARY,
            if gzipped {
                "Accept, Accept-Encoding"
            } else {
                "Accept"
            },
        )
        .header(header::CONTENT_LENGTH, body.len());
    if gzipped {
        builder = builder.header(header::CONTENT_ENCODING, "gzip");
    }
    if let Some(headers_mut) = builder.headers_mut() {
        for (name, value) in extra_headers {
            headers_mut.append(name, value.clone());
        }
    }
    builder.body(Body::from(body)).unwrap()
}

struct DevStaticRouteState {
    renderer: Arc<dyn Renderer>,
    entry: String,
    shell: Shell,
    pages: HashMap<String, (Vec<u8>, DocumentAttributes)>,
}

async fn handle_dev_static_route(
    State(state): State<Arc<DevStaticRouteState>>,
    req: Request,
) -> Response {
    let path = req.uri().path();
    let Some((props, doc)) = state.pages.get(path) else {
        return StatusCode::NOT_FOUND.into_response();
    };
    let safe_json = escape_script_json(props);
    let render_req = RenderRequest {
        entry: &state.entry,
        props_json: &safe_json,
        head_only: false,
    };
    match state.renderer.render(render_req).await {
        Ok(RenderOutput::Buffered { head, body }) => {
            let html = state.shell.render_buffered(&head, &body, &safe_json, doc);
            Response::builder()
                .status(StatusCode::OK)
                .header(header::CONTENT_TYPE, "text/html; charset=utf-8")
                .header(header::CACHE_CONTROL, "no-store")
                .header(header::CONTENT_LENGTH, html.len())
                .body(Body::from(html))
                .unwrap()
        }
        Err(err) => (StatusCode::INTERNAL_SERVER_ERROR, err.to_string()).into_response(),
    }
}

fn is_websocket_upgrade(headers: &HeaderMap) -> bool {
    headers
        .get(header::UPGRADE)
        .and_then(|v| v.to_str().ok())
        .map(|v| v.eq_ignore_ascii_case("websocket"))
        .unwrap_or(false)
}

async fn handle_dev_proxy(State(vite_port): State<u16>, req: Request) -> Response {
    let path_and_query = req
        .uri()
        .path_and_query()
        .map(|pq| pq.as_str())
        .unwrap_or(DEV_PREFIX)
        .to_string();

    if is_websocket_upgrade(req.headers()) {
        return handle_dev_ws_proxy(vite_port, path_and_query, req).await;
    }

    let method = req.method().clone();
    let headers = req.headers().clone();
    let body_bytes = match req.into_body().collect().await {
        Ok(collected) => collected.to_bytes(),
        Err(e) => return (StatusCode::BAD_GATEWAY, e.to_string()).into_response(),
    };

    let stream = match TcpStream::connect(("127.0.0.1", vite_port)).await {
        Ok(s) => s,
        Err(e) => return (StatusCode::BAD_GATEWAY, e.to_string()).into_response(),
    };
    let io = TokioIo::new(stream);
    let (mut sender, conn) = match hyper::client::conn::http1::handshake(io).await {
        Ok(c) => c,
        Err(e) => return (StatusCode::BAD_GATEWAY, e.to_string()).into_response(),
    };
    tokio::spawn(async move {
        let _ = conn.await;
    });

    let mut proxy_req = hyper::Request::builder()
        .method(method)
        .uri(&path_and_query)
        .header(header::HOST, format!("127.0.0.1:{vite_port}"));
    if let Some(h) = proxy_req.headers_mut() {
        for (name, val) in &headers {
            if name != header::HOST && name != header::CONNECTION {
                h.append(name, val.clone());
            }
        }
    }
    let proxy_req = match proxy_req.body(Full::new(body_bytes)) {
        Ok(r) => r,
        Err(e) => return (StatusCode::BAD_GATEWAY, e.to_string()).into_response(),
    };

    let resp = match sender.send_request(proxy_req).await {
        Ok(r) => r,
        Err(e) => return (StatusCode::BAD_GATEWAY, e.to_string()).into_response(),
    };
    let status = resp.status();
    let resp_headers = resp.headers().clone();
    let resp_bytes = match resp.into_body().collect().await {
        Ok(c) => c.to_bytes(),
        Err(e) => return (StatusCode::BAD_GATEWAY, e.to_string()).into_response(),
    };

    let mut out = Response::builder().status(status);
    if let Some(h) = out.headers_mut() {
        for (name, val) in &resp_headers {
            if name != header::TRANSFER_ENCODING && name != header::CONNECTION {
                h.append(name, val.clone());
            }
        }
    }
    out.body(Body::from(resp_bytes)).unwrap()
}

/// Proxies WebSocket upgrade requests (used by Vite HMR) bidirectionally over
/// HTTP/1.1 upgrades without requiring an extra WebSocket crate.
async fn handle_dev_ws_proxy(
    vite_port: u16,
    path_and_query: String,
    mut client_req: Request,
) -> Response {
    let client_upgrade = hyper::upgrade::on(&mut client_req);

    let stream = match TcpStream::connect(("127.0.0.1", vite_port)).await {
        Ok(s) => s,
        Err(e) => return (StatusCode::BAD_GATEWAY, e.to_string()).into_response(),
    };
    let io = TokioIo::new(stream);
    let (mut sender, conn) = match hyper::client::conn::http1::handshake(io).await {
        Ok(c) => c,
        Err(e) => return (StatusCode::BAD_GATEWAY, e.to_string()).into_response(),
    };
    tokio::spawn(async move {
        let _ = conn.with_upgrades().await;
    });

    let mut upstream_req = hyper::Request::builder()
        .method(client_req.method().clone())
        .uri(&path_and_query)
        .header(header::HOST, format!("127.0.0.1:{vite_port}"));
    if let Some(h) = upstream_req.headers_mut() {
        for (name, val) in client_req.headers() {
            if name != header::HOST {
                h.append(name, val.clone());
            }
        }
    }
    let upstream_req = match upstream_req.body(Full::new(Bytes::new())) {
        Ok(r) => r,
        Err(e) => return (StatusCode::BAD_GATEWAY, e.to_string()).into_response(),
    };

    let mut upstream_resp = match sender.send_request(upstream_req).await {
        Ok(r) => r,
        Err(e) => return (StatusCode::BAD_GATEWAY, e.to_string()).into_response(),
    };

    if upstream_resp.status() != StatusCode::SWITCHING_PROTOCOLS {
        let status = upstream_resp.status();
        let body = upstream_resp
            .into_body()
            .collect()
            .await
            .map(|c| c.to_bytes())
            .unwrap_or_default();
        return (status, body).into_response();
    }

    let mut resp_builder = Response::builder().status(StatusCode::SWITCHING_PROTOCOLS);
    if let Some(h) = resp_builder.headers_mut() {
        for (name, val) in upstream_resp.headers() {
            h.append(name, val.clone());
        }
    }

    let upstream_upgrade = hyper::upgrade::on(&mut upstream_resp);
    tokio::spawn(async move {
        if let (Ok(client_io), Ok(upstream_io)) = (client_upgrade.await, upstream_upgrade.await) {
            let mut client_stream = TokioIo::new(client_io);
            let mut upstream_stream = TokioIo::new(upstream_io);
            let _ = tokio::io::copy_bidirectional(&mut client_stream, &mut upstream_stream).await;
        }
    });

    resp_builder.body(Body::empty()).unwrap()
}

pub struct Runtime {
    pub router: Router,
    pub renderer: Option<Arc<dyn Renderer>>,
    pub markdown_matcher: Arc<MarkdownMatcher>,
    _runtime_dir: Option<PathBuf>,
}

impl Drop for Runtime {
    fn drop(&mut self) {
        if let Some(ref dir) = self._runtime_dir {
            let _ = std::fs::remove_dir_all(dir);
        }
    }
}

fn axum_pattern(pattern: &str) -> String {
    let base = if pattern == "/{$}" {
        "/".to_string()
    } else if let Some(stripped) = pattern.strip_suffix("/{$}") {
        if stripped.is_empty() {
            "/".to_string()
        } else {
            stripped.to_string()
        }
    } else {
        pattern.to_string()
    };
    // Convert Go ServeMux wildcard `{name...}` to Axum 0.8 `{*name}`
    if let Some(open) = base.find('{') {
        if let Some(rest) = base[open + 1..].strip_suffix("...}") {
            return format!("{}{{*{rest}}}", &base[..open]);
        }
    }
    base
}

fn extract_dir(dir: &Dir<'_>, dst: &Path) -> Result<(), Error> {
    std::fs::create_dir_all(dst)?;
    for file in dir.files() {
        let out = dst.join(file.path());
        if let Some(parent) = out.parent() {
            std::fs::create_dir_all(parent)?;
        }
        std::fs::write(&out, file.contents())?;
    }
    for sub in dir.dirs() {
        extract_dir(sub, dst)?;
    }
    Ok(())
}

fn entry_files_for_framework(framework: &str, view_id: &str) -> (String, String) {
    match framework {
        "svelte" => (format!("{view_id}-client.ts"), format!("{view_id}-server.ts")),
        _ => (
            format!("{view_id}-client.tsx"),
            format!("{view_id}-server.tsx"),
        ),
    }
}

#[allow(clippy::too_many_arguments)]
pub async fn compile_runtime(
    assets: &'static Dir<'static>,
    framework: &str,
    expected_spec_hash: &str,
    routes: Vec<RouteDecl>,
    render_concurrency: usize,
    render_queue: usize,
    limits: RuntimeLimits,
    custom_renderer: Option<Arc<dyn Renderer>>,
) -> Result<Runtime, Error> {
    let dev_dir = std::env::var("BIFROST_DEV_DIR")
        .ok()
        .filter(|v| !v.is_empty());

    let manifest_bytes: Vec<u8> = if let Some(f) = assets.get_file("manifest.json") {
        f.contents().to_vec()
    } else if dev_dir.is_some() {
        std::fs::read(".bifrost/manifest.json")
            .map_err(|e| Error::new(format!("read dev manifest.json: {e}")))?
    } else {
        return Err(Error::new(
            "missing embedded manifest.json; run `bifrost build` first",
        ));
    };

    let manifest: Manifest = serde_json::from_slice(&manifest_bytes)?;
    if manifest.schema != SCHEMA {
        return Err(Error::new(format!(
            "manifest schema {} does not match runtime schema {SCHEMA}",
            manifest.schema
        )));
    }
    if manifest.spec_hash != expected_spec_hash {
        return Err(Error::new(format!(
            "stale build manifest: spec hash {} != app spec hash {expected_spec_hash}; run `bifrost build`",
            manifest.spec_hash
        )));
    }

    let mut runtime_dir: Option<PathBuf> = None;
    let renderer: Option<Arc<dyn Renderer>> = if let Some(custom) = custom_renderer {
        Some(custom)
    } else if dev_dir.is_some() {
        let socket = std::env::var("BIFROST_VITE_SOCKET")
            .map_err(|_| Error::new("BIFROST_VITE_SOCKET is required in dev mode"))?;
        let r = ViteDevRenderer::attach(socket)
            .await
            .map_err(Error::new)?;
        Some(Arc::new(r))
    } else if let Some(ref rt_file) = manifest.runtime {
        let dir = std::env::temp_dir().join(format!("bifrost-rs-run-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        if let Some(rt) = assets.get_dir("runtime") {
            extract_dir(rt, &dir)?;
        }
        if let Some(ssr) = assets.get_dir("ssr") {
            extract_dir(ssr, &dir)?;
        }
        let script = dir.join(&rt_file.path);
        let bun_bin = std::env::var("BIFROST_BUN").unwrap_or_else(|_| "bun".to_string());
        let r = BunIpcRenderer::start(
            &bun_bin,
            &script,
            &dir,
            render_concurrency,
            render_queue,
        )
        .await
        .map_err(Error::new)?;
        runtime_dir = Some(dir);
        Some(Arc::new(r))
    } else {
        None
    };

    let asset_base = if dev_dir.is_some() {
        String::new()
    } else {
        std::env::var("BIFROST_ASSET_BASE")
            .ok()
            .filter(|v| !v.is_empty())
            .unwrap_or_else(|| manifest.asset_base.clone())
    };

    let views_by_id: HashMap<&str, &crate::protocol::BuiltView> =
        manifest.views.iter().map(|v| (v.id.as_str(), v)).collect();
    let built_routes: HashMap<&str, &crate::protocol::BuiltRoute> = manifest
        .routes
        .iter()
        .map(|r| (r.pattern.as_str(), r))
        .collect();
    let mut encoded_map: HashMap<&str, Vec<(&str, &FileRef)>> = HashMap::new();
    for enc in &manifest.encoded {
        encoded_map
            .entry(enc.path.as_str())
            .or_default()
            .push((enc.encoding.as_str(), &enc.file));
    }

    let mut router = Router::new();
    let mut server_patterns = Vec::new();
    let mut non_server_exact = Vec::new();

    for decl in routes {
        let built = built_routes.get(decl.pattern.as_str()).ok_or_else(|| {
            Error::new(format!("manifest missing route {}", decl.pattern))
        })?;
        let view = views_by_id.get(built.view_id.as_str()).ok_or_else(|| {
            Error::new(format!("manifest missing view {}", built.view_id))
        })?;

        let (mut shell, server_entry) = if let Some(ref dev) = dev_dir {
            let (client_name, server_name) = entry_files_for_framework(framework, &view.id);
            let client_path = format!("{DEV_PREFIX}@fs{dev}/entries/{client_name}");
            let server_path = format!("/@fs{dev}/entries/{server_name}");
            let dev_assets = crate::protocol::AssetSet {
                entry: FileRef {
                    path: client_path,
                    hash: String::new(),
                    size: 0,
                },
                styles: vec![],
                imports: vec![],
            };
            (Shell::new(&dev_assets, "")?, server_path)
        } else {
            let shell = Shell::new(&view.client, &asset_base)?;
            let entry = view
                .server
                .as_ref()
                .and_then(|s| runtime_dir.as_ref().map(|d| d.join(&s.entry.path)))
                .map(|p| p.to_string_lossy().into_owned())
                .unwrap_or_default();
            (shell, entry)
        };

        let route_pat = axum_pattern(&decl.pattern);

        match decl.kind {
            RouteKind::Server {
                loader,
                cache_control,
                navigation,
            } => {
                let r = renderer.clone().ok_or_else(|| {
                    Error::new(format!("server route {} has no renderer", decl.pattern))
                })?;
                server_patterns.push(decl.pattern.clone());
                let (nav_view, nav_build) = if navigation {
                    shell = shell.with_navigation(manifest.build_id.clone());
                    (Some(view.id.clone()), Some(manifest.build_id.clone()))
                } else {
                    (None, None)
                };
                let state = Arc::new(ServerRouteState {
                    renderer: r,
                    entry: server_entry,
                    shell,
                    loader,
                    cache_control: cache_control
                        .unwrap_or_else(|| DEFAULT_CACHE_CONTROL.to_string()),
                    limits,
                    navigation_view: nav_view,
                    navigation_build: nav_build,
                });
                router = router.route(&route_pat, get(handle_server_route).with_state(state));
            }
            RouteKind::Static => {
                for doc in &built.documents {
                    non_server_exact.push(doc.path.clone());
                }
                if dev_dir.is_some() {
                    let r = renderer.clone().ok_or_else(|| {
                        Error::new(format!("static dev route {} has no renderer", decl.pattern))
                    })?;
                    let mut pages = HashMap::with_capacity(built.documents.len());
                    for doc in &built.documents {
                        let props = doc
                            .props
                            .as_ref()
                            .map(|raw| raw.get().as_bytes().to_vec())
                            .unwrap_or_else(|| b"{}".to_vec());
                        pages.insert(doc.path.clone(), (props, doc.document.clone()));
                    }
                    let state = Arc::new(DevStaticRouteState {
                        renderer: r,
                        entry: server_entry,
                        shell,
                        pages,
                    });
                    router = router.route(
                        &route_pat,
                        get(handle_dev_static_route).with_state(state),
                    );
                } else {
                    let mut docs: HashMap<String, PreparedArtifact> =
                        HashMap::with_capacity(built.documents.len());
                    for doc in &built.documents {
                        let art = PreparedArtifact::from_dir(
                            assets,
                            &doc.file,
                            &encoded_map,
                            "text/html; charset=utf-8",
                        )?;
                        docs.insert(doc.path.clone(), art);
                    }
                    let docs = Arc::new(docs);
                    router = router.route(
                        &route_pat,
                        get(move |req: Request| {
                            let docs = Arc::clone(&docs);
                            async move {
                                match docs.get(req.uri().path()) {
                                    Some(art) => serve_artifact(art, req.headers(), "no-cache"),
                                    None => StatusCode::NOT_FOUND.into_response(),
                                }
                            }
                        }),
                    );
                }
            }
            RouteKind::Client => {
                non_server_exact.push(route_pat.clone());
                let doc = shell.client_document();
                router = router.route(
                    &route_pat,
                    get(move || {
                        let doc = doc.clone();
                        async move {
                            Response::builder()
                                .status(StatusCode::OK)
                                .header(header::CONTENT_TYPE, "text/html; charset=utf-8")
                                .header(header::CACHE_CONTROL, "no-cache")
                                .header(header::CONTENT_LENGTH, doc.len())
                                .body(Body::from(doc))
                                .unwrap()
                        }
                    }),
                );
            }
        }
    }

    // Serve immutable built assets under /_bifrost/{*path}
    if dev_dir.is_none() {
        let mut client_assets: HashMap<String, PreparedArtifact> =
            HashMap::with_capacity(manifest.client_files.len());
        for file in &manifest.client_files {
            let mime = mime_guess::from_path(&file.path)
                .first_or_octet_stream()
                .essence_str()
                .to_string();
            let art = PreparedArtifact::from_dir(assets, file, &encoded_map, &mime)?;
            client_assets.insert(file.path.clone(), art);
        }
        let client_assets = Arc::new(client_assets);
        router = router.route(
            &format!("{ASSET_PREFIX}{{*path}}"),
            get(move |AxumPath(path): AxumPath<String>, headers: HeaderMap| {
                let client_assets = Arc::clone(&client_assets);
                async move {
                    match client_assets.get(&path) {
                        Some(art) => serve_artifact(
                            art,
                            &headers,
                            "public, max-age=31536000, immutable",
                        ),
                        None => StatusCode::NOT_FOUND.into_response(),
                    }
                }
            }),
        );

        // Serve public/ files
        for pub_asset in &manifest.public {
            non_server_exact.push(pub_asset.url.clone());
            let mime = mime_guess::from_path(&pub_asset.file.path)
                .first_or_octet_stream()
                .essence_str()
                .to_string();
            let art = Arc::new(PreparedArtifact::from_dir(
                assets,
                &pub_asset.file,
                &encoded_map,
                &mime,
            )?);
            router = router.route(
                &pub_asset.url,
                get(move |headers: HeaderMap| {
                    let art = Arc::clone(&art);
                    async move { serve_artifact(&art, &headers, "public, max-age=3600") }
                }),
            );
        }
    } else {
        // Dev proxy to Vite at /_bifrost/dev/{*path} (HTTP + WebSocket HMR upgrades)
        let vite_port: u16 = std::env::var("BIFROST_VITE_PORT")
            .ok()
            .and_then(|v| v.parse().ok())
            .ok_or_else(|| Error::new("invalid or missing BIFROST_VITE_PORT"))?;
        router = router
            .route(DEV_PREFIX, any(handle_dev_proxy).with_state(vite_port))
            .route(
                &format!("{DEV_PREFIX}{{*path}}"),
                any(handle_dev_proxy).with_state(vite_port),
            );
    }

    // Health check: GET /_bifrost/ready
    let health_renderer = renderer.clone();
    router = router.route(
        &format!("{ASSET_PREFIX}ready"),
        get(move || {
            let r = health_renderer.clone();
            async move {
                match r {
                    Some(renderer) => match renderer.health().await {
                        Ok(()) => StatusCode::NO_CONTENT,
                        Err(_) => StatusCode::SERVICE_UNAVAILABLE,
                    },
                    None => StatusCode::NO_CONTENT,
                }
            }
        }),
    );

    // Build ID endpoint (long-poll in dev mode for process replacement detection)
    let build_id = Arc::new(manifest.build_id.clone());
    let is_dev = dev_dir.is_some();
    router = router.route(
        &format!("{ASSET_PREFIX}build-id"),
        get(move |req: Request| {
            let build_id = Arc::clone(&build_id);
            async move {
                if is_dev {
                    if let Some(q) = req.uri().query() {
                        if q.contains(&format!("wait={build_id}")) {
                            tokio::time::sleep(std::time::Duration::from_secs(30)).await;
                        }
                    }
                }
                Response::builder()
                    .status(StatusCode::OK)
                    .header(header::CONTENT_TYPE, "text/plain; charset=utf-8")
                    .header(header::CACHE_CONTROL, "no-store")
                    .body(Body::from(build_id.as_str().to_string()))
                    .unwrap()
            }
        }),
    );

    let markdown_matcher = Arc::new(MarkdownMatcher {
        server_patterns,
        non_server_exact,
    });

    Ok(Runtime {
        router,
        renderer,
        markdown_matcher,
        _runtime_dir: runtime_dir,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::markdown::pattern_matches;

    #[test]
    fn pattern_matching_for_markdown_suffix() {
        assert!(pattern_matches("/{$}", "/"));
        assert!(!pattern_matches("/{$}", "/about"));
        assert!(pattern_matches("/post/{slug}", "/post/hello-rust"));
        assert!(!pattern_matches("/post/{slug}", "/post/a/b"));
        assert!(pattern_matches("/docs/{path...}", "/docs/a/b/c"));
    }

    #[test]
    fn gzip_encoding_roundtrip() {
        let input = b"<html><body><h1>Hello Bifrost Rust</h1></body></html>";
        let gz = gzip_bytes(input).unwrap();
        assert_eq!(&gz[..2], &[0x1f, 0x8b]);
    }
}
