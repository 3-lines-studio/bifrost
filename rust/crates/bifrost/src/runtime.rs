use crate::ctx::HeaderReadTracker;
use crate::dochtml::{ASSET_PREFIX, DEV_PREFIX, Shell, escape_script_json};
use crate::error::{Error, LoaderError};
use crate::hooks::{Hooks, LoadEvent, QueueEvent, RenderEvent, ResponseEvent};
use crate::markdown::{MarkdownMatcher, MarkdownRequested, accepts_markdown, html_to_markdown};
use crate::protocol::{
    DEFAULT_MAX_MARKDOWN_BYTES, DocumentAttributes, FileRef, Manifest, RuntimeLimits, SCHEMA,
};
#[cfg(feature = "dev")]
use crate::renderer::ViteDevRenderer;
use crate::renderer::{
    BunIpcRenderer, QueueCallback, RenderError, RenderOutput, RenderRequest, Renderer,
};
use axum::Router;
use axum::body::Body;
use axum::extract::{Path as AxumPath, Request, State};
use axum::http::{HeaderMap, HeaderName, HeaderValue, Method, StatusCode, header};
use axum::response::{IntoResponse, Response};
#[cfg(feature = "dev")]
use axum::routing::any;
use axum::routing::get;
use bytes::Bytes;
use flate2::Compression;
use flate2::read::GzDecoder;
use flate2::write::GzEncoder;
use http_body::{Body as HttpBody, Frame};
#[cfg(feature = "dev")]
use http_body_util::{BodyExt, Full};
#[cfg(feature = "dev")]
use hyper_util::rt::TokioIo;
use include_dir::Dir;
use serde::Serialize;
use std::collections::HashMap;
use std::future::Future;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::sync::{Arc, OnceLock, RwLock};
use std::task::{Context, Poll};
use std::time::{Duration, Instant, SystemTime};
#[cfg(feature = "dev")]
use tokio::net::TcpStream;
use tokio::sync::{Semaphore, mpsc};

const DEFAULT_CACHE_CONTROL: &str = "private, no-cache, no-store, max-age=0, must-revalidate";
pub const NAVIGATION_MEDIA_TYPE: &str = "application/vnd.bifrost.navigation+json";
const RUNTIME_RETENTION: Duration = Duration::from_secs(7 * 24 * 60 * 60);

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

pub type CacheControlFn = Arc<dyn Fn(&Request) -> Option<String> + Send + Sync>;

#[derive(Clone)]
pub enum RouteKind {
    Server {
        loader: Option<BoxLoader>,
        cache_control: Option<String>,
        cache_fn: Option<CacheControlFn>,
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
    pub framework: Option<String>,
    pub max_concurrency: Option<usize>,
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
    identity: Option<PreparedVariant>,
    identity_etag: HeaderValue,
    lazy_identity: Arc<OnceLock<PreparedVariant>>,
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
        let identity_etag = HeaderValue::from_str(&format!("\"{}\"", file.hash))
            .map_err(|e| Error::new(e.to_string()))?;
        let identity = dir.get_file(&file.path).map(|f| PreparedVariant {
            data: Bytes::from_static(f.contents()),
            etag: identity_etag.clone(),
            encoding: None,
        });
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
        if identity.is_none() && gzip.is_none() {
            return Err(Error::new(format!("missing embedded artifact {}", file.path)));
        }
        Ok(Self {
            content_type: HeaderValue::from_str(content_type)
                .map_err(|e| Error::new(e.to_string()))?,
            identity,
            identity_etag,
            lazy_identity: Arc::new(OnceLock::new()),
            br,
            gzip,
        })
    }

    fn select(&self, accept_encoding: &str) -> &PreparedVariant {
        if !accept_encoding.is_empty() {
            if let Some(ref br) = self.br
                && accept_encoding.contains("br")
            {
                return br;
            }
            if let Some(ref gz) = self.gzip
                && accept_encoding.contains("gzip")
            {
                return gz;
            }
        }
        if let Some(ref id) = self.identity {
            return id;
        }
        self.lazy_identity.get_or_init(|| {
            let gz = self.gzip.as_ref().expect("gzip variant present");
            let mut dec = GzDecoder::new(&gz.data[..]);
            let mut raw = Vec::new();
            let _ = dec.read_to_end(&mut raw);
            PreparedVariant {
                data: Bytes::from(raw),
                etag: self.identity_etag.clone(),
                encoding: None,
            }
        })
    }
}

fn accepts_gzip(headers: &HeaderMap) -> bool {
    let Some(raw) = headers.get(header::ACCEPT_ENCODING).and_then(|v| v.to_str().ok()) else {
        return false;
    };
    if !raw.contains(';') {
        return raw
            .split(',')
            .any(|part| part.trim().eq_ignore_ascii_case("gzip"));
    }
    raw.split(',').any(|part| {
        let mut iter = part.split(';').map(str::trim);
        let Some(enc) = iter.next() else {
            return false;
        };
        if !enc.eq_ignore_ascii_case("gzip") {
            return false;
        }
        for param in iter {
            if let Some((k, v)) = param.split_once('=')
                && k.trim().eq_ignore_ascii_case("q")
            {
                return v.trim().parse::<f64>().map(|q| q > 0.0).unwrap_or(false);
            }
        }
        true
    })
}

const MIN_GZIP_BYTES: usize = 1024;

fn gzip_bytes(data: &[u8]) -> Option<Bytes> {
    let mut encoder = GzEncoder::new(Vec::with_capacity(data.len() / 2), Compression::fast());
    encoder.write_all(data).ok()?;
    let compressed = encoder.finish().ok()?;
    Some(Bytes::from(compressed))
}

fn serve_artifact(
    artifact: &PreparedArtifact,
    req_headers: &HeaderMap,
    cache_control: &'static str,
    hooks: &Hooks,
    is_public: bool,
) -> Response {
    let ae = req_headers
        .get(header::ACCEPT_ENCODING)
        .and_then(|v| v.to_str().ok())
        .unwrap_or("");
    let variant = artifact.select(ae);

    if let Some(inm) = req_headers
        .get(header::IF_NONE_MATCH)
        .and_then(|v| v.to_str().ok())
        && (inm == "*" || inm == variant.etag.to_str().unwrap_or(""))
    {
        return Response::builder()
            .status(StatusCode::NOT_MODIFIED)
            .header(header::ETAG, variant.etag.clone())
            .header(header::VARY, "Accept-Encoding")
            .body(Body::empty())
            .unwrap();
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
    if let Some(ref hook) = hooks.asset_headers
        && let Some(h) = builder.headers_mut()
    {
        hook(h, is_public);
    }
    builder.body(Body::from(variant.data.clone())).unwrap()
}

struct ResponseObserver {
    pattern: String,
    status: u16,
    started: Instant,
    bytes: usize,
    hooks: Hooks,
    emitted: bool,
    completed_cleanly: bool,
}

impl ResponseObserver {
    fn finish(&mut self, error: Option<String>) {
        if self.emitted {
            return;
        }
        self.emitted = true;
        self.hooks.observe_response(&ResponseEvent {
            pattern: self.pattern.clone(),
            status: self.status,
            bytes: self.bytes,
            duration: self.started.elapsed(),
            error,
        });
    }
}

impl Drop for ResponseObserver {
    fn drop(&mut self) {
        if !self.emitted {
            if self.completed_cleanly {
                self.finish(None);
            } else {
                self.finish(Some("client aborted stream".to_string()));
            }
        }
    }
}

/// Progressive HTTP body streaming `<preamble>`, body chunks from Bun, and `<suffix>`.
struct StreamingPageBody {
    preamble: Option<Bytes>,
    chunks: mpsc::Receiver<Result<Bytes, RenderError>>,
    suffix: Option<Bytes>,
    done: bool,
    observer: Option<ResponseObserver>,
}

impl HttpBody for StreamingPageBody {
    type Data = Bytes;
    type Error = std::io::Error;

    fn poll_frame(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
    ) -> Poll<Option<Result<Frame<Self::Data>, Self::Error>>> {
        if let Some(pre) = self.preamble.take() {
            if let Some(ref mut obs) = self.observer {
                obs.bytes += pre.len();
            }
            return Poll::Ready(Some(Ok(Frame::data(pre))));
        }
        if self.done {
            // Post-response bookkeeping runs AFTER the final HTML byte (`suffix`)
            // has already been handed to the HTTP transport.
            if let Some(ref mut obs) = self.observer {
                obs.finish(None);
            }
            return Poll::Ready(None);
        }
        match self.chunks.poll_recv(cx) {
            Poll::Ready(Some(Ok(chunk))) => {
                if let Some(ref mut obs) = self.observer {
                    obs.bytes += chunk.len();
                }
                Poll::Ready(Some(Ok(Frame::data(chunk))))
            }
            Poll::Ready(Some(Err(err))) => {
                self.done = true;
                let msg = err.to_string();
                if let Some(ref mut obs) = self.observer {
                    obs.finish(Some(msg.clone()));
                }
                Poll::Ready(Some(Err(std::io::Error::other(msg))))
            }
            Poll::Ready(None) => {
                self.done = true;
                match self.suffix.take() {
                    Some(suf) => {
                        if let Some(ref mut obs) = self.observer {
                            obs.bytes += suf.len();
                            obs.completed_cleanly = true;
                        }
                        Poll::Ready(Some(Ok(Frame::data(suf))))
                    }
                    None => {
                        if let Some(ref mut obs) = self.observer {
                            obs.finish(None);
                        }
                        Poll::Ready(None)
                    }
                }
            }
            Poll::Pending => Poll::Pending,
        }
    }
}

#[derive(Serialize)]
struct NavigationPage<'a> {
    build: &'a str,
    view: &'a str,
    props: &'a serde_json::value::RawValue,
    document: &'a DocumentAttributes,
    head: &'a str,
}

#[derive(Clone)]
struct CachedPage {
    content_type: HeaderValue,
    cache_control: HeaderValue,
    extra_headers: HeaderMap,
    identity: Bytes,
    gzip: Option<Bytes>,
    fresh_until: Instant,
    stale_until: Instant,
}

impl CachedPage {
    fn to_response(&self, want_gzip: bool) -> (Response, usize) {
        let (body, gzipped) = if want_gzip {
            match self.gzip {
                Some(ref gz) => (gz.clone(), true),
                None => (self.identity.clone(), false),
            }
        } else {
            (self.identity.clone(), false)
        };
        let len = body.len();
        let mut builder = Response::builder()
            .status(StatusCode::OK)
            .header(header::CONTENT_TYPE, self.content_type.clone())
            .header(header::CACHE_CONTROL, self.cache_control.clone())
            .header(
                header::VARY,
                if gzipped {
                    HeaderValue::from_static("Accept, Accept-Encoding")
                } else {
                    HeaderValue::from_static("Accept")
                },
            )
            .header(header::CONTENT_LENGTH, len);
        if gzipped {
            builder = builder.header(header::CONTENT_ENCODING, HeaderValue::from_static("gzip"));
        }
        if let Some(headers_mut) = builder.headers_mut() {
            for (name, value) in &self.extra_headers {
                headers_mut.append(name, value.clone());
            }
        }
        (builder.body(Body::from(body)).unwrap(), len)
    }
}

const PAGE_CACHE_MAX_ENTRIES: usize = 256;
const PAGE_CACHE_MAX_BYTES: usize = 256 * 1024;
const PAGE_CACHE_MAX_VARIANTS: usize = 32;

#[derive(Clone)]
enum CacheBucket {
    Single(CachedPage),
    Varied {
        vary_headers: Vec<HeaderName>,
        variants: Vec<(Vec<Vec<u8>>, CachedPage)>,
    },
}

impl CacheBucket {
    fn newest_stale_until(&self) -> Instant {
        match self {
            CacheBucket::Single(p) => p.stale_until,
            CacheBucket::Varied { variants, .. } => variants
                .iter()
                .map(|(_, p)| p.stale_until)
                .max()
                .unwrap_or_else(Instant::now),
        }
    }

    fn oldest_fresh_until(&self) -> Instant {
        match self {
            CacheBucket::Single(p) => p.fresh_until,
            CacheBucket::Varied { variants, .. } => variants
                .iter()
                .map(|(_, p)| p.fresh_until)
                .min()
                .unwrap_or_else(Instant::now),
        }
    }
}

fn extract_vary_key(req_headers: &HeaderMap, vary_headers: &[HeaderName]) -> Vec<Vec<u8>> {
    vary_headers
        .iter()
        .map(|name| {
            let mut joined = Vec::new();
            for (idx, val) in req_headers.get_all(name).iter().enumerate() {
                if idx > 0 {
                    joined.extend_from_slice(b", ");
                }
                joined.extend_from_slice(val.as_bytes());
            }
            joined
        })
        .collect()
}

/// Evaluates whether a loader response is safe to store in the shared in-memory
/// SWR cache and returns the normalized list of extra `Vary` headers (excluding
/// `Accept` and `Accept-Encoding`, which are handled structurally).
/// Returns `None` if caching must be skipped (`Set-Cookie`, private/no-store
/// `Cache-Control`, or `Vary: *`).
fn resolve_cache_vary_headers(
    response_headers: &mut HeaderMap,
    tracked_reads: &[String],
) -> Option<Vec<HeaderName>> {
    if response_headers.contains_key(header::SET_COOKIE) {
        return None;
    }
    for val in response_headers.get_all(header::CACHE_CONTROL) {
        if let Ok(s) = val.to_str() {
            for part in s.split(',') {
                let token = part.trim();
                if token.eq_ignore_ascii_case("private")
                    || token.eq_ignore_ascii_case("no-store")
                    || token.eq_ignore_ascii_case("no-cache")
                {
                    return None;
                }
            }
        }
    }

    let mut explicit_vary: Vec<String> = Vec::new();
    for val in response_headers.get_all(header::VARY) {
        if let Ok(s) = val.to_str() {
            for token in s.split(',') {
                let t = token.trim().to_ascii_lowercase();
                if t == "*" {
                    return None;
                }
                if !t.is_empty() && !explicit_vary.iter().any(|x| x == &t) {
                    explicit_vary.push(t);
                }
            }
        }
    }

    let mut vary_names: Vec<HeaderName> = Vec::new();
    for raw in explicit_vary.iter().chain(tracked_reads.iter()) {
        if matches!(
            raw.as_str(),
            "accept" | "accept-encoding" | "cookie" | "authorization"
        ) {
            continue;
        }
        if let Ok(name) = HeaderName::from_bytes(raw.as_bytes())
            && !vary_names.contains(&name)
        {
            vary_names.push(name);
        }
    }
    vary_names.sort_by(|a, b| a.as_str().cmp(b.as_str()));

    // Ensure auto-tracked headers are also emitted in the HTTP `Vary` response header
    // so downstream CDNs and proxies never cross-serve personalized variants.
    for name in &vary_names {
        if !explicit_vary.iter().any(|x| x == name.as_str())
            && let Ok(hv) = HeaderValue::from_str(name.as_str())
        {
            response_headers.append(header::VARY, hv);
        }
    }

    Some(vary_names)
}

struct PageCache {
    entries: RwLock<HashMap<String, CacheBucket>>,
    refreshing: RwLock<std::collections::HashSet<String>>,
}

impl PageCache {
    fn new() -> Arc<Self> {
        Arc::new(Self {
            entries: RwLock::new(HashMap::new()),
            refreshing: RwLock::new(std::collections::HashSet::new()),
        })
    }

    fn get(
        &self,
        key: &str,
        req_headers: &HeaderMap,
        now: Instant,
    ) -> Option<(CachedPage, bool)> {
        let guard = self.entries.read().ok()?;
        let bucket = guard.get(key)?;
        let entry = match bucket {
            CacheBucket::Single(p) => p,
            CacheBucket::Varied {
                vary_headers,
                variants,
            } => {
                let req_key = extract_vary_key(req_headers, vary_headers);
                &variants.iter().find(|(k, _)| *k == req_key)?.1
            }
        };
        if now < entry.fresh_until {
            Some((entry.clone(), false))
        } else if now < entry.stale_until {
            Some((entry.clone(), true))
        } else {
            None
        }
    }

    fn insert(
        &self,
        key: String,
        vary_headers: Vec<HeaderName>,
        req_headers: &HeaderMap,
        entry: CachedPage,
    ) {
        let Ok(mut guard) = self.entries.write() else {
            return;
        };
        if guard.len() >= PAGE_CACHE_MAX_ENTRIES && !guard.contains_key(&key) {
            let now = Instant::now();
            guard.retain(|_, b| now < b.newest_stale_until());
            if guard.len() >= PAGE_CACHE_MAX_ENTRIES
                && let Some(oldest) = guard
                    .iter()
                    .min_by_key(|(_, b)| b.oldest_fresh_until())
                    .map(|(k, _)| k.clone())
            {
                guard.remove(&oldest);
            }
        }
        if vary_headers.is_empty() {
            guard.insert(key, CacheBucket::Single(entry));
            return;
        }
        let vkey = extract_vary_key(req_headers, &vary_headers);
        match guard.get_mut(&key) {
            Some(CacheBucket::Varied {
                vary_headers: existing_hdrs,
                variants,
            }) if *existing_hdrs == vary_headers => {
                if let Some((_, slot)) = variants.iter_mut().find(|(k, _)| *k == vkey) {
                    *slot = entry;
                } else {
                    if variants.len() >= PAGE_CACHE_MAX_VARIANTS {
                        let now = Instant::now();
                        variants.retain(|(_, p)| now < p.stale_until);
                        if variants.len() >= PAGE_CACHE_MAX_VARIANTS
                            && let Some((idx, _)) = variants
                                .iter()
                                .enumerate()
                                .min_by_key(|(_, (_, p))| p.fresh_until)
                        {
                            variants.remove(idx);
                        }
                    }
                    variants.push((vkey, entry));
                }
            }
            _ => {
                guard.insert(
                    key,
                    CacheBucket::Varied {
                        vary_headers,
                        variants: vec![(vkey, entry)],
                    },
                );
            }
        }
    }

    fn try_begin_refresh(&self, key: &str) -> bool {
        self.refreshing
            .write()
            .map(|mut s| s.insert(key.to_string()))
            .unwrap_or(false)
    }

    fn end_refresh(&self, key: &str) {
        if let Ok(mut s) = self.refreshing.write() {
            s.remove(key);
        }
    }
}

/// Parses `Cache-Control` for safe in-memory public SSR caching (`public` + positive
/// `s-maxage` or `max-age`, no `private`/`no-store`/`no-cache`).
/// Returns `(fresh_ttl, stale_while_revalidate)`.
fn parse_public_cache_policy(header: &str) -> Option<(Duration, Duration)> {
    let mut is_public = false;
    let mut s_maxage: Option<u64> = None;
    let mut max_age: Option<u64> = None;
    let mut swr: u64 = 0;

    for part in header.split(',') {
        let trimmed = part.trim();
        if trimmed.is_empty() {
            continue;
        }
        if trimmed.eq_ignore_ascii_case("private")
            || trimmed.eq_ignore_ascii_case("no-store")
            || trimmed.eq_ignore_ascii_case("no-cache")
        {
            return None;
        }
        if trimmed.eq_ignore_ascii_case("public") {
            is_public = true;
            continue;
        }
        if let Some((k, v)) = trimmed.split_once('=') {
            let key = k.trim();
            let val = v.trim().trim_matches('"');
            if key.eq_ignore_ascii_case("s-maxage") {
                s_maxage = val.parse::<u64>().ok();
            } else if key.eq_ignore_ascii_case("max-age") {
                max_age = val.parse::<u64>().ok();
            } else if key.eq_ignore_ascii_case("stale-while-revalidate") {
                swr = val.parse::<u64>().unwrap_or(0);
            }
        }
    }
    if !is_public {
        return None;
    }
    let ttl = s_maxage.or(max_age)?;
    if ttl == 0 {
        return None;
    }
    Some((Duration::from_secs(ttl), Duration::from_secs(swr)))
}

struct ServerRouteState {
    pattern: String,
    renderer: Arc<dyn Renderer>,
    entry: String,
    shell: Shell,
    loader: Option<BoxLoader>,
    cache_control: HeaderValue,
    cache_policy: Option<(Duration, Duration)>,
    cache_fn: Option<CacheControlFn>,
    page_cache: Option<Arc<PageCache>>,
    limits: RuntimeLimits,
    hooks: Hooks,
    navigation_view: Option<String>,
    navigation_build: Option<String>,
    route_gate: Option<Arc<Semaphore>>,
    is_dev: bool,
}

enum RouteOutcome {
    Immediate {
        response: Response,
        bytes: usize,
        error: Option<String>,
    },
    Streamed(Response),
}

async fn handle_server_route(State(state): State<Arc<ServerRouteState>>, req: Request) -> Response {
    let started = (!state.hooks.response_hooks.is_empty()).then(Instant::now);
    match handle_server_route_inner(Arc::clone(&state), req, started).await {
        RouteOutcome::Immediate {
            response,
            bytes,
            error,
        } => {
            if let Some(t0) = started {
                let status = response.status().as_u16();
                let reported_bytes = if bytes > 0 {
                    bytes
                } else {
                    response
                        .headers()
                        .get(header::CONTENT_LENGTH)
                        .and_then(|v| v.to_str().ok())
                        .and_then(|s| s.parse::<usize>().ok())
                        .unwrap_or(0)
                };
                state.hooks.observe_response(&ResponseEvent {
                    pattern: state.pattern.clone(),
                    status,
                    bytes: reported_bytes,
                    duration: t0.elapsed(),
                    error,
                });
            }
            response
        }
        RouteOutcome::Streamed(response) => response,
    }
}

async fn handle_server_route_inner(
    state: Arc<ServerRouteState>,
    req: Request,
    req_started: Option<Instant>,
) -> RouteOutcome {
    let is_head = req.method() == Method::HEAD;
    let want_gzip = !is_head && accepts_gzip(req.headers());
    let (effective_cache, effective_policy) = match state
        .cache_fn
        .as_ref()
        .and_then(|f| f(&req))
        .filter(|s| !s.is_empty())
    {
        Some(dyn_str) => {
            let policy = parse_public_cache_policy(&dyn_str);
            let hdr = HeaderValue::from_str(&dyn_str).unwrap_or_else(|_| state.cache_control.clone());
            (hdr, policy)
        }
        None => (state.cache_control.clone(), state.cache_policy),
    };
    let accept_header = req
        .headers()
        .get(header::ACCEPT)
        .and_then(|v| v.to_str().ok())
        .unwrap_or("");
    let is_navigation = state.navigation_view.is_some()
        && req.method() == Method::GET
        && accept_header == NAVIGATION_MEDIA_TYPE;
    let is_markdown = cfg!(feature = "markdown")
        && (req.extensions().get::<MarkdownRequested>().is_some()
            || accepts_markdown(accept_header));

    let cache_key: Option<String> = if let (Some(cache), Some(_policy)) =
        (&state.page_cache, effective_policy)
        && !state.is_dev
        && !is_navigation
        && (req.method() == Method::GET || is_head)
        && !req.headers().contains_key(header::AUTHORIZATION)
        && !req.headers().contains_key(header::COOKIE)
    {
        let pq = req
            .uri()
            .path_and_query()
            .map(|p| p.as_str())
            .unwrap_or("/");
        let key = if is_markdown {
            format!("md:{pq}")
        } else {
            format!("html:{pq}")
        };
        if let Some((cached, is_stale)) = cache.get(&key, req.headers(), Instant::now()) {
            if is_stale && cache.try_begin_refresh(&key) {
                let bg_state = Arc::clone(&state);
                let bg_req = crate::app_router::clone_request_head(&req);
                let bg_cache = Arc::clone(cache);
                let bg_key = key.clone();
                tokio::spawn(async move {
                    let _ = handle_server_route_uncached(bg_state, bg_req, None).await;
                    bg_cache.end_refresh(&bg_key);
                });
            }
            let (resp, len) = cached.to_response(want_gzip);
            return RouteOutcome::Immediate {
                response: resp,
                bytes: len,
                error: None,
            };
        }
        Some(key)
    } else {
        None
    };

    handle_server_route_render(
        state,
        req,
        req_started,
        want_gzip,
        effective_cache,
        effective_policy,
        is_navigation,
        is_markdown,
        cache_key,
    )
    .await
}

async fn handle_server_route_uncached(
    state: Arc<ServerRouteState>,
    req: Request,
    req_started: Option<Instant>,
) -> RouteOutcome {
    let is_head = req.method() == Method::HEAD;
    let want_gzip = !is_head && accepts_gzip(req.headers());
    let (effective_cache, effective_policy) = match state
        .cache_fn
        .as_ref()
        .and_then(|f| f(&req))
        .filter(|s| !s.is_empty())
    {
        Some(dyn_str) => {
            let policy = parse_public_cache_policy(&dyn_str);
            let hdr = HeaderValue::from_str(&dyn_str).unwrap_or_else(|_| state.cache_control.clone());
            (hdr, policy)
        }
        None => (state.cache_control.clone(), state.cache_policy),
    };
    let accept_header = req
        .headers()
        .get(header::ACCEPT)
        .and_then(|v| v.to_str().ok())
        .unwrap_or("");
    let is_navigation = state.navigation_view.is_some()
        && req.method() == Method::GET
        && accept_header == NAVIGATION_MEDIA_TYPE;
    let is_markdown = cfg!(feature = "markdown")
        && (req.extensions().get::<MarkdownRequested>().is_some()
            || accepts_markdown(accept_header));
    let cache_key = effective_policy.map(|_| {
        let pq = req
            .uri()
            .path_and_query()
            .map(|p| p.as_str())
            .unwrap_or("/");
        if is_markdown {
            format!("md:{pq}")
        } else {
            format!("html:{pq}")
        }
    });
    handle_server_route_render(
        state,
        req,
        req_started,
        want_gzip,
        effective_cache,
        effective_policy,
        is_navigation,
        is_markdown,
        cache_key,
    )
    .await
}

#[allow(clippy::too_many_arguments)]
async fn handle_server_route_render(
    state: Arc<ServerRouteState>,
    mut req: Request,
    req_started: Option<Instant>,
    want_gzip: bool,
    effective_cache: HeaderValue,
    effective_policy: Option<(Duration, Duration)>,
    is_navigation: bool,
    is_markdown: bool,
    cache_key: Option<String>,
) -> RouteOutcome {
    let req_headers_for_cache = cache_key.as_ref().map(|_| req.headers().clone());
    let header_tracker = if cache_key.is_some() {
        let tracker = HeaderReadTracker::new();
        req.extensions_mut().insert(tracker.clone());
        Some(tracker)
    } else {
        None
    };

    let mut loaded = match &state.loader {
        Some(loader) => {
            let load_started = (!state.hooks.load_hooks.is_empty()).then(Instant::now);
            let res = loader(req).await;
            if let Some(started) = load_started {
                state.hooks.observe_load(&LoadEvent {
                    pattern: state.pattern.clone(),
                    duration: started.elapsed(),
                    error: res.as_ref().err().map(ToString::to_string),
                });
            }
            match res {
                Ok(page) => page,
                Err(err) => {
                    let msg = err.to_string();
                    return RouteOutcome::Immediate {
                        response: err.into_response(),
                        bytes: 0,
                        error: Some(msg),
                    };
                }
            }
        }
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

    let tracked_reads = header_tracker
        .as_ref()
        .map(HeaderReadTracker::snapshot)
        .unwrap_or_default();
    let cache_vary_headers = if cache_key.is_some() {
        resolve_cache_vary_headers(&mut loaded.headers, &tracked_reads)
    } else {
        None
    };

    if loaded.props_json.len() > state.limits.max_props_bytes {
        let msg = "page props exceed limit";
        return RouteOutcome::Immediate {
            response: render_error_response(&state, msg),
            bytes: 0,
            error: Some(msg.to_string()),
        };
    }
    let safe_json = escape_script_json(&loaded.props_json);

    let render_req = RenderRequest {
        entry: &state.entry,
        props_json: &safe_json,
        head_only: is_navigation,
    };

    let queue_cb: Option<QueueCallback> = if state.hooks.queue_hooks.is_empty() {
            None
        } else {
            let hooks = state.hooks.clone();
            let pattern = state.pattern.clone();
            Some(Arc::new(move |wait, err| {
                hooks.observe_queue(&QueueEvent {
                    pattern: pattern.clone(),
                    wait,
                    error: err.map(ToString::to_string),
                });
            }))
        };

    let _route_permit = match &state.route_gate {
        Some(gate) => match gate.try_acquire() {
            Ok(permit) => Some(permit),
            Err(_) => {
                if !state.hooks.queue_hooks.is_empty() {
                    state.hooks.observe_queue(&QueueEvent {
                        pattern: state.pattern.clone(),
                        wait: Duration::ZERO,
                        error: Some("route concurrency limit reached".to_string()),
                    });
                }
                let resp = Response::builder()
                    .status(StatusCode::SERVICE_UNAVAILABLE)
                    .header(header::RETRY_AFTER, "1")
                    .body(Body::from("Service Unavailable"))
                    .unwrap();
                return RouteOutcome::Immediate {
                    response: resp,
                    bytes: 19,
                    error: Some("route concurrency limit reached".to_string()),
                };
            }
        },
        None => None,
    };

    let render_started = (!state.hooks.render_hooks.is_empty()).then(Instant::now);
    let render_res = state.renderer.render_with_queue(render_req, queue_cb).await;
    if let Some(started) = render_started {
        state.hooks.observe_render(&RenderEvent {
            pattern: state.pattern.clone(),
            duration: started.elapsed(),
            error: render_res.as_ref().err().map(ToString::to_string),
        });
    }

    match render_res {
        Ok(RenderOutput::Buffered { head, body }) => {
            if head.len() > state.limits.max_head_bytes {
                let msg = "renderer head exceeds limit";
                return RouteOutcome::Immediate {
                    response: render_error_response(&state, msg),
                    bytes: 0,
                    error: Some(msg.to_string()),
                };
            }

            if is_markdown {
                if body.len() > DEFAULT_MAX_MARKDOWN_BYTES {
                    let msg = "markdown body exceeds limit";
                    return RouteOutcome::Immediate {
                        response: render_error_response(&state, msg),
                        bytes: 0,
                        error: Some(msg.to_string()),
                    };
                }
                let html_str = String::from_utf8_lossy(&body);
                let md = match html_to_markdown(&html_str) {
                    Ok(m) => m,
                    Err(e) => {
                        let msg = e.to_string();
                        return RouteOutcome::Immediate {
                            response: render_error_response(&state, &msg),
                            bytes: 0,
                            error: Some(msg),
                        };
                    }
                };
                let md_bytes = Bytes::from(md);
                let len = md_bytes.len();
                if let (Some(cache), Some(key), Some((ttl, swr)), Some(vary_hdrs), Some(req_hdrs)) = (
                    &state.page_cache,
                    cache_key,
                    effective_policy,
                    cache_vary_headers,
                    req_headers_for_cache.as_ref(),
                )
                    && loaded.status == StatusCode::OK
                    && len <= PAGE_CACHE_MAX_BYTES
                {
                    let now = Instant::now();
                    let entry = CachedPage {
                        content_type: HeaderValue::from_static("text/markdown; charset=utf-8"),
                        cache_control: effective_cache.clone(),
                        extra_headers: loaded.headers.clone(),
                        identity: md_bytes.clone(),
                        gzip: None,
                        fresh_until: now + ttl,
                        stale_until: now + ttl + swr,
                    };
                    cache.insert(key, vary_hdrs, req_hdrs, entry);
                }
                let resp = Response::builder()
                    .status(loaded.status)
                    .header(
                        header::CONTENT_TYPE,
                        HeaderValue::from_static("text/markdown; charset=utf-8"),
                    )
                    .header(header::CACHE_CONTROL, effective_cache)
                    .header(header::VARY, HeaderValue::from_static("Accept"))
                    .header(header::CONTENT_LENGTH, len)
                    .body(Body::from(md_bytes))
                    .unwrap();
                return RouteOutcome::Immediate {
                    response: resp,
                    bytes: len,
                    error: None,
                };
            }

            if is_navigation {
                return RouteOutcome::Immediate {
                    response: build_navigation_response(&state, &loaded, &head, &safe_json, want_gzip),
                    bytes: 0,
                    error: None,
                };
            }

            let html = state
                .shell
                .render_buffered(&head, &body, &safe_json, &loaded.document);
            if let (Some(cache), Some(key), Some((ttl, swr)), Some(vary_hdrs), Some(req_hdrs)) = (
                &state.page_cache,
                cache_key,
                effective_policy,
                cache_vary_headers,
                req_headers_for_cache.as_ref(),
            )
                && loaded.status == StatusCode::OK
                && html.len() <= PAGE_CACHE_MAX_BYTES
            {
                let gzip = if html.len() >= MIN_GZIP_BYTES {
                    gzip_bytes(&html).filter(|gz| gz.len() < html.len())
                } else {
                    None
                };
                let now = Instant::now();
                let entry = CachedPage {
                    content_type: HeaderValue::from_static("text/html; charset=utf-8"),
                    cache_control: effective_cache.clone(),
                    extra_headers: loaded.headers.clone(),
                    identity: html,
                    gzip,
                    fresh_until: now + ttl,
                    stale_until: now + ttl + swr,
                };
                let (response, bytes) = entry.to_response(want_gzip);
                cache.insert(key, vary_hdrs, req_hdrs, entry);
                return RouteOutcome::Immediate {
                    response,
                    bytes,
                    error: None,
                };
            }
            RouteOutcome::Immediate {
                response: build_encoded_response(
                    loaded.status,
                    HeaderValue::from_static("text/html; charset=utf-8"),
                    effective_cache,
                    &loaded.headers,
                    html,
                    want_gzip,
                ),
                bytes: 0,
                error: None,
            }
        }
        Ok(RenderOutput::Stream { head, mut body }) => {
            if head.len() > state.limits.max_head_bytes {
                let msg = "renderer head exceeds limit";
                return RouteOutcome::Immediate {
                    response: render_error_response(&state, msg),
                    bytes: 0,
                    error: Some(msg.to_string()),
                };
            }

            if is_markdown {
                let mut collected = Vec::new();
                while let Some(chunk) = body.recv().await {
                    match chunk {
                        Ok(bytes) => {
                            if collected.len() + bytes.len() > DEFAULT_MAX_MARKDOWN_BYTES {
                                let msg = "markdown body exceeds limit";
                                return RouteOutcome::Immediate {
                                    response: render_error_response(&state, msg),
                                    bytes: 0,
                                    error: Some(msg.to_string()),
                                };
                            }
                            collected.extend_from_slice(&bytes);
                        }
                        Err(e) => {
                            let msg = e.to_string();
                            return RouteOutcome::Immediate {
                                response: render_error_response(&state, &msg),
                                bytes: 0,
                                error: Some(msg),
                            };
                        }
                    }
                }
                let html_str = String::from_utf8_lossy(&collected);
                let md = match html_to_markdown(&html_str) {
                    Ok(m) => m,
                    Err(e) => {
                        let msg = e.to_string();
                        return RouteOutcome::Immediate {
                            response: render_error_response(&state, &msg),
                            bytes: 0,
                            error: Some(msg),
                        };
                    }
                };
                let md_bytes = Bytes::from(md);
                let len = md_bytes.len();
                if let (Some(cache), Some(key), Some((ttl, swr)), Some(vary_hdrs), Some(req_hdrs)) = (
                    &state.page_cache,
                    cache_key,
                    effective_policy,
                    cache_vary_headers,
                    req_headers_for_cache.as_ref(),
                )
                    && loaded.status == StatusCode::OK
                    && len <= PAGE_CACHE_MAX_BYTES
                {
                    let now = Instant::now();
                    let entry = CachedPage {
                        content_type: HeaderValue::from_static("text/markdown; charset=utf-8"),
                        cache_control: effective_cache.clone(),
                        extra_headers: loaded.headers.clone(),
                        identity: md_bytes.clone(),
                        gzip: None,
                        fresh_until: now + ttl,
                        stale_until: now + ttl + swr,
                    };
                    cache.insert(key, vary_hdrs, req_hdrs, entry);
                }
                let resp = Response::builder()
                    .status(loaded.status)
                    .header(
                        header::CONTENT_TYPE,
                        HeaderValue::from_static("text/markdown; charset=utf-8"),
                    )
                    .header(header::CACHE_CONTROL, effective_cache)
                    .header(header::VARY, HeaderValue::from_static("Accept"))
                    .header(header::CONTENT_LENGTH, len)
                    .body(Body::from(md_bytes))
                    .unwrap();
                return RouteOutcome::Immediate {
                    response: resp,
                    bytes: len,
                    error: None,
                };
            }

            if is_navigation {
                return RouteOutcome::Immediate {
                    response: build_navigation_response(&state, &loaded, &head, &safe_json, want_gzip),
                    bytes: 0,
                    error: None,
                };
            }

            let preamble = state.shell.render_preamble(&head, &loaded.document);
            let suffix = state.shell.render_suffix(&safe_json, &loaded.document);
            let observer = req_started.map(|started| ResponseObserver {
                pattern: state.pattern.clone(),
                status: loaded.status.as_u16(),
                started,
                bytes: 0,
                hooks: state.hooks.clone(),
                emitted: false,
                completed_cleanly: false,
            });
            let stream = StreamingPageBody {
                preamble: Some(preamble),
                chunks: body,
                suffix: Some(suffix),
                done: false,
                observer,
            };
            let mut builder = Response::builder()
                .status(loaded.status)
                .header(
                    header::CONTENT_TYPE,
                    HeaderValue::from_static("text/html; charset=utf-8"),
                )
                .header(header::CACHE_CONTROL, effective_cache)
                .header(header::VARY, HeaderValue::from_static("Accept"));
            if let Some(headers_mut) = builder.headers_mut() {
                for (name, value) in &loaded.headers {
                    headers_mut.append(name, value.clone());
                }
            }
            RouteOutcome::Streamed(builder.body(Body::new(stream)).unwrap())
        }
        Err(RenderError::Overloaded) => RouteOutcome::Immediate {
            response: Response::builder()
                .status(StatusCode::SERVICE_UNAVAILABLE)
                .header(header::RETRY_AFTER, "1")
                .body(Body::from("renderer busy"))
                .unwrap(),
            bytes: b"renderer busy".len(),
            error: Some("renderer overloaded".to_string()),
        },
        Err(err) => {
            let err_str = err.to_string();
            if loaded.error_fallbacks > 0 {
                let message = if state.is_dev {
                    err_str.clone()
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
                        let html =
                            state
                                .shell
                                .render_buffered(&head, &body, &err_safe, &loaded.document);
                        return RouteOutcome::Immediate {
                            response: build_encoded_response(
                                StatusCode::INTERNAL_SERVER_ERROR,
                                HeaderValue::from_static("text/html; charset=utf-8"),
                                effective_cache,
                                &HeaderMap::new(),
                                html,
                                want_gzip,
                            ),
                            bytes: 0,
                            error: Some(err_str),
                        };
                    }
                }
            }
            RouteOutcome::Immediate {
                response: render_error_response(&state, &err_str),
                bytes: 0,
                error: Some(err_str),
            }
        }
    }
}

fn render_error_response(state: &ServerRouteState, message: &str) -> Response {
    if let Some(ref handler) = state.hooks.error_handler {
        return handler(&state.pattern, message);
    }
    if state.is_dev {
        (StatusCode::INTERNAL_SERVER_ERROR, message.to_string()).into_response()
    } else {
        (StatusCode::INTERNAL_SERVER_ERROR, "Internal Server Error").into_response()
    }
}

fn build_navigation_response(
    state: &ServerRouteState,
    loaded: &LoadedPage,
    head: &[u8],
    safe_json: &[u8],
    want_gzip: bool,
) -> Response {
    let props_str = match std::str::from_utf8(safe_json) {
        Ok(s) => s,
        Err(e) => return render_error_response(state, &e.to_string()),
    };
    let raw_props = match serde_json::value::RawValue::from_string(props_str.to_string()) {
        Ok(r) => r,
        Err(e) => return render_error_response(state, &e.to_string()),
    };
    let head_str = String::from_utf8_lossy(head);
    let payload = NavigationPage {
        build: state.navigation_build.as_deref().unwrap_or(""),
        view: state.navigation_view.as_deref().unwrap_or(""),
        props: &raw_props,
        document: &loaded.document,
        head: &head_str,
    };
    let json = match serde_json::to_vec(&payload) {
        Ok(j) => Bytes::from(j),
        Err(e) => return render_error_response(state, &e.to_string()),
    };
    build_encoded_response(
        loaded.status,
        HeaderValue::from_static(NAVIGATION_MEDIA_TYPE),
        HeaderValue::from_static("no-store"),
        &loaded.headers,
        json,
        want_gzip,
    )
}

fn build_encoded_response(
    status: StatusCode,
    content_type: HeaderValue,
    cache_control: HeaderValue,
    extra_headers: &HeaderMap,
    payload: Bytes,
    want_gzip: bool,
) -> Response {
    let (body, gzipped) = if want_gzip && payload.len() >= MIN_GZIP_BYTES {
        match gzip_bytes(&payload) {
            Some(gz) if gz.len() < payload.len() => (gz, true),
            _ => (payload, false),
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
                HeaderValue::from_static("Accept, Accept-Encoding")
            } else {
                HeaderValue::from_static("Accept")
            },
        )
        .header(header::CONTENT_LENGTH, body.len());
    if gzipped {
        builder = builder.header(header::CONTENT_ENCODING, HeaderValue::from_static("gzip"));
    }
    if let Some(headers_mut) = builder.headers_mut() {
        for (name, value) in extra_headers {
            headers_mut.append(name, value.clone());
        }
    }
    builder.body(Body::from(body)).unwrap()
}

#[cfg(feature = "dev")]
struct DevStaticRouteState {
    renderer: Arc<dyn Renderer>,
    entry: String,
    shell: Shell,
    pages: HashMap<String, (Vec<u8>, DocumentAttributes)>,
}

#[cfg(feature = "dev")]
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
        Ok(RenderOutput::Stream { head, body }) => {
            let stream = StreamingPageBody {
                preamble: Some(state.shell.render_preamble(&head, doc)),
                chunks: body,
                suffix: Some(state.shell.render_suffix(&safe_json, doc)),
                done: false,
                observer: None,
            };
            Response::builder()
                .status(StatusCode::OK)
                .header(header::CONTENT_TYPE, "text/html; charset=utf-8")
                .header(header::CACHE_CONTROL, "no-store")
                .body(Body::new(stream))
                .unwrap()
        }
        Err(err) => (StatusCode::INTERNAL_SERVER_ERROR, err.to_string()).into_response(),
    }
}

#[cfg(feature = "dev")]
fn is_websocket_upgrade(headers: &HeaderMap) -> bool {
    headers
        .get(header::UPGRADE)
        .and_then(|v| v.to_str().ok())
        .map(|v| v.eq_ignore_ascii_case("websocket"))
        .unwrap_or(false)
}

#[cfg(feature = "dev")]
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
#[cfg(feature = "dev")]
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
    if let Some(open) = base.find('{')
        && let Some(rest) = base[open + 1..].strip_suffix("...}")
    {
        return format!("{}{{*{rest}}}", &base[..open]);
    }
    base
}

fn verify_file_ref(assets: &Dir<'_>, file: &FileRef) -> Result<(), Error> {
    if file.hash.is_empty() {
        return Ok(());
    }
    let embedded = assets
        .get_file(&file.path)
        .ok_or_else(|| Error::new(format!("missing artifact {}", file.path)))?;
    let actual = crate::protocol::sha256_hex(embedded.contents());
    if actual != file.hash {
        return Err(Error::new(format!(
            "corrupt artifact {}: hash {actual} != manifest hash {}",
            file.path, file.hash
        )));
    }
    Ok(())
}

/// Validates SHA-256 digests of every artifact referenced in `manifest` against
/// the embedded `assets` tree (matching Go's strict `validateManifest`).
pub fn verify_manifest_hashes(assets: &Dir<'_>, manifest: &Manifest) -> Result<(), Error> {
    if let Some(ref rt) = manifest.runtime {
        verify_file_ref(assets, rt)?;
    }
    if manifest.runtime_kind != "aot" {
        for view in &manifest.views {
            if let Some(ref srv) = view.server {
                verify_file_ref(assets, &srv.entry)?;
                for imp in &srv.imports {
                    verify_file_ref(assets, imp)?;
                }
            }
        }
    }
    let gzipped_paths: std::collections::HashSet<&str> = manifest
        .encoded
        .iter()
        .filter(|e| e.encoding == "gzip")
        .map(|e| e.path.as_str())
        .collect();
    for route in &manifest.routes {
        for doc in &route.documents {
            if assets.get_file(&doc.file.path).is_some()
                || !gzipped_paths.contains(doc.file.path.as_str())
            {
                verify_file_ref(assets, &doc.file)?;
            }
        }
    }
    for f in &manifest.client_files {
        if assets.get_file(&f.path).is_some() || !gzipped_paths.contains(f.path.as_str()) {
            verify_file_ref(assets, f)?;
        }
    }
    for p in &manifest.public {
        verify_file_ref(assets, &p.file)?;
    }
    for e in &manifest.encoded {
        verify_file_ref(assets, &e.file)?;
    }
    Ok(())
}

fn extract_dir(dir: &Dir<'_>, dst: &Path) -> Result<(), Error> {
    std::fs::create_dir_all(dst)?;
    for file in dir.files() {
        let out = dst.join(file.path());
        if let Some(parent) = out.parent() {
            std::fs::create_dir_all(parent)?;
        }
        // Skip rewrite if already present with identical size (warm cache hit)
        if let Ok(meta) = std::fs::metadata(&out)
            && meta.len() == file.contents().len() as u64
        {
            continue;
        }
        let tmp = out.with_extension(format!("tmp-{}", std::process::id()));
        std::fs::write(&tmp, file.contents())?;
        std::fs::rename(&tmp, &out)?;
    }
    for sub in dir.dirs() {
        extract_dir(sub, dst)?;
    }
    Ok(())
}

fn prune_stale_runtime_caches(base: &Path, keep_name: &str) {
    let Ok(entries) = std::fs::read_dir(base) else {
        return;
    };
    let now = SystemTime::now();
    for entry in entries.flatten() {
        let name = entry.file_name();
        let Some(name_str) = name.to_str() else {
            continue;
        };
        if !name_str.starts_with("bifrost-rs-cache-") || name_str == keep_name {
            continue;
        }
        if let Ok(meta) = entry.metadata()
            && let Ok(modified) = meta.modified()
            && let Ok(age) = now.duration_since(modified)
            && age > RUNTIME_RETENTION
        {
            let _ = std::fs::remove_dir_all(entry.path());
        }
    }
}

fn mime_for_path(path: &str) -> &'static str {
    let ext = Path::new(path)
        .extension()
        .and_then(|e| e.to_str())
        .unwrap_or("");
    match ext.to_ascii_lowercase().as_str() {
        "html" | "htm" => "text/html; charset=utf-8",
        "css" => "text/css; charset=utf-8",
        "js" | "mjs" | "cjs" => "text/javascript; charset=utf-8",
        "json" | "map" => "application/json",
        "svg" => "image/svg+xml",
        "png" => "image/png",
        "jpg" | "jpeg" => "image/jpeg",
        "gif" => "image/gif",
        "webp" => "image/webp",
        "avif" => "image/avif",
        "ico" => "image/x-icon",
        "woff2" => "font/woff2",
        "woff" => "font/woff",
        "ttf" => "font/ttf",
        "otf" => "font/otf",
        "eot" => "application/vnd.ms-fontobject",
        "wasm" => "application/wasm",
        "xml" => "application/xml",
        "txt" => "text/plain; charset=utf-8",
        "md" => "text/markdown; charset=utf-8",
        "csv" => "text/csv; charset=utf-8",
        "pdf" => "application/pdf",
        "mp4" => "video/mp4",
        "webm" => "video/webm",
        "ogg" => "audio/ogg",
        "mp3" => "audio/mpeg",
        "wav" => "audio/wav",
        "webmanifest" => "application/manifest+json",
        "zip" => "application/zip",
        _ => "application/octet-stream",
    }
}

fn entry_files_for_framework(framework: &str, view_id: &str) -> (String, String) {
    match framework {
        "svelte" => (
            format!("{view_id}-client.ts"),
            format!("{view_id}-server.ts"),
        ),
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
    hooks: Hooks,
    plugin_routers: Vec<Router>,
    custom_renderer: Option<Arc<dyn Renderer>>,
) -> Result<Runtime, Error> {
    let dev_dir = std::env::var("BIFROST_DEV_DIR")
        .ok()
        .filter(|v| !v.is_empty());

    let manifest_bytes: Vec<u8> = if let Some(ref dev) = dev_dir {
        let dev_manifest = Path::new(dev).join("manifest.json");
        if dev_manifest.is_file() {
            std::fs::read(&dev_manifest)
                .map_err(|e| Error::new(format!("read dev manifest.json: {e}")))?
        } else if let Some(f) = assets.get_file("manifest.json") {
            f.contents().to_vec()
        } else {
            std::fs::read(".bifrost/manifest.json")
                .map_err(|e| Error::new(format!("read dev manifest.json: {e}")))?
        }
    } else if let Some(f) = assets.get_file("manifest.json") {
        f.contents().to_vec()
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

    if dev_dir.is_none()
        && std::env::var("BIFROST_VERIFY_ASSETS").ok().as_deref() == Some("1")
    {
        verify_manifest_hashes(assets, &manifest)?;
    }

    let mut runtime_dir: Option<PathBuf> = None;
    let renderer: Option<Arc<dyn Renderer>> = if let Some(custom) = custom_renderer {
        Some(custom)
    } else if dev_dir.is_some() {
        #[cfg(feature = "dev")]
        {
            let socket = std::env::var("BIFROST_VITE_SOCKET")
                .map_err(|_| Error::new("BIFROST_VITE_SOCKET is required in dev mode"))?;
            let r = ViteDevRenderer::attach(socket).await.map_err(Error::new)?;
            Some(Arc::new(r))
        }
        #[cfg(not(feature = "dev"))]
        {
            return Err(Error::new(
                "dev mode requires the `bifrost/dev` feature (run via `bifrost dev`)",
            ));
        }
    } else if let Some(ref rt_file) = manifest.runtime {
        let cache_key = &manifest.build_id[..manifest.build_id.len().min(16)];
        let cache_name = format!("bifrost-rs-cache-{cache_key}");
        let dir = std::env::temp_dir().join(&cache_name);
        let prune_base = std::env::temp_dir();
        let prune_keep = cache_name.clone();
        tokio::task::spawn_blocking(move || {
            prune_stale_runtime_caches(&prune_base, &prune_keep);
        });
        if let Some(rt) = assets.get_dir("runtime") {
            extract_dir(rt, &dir)?;
        }
        if let Some(ssr) = assets.get_dir("ssr") {
            extract_dir(ssr, &dir)?;
        }
        let runtime_path = dir.join(&rt_file.path);

        // Publish runtime script for external supervisor if BIFROST_RUNTIME_SCRIPT is set.
        if let Ok(publish_to) = std::env::var("BIFROST_RUNTIME_SCRIPT")
            && !publish_to.is_empty()
            && let Some(embedded_rt) = assets.get_file(&rt_file.path)
        {
            let target = PathBuf::from(publish_to);
            if let Some(parent) = target.parent() {
                std::fs::create_dir_all(parent)?;
            }
            let tmp = target.with_extension(format!("tmp-{}", std::process::id()));
            std::fs::write(&tmp, embedded_rt.contents())?;
            std::fs::rename(&tmp, &target)?;
        }

        let r = if let Ok(shared_sock) = std::env::var("BIFROST_RENDERER_SOCKET")
            && !shared_sock.is_empty()
        {
            if render_concurrency > 1 {
                eprintln!(
                    "bifrost: BIFROST_RENDERER_SOCKET caps render_concurrency={render_concurrency} to 1"
                );
            }
            BunIpcRenderer::attach_socket(shared_sock, render_queue)
                .await
                .map_err(Error::new)?
        } else if manifest.runtime_kind != "bun" {
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                let mut perms = std::fs::metadata(&runtime_path)?.permissions();
                perms.set_mode(0o755);
                std::fs::set_permissions(&runtime_path, perms)?;
            }
            BunIpcRenderer::start_binary(&runtime_path, &dir, render_concurrency, render_queue)
                .await
                .map_err(Error::new)?
        } else {
            let bun_bin = std::env::var("BIFROST_BUN").unwrap_or_else(|_| "bun".to_string());
            BunIpcRenderer::start(
                &bun_bin,
                &runtime_path,
                &dir,
                render_concurrency,
                render_queue,
            )
            .await
            .map_err(Error::new)?
        };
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
        let built = built_routes
            .get(decl.pattern.as_str())
            .ok_or_else(|| Error::new(format!("manifest missing route {}", decl.pattern)))?;
        let view = views_by_id
            .get(built.view_id.as_str())
            .ok_or_else(|| Error::new(format!("manifest missing view {}", built.view_id)))?;
        let declared_fw = decl
            .framework
            .as_deref()
            .filter(|s| !s.is_empty())
            .unwrap_or(framework);
        let view_fw = if view.framework.is_empty() {
            framework
        } else {
            view.framework.as_str()
        };
        if view_fw != declared_fw {
            return Err(Error::new(format!(
                "manifest route {} view framework {:?} does not match app framework {:?}",
                decl.pattern, view_fw, declared_fw
            )));
        }

        let (mut shell, server_entry) = if let Some(ref dev) = dev_dir {
            let (client_name, server_name) = entry_files_for_framework(view_fw, &view.id);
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
            (
                Shell::new_for_framework(&dev_assets, "", view_fw)?,
                server_path,
            )
        } else {
            let shell = Shell::new_for_framework(&view.client, &asset_base, view_fw)?;
            let entry = view
                .server
                .as_ref()
                .map(|s| {
                    if manifest.runtime_kind == "aot" {
                        s.entry.path.clone()
                    } else {
                        match runtime_dir.as_ref() {
                            Some(d) => d.join(&s.entry.path).to_string_lossy().into_owned(),
                            None => s.entry.path.clone(),
                        }
                    }
                })
                .unwrap_or_default();
            (shell, entry)
        };

        let route_pat = axum_pattern(&decl.pattern);

        match decl.kind {
            RouteKind::Server {
                loader,
                cache_control,
                cache_fn,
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
                let (cache_hdr, cache_policy) = match cache_control {
                    Some(v) => {
                        let policy = parse_public_cache_policy(&v);
                        let hdr = HeaderValue::from_str(&v)
                            .unwrap_or_else(|_| HeaderValue::from_static(DEFAULT_CACHE_CONTROL));
                        (hdr, policy)
                    }
                    None => (HeaderValue::from_static(DEFAULT_CACHE_CONTROL), None),
                };
                let page_cache = if dev_dir.is_none() && (cache_policy.is_some() || cache_fn.is_some())
                {
                    Some(PageCache::new())
                } else {
                    None
                };
                let route_gate = decl
                    .max_concurrency
                    .filter(|&n| n > 0)
                    .map(|n| Arc::new(Semaphore::new(n)));
                let state = Arc::new(ServerRouteState {
                    pattern: decl.pattern.clone(),
                    renderer: r,
                    entry: server_entry,
                    shell,
                    loader,
                    cache_control: cache_hdr,
                    cache_policy,
                    cache_fn,
                    page_cache,
                    limits,
                    hooks: hooks.clone(),
                    navigation_view: nav_view,
                    navigation_build: nav_build,
                    route_gate,
                    is_dev: dev_dir.is_some(),
                });
                router = router.route(&route_pat, get(handle_server_route).with_state(state));
            }
            RouteKind::Static => {
                for doc in &built.documents {
                    non_server_exact.push(doc.path.clone());
                }
                if dev_dir.is_some() {
                    #[cfg(feature = "dev")]
                    {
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
                        router =
                            router.route(&route_pat, get(handle_dev_static_route).with_state(state));
                    }
                    #[cfg(not(feature = "dev"))]
                    {
                        return Err(Error::new(
                            "dev mode requires the `bifrost/dev` feature (run via `bifrost dev`)",
                        ));
                    }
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
                    let route_hooks = hooks.clone();
                    router = router.route(
                        &route_pat,
                        get(move |req: Request| {
                            let docs = Arc::clone(&docs);
                            let route_hooks = route_hooks.clone();
                            async move {
                                match docs.get(req.uri().path()) {
                                    Some(art) => serve_artifact(
                                        art,
                                        req.headers(),
                                        "no-cache",
                                        &route_hooks,
                                        false,
                                    ),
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
            let mime = mime_for_path(&file.path);
            let art = PreparedArtifact::from_dir(assets, file, &encoded_map, mime)?;
            client_assets.insert(file.path.clone(), art);
        }
        let client_assets = Arc::new(client_assets);
        let asset_hooks = hooks.clone();
        router = router.route(
            &format!("{ASSET_PREFIX}{{*path}}"),
            get(
                move |AxumPath(path): AxumPath<String>, headers: HeaderMap| {
                    let client_assets = Arc::clone(&client_assets);
                    let asset_hooks = asset_hooks.clone();
                    async move {
                        match client_assets.get(&path) {
                            Some(art) => serve_artifact(
                                art,
                                &headers,
                                "public, max-age=31536000, immutable",
                                &asset_hooks,
                                false,
                            ),
                            None => StatusCode::NOT_FOUND.into_response(),
                        }
                    }
                },
            ),
        );

        // Serve public/ files
        for pub_asset in &manifest.public {
            non_server_exact.push(pub_asset.url.clone());
            let mime = mime_for_path(&pub_asset.file.path);
            let art = Arc::new(PreparedArtifact::from_dir(
                assets,
                &pub_asset.file,
                &encoded_map,
                mime,
            )?);
            let pub_hooks = hooks.clone();
            router = router.route(
                &pub_asset.url,
                get(move |headers: HeaderMap| {
                    let art = Arc::clone(&art);
                    let pub_hooks = pub_hooks.clone();
                    async move {
                        serve_artifact(&art, &headers, "public, max-age=3600", &pub_hooks, true)
                    }
                }),
            );
        }
    } else {
        #[cfg(feature = "dev")]
        {
            // Dev proxy to Vite at /_bifrost/dev/ and /_bifrost/dev/{*path} (HTTP + WS HMR)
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
        #[cfg(not(feature = "dev"))]
        {
            return Err(Error::new(
                "dev mode requires the `bifrost/dev` feature (run via `bifrost dev`)",
            ));
        }
    }

    // Health check: GET /_bifrost/ready (includes X-Bifrost-Pressure autoscaling signal)
    let health_renderer = renderer.clone();
    router = router.route(
        &format!("{ASSET_PREFIX}ready"),
        get(move || {
            let r = health_renderer.clone();
            async move {
                match r {
                    Some(renderer) => {
                        let snap = renderer.pressure();
                        let status = match renderer.health().await {
                            Ok(()) => StatusCode::NO_CONTENT,
                            Err(_) => StatusCode::SERVICE_UNAVAILABLE,
                        };
                        Response::builder()
                            .status(status)
                            .header("x-bifrost-pressure", format!("{:.3}", snap.pressure))
                            .body(Body::empty())
                            .unwrap()
                    }
                    None => Response::builder()
                        .status(StatusCode::NO_CONTENT)
                        .header("x-bifrost-pressure", "0.000")
                        .body(Body::empty())
                        .unwrap(),
                }
            }
        }),
    );

    for plugin_router in plugin_routers {
        router = router.merge(plugin_router);
    }

    // Build ID endpoint (long-poll in dev mode for process replacement detection)
    let build_id = Arc::new(manifest.build_id.clone());
    let is_dev = dev_dir.is_some();
    router = router.route(
        &format!("{ASSET_PREFIX}build-id"),
        get(move |req: Request| {
            let build_id = Arc::clone(&build_id);
            async move {
                if is_dev
                    && let Some(q) = req.uri().query()
                    && q.contains(&format!("wait={build_id}"))
                {
                    tokio::time::sleep(Duration::from_secs(30)).await;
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
    })
}

/// Middleware that redirects non-root trailing slashes (`/about/` -> `/about`, 308)
/// matching Go's App Router `redirectTrailingSlash`.
pub async fn redirect_trailing_slash(req: Request, next: axum::middleware::Next) -> Response {
    let path = req.uri().path();
    if path.len() >= 2 && path.ends_with('/') {
        let trimmed = path.trim_end_matches('/');
        let target = match req.uri().query() {
            Some(q) => format!("{trimmed}?{q}"),
            None => trimmed.to_string(),
        };
        return axum::response::Redirect::permanent(&target).into_response();
    }
    next.run(req).await
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::markdown::pattern_matches;
    use include_dir::{DirEntry, File};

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

    #[test]
    fn parse_public_cache_policy_enforces_safety() {
        assert_eq!(
            parse_public_cache_policy("public, s-maxage=60, stale-while-revalidate=30"),
            Some((Duration::from_secs(60), Duration::from_secs(30)))
        );
        assert_eq!(
            parse_public_cache_policy("public, max-age=10"),
            Some((Duration::from_secs(10), Duration::ZERO))
        );
        assert_eq!(parse_public_cache_policy("private, max-age=60"), None);
        assert_eq!(parse_public_cache_policy("public, no-store, max-age=60"), None);
        assert_eq!(parse_public_cache_policy("public, no-cache"), None);
        assert_eq!(parse_public_cache_policy("max-age=60"), None);
        assert_eq!(parse_public_cache_policy("public, max-age=0"), None);
    }

    #[test]
    fn verify_manifest_hashes_rejects_corrupt_artifact() {
        const FILE: File<'static> = File::new("dist/app.js", b"console.log('tampered')");
        static ENTRIES: &[DirEntry<'static>] = &[DirEntry::File(FILE)];
        static DIR: Dir<'static> = Dir::new("", ENTRIES);

        let manifest = Manifest {
            schema: SCHEMA,
            spec_hash: "abc".into(),
            build_id: "def".into(),
            toolchain: Default::default(),
            runtime: None,
            runtime_kind: String::new(),
            asset_base: String::new(),
            views: vec![],
            routes: vec![],
            client_files: vec![FileRef {
                path: "dist/app.js".into(),
                hash: "0000000000000000000000000000000000000000000000000000000000000000".into(),
                size: 23,
            }],
            public: vec![],
            encoded: vec![],
        };
        let err = verify_manifest_hashes(&DIR, &manifest).unwrap_err();
        assert!(err.to_string().contains("corrupt artifact"));
    }

    #[test]
    fn verify_manifest_hashes_allows_aot_without_ssr_files() {
        const RUNTIME_BYTES: &[u8] = b"aot-binary";
        const RT_FILE: File<'static> = File::new("runtime/bifrost-renderer", RUNTIME_BYTES);
        static RT_ENTRIES: &[DirEntry<'static>] = &[DirEntry::File(RT_FILE)];
        static ROOT_ENTRIES: &[DirEntry<'static>] = &[DirEntry::Dir(Dir::new("runtime", RT_ENTRIES))];
        static ROOT: Dir<'static> = Dir::new("", ROOT_ENTRIES);

        let rt_hash = crate::protocol::sha256_hex(RUNTIME_BYTES);
        let manifest = Manifest {
            schema: SCHEMA,
            spec_hash: "abc".into(),
            build_id: "def".into(),
            toolchain: Default::default(),
            runtime: Some(FileRef {
                path: "runtime/bifrost-renderer".into(),
                hash: rt_hash,
                size: RUNTIME_BYTES.len() as i64,
            }),
            runtime_kind: "aot".into(),
            asset_base: String::new(),
            views: vec![crate::protocol::BuiltView {
                id: "v1".into(),
                source: "app/page.svelte".into(),
                mode: "hydrate".into(),
                framework: String::new(),
                client: crate::protocol::AssetSet {
                    entry: FileRef {
                        path: "dist/home.js".into(),
                        hash: String::new(),
                        size: 0,
                    },
                    styles: vec![],
                    imports: vec![],
                },
                server: Some(crate::protocol::ServerAssets {
                    entry: FileRef {
                        path: "ssr/home-server.js".into(),
                        hash: "00".repeat(32),
                        size: 42,
                    },
                    imports: vec![],
                }),
            }],
            routes: vec![],
            client_files: vec![],
            public: vec![],
            encoded: vec![],
        };
        verify_manifest_hashes(&ROOT, &manifest).expect("AOT manifest without ssr files should pass");
    }
}
