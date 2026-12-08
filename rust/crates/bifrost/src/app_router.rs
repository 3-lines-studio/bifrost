//! Runtime helpers used by generated Rust App Router entrypoints (`.bifrost/app/app_router.rs`).

use crate::ctx::IntoPageData;
use crate::dochtml::Document;
use crate::error::{Error, LoaderError};
use crate::protocol::DocumentAttributes;
use crate::runtime::LoadedPage;
use crate::StaticPage;
use axum::http::{HeaderMap, StatusCode};
use std::collections::HashMap;

/// Parses a URL query string into the App Router `searchParams` JSON shape
/// (`Record<string, string | string[]>`).
pub fn parse_search_params(raw_query: Option<&str>) -> HashMap<String, serde_json::Value> {
    let mut grouped: HashMap<String, Vec<String>> = HashMap::new();
    let Some(query) = raw_query else {
        return HashMap::new();
    };
    if query.is_empty() {
        return HashMap::new();
    }
    for pair in query.split('&') {
        if pair.is_empty() {
            continue;
        }
        let (k, v) = pair.split_once('=').unwrap_or((pair, ""));
        let key = percent_decode(k);
        let val = percent_decode(v);
        grouped.entry(key).or_default().push(val);
    }
    grouped
        .into_iter()
        .map(|(k, mut vals)| {
            let v = if vals.len() == 1 {
                serde_json::Value::String(vals.pop().unwrap())
            } else {
                serde_json::Value::Array(vals.into_iter().map(serde_json::Value::String).collect())
            };
            (k, v)
        })
        .collect()
}

pub(crate) fn percent_decode(input: &str) -> String {
    let bytes = input.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        match bytes[i] {
            b'+' => {
                out.push(b' ');
                i += 1;
            }
            b'%' if i + 2 < bytes.len() => {
                if let (Some(h), Some(l)) = (hex_val(bytes[i + 1]), hex_val(bytes[i + 2])) {
                    out.push((h << 4) | l);
                    i += 3;
                } else {
                    out.push(b'%');
                    i += 1;
                }
            }
            b => {
                out.push(b);
                i += 1;
            }
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn hex_val(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}

/// Splits a catch-all path parameter into segments (matching Go's `requestSegments`).
pub fn request_segments(value: &str) -> serde_json::Value {
    let trimmed = value.trim_matches('/');
    if trimmed.is_empty() {
        return serde_json::Value::Array(Vec::new());
    }
    serde_json::Value::Array(
        trimmed
            .split('/')
            .map(|s| serde_json::Value::String(s.to_string()))
            .collect(),
    )
}

/// Single-pass JSON splicing that appends `params`, `searchParams`, and `pathname`
/// onto an already-serialized JSON object without intermediate buffers or map clones.
pub fn enrich_props_json(
    base_json: &[u8],
    params: &[(&str, serde_json::Value)],
    raw_query: Option<&str>,
    pathname: &str,
) -> Result<Vec<u8>, Error> {
    let base = if base_json.is_empty() {
        b"{}".as_slice()
    } else {
        base_json
    };
    if base.len() < 2 || base[0] != b'{' || base[base.len() - 1] != b'}' {
        return Err(Error::new("page props must be a JSON object"));
    }

    let extra_est = 64 + pathname.len() + params.len() * 24 + raw_query.map_or(0, str::len);
    let mut out = Vec::with_capacity(base.len() + extra_est);
    if base.len() == 2 {
        out.push(b'{');
    } else {
        out.extend_from_slice(&base[..base.len() - 1]);
        out.push(b',');
    }

    out.extend_from_slice(br#""params":{"#);
    for (idx, (k, v)) in params.iter().enumerate() {
        if idx > 0 {
            out.push(b',');
        }
        write_json_str(&mut out, k);
        out.push(b':');
        match v {
            serde_json::Value::String(s) => write_json_str(&mut out, s),
            other => serde_json::to_writer(&mut out, other)?,
        }
    }
    out.extend_from_slice(br#"},"searchParams":"#);
    match raw_query {
        Some(q) if !q.is_empty() => serde_json::to_writer(&mut out, &parse_search_params(Some(q)))?,
        _ => out.extend_from_slice(b"{}"),
    }
    out.extend_from_slice(br#","pathname":"#);
    write_json_str(&mut out, pathname);
    out.push(b'}');
    Ok(out)
}

fn write_json_str(dst: &mut Vec<u8>, s: &str) {
    if !s.bytes().any(|b| b == b'"' || b == b'\\' || b < 0x20) {
        dst.push(b'"');
        dst.extend_from_slice(s.as_bytes());
        dst.push(b'"');
    } else {
        let _ = serde_json::to_writer(dst, s);
    }
}

/// Enriches App Router page loader results with `params`, `searchParams`, `pathname`,
/// and maps `404` / loader errors to `not-found.svelte` / `error.svelte` boundaries.
pub fn request_page<P: IntoPageData>(
    pathname: &str,
    raw_query: Option<&str>,
    params: &[(&str, serde_json::Value)],
    result: Result<P, LoaderError>,
    has_not_found: bool,
    error_fallbacks: usize,
) -> Result<LoadedPage, LoaderError> {
    match result {
        Ok(raw) => {
            let page = raw.into_page_data();
            let base = serde_json::to_vec(&page.props)
                .map_err(|e| LoaderError::internal(format!("encode page props: {e}")))?;
            let props_json = enrich_props_json(&base, params, raw_query, pathname)
                .map_err(|e| LoaderError::internal(e.to_string()))?;
            let document = page
                .document
                .normalize()
                .map_err(|e| LoaderError::internal(e.to_string()))?;
            Ok(LoadedPage {
                props_json,
                document,
                status: page.status,
                headers: page.headers,
                error_fallbacks,
            })
        }
        Err(err) => handle_loader_error(
            pathname,
            raw_query,
            params,
            err,
            has_not_found,
            error_fallbacks,
        ),
    }
}

/// Clones the HTTP method, URI, version, and headers of an incoming request into
/// a bodyless `axum::extract::Request` so ancestor `layout.rs` loaders share the
/// exact same `pub async fn load(req: Request)` signature as `page.rs`.
pub fn clone_request_head(req: &axum::extract::Request) -> axum::extract::Request {
    let mut builder = axum::http::Request::builder()
        .method(req.method().clone())
        .uri(req.uri().clone())
        .version(req.version());
    if let Some(headers) = builder.headers_mut() {
        *headers = req.headers().clone();
    }
    builder
        .body(axum::body::Body::empty())
        .expect("valid cloned request head")
}

type JsonFieldSpan = (std::ops::Range<usize>, std::ops::Range<usize>);

/// Accumulates props, headers, status, and HTML document metadata across
/// nested `layout.rs` loaders (outermost -> innermost) and `page.rs` without
/// building an intermediate `serde_json::Value` DOM tree.
pub struct PageAccumulator {
    buf: Vec<u8>,
    /// `(key_range_in_buf, full_field_range_in_buf)` preserving insertion order
    /// with last-writer-wins deduplication.
    fields: Vec<JsonFieldSpan>,
    document: Document,
    status: StatusCode,
    headers: HeaderMap,
}

impl Default for PageAccumulator {
    fn default() -> Self {
        Self::new()
    }
}

impl PageAccumulator {
    pub fn new() -> Self {
        Self {
            buf: Vec::with_capacity(256),
            fields: Vec::with_capacity(16),
            document: Document::default(),
            status: StatusCode::OK,
            headers: HeaderMap::new(),
        }
    }

    pub fn merge<P: IntoPageData>(
        &mut self,
        result: Result<P, LoaderError>,
    ) -> Result<(), LoaderError> {
        let page = result?.into_page_data();
        let start = self.buf.len();
        serde_json::to_writer(&mut self.buf, &page.props)
            .map_err(|e| LoaderError::internal(format!("encode page props: {e}")))?;
        let slice = &self.buf[start..];
        if slice == b"null" {
            self.buf.truncate(start);
        } else if slice.len() >= 2 && slice[0] == b'{' && slice[slice.len() - 1] == b'}' {
            let parsed = scan_top_level_json_fields(&self.buf, start + 1, self.buf.len() - 1)
                .map_err(|e| LoaderError::internal(format!("parse page props: {e}")))?;
            for (k_range, f_range) in parsed {
                let new_key = &self.buf[k_range.clone()];
                if let Some(existing) = self
                    .fields
                    .iter_mut()
                    .find(|(ek, _)| &self.buf[ek.clone()] == new_key)
                {
                    *existing = (k_range, f_range);
                } else {
                    self.fields.push((k_range, f_range));
                }
            }
        } else {
            self.buf.truncate(start);
            return Err(LoaderError::internal("page props must be a JSON object"));
        }

        if !page.document.lang.is_empty() {
            self.document.lang = page.document.lang;
        }
        if !page.document.class.is_empty() {
            self.document.class = page.document.class;
        }
        if !page.document.dir.is_empty() {
            self.document.dir = page.document.dir;
        }
        if !page.document.nonce.is_empty() {
            self.document.nonce = page.document.nonce;
        }
        if page.status != StatusCode::OK {
            self.status = page.status;
        }
        for (name, value) in &page.headers {
            self.headers.append(name.clone(), value.clone());
        }
        Ok(())
    }

    pub fn into_loaded_page(
        self,
        pathname: &str,
        raw_query: Option<&str>,
        params: &[(&str, serde_json::Value)],
        error_fallbacks: usize,
    ) -> Result<LoadedPage, LoaderError> {
        let fields_bytes: usize = self.fields.iter().map(|(_, f)| f.len() + 1).sum();
        let extra_est = 64 + pathname.len() + params.len() * 24 + raw_query.map_or(0, str::len);
        let mut out = Vec::with_capacity(fields_bytes + extra_est + 2);
        out.push(b'{');
        for (idx, (_, f_range)) in self.fields.iter().enumerate() {
            if idx > 0 {
                out.push(b',');
            }
            out.extend_from_slice(&self.buf[f_range.clone()]);
        }
        if !self.fields.is_empty() {
            out.push(b',');
        }
        append_router_fields(&mut out, params, raw_query, pathname)
            .map_err(|e| LoaderError::internal(e.to_string()))?;
        out.push(b'}');

        let document = self
            .document
            .normalize()
            .map_err(|e| LoaderError::internal(e.to_string()))?;
        Ok(LoadedPage {
            props_json: out,
            document,
            status: self.status,
            headers: self.headers,
            error_fallbacks,
        })
    }
}

fn append_router_fields(
    out: &mut Vec<u8>,
    params: &[(&str, serde_json::Value)],
    raw_query: Option<&str>,
    pathname: &str,
) -> Result<(), Error> {
    out.extend_from_slice(br#""params":{"#);
    for (idx, (k, v)) in params.iter().enumerate() {
        if idx > 0 {
            out.push(b',');
        }
        write_json_str(out, k);
        out.push(b':');
        match v {
            serde_json::Value::String(s) => write_json_str(out, s),
            other => serde_json::to_writer(&mut *out, other)?,
        }
    }
    out.extend_from_slice(br#"},"searchParams":"#);
    match raw_query {
        Some(q) if !q.is_empty() => serde_json::to_writer(&mut *out, &parse_search_params(Some(q)))?,
        _ => out.extend_from_slice(b"{}"),
    }
    out.extend_from_slice(br#","pathname":"#);
    write_json_str(out, pathname);
    Ok(())
}

/// Scans top-level `"key":value` spans inside a serialized JSON object body
/// (`buf[start..end]`), avoiding any DOM allocation.
fn scan_top_level_json_fields(
    buf: &[u8],
    mut i: usize,
    end: usize,
) -> Result<Vec<JsonFieldSpan>, &'static str> {
    let mut out = Vec::with_capacity(8);
    loop {
        while i < end && buf[i].is_ascii_whitespace() {
            i += 1;
        }
        if i >= end {
            return Ok(out);
        }
        if buf[i] != b'"' {
            return Err("expected JSON object key");
        }
        let field_start = i;
        let key_end = skip_json_string(buf, i, end)?;
        let key_range = field_start..key_end;
        i = key_end;
        while i < end && buf[i].is_ascii_whitespace() {
            i += 1;
        }
        if i >= end || buf[i] != b':' {
            return Err("expected ':' after JSON object key");
        }
        i += 1;
        while i < end && buf[i].is_ascii_whitespace() {
            i += 1;
        }
        let val_end = skip_json_value(buf, i, end)?;
        out.push((key_range, field_start..val_end));
        i = val_end;
        while i < end && buf[i].is_ascii_whitespace() {
            i += 1;
        }
        if i >= end {
            return Ok(out);
        }
        if buf[i] != b',' {
            return Err("expected ',' between JSON object fields");
        }
        i += 1;
    }
}

fn skip_json_string(buf: &[u8], mut i: usize, end: usize) -> Result<usize, &'static str> {
    debug_assert_eq!(buf[i], b'"');
    i += 1;
    while i < end {
        match buf[i] {
            b'\\' => i += 2,
            b'"' => return Ok(i + 1),
            _ => i += 1,
        }
    }
    Err("unterminated JSON string")
}

fn skip_json_value(buf: &[u8], mut i: usize, end: usize) -> Result<usize, &'static str> {
    if i >= end {
        return Err("missing JSON value");
    }
    match buf[i] {
        b'"' => skip_json_string(buf, i, end),
        b'{' | b'[' => {
            let mut depth = 0usize;
            while i < end {
                match buf[i] {
                    b'"' => i = skip_json_string(buf, i, end)?,
                    b'{' | b'[' => {
                        depth += 1;
                        i += 1;
                    }
                    b'}' | b']' => {
                        depth -= 1;
                        i += 1;
                        if depth == 0 {
                            return Ok(i);
                        }
                    }
                    _ => i += 1,
                }
            }
            Err("unterminated JSON container")
        }
        _ => {
            while i < end
                && !matches!(buf[i], b',' | b'}' | b']')
                && !buf[i].is_ascii_whitespace()
            {
                i += 1;
            }
            Ok(i)
        }
    }
}

/// Maps a loader error (from either `layout.rs` or `page.rs`) into a redirect,
/// `not-found` boundary, `error` boundary, or direct HTTP error response.
pub fn handle_loader_error(
    pathname: &str,
    raw_query: Option<&str>,
    params: &[(&str, serde_json::Value)],
    err: LoaderError,
    has_not_found: bool,
    error_fallbacks: usize,
) -> Result<LoadedPage, LoaderError> {
    match err {
        err @ LoaderError::Redirect { .. } => Err(err),
        LoaderError::Status { status, message } => {
            if status == StatusCode::NOT_FOUND && has_not_found {
                let props_json = enrich_props_json(
                    br#"{"__bifrostNotFound":true}"#,
                    params,
                    raw_query,
                    pathname,
                )
                .map_err(|e| LoaderError::internal(e.to_string()))?;
                return Ok(LoadedPage {
                    props_json,
                    document: Document::default().normalize().unwrap_or_default(),
                    status,
                    headers: HeaderMap::new(),
                    error_fallbacks,
                });
            }
            if error_fallbacks > 0 {
                let is_dev = std::env::var("BIFROST_DEV_DIR")
                    .map(|v| !v.is_empty())
                    .unwrap_or(false);
                let shown = if is_dev {
                    message
                } else {
                    status
                        .canonical_reason()
                        .unwrap_or("Internal Server Error")
                        .to_string()
                };
                let payload = serde_json::json!({
                    "__bifrostError": shown,
                    "__bifrostErrorLevel": error_fallbacks - 1,
                });
                let base = serde_json::to_vec(&payload)
                    .map_err(|e| LoaderError::internal(e.to_string()))?;
                let props_json = enrich_props_json(&base, params, raw_query, pathname)
                    .map_err(|e| LoaderError::internal(e.to_string()))?;
                return Ok(LoadedPage {
                    props_json,
                    document: Document::default().normalize().unwrap_or_default(),
                    status,
                    headers: HeaderMap::new(),
                    error_fallbacks,
                });
            }
            Err(LoaderError::Status { status, message })
        }
    }
}

/// Builds a `LoadedPage` for a Server route without a custom `load` function.
pub fn empty_request_page(
    pathname: &str,
    raw_query: Option<&str>,
    params: &[(&str, serde_json::Value)],
    error_fallbacks: usize,
) -> Result<LoadedPage, LoaderError> {
    let props_json = enrich_props_json(b"{}", params, raw_query, pathname)
        .map_err(|e| LoaderError::internal(e.to_string()))?;
    Ok(LoadedPage {
        props_json,
        document: DocumentAttributes {
            lang: "en".into(),
            ..Default::default()
        },
        status: StatusCode::OK,
        headers: HeaderMap::new(),
        error_fallbacks,
    })
}

/// Builds a 404 `LoadedPage` for root `not-found.svelte` catch-all routes.
pub fn not_found_page(pathname: &str) -> Result<LoadedPage, LoaderError> {
    let props_json = enrich_props_json(b"{}", &[], None, pathname)
        .map_err(|e| LoaderError::internal(e.to_string()))?;
    Ok(LoadedPage {
        props_json,
        document: DocumentAttributes {
            lang: "en".into(),
            ..Default::default()
        },
        status: StatusCode::NOT_FOUND,
        headers: HeaderMap::new(),
        error_fallbacks: 0,
    })
}

/// Ensures generated App Router static pages include `params`, `searchParams`,
/// and `pathname` so nested layouts and navigation hooks work consistently.
pub fn enrich_static_pages(pages: Vec<StaticPage>) -> Result<Vec<StaticPage>, Error> {
    let mut out = Vec::with_capacity(pages.len());
    for mut page in pages {
        let mut map: serde_json::Map<String, serde_json::Value> = if page.props_json.is_empty() {
            serde_json::Map::new()
        } else {
            serde_json::from_slice(&page.props_json)?
        };
        map.entry("params".to_string())
            .or_insert_with(|| serde_json::Value::Object(serde_json::Map::new()));
        map.entry("searchParams".to_string())
            .or_insert_with(|| serde_json::Value::Object(serde_json::Map::new()));
        map.insert(
            "pathname".to_string(),
            serde_json::Value::String(page.path.clone()),
        );
        page.props_json = serde_json::to_vec(&map)?;
        out.push(page);
    }
    Ok(out)
}

/// Matches a request pathname against an App Router middleware directory scope,
/// supporting static prefixes (`/admin`), dynamic segments (`/posts/{slug}`),
/// and catch-all segments (`/docs/{slug...}`).
pub fn matches_scope(path: &str, scope_pattern: &str) -> bool {
    let trimmed_scope = scope_pattern.strip_suffix("{$}").unwrap_or(scope_pattern);
    let scope_iter = trimmed_scope.split('/').filter(|s| !s.is_empty());
    let mut path_iter = path.split('/').filter(|s| !s.is_empty());
    for seg in scope_iter {
        if seg.starts_with('{') && seg.ends_with("...}") {
            return path_iter.next().is_some();
        }
        let Some(actual) = path_iter.next() else {
            return false;
        };
        if seg.starts_with('{') && seg.ends_with('}') {
            continue;
        }
        if actual != seg {
            return false;
        }
    }
    true
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::PageData;

    #[test]
    fn matches_scope_handles_static_dynamic_and_catch_all() {
        assert!(matches_scope("/", "/"));
        assert!(matches_scope("/anything/here", "/"));
        assert!(matches_scope("/admin", "/admin"));
        assert!(matches_scope("/admin/users", "/admin"));
        assert!(!matches_scope("/administrator", "/admin"));
        assert!(!matches_scope("/", "/admin"));

        assert!(matches_scope("/posts/hello", "/posts/{slug}"));
        assert!(matches_scope("/posts/hello/comments", "/posts/{slug}"));
        assert!(!matches_scope("/posts", "/posts/{slug}"));
        assert!(!matches_scope("/posts/", "/posts/{slug}"));

        assert!(matches_scope(
            "/orgs/acme/projects/web/settings",
            "/orgs/{org}/projects/{id}"
        ));
        assert!(!matches_scope(
            "/orgs/acme/other/web",
            "/orgs/{org}/projects/{id}"
        ));

        assert!(matches_scope("/docs/intro", "/docs/{slug...}"));
        assert!(matches_scope("/docs/a/b/c", "/docs/{slug...}"));
        assert!(!matches_scope("/docs", "/docs/{slug...}"));
    }

    #[test]
    fn enrich_props_json_splices_single_pass() {
        let out = enrich_props_json(
            br#"{"name":"Berti"}"#,
            &[("slug", serde_json::Value::String("hello".into()))],
            Some("a=1&b=two&b=three"),
            "/posts/hello",
        )
        .unwrap();
        let parsed: serde_json::Value = serde_json::from_slice(&out).unwrap();
        assert_eq!(parsed["name"], "Berti");
        assert_eq!(parsed["params"]["slug"], "hello");
        assert_eq!(parsed["searchParams"]["a"], "1");
        assert_eq!(parsed["searchParams"]["b"][0], "two");
        assert_eq!(parsed["pathname"], "/posts/hello");
    }

    #[test]
    fn page_accumulator_merges_layout_and_page_props() {
        let mut acc = PageAccumulator::new();
        acc.merge(Ok(PageData::new(serde_json::json!({
            "user": "berti",
            "title": "Layout Title"
        }))))
        .unwrap();
        acc.merge(Ok(PageData::new(serde_json::json!({
            "title": "Page Title",
            "count": 42
        }))))
        .unwrap();
        let loaded = acc.into_loaded_page("/billing", None, &[], 0).unwrap();
        let parsed: serde_json::Value = serde_json::from_slice(&loaded.props_json).unwrap();
        assert_eq!(parsed["user"], "berti");
        assert_eq!(parsed["title"], "Page Title");
        assert_eq!(parsed["count"], 42);
        assert_eq!(parsed["pathname"], "/billing");
    }

    #[test]
    fn page_accumulator_short_circuits_redirect() {
        let mut acc = PageAccumulator::new();
        let err = acc
            .merge::<serde_json::Value>(Err(LoaderError::redirect("/login")))
            .unwrap_err();
        assert!(matches!(
            err,
            LoaderError::Redirect { ref location, .. } if location == "/login"
        ));
    }
}
