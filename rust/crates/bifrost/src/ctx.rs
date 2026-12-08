//! Ergonomic request context and prelude for App Router `page.rs` and `layout.rs` loaders.

use crate::dochtml::Document;
use crate::error::LoaderError;
use crate::PageData;
use axum::extract::{FromRequestParts, Path};
use axum::http::request::Parts;
use axum::http::{Extensions, HeaderMap, Method, Uri};
use serde::Serialize;
use std::collections::HashMap;
use std::convert::Infallible;
use std::sync::{Arc, Mutex};

/// Request-scoped tracker inserted into `req.extensions()` on public cacheable
/// routes so `Ctx::header(...)` reads automatically inform `Vary` and SWR cache keys.
#[derive(Clone, Debug)]
pub(crate) struct HeaderReadTracker(Arc<Mutex<Vec<String>>>);

impl HeaderReadTracker {
    pub(crate) fn new() -> Self {
        Self(Arc::new(Mutex::new(Vec::new())))
    }

    pub(crate) fn record(&self, name: &str) {
        let lower = name.trim().to_ascii_lowercase();
        if lower.is_empty() {
            return;
        }
        if let Ok(mut list) = self.0.lock()
            && !list.iter().any(|existing| existing == &lower)
        {
            list.push(lower);
        }
    }

    pub(crate) fn snapshot(&self) -> Vec<String> {
        self.0
            .lock()
            .map(|list| list.clone())
            .unwrap_or_default()
    }
}

/// Ergonomic result alias for App Router loaders (`Result<T, LoaderError>`).
pub type LoaderResult<T> = Result<T, LoaderError>;

/// Ergonomic request context passed to `pub async fn load(ctx: Ctx)` loaders.
///
/// Gives zero-boilerplate access to dynamic path parameters, query parameters,
/// HTTP headers, shared application state (`app/server.rs::state()`), method,
/// and pathname without manually importing `axum::RequestExt`.
#[derive(Debug)]
pub struct Ctx {
    pub pathname: String,
    pub method: Method,
    pub uri: Uri,
    pub headers: HeaderMap,
    extensions: Extensions,
    params: HashMap<String, String>,
    query: HashMap<String, Vec<String>>,
}

impl Ctx {
    /// Constructs a `Ctx` from an incoming Axum request and already-extracted path params.
    pub fn from_request(req: &axum::extract::Request, params: HashMap<String, String>) -> Self {
        let pathname = req.uri().path().to_string();
        let query = parse_query_map(req.uri().query());
        Self {
            pathname,
            method: req.method().clone(),
            uri: req.uri().clone(),
            headers: req.headers().clone(),
            extensions: req.extensions().clone(),
            params,
            query,
        }
    }

    /// Returns a reference to shared application state registered by `app/server.rs::state()`
    /// (or any Axum `Extension<T>` layer).
    pub fn state<T: Send + Sync + 'static>(&self) -> Option<&T> {
        self.extensions.get::<T>()
    }

    /// Returns a dynamic route parameter (`slug_/` -> `ctx.param("slug")`),
    /// returning a `404 Not Found` [`LoaderError`] if missing or empty.
    pub fn param(&self, name: &str) -> Result<&str, LoaderError> {
        self.params
            .get(name)
            .map(String::as_str)
            .filter(|s| !s.is_empty())
            .ok_or_else(|| LoaderError::not_found(format!("missing parameter {name}")))
    }

    /// Returns an optional dynamic route parameter without erroring.
    pub fn param_opt(&self, name: &str) -> Option<&str> {
        self.params
            .get(name)
            .map(String::as_str)
            .filter(|s| !s.is_empty())
    }

    /// Returns a catch-all parameter (`slug__/`) split into non-empty path segments.
    pub fn segments(&self, name: &str) -> Vec<&str> {
        self.params
            .get(name)
            .map(|v| {
                v.trim_matches('/')
                    .split('/')
                    .filter(|s| !s.is_empty())
                    .collect()
            })
            .unwrap_or_default()
    }

    /// Returns the first value for a URL query parameter (`?name=alice` -> `Some("alice")`).
    pub fn query(&self, name: &str) -> Option<&str> {
        self.query
            .get(name)
            .and_then(|vals| vals.first())
            .map(String::as_str)
            .filter(|s| !s.is_empty())
    }

    /// Returns all values for a repeated URL query parameter (`?tag=a&tag=b`).
    pub fn query_all(&self, name: &str) -> &[String] {
        self.query.get(name).map(Vec::as_slice).unwrap_or(&[])
    }

    /// Returns a request header value as `&str` if present and valid UTF-8.
    ///
    /// On public cacheable routes, reading a header via `ctx.header(...)` automatically
    /// records it for `Vary` and in-memory SWR cache key isolation.
    pub fn header(&self, name: &str) -> Option<&str> {
        if let Some(tracker) = self.extensions.get::<HeaderReadTracker>() {
            tracker.record(name);
        }
        self.headers.get(name).and_then(|v| v.to_str().ok())
    }
}

impl<S: Send + Sync> FromRequestParts<S> for Ctx {
    type Rejection = Infallible;

    async fn from_request_parts(parts: &mut Parts, state: &S) -> Result<Self, Self::Rejection> {
        let params = Path::<HashMap<String, String>>::from_request_parts(parts, state)
            .await
            .map(|Path(m)| m)
            .unwrap_or_default();
        let pathname = parts.uri.path().to_string();
        let query = parse_query_map(parts.uri.query());
        Ok(Self {
            pathname,
            method: parts.method.clone(),
            uri: parts.uri.clone(),
            headers: parts.headers.clone(),
            extensions: parts.extensions.clone(),
            params,
            query,
        })
    }
}

fn parse_query_map(raw: Option<&str>) -> HashMap<String, Vec<String>> {
    let mut grouped: HashMap<String, Vec<String>> = HashMap::new();
    let Some(query) = raw else {
        return grouped;
    };
    if query.is_empty() {
        return grouped;
    }
    for pair in query.split('&') {
        if pair.is_empty() {
            continue;
        }
        let (k, v) = pair.split_once('=').unwrap_or((pair, ""));
        grouped
            .entry(crate::app_router::percent_decode(k))
            .or_default()
            .push(crate::app_router::percent_decode(v));
    }
    grouped
}

/// Converts either a plain `Serialize` props struct or a full [`PageData<T>`]
/// into [`PageData`], allowing loaders to return `Ok(MyProps { ... })` directly
/// or `Ok(PageData::new(MyProps { ... }).status(...).document(...))`.
pub trait IntoPageData {
    type Props: Serialize;
    fn into_page_data(self) -> PageData<Self::Props>;
}

impl<T: Serialize> IntoPageData for T {
    type Props = T;
    fn into_page_data(self) -> PageData<T> {
        PageData::new(self)
    }
}

impl<T: Serialize> IntoPageData for PageData<T> {
    type Props = T;
    fn into_page_data(self) -> PageData<T> {
        self
    }
}

/// Convenience conversion helpers on [`PageData`] and [`Document`].
impl Document {
    pub fn lang(mut self, lang: impl Into<String>) -> Self {
        self.lang = lang.into();
        self
    }

    pub fn class(mut self, class: impl Into<String>) -> Self {
        self.class = class.into();
        self
    }

    pub fn dir(mut self, dir: impl Into<String>) -> Self {
        self.dir = dir.into();
        self
    }

    pub fn nonce(mut self, nonce: impl Into<String>) -> Self {
        self.nonce = nonce.into();
        self
    }

    /// Shorthand for `PageData::new(props).document(...)`.
    pub fn into_page<T: Serialize>(self, props: T) -> PageData<T> {
        PageData::new(props).document(self)
    }
}

/// One-line prelude for `app/**/page.rs`, `layout.rs`, `route.rs`, and `middleware.rs`.
pub mod prelude {
    pub use crate::ctx::{Ctx, IntoPageData, LoaderResult};
    pub use crate::{Document, Error, LoaderError, PageData, StaticPage};
    #[cfg(feature = "typegen")]
    pub use crate::TS;
    pub use axum::extract::{Extension, Form, Path, Query, Request};
    pub use axum::http::{HeaderMap, HeaderValue, StatusCode};
    pub use axum::middleware::Next;
    pub use axum::response::{IntoResponse, Redirect, Response};
    pub use axum::{Json, RequestExt, Router};
    pub use serde::{Deserialize, Serialize};
    pub use serde_json::{Value, json};
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::body::Body;
    use axum::http::StatusCode;

    #[derive(Serialize)]
    struct DemoProps {
        slug: String,
    }

    #[test]
    fn into_page_data_accepts_plain_props_and_page_data() {
        let p1 = DemoProps {
            slug: "a".into(),
        }
        .into_page_data();
        assert_eq!(p1.status, StatusCode::OK);
        assert_eq!(p1.props.slug, "a");

        let p2 = PageData::new(DemoProps {
            slug: "b".into(),
        })
        .status(StatusCode::CREATED)
        .into_page_data();
        assert_eq!(p2.status, StatusCode::CREATED);
        assert_eq!(p2.props.slug, "b");
    }

    #[test]
    fn ctx_reads_params_query_and_headers() {
        let req = axum::http::Request::builder()
            .uri("/posts/hello?name=Berti&tag=rust&tag=svelte")
            .header("x-test", "ok")
            .body(Body::empty())
            .unwrap();
        let mut params = HashMap::new();
        params.insert("slug".into(), "hello".into());
        let ctx = Ctx::from_request(&req, params);
        assert_eq!(ctx.pathname, "/posts/hello");
        assert_eq!(ctx.param("slug").unwrap(), "hello");
        assert!(ctx.param("missing").is_err());
        assert_eq!(ctx.query("name"), Some("Berti"));
        assert_eq!(ctx.query_all("tag"), &["rust", "svelte"]);
        assert_eq!(ctx.header("x-test"), Some("ok"));
    }
}
