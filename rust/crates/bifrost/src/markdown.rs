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
        let path = req.uri().path();
        if path.len() > 3
            && path.as_bytes()[path.len() - 3..].eq_ignore_ascii_case(b".md")
            && !self.is_non_server_exact(path)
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
        if stripped.is_empty() { "/" } else { stripped }
    } else {
        pattern
    };
    if pat == "/" {
        return path == "/";
    }
    let mut pat_iter = pat.trim_matches('/').split('/');
    let mut path_iter = path.trim_matches('/').split('/');
    loop {
        match (pat_iter.next(), path_iter.next()) {
            (Some(seg), actual) if seg.starts_with("{*") || seg.ends_with("...}") => {
                return actual.is_some();
            }
            (Some(seg), Some(actual)) => {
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
            (None, None) => return true,
            _ => return false,
        }
    }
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
            if let Some((k, v)) = param.split_once('=')
                && k.trim().eq_ignore_ascii_case("q")
            {
                match v.trim().parse::<f64>() {
                    Ok(parsed) if (0.0..=1.0).contains(&parsed) => q = parsed,
                    _ => {
                        valid = false;
                        break;
                    }
                }
            }
        }
        if !valid {
            continue;
        }
        if media_type.eq_ignore_ascii_case("text/markdown") {
            md_q = md_q.max(q);
        } else if media_type.eq_ignore_ascii_case("text/html") {
            html_q = html_q.max(q);
        } else if media_type.eq_ignore_ascii_case("text/*") {
            text_q = text_q.max(q);
        } else if media_type == "*/*" {
            any_q = any_q.max(q);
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

/// Converts a rendered HTML fragment into clean SEO/LLM-friendly Markdown
/// using a lightweight single-pass pure-Rust streaming converter (no DOM / html5ever).
#[cfg(feature = "markdown")]
pub fn html_to_markdown(html: &str) -> Result<String, Error> {
    Ok(convert_html_to_markdown(html))
}

/// Fallback when compiled without the `markdown` feature.
#[cfg(not(feature = "markdown"))]
pub fn html_to_markdown(_html: &str) -> Result<String, Error> {
    Err(Error::new(
        "markdown conversion requires the `bifrost/markdown` feature",
    ))
}

#[cfg(feature = "markdown")]
#[derive(Clone, Copy)]
enum ListKind {
    Unordered,
    Ordered(usize),
}

#[cfg(feature = "markdown")]
struct LinkState {
    href: String,
    start_len: usize,
}

#[cfg(feature = "markdown")]
struct TableState {
    rows: Vec<Vec<String>>,
    cur_row: Vec<String>,
    cur_cell: String,
    in_cell: bool,
}

#[cfg(feature = "markdown")]
fn convert_html_to_markdown(html: &str) -> String {
    let bytes = html.as_bytes();
    let len = bytes.len();
    let mut i = 0;

    let mut out = String::with_capacity(html.len() / 2 + 64);
    let mut skip_tag: Option<&'static str> = None;
    let mut skip_depth: usize = 0;
    let mut in_pre = false;
    let mut pre_lang = String::new();
    let mut in_inline_code = false;
    let mut blockquote_depth: usize = 0;
    let mut lists: Vec<ListKind> = Vec::new();
    let mut link_stack: Vec<LinkState> = Vec::new();
    let mut table: Option<TableState> = None;

    while i < len {
        if bytes[i] == b'<' {
            // HTML comment: <!-- ... -->
            if html[i..].starts_with("<!--") {
                if let Some(end) = html[i + 4..].find("-->") {
                    i = i + 4 + end + 3;
                } else {
                    break;
                }
                continue;
            }
            // Doctype or processing instruction
            if html[i..].starts_with("<!") || html[i..].starts_with("<?") {
                if let Some(end) = html[i + 2..].find('>') {
                    i = i + 2 + end + 1;
                } else {
                    break;
                }
                continue;
            }

            let Some(tag_end_rel) = find_tag_end(&bytes[i..]) else {
                // Unclosed '<', treat as literal text
                push_text(&mut out, &mut table, "<", in_pre, in_inline_code, blockquote_depth);
                i += 1;
                continue;
            };
            let raw_tag = &html[i + 1..i + tag_end_rel];
            i += tag_end_rel + 1;

            let trimmed = raw_tag.trim();
            if trimmed.is_empty() {
                continue;
            }
            let is_closing = trimmed.starts_with('/');
            let inner = if is_closing {
                trimmed[1..].trim_start()
            } else {
                trimmed
            };
            let is_self_closing = !is_closing && inner.ends_with('/');
            let inner = if is_self_closing {
                inner[..inner.len() - 1].trim_end()
            } else {
                inner
            };

            let name_end = inner
                .find(|c: char| c.is_ascii_whitespace() || c == '/')
                .unwrap_or(inner.len());
            let tag_name = inner[..name_end].to_ascii_lowercase();
            let attrs = &inner[name_end..];

            if let Some(sk) = skip_tag {
                if tag_name == sk {
                    if is_closing {
                        skip_depth = skip_depth.saturating_sub(1);
                        if skip_depth == 0 {
                            skip_tag = None;
                        }
                    } else if !is_self_closing {
                        skip_depth += 1;
                    }
                }
                continue;
            }

            if !is_closing
                && !is_self_closing
                && let Some(sk) = match tag_name.as_str() {
                    "script" => Some("script"),
                    "style" => Some("style"),
                    "noscript" => Some("noscript"),
                    "template" => Some("template"),
                    "svg" => Some("svg"),
                    "head" => Some("head"),
                    _ => None,
                }
            {
                skip_tag = Some(sk);
                skip_depth = 1;
                continue;
            }

            // Table handling
            if tag_name == "table" {
                if !is_closing {
                    ensure_blank_line(&mut out, blockquote_depth);
                    table = Some(TableState {
                        rows: Vec::new(),
                        cur_row: Vec::new(),
                        cur_cell: String::new(),
                        in_cell: false,
                    });
                } else if let Some(mut t) = table.take() {
                    if t.in_cell {
                        t.cur_row.push(clean_cell(&t.cur_cell));
                    }
                    if !t.cur_row.is_empty() {
                        t.rows.push(t.cur_row);
                    }
                    emit_markdown_table(&mut out, &t.rows, blockquote_depth);
                    ensure_blank_line(&mut out, blockquote_depth);
                }
                continue;
            }
            if let Some(ref mut t) = table {
                match tag_name.as_str() {
                    "tr" => {
                        if !is_closing {
                            t.cur_row.clear();
                        } else {
                            if t.in_cell {
                                t.cur_row.push(clean_cell(&t.cur_cell));
                                t.cur_cell.clear();
                                t.in_cell = false;
                            }
                            if !t.cur_row.is_empty() {
                                t.rows.push(std::mem::take(&mut t.cur_row));
                            }
                        }
                        continue;
                    }
                    "th" | "td" => {
                        if !is_closing {
                            if t.in_cell {
                                t.cur_row.push(clean_cell(&t.cur_cell));
                                t.cur_cell.clear();
                            }
                            t.in_cell = true;
                        } else if t.in_cell {
                            t.cur_row.push(clean_cell(&t.cur_cell));
                            t.cur_cell.clear();
                            t.in_cell = false;
                        }
                        continue;
                    }
                    "thead" | "tbody" | "tfoot" | "colgroup" | "col" => continue,
                    _ => {}
                }
            }

            match tag_name.as_str() {
                "h1" | "h2" | "h3" | "h4" | "h5" | "h6" => {
                    let level = (tag_name.as_bytes()[1] - b'0') as usize;
                    if !is_closing {
                        ensure_blank_line(&mut out, blockquote_depth);
                        for _ in 0..level {
                            out.push('#');
                        }
                        out.push(' ');
                    } else {
                        trim_trailing_spaces(&mut out);
                        ensure_blank_line(&mut out, blockquote_depth);
                    }
                }
                "p" => {
                    if !is_closing {
                        ensure_blank_line(&mut out, blockquote_depth);
                    } else {
                        trim_trailing_spaces(&mut out);
                        ensure_blank_line(&mut out, blockquote_depth);
                    }
                }
                "div" | "section" | "article" | "main" | "header" | "footer" | "nav" | "aside"
                | "figure" | "figcaption" => {
                    if !out.is_empty() && !out.ends_with('\n') {
                        trim_trailing_spaces(&mut out);
                        out.push('\n');
                        push_blockquote_prefix(&mut out, blockquote_depth);
                    }
                }
                "br" => {
                    if let Some(ref mut t) = table {
                        if t.in_cell {
                            t.cur_cell.push(' ');
                        }
                    } else {
                        trim_trailing_spaces(&mut out);
                        out.push('\n');
                        push_blockquote_prefix(&mut out, blockquote_depth);
                    }
                }
                "hr" => {
                    ensure_blank_line(&mut out, blockquote_depth);
                    out.push_str("---");
                    ensure_blank_line(&mut out, blockquote_depth);
                }
                "strong" | "b" => {
                    push_raw(&mut out, &mut table, "**");
                }
                "em" | "i" => {
                    push_raw(&mut out, &mut table, "*");
                }
                "s" | "del" | "strike" => {
                    push_raw(&mut out, &mut table, "~~");
                }
                "pre" => {
                    if !is_closing {
                        in_pre = true;
                        pre_lang.clear();
                        ensure_blank_line(&mut out, blockquote_depth);
                        out.push_str("```");
                        if let Some(lang) = extract_code_lang(attrs) {
                            pre_lang = lang;
                            out.push_str(&pre_lang);
                        }
                        out.push('\n');
                    } else {
                        if !out.ends_with('\n') {
                            out.push('\n');
                        }
                        out.push_str("```");
                        in_pre = false;
                        pre_lang.clear();
                        ensure_blank_line(&mut out, blockquote_depth);
                    }
                }
                "code" => {
                    if in_pre {
                        if !is_closing && pre_lang.is_empty()
                            && let Some(lang) = extract_code_lang(attrs)
                            && out.ends_with("```\n")
                        {
                            out.pop(); // remove '\n'
                            out.push_str(&lang);
                            out.push('\n');
                            pre_lang = lang;
                        }
                    } else if !is_closing {
                        in_inline_code = true;
                        push_raw(&mut out, &mut table, "`");
                    } else {
                        in_inline_code = false;
                        push_raw(&mut out, &mut table, "`");
                    }
                }
                "blockquote" => {
                    if !is_closing {
                        ensure_blank_line(&mut out, blockquote_depth);
                        blockquote_depth += 1;
                        push_blockquote_prefix(&mut out, blockquote_depth);
                    } else {
                        blockquote_depth = blockquote_depth.saturating_sub(1);
                        trim_trailing_spaces(&mut out);
                        ensure_blank_line(&mut out, blockquote_depth);
                    }
                }
                "ul" => {
                    if !is_closing {
                        if lists.is_empty() {
                            ensure_blank_line(&mut out, blockquote_depth);
                        } else if !out.ends_with('\n') {
                            out.push('\n');
                        }
                        lists.push(ListKind::Unordered);
                    } else {
                        lists.pop();
                        if lists.is_empty() {
                            ensure_blank_line(&mut out, blockquote_depth);
                        }
                    }
                }
                "ol" => {
                    if !is_closing {
                        if lists.is_empty() {
                            ensure_blank_line(&mut out, blockquote_depth);
                        } else if !out.ends_with('\n') {
                            out.push('\n');
                        }
                        lists.push(ListKind::Ordered(1));
                    } else {
                        lists.pop();
                        if lists.is_empty() {
                            ensure_blank_line(&mut out, blockquote_depth);
                        }
                    }
                }
                "li" => {
                    if !is_closing {
                        if !out.is_empty() && !out.ends_with('\n') {
                            trim_trailing_spaces(&mut out);
                            out.push('\n');
                        }
                        push_blockquote_prefix(&mut out, blockquote_depth);
                        let indent = lists.len().saturating_sub(1) * 2;
                        for _ in 0..indent {
                            out.push(' ');
                        }
                        match lists.last_mut() {
                            Some(ListKind::Ordered(n)) => {
                                out.push_str(&format!("{n}. "));
                                *n += 1;
                            }
                            _ => {
                                out.push_str("- ");
                            }
                        }
                    } else {
                        trim_trailing_spaces(&mut out);
                        if !out.ends_with('\n') {
                            out.push('\n');
                        }
                    }
                }
                "a" => {
                    if !is_closing {
                        let href = get_attr(attrs, "href").unwrap_or_default();
                        let start_len = match table {
                            Some(ref t) if t.in_cell => t.cur_cell.len(),
                            _ => out.len(),
                        };
                        push_raw(&mut out, &mut table, "[");
                        link_stack.push(LinkState { href, start_len });
                    } else if let Some(link) = link_stack.pop() {
                        let target = match table {
                            Some(ref mut t) if t.in_cell => &mut t.cur_cell,
                            _ => &mut out,
                        };
                        // Trim trailing space inside [...]
                        while target.ends_with(' ') && target.len() > link.start_len + 1 {
                            target.pop();
                        }
                        if link.href.is_empty() {
                            // Remove the opening '[' we inserted if there's no href
                            if link.start_len < target.len()
                                && target.as_bytes()[link.start_len] == b'['
                            {
                                target.remove(link.start_len);
                            }
                        } else {
                            target.push_str("](");
                            target.push_str(&link.href);
                            target.push(')');
                        }
                    }
                }
                "img" => {
                    let src = get_attr(attrs, "src").unwrap_or_default();
                    let alt = get_attr(attrs, "alt").unwrap_or_default();
                    if !src.is_empty() {
                        let md_img = format!("![{alt}]({src})");
                        push_raw(&mut out, &mut table, &md_img);
                    }
                }
                _ => {}
            }
        } else {
            let start = i;
            while i < len && bytes[i] != b'<' {
                i += 1;
            }
            if skip_tag.is_none() {
                let text = &html[start..i];
                push_text(
                    &mut out,
                    &mut table,
                    text,
                    in_pre,
                    in_inline_code,
                    blockquote_depth,
                );
            }
        }
    }

    normalize_markdown_output(&out)
}

#[cfg(feature = "markdown")]
fn find_tag_end(bytes: &[u8]) -> Option<usize> {
    let mut quote: u8 = 0;
    let mut j = 1;
    while j < bytes.len() {
        let b = bytes[j];
        if quote != 0 {
            if b == quote {
                quote = 0;
            }
        } else if b == b'"' || b == b'\'' {
            quote = b;
        } else if b == b'>' {
            return Some(j);
        }
        j += 1;
    }
    None
}

#[cfg(feature = "markdown")]
fn get_attr(attrs: &str, name: &str) -> Option<String> {
    let bytes = attrs.as_bytes();
    let len = bytes.len();
    let mut i = 0;
    while i < len {
        while i < len && bytes[i].is_ascii_whitespace() {
            i += 1;
        }
        let key_start = i;
        while i < len && !bytes[i].is_ascii_whitespace() && bytes[i] != b'=' {
            i += 1;
        }
        let key = &attrs[key_start..i];
        while i < len && bytes[i].is_ascii_whitespace() {
            i += 1;
        }
        let val = if i < len && bytes[i] == b'=' {
            i += 1;
            while i < len && bytes[i].is_ascii_whitespace() {
                i += 1;
            }
            if i < len && (bytes[i] == b'"' || bytes[i] == b'\'') {
                let q = bytes[i];
                i += 1;
                let vstart = i;
                while i < len && bytes[i] != q {
                    i += 1;
                }
                let v = &attrs[vstart..i];
                if i < len {
                    i += 1;
                }
                v
            } else {
                let vstart = i;
                while i < len && !bytes[i].is_ascii_whitespace() {
                    i += 1;
                }
                &attrs[vstart..i]
            }
        } else {
            ""
        };
        if key.eq_ignore_ascii_case(name) {
            return Some(decode_entities(val));
        }
    }
    None
}

#[cfg(feature = "markdown")]
fn extract_code_lang(attrs: &str) -> Option<String> {
    let class = get_attr(attrs, "class")?;
    for token in class.split_whitespace() {
        if let Some(lang) = token
            .strip_prefix("language-")
            .or_else(|| token.strip_prefix("lang-"))
            && !lang.is_empty()
        {
            return Some(lang.to_string());
        }
    }
    None
}

#[cfg(feature = "markdown")]
fn push_raw(out: &mut String, table: &mut Option<TableState>, s: &str) {
    if let Some(t) = table.as_mut()
        && t.in_cell
    {
        t.cur_cell.push_str(s);
        return;
    }
    out.push_str(s);
}

#[cfg(feature = "markdown")]
fn push_text(
    out: &mut String,
    table: &mut Option<TableState>,
    raw: &str,
    in_pre: bool,
    in_inline_code: bool,
    blockquote_depth: usize,
) {
    let decoded = decode_entities(raw);
    if let Some(t) = table.as_mut() {
        if t.in_cell {
            append_collapsed(&mut t.cur_cell, &decoded);
        }
        return;
    }
    if in_pre {
        if blockquote_depth == 0 {
            out.push_str(&decoded);
        } else {
            for (idx, line) in decoded.split('\n').enumerate() {
                if idx > 0 {
                    out.push('\n');
                    push_blockquote_prefix(out, blockquote_depth);
                }
                out.push_str(line);
            }
        }
        return;
    }
    if in_inline_code {
        out.push_str(&decoded);
        return;
    }
    append_collapsed(out, &decoded);
}

#[cfg(feature = "markdown")]
fn append_collapsed(dst: &mut String, text: &str) {
    let mut prev_ws = dst.is_empty()
        || dst.ends_with(' ')
        || dst.ends_with('\n')
        || dst.ends_with('[')
        || dst.ends_with("> ");
    for ch in text.chars() {
        if ch.is_whitespace() {
            if !prev_ws {
                dst.push(' ');
                prev_ws = true;
            }
        } else {
            dst.push(ch);
            prev_ws = false;
        }
    }
}

#[cfg(feature = "markdown")]
fn trim_trailing_spaces(out: &mut String) {
    while out.ends_with(' ') {
        out.pop();
    }
}

#[cfg(feature = "markdown")]
fn push_blockquote_prefix(out: &mut String, depth: usize) {
    for _ in 0..depth {
        out.push_str("> ");
    }
}

#[cfg(feature = "markdown")]
fn ensure_blank_line(out: &mut String, blockquote_depth: usize) {
    trim_trailing_spaces(out);
    if out.is_empty() {
        return;
    }
    if out.ends_with("\n\n") {
        if blockquote_depth > 0 {
            push_blockquote_prefix(out, blockquote_depth);
        }
        return;
    }
    if out.ends_with('\n') {
        out.push('\n');
    } else {
        out.push_str("\n\n");
    }
    push_blockquote_prefix(out, blockquote_depth);
}

#[cfg(feature = "markdown")]
fn clean_cell(s: &str) -> String {
    s.trim().replace('|', "\\|")
}

#[cfg(feature = "markdown")]
fn emit_markdown_table(out: &mut String, rows: &[Vec<String>], blockquote_depth: usize) {
    if rows.is_empty() {
        return;
    }
    let cols = rows.iter().map(Vec::len).max().unwrap_or(0);
    if cols == 0 {
        return;
    }
    for (ridx, row) in rows.iter().enumerate() {
        if ridx > 0 {
            push_blockquote_prefix(out, blockquote_depth);
        }
        out.push('|');
        for c in 0..cols {
            out.push(' ');
            if let Some(cell) = row.get(c) {
                out.push_str(cell);
            }
            out.push_str(" |");
        }
        out.push('\n');
        if ridx == 0 {
            push_blockquote_prefix(out, blockquote_depth);
            out.push('|');
            for _ in 0..cols {
                out.push_str(" --- |");
            }
            out.push('\n');
        }
    }
}

#[cfg(feature = "markdown")]
fn decode_entities(s: &str) -> String {
    if !s.contains('&') {
        return s.to_string();
    }
    let mut out = String::with_capacity(s.len());
    let mut rest = s;
    while let Some(amp) = rest.find('&') {
        out.push_str(&rest[..amp]);
        rest = &rest[amp + 1..];
        let Some(semi) = rest.find(';') else {
            out.push('&');
            continue;
        };
        if semi > 12 {
            out.push('&');
            continue;
        }
        let ent = &rest[..semi];
        let decoded = match ent {
            "amp" => Some("&".to_string()),
            "lt" => Some("<".to_string()),
            "gt" => Some(">".to_string()),
            "quot" => Some("\"".to_string()),
            "apos" | "#39" | "#x27" | "#X27" => Some("'".to_string()),
            "nbsp" => Some(" ".to_string()),
            "mdash" => Some("\u{2014}".to_string()),
            "ndash" => Some("\u{2013}".to_string()),
            "hellip" => Some("\u{2026}".to_string()),
            "copy" => Some("\u{00A9}".to_string()),
            "reg" => Some("\u{00AE}".to_string()),
            "trade" => Some("\u{2122}".to_string()),
            "laquo" => Some("\u{00AB}".to_string()),
            "raquo" => Some("\u{00BB}".to_string()),
            _ if ent.starts_with("#x") || ent.starts_with("#X") => u32::from_str_radix(&ent[2..], 16)
                .ok()
                .and_then(char::from_u32)
                .map(|c| c.to_string()),
            _ if ent.starts_with('#') => ent[1..]
                .parse::<u32>()
                .ok()
                .and_then(char::from_u32)
                .map(|c| c.to_string()),
            _ => None,
        };
        if let Some(d) = decoded {
            out.push_str(&d);
            rest = &rest[semi + 1..];
        } else {
            out.push('&');
        }
    }
    out.push_str(rest);
    out
}

#[cfg(feature = "markdown")]
fn normalize_markdown_output(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    let mut blank_run = 0usize;
    for line in raw.lines() {
        let trimmed_end = line.trim_end();
        if trimmed_end.is_empty() {
            if !out.is_empty() {
                blank_run += 1;
            }
            continue;
        }
        if blank_run > 0 {
            out.push('\n');
            blank_run = 0;
        }
        out.push_str(trimmed_end);
        out.push('\n');
    }
    out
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

    #[cfg(feature = "markdown")]
    #[test]
    fn converts_svelte_html_to_markdown() {
        let md =
            html_to_markdown("<main><!--[--><h1>Hello Rust</h1><p>Fast <strong>SSR</strong> &amp; <em>SEO</em></p><!--]--></main>")
                .unwrap();
        assert!(md.contains("# Hello Rust"));
        assert!(md.contains("Fast **SSR** & *SEO*"));
        assert!(!md.contains("<!--"));
    }

    #[cfg(feature = "markdown")]
    #[test]
    fn converts_links_lists_code_tables_and_strips_scripts() {
        let html = r#"
        <script>alert("x")</script>
        <style>.a { color: red; }</style>
        <article>
          <h2>Guide</h2>
          <p>Read <a href="https://bifrost.dev">the docs</a> and check <code>bifrost build</code>.</p>
          <ul>
            <li>Fast</li>
            <li>Small<ul><li>2MB</li></ul></li>
          </ul>
          <ol><li>One</li><li>Two</li></ol>
          <pre><code class="language-rust">fn main() { println!("&lt;hi&gt;"); }</code></pre>
          <blockquote><p>Quoted text</p></blockquote>
          <table><thead><tr><th>Name</th><th>Size</th></tr></thead><tbody><tr><td>Rust</td><td>2MB</td></tr></tbody></table>
          <img src="/logo.png" alt="Bifrost" />
        </article>
        "#;
        let md = html_to_markdown(html).unwrap();
        assert!(!md.contains("alert"));
        assert!(!md.contains("color: red"));
        assert!(md.contains("## Guide"));
        assert!(md.contains("[the docs](https://bifrost.dev)"));
        assert!(md.contains("`bifrost build`"));
        assert!(md.contains("- Fast"));
        assert!(md.contains("  - 2MB"));
        assert!(md.contains("1. One"));
        assert!(md.contains("2. Two"));
        assert!(md.contains("```rust\nfn main() { println!(\"<hi>\"); }\n```"));
        assert!(md.contains("> Quoted text"));
        assert!(md.contains("| Name | Size |\n| --- | --- |\n| Rust | 2MB |"));
        assert!(md.contains("![Bifrost](/logo.png)"));
    }
}
