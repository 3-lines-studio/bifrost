use crate::error::Error;
use axum::extract::Request;
use axum::http::Uri;
use axum::response::Response;
use std::convert::Infallible;
use std::sync::Arc;
use std::task::{Context, Poll};
use tower::Service;

/// Marker extension inserted into requests that should render as Markdown.
#[derive(Clone, Copy, Debug)]
pub struct MarkdownRequested;

/// Pre-routing path matcher used by [`ResolveMarkdown`] to rewrite `<server-route>.md`
/// requests before Axum extracts path parameters.
#[derive(Clone, Debug, Default)]
pub struct MarkdownMatcher {
    pub(crate) server_patterns: Vec<String>,
    pub(crate) non_server_exact: Vec<String>,
}

impl MarkdownMatcher {
    pub(crate) fn matches_server(&self, path: &str) -> bool {
        self.server_patterns
            .iter()
            .any(|pat| pattern_matches(pat, path))
    }

    pub(crate) fn is_non_server_exact(&self, path: &str) -> bool {
        self.non_server_exact.iter().any(|p| p == path)
    }

    pub fn rewrite_request(&self, req: &mut Request) {
        let path = req.uri().path().to_string();
        if path.len() > 3
            && path[path.len() - 3..].eq_ignore_ascii_case(".md")
            && !self.is_non_server_exact(&path)
        {
            let stripped = &path[..path.len() - 3];
            if self.matches_server(stripped) {
                let new_pq = match req.uri().query() {
                    Some(q) => format!("{stripped}?{q}"),
                    None => stripped.to_string(),
                };
                if let Ok(new_uri) = new_pq.parse::<Uri>() {
                    *req.uri_mut() = new_uri;
                    req.extensions_mut().insert(MarkdownRequested);
                }
            }
        }
    }
}

pub(crate) fn pattern_matches(pattern: &str, path: &str) -> bool {
    let pat = if pattern == "/{$}" {
        "/"
    } else if let Some(stripped) = pattern.strip_suffix("/{$}") {
        if stripped.is_empty() {
            "/"
        } else {
            stripped
        }
    } else {
        pattern
    };
    if pat == "/" {
        return path == "/";
    }
    let pat_segs: Vec<&str> = pat.trim_matches('/').split('/').collect();
    let path_segs: Vec<&str> = path.trim_matches('/').split('/').collect();
    for (i, seg) in pat_segs.iter().enumerate() {
        if seg.starts_with("{*") || seg.ends_with("...}") {
            return i < path_segs.len();
        }
        let Some(actual) = path_segs.get(i) else {
            return false;
        };
        if seg.starts_with('{') && seg.ends_with('}') {
            if actual.is_empty() {
                return false;
            }
            continue;
        }
        if seg != actual {
            return false;
        }
    }
    pat_segs.len() == path_segs.len()
}

/// Pre-routing service wrapper (mirroring Go's `app.ResolveMarkdown(mux)`) that
/// strips `.md` suffixes on Server routes before Axum performs route matching.
#[derive(Clone)]
pub struct ResolveMarkdown<S> {
    inner: S,
    matcher: Arc<MarkdownMatcher>,
}

impl<S> ResolveMarkdown<S> {
    pub(crate) fn new(inner: S, matcher: Arc<MarkdownMatcher>) -> Self {
        Self { inner, matcher }
    }
}

impl<S> Service<Request> for ResolveMarkdown<S>
where
    S: Service<Request, Response = Response, Error = Infallible> + Clone + Send + 'static,
    S::Future: Send + 'static,
{
    type Response = Response;
    type Error = Infallible;
    type Future = S::Future;

    fn poll_ready(&mut self, cx: &mut Context<'_>) -> Poll<Result<(), Self::Error>> {
        self.inner.poll_ready(cx)
    }

    fn call(&mut self, mut req: Request) -> Self::Future {
        self.matcher.rewrite_request(&mut req);
        self.inner.call(req)
    }
}

/// Reports whether the HTTP `Accept` header prefers `text/markdown` over HTML,
/// matching Go's `acceptsMarkdown` quality-factor negotiation.
pub fn accepts_markdown(header: &str) -> bool {
    let mut md_q: f64 = -1.0;
    let mut html_q: f64 = -1.0;
    let mut text_q: f64 = -1.0;
    let mut any_q: f64 = -1.0;

    for part in header.split(',') {
        let mut segments = part.split(';').map(str::trim);
        let Some(media_type) = segments.next() else {
            continue;
        };
        if media_type.is_empty() {
            continue;
        }
        let mut q: f64 = 1.0;
        let mut valid = true;
        for param in segments {
            if let Some((k, v)) = param.split_once('=') {
                if k.trim().eq_ignore_ascii_case("q") {
                    match v.trim().parse::<f64>() {
                        Ok(parsed) if (0.0..=1.0).contains(&parsed) => q = parsed,
                        _ => {
                            valid = false;
                            break;
                        }
                    }
                }
            }
        }
        if !valid {
            continue;
        }
        let mt = media_type.to_ascii_lowercase();
        match mt.as_str() {
            "text/markdown" => md_q = md_q.max(q),
            "text/html" => html_q = html_q.max(q),
            "text/*" => text_q = text_q.max(q),
            "*/*" => any_q = any_q.max(q),
            _ => {}
        }
    }

    if md_q <= 0.0 {
        return false;
    }
    if html_q < 0.0 {
        html_q = text_q;
    }
    if html_q < 0.0 {
        html_q = any_q;
    }
    md_q >= html_q
}

/// Converts a rendered HTML fragment into clean Markdown.
pub fn html_to_markdown(html: &str) -> Result<String, Error> {
    let mut md = htmd::convert(html).map_err(|e| Error::new(format!("convert markdown: {e}")))?;
    let trimmed = md.trim();
    if trimmed.len() != md.len() {
        md = trimmed.to_string();
    }
    if !md.is_empty() && !md.ends_with('\n') {
        md.push('\n');
    }
    Ok(md)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn accept_negotiation_matches_rfc() {
        assert!(accepts_markdown("text/markdown"));
        assert!(accepts_markdown("text/markdown, text/html;q=0.9"));
        assert!(accepts_markdown("text/markdown;q=0.8, text/html;q=0.8"));
        assert!(!accepts_markdown("text/html, text/markdown;q=0.5"));
        assert!(!accepts_markdown("text/html, */*;q=0.8"));
        assert!(!accepts_markdown("text/markdown;q=0"));
        assert!(!accepts_markdown(""));
    }

    #[test]
    fn converts_svelte_html_to_markdown() {
        let md = html_to_markdown("<main><h1>Hello Rust</h1><p>Fast <strong>SSR</strong></p></main>").unwrap();
        assert!(md.contains("Hello Rust"));
        assert!(md.contains("**SSR**"));
    }
}
