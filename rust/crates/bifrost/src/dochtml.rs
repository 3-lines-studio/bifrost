use crate::error::Error;
use crate::protocol::{AssetSet, DocumentAttributes};
use bytes::{BufMut, Bytes, BytesMut};
use std::borrow::Cow;

pub const ASSET_PREFIX: &str = "/_bifrost/";
pub const DEV_PREFIX: &str = "/_bifrost/dev/";
const DEFAULT_OPEN: &str = r#"<!doctype html><html lang="en"><head><meta charset="utf-8"><meta name="viewport" content="width=device-width,initial-scale=1">"#;

/// Per-request root HTML document metadata (`<html lang class dir>` and CSP nonce).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Document {
    pub lang: String,
    pub class: String,
    pub dir: String,
    pub nonce: String,
}

impl Document {
    pub fn normalize(mut self) -> Result<DocumentAttributes, Error> {
        if self.lang.is_empty() {
            self.lang = "en".to_string();
        }
        if !valid_lang_tag(&self.lang) {
            return Err(Error::new("invalid document language"));
        }
        if !self.dir.is_empty() && !matches!(self.dir.as_str(), "ltr" | "rtl" | "auto") {
            return Err(Error::new("document direction must be ltr, rtl, or auto"));
        }
        if self.class.len() > 1024 {
            return Err(Error::new("document class exceeds 1024 bytes"));
        }
        if self
            .class
            .chars()
            .any(|c| c.is_control() && !matches!(c, '\t' | '\n' | '\r'))
        {
            return Err(Error::new("document class contains a control character"));
        }
        let class = self.class.split_whitespace().collect::<Vec<_>>().join(" ");
        if !self.nonce.is_empty() {
            validate_nonce(&self.nonce)?;
        }
        Ok(DocumentAttributes {
            lang: self.lang,
            class,
            dir: self.dir,
            nonce: self.nonce,
        })
    }
}

fn valid_lang_tag(value: &str) -> bool {
    if value.is_empty() || value.len() > 64 || value.trim() != value {
        return false;
    }
    for (idx, part) in value.split('-').enumerate() {
        if part.is_empty() || part.len() > 8 {
            return false;
        }
        for (offset, ch) in part.chars().enumerate() {
            let letter = ch.is_ascii_alphabetic();
            let digit = ch.is_ascii_digit();
            if !letter && (!digit || (idx == 0 && offset == 0)) {
                return false;
            }
        }
    }
    true
}

fn validate_nonce(value: &str) -> Result<(), Error> {
    if value.len() > 256 {
        return Err(Error::new("document nonce exceeds 256 bytes"));
    }
    for b in value.bytes() {
        if b <= 0x20 || b >= 0x7f || matches!(b, b'"' | b'\'' | b'<' | b'>') {
            return Err(Error::new("document nonce contains an invalid character"));
        }
    }
    Ok(())
}

/// Immutable HTML document shell for one built view.
#[derive(Clone)]
pub struct Shell {
    navigation_build: Option<String>,
    after_head: String,
    entry_url: String,
    suffix_before: String,
    suffix_after: String,
}

impl Shell {
    pub fn new(assets: &AssetSet, asset_base: &str) -> Result<Self, Error> {
        Self::new_for_framework(assets, asset_base, "svelte")
    }

    pub fn new_for_framework(
        assets: &AssetSet,
        asset_base: &str,
        framework: &str,
    ) -> Result<Self, Error> {
        if assets.entry.path.is_empty() {
            return Err(Error::new("missing client entry"));
        }
        let mut after = String::with_capacity(512);
        for style in &assets.styles {
            after.push_str(r#"<link rel="stylesheet" href=""#);
            push_escaped(&mut after, &asset_url(&style.path, asset_base));
            after.push_str(r#"">"#);
        }
        for imp in &assets.imports {
            after.push_str(r#"<link rel="modulepreload" fetchpriority="low" href=""#);
            push_escaped(&mut after, &asset_url(&imp.path, asset_base));
            after.push_str(r#"">"#);
        }
        let entry_url = asset_url(&assets.entry.path, asset_base);
        if entry_url.starts_with(DEV_PREFIX) {
            if framework == "react" {
                after.push_str(r#"<script type="module">import RefreshRuntime from ""#);
                after.push_str(DEV_PREFIX);
                after.push_str(r#"@react-refresh";RefreshRuntime.injectIntoGlobalHook(window);window.$RefreshReg$=()=>{};window.$RefreshSig$=()=>type=>type;window.__vite_plugin_react_preamble_installed__=true;</script>"#);
            }
            after.push_str(r#"<script type="module" src=""#);
            push_escaped(&mut after, &format!("{DEV_PREFIX}@vite/client"));
            after.push_str(r#""></script>"#);
        }
        let mut escaped_entry = String::with_capacity(entry_url.len());
        push_escaped(&mut escaped_entry, &entry_url);

        after.push_str(r#"<link rel="modulepreload" fetchpriority="low" href=""#);
        after.push_str(&escaped_entry);
        after.push_str(r#""></head><body><div id="app">"#);

        Ok(Self {
            navigation_build: None,
            after_head: after,
            entry_url: escaped_entry.clone(),
            suffix_before: String::from(
                r#"</div><script id="__BIFROST_PROPS__" type="application/json">"#,
            ),
            suffix_after: format!(
                r#"</script><script type="module" src="{escaped_entry}"></script></body></html>"#
            ),
        })
    }

    pub fn with_navigation(mut self, build_id: impl Into<String>) -> Self {
        let raw = build_id.into();
        let mut esc = String::with_capacity(raw.len());
        push_escaped(&mut esc, &raw);
        self.navigation_build = Some(esc);
        self
    }

    pub fn render_preamble(&self, head: &[u8], doc: &DocumentAttributes) -> Bytes {
        let open_owned;
        let open = if (doc.lang.is_empty() || doc.lang == "en")
            && doc.class.is_empty()
            && doc.dir.is_empty()
        {
            DEFAULT_OPEN
        } else {
            open_owned = open_tag(doc);
            open_owned.as_str()
        };

        let after_owned;
        let after = if !doc.nonce.is_empty() && self.after_head.contains("<script") {
            let mut esc = String::with_capacity(doc.nonce.len());
            push_escaped(&mut esc, &doc.nonce);
            after_owned = self
                .after_head
                .replace("<script", &format!(r#"<script nonce="{esc}""#));
            after_owned.as_str()
        } else {
            self.after_head.as_str()
        };

        let mut buf = BytesMut::with_capacity(open.len() + head.len() + after.len() + 160);
        buf.put_slice(open.as_bytes());
        if let Some(ref esc_build) = self.navigation_build {
            buf.put_slice(b"<meta name=\"bifrost-build\" content=\"");
            buf.put_slice(esc_build.as_bytes());
            buf.put_slice(b"\" data-document-class=\"");
            if !doc.class.is_empty() {
                let mut esc_class = String::with_capacity(doc.class.len());
                push_escaped(&mut esc_class, &doc.class);
                buf.put_slice(esc_class.as_bytes());
            }
            buf.put_slice(b"\"><meta name=\"bifrost-head-start\">");
        }
        buf.put_slice(head);
        if self.navigation_build.is_some() {
            buf.put_slice(b"<meta name=\"bifrost-head-end\">");
        }
        buf.put_slice(after.as_bytes());
        buf.freeze()
    }

    pub fn render_suffix(&self, safe_props: &[u8], doc: &DocumentAttributes) -> Bytes {
        let mut buf = BytesMut::with_capacity(
            self.suffix_before.len() + safe_props.len() + self.suffix_after.len() + 64,
        );
        if doc.nonce.is_empty() {
            buf.put_slice(self.suffix_before.as_bytes());
            buf.put_slice(safe_props);
            buf.put_slice(self.suffix_after.as_bytes());
        } else {
            let mut esc = String::with_capacity(doc.nonce.len());
            push_escaped(&mut esc, &doc.nonce);
            buf.put_slice(b"</div><script nonce=\"");
            buf.put_slice(esc.as_bytes());
            buf.put_slice(b"\" id=\"__BIFROST_PROPS__\" type=\"application/json\">");
            buf.put_slice(safe_props);
            buf.put_slice(b"</script><script nonce=\"");
            buf.put_slice(esc.as_bytes());
            buf.put_slice(b"\" type=\"module\" src=\"");
            buf.put_slice(self.entry_url.as_bytes());
            buf.put_slice(b"\"></script></body></html>");
        }
        buf.freeze()
    }

    pub fn render_buffered(
        &self,
        head: &[u8],
        body: &[u8],
        safe_props: &[u8],
        doc: &DocumentAttributes,
    ) -> Bytes {
        let open_owned;
        let open = if (doc.lang.is_empty() || doc.lang == "en")
            && doc.class.is_empty()
            && doc.dir.is_empty()
        {
            DEFAULT_OPEN
        } else {
            open_owned = open_tag(doc);
            open_owned.as_str()
        };

        let after_owned;
        let after = if !doc.nonce.is_empty() && self.after_head.contains("<script") {
            let mut esc = String::with_capacity(doc.nonce.len());
            push_escaped(&mut esc, &doc.nonce);
            after_owned = self
                .after_head
                .replace("<script", &format!(r#"<script nonce="{esc}""#));
            after_owned.as_str()
        } else {
            self.after_head.as_str()
        };

        let total = open.len()
            + head.len()
            + after.len()
            + body.len()
            + self.suffix_before.len()
            + safe_props.len()
            + self.suffix_after.len()
            + 192;
        let mut buf = BytesMut::with_capacity(total);
        buf.put_slice(open.as_bytes());
        if let Some(ref esc_build) = self.navigation_build {
            buf.put_slice(b"<meta name=\"bifrost-build\" content=\"");
            buf.put_slice(esc_build.as_bytes());
            buf.put_slice(b"\" data-document-class=\"");
            if !doc.class.is_empty() {
                let mut esc_class = String::with_capacity(doc.class.len());
                push_escaped(&mut esc_class, &doc.class);
                buf.put_slice(esc_class.as_bytes());
            }
            buf.put_slice(b"\"><meta name=\"bifrost-head-start\">");
        }
        buf.put_slice(head);
        if self.navigation_build.is_some() {
            buf.put_slice(b"<meta name=\"bifrost-head-end\">");
        }
        buf.put_slice(after.as_bytes());
        buf.put_slice(body);
        if doc.nonce.is_empty() {
            buf.put_slice(self.suffix_before.as_bytes());
            buf.put_slice(safe_props);
            buf.put_slice(self.suffix_after.as_bytes());
        } else {
            let mut esc = String::with_capacity(doc.nonce.len());
            push_escaped(&mut esc, &doc.nonce);
            buf.put_slice(b"</div><script nonce=\"");
            buf.put_slice(esc.as_bytes());
            buf.put_slice(b"\" id=\"__BIFROST_PROPS__\" type=\"application/json\">");
            buf.put_slice(safe_props);
            buf.put_slice(b"</script><script nonce=\"");
            buf.put_slice(esc.as_bytes());
            buf.put_slice(b"\" type=\"module\" src=\"");
            buf.put_slice(self.entry_url.as_bytes());
            buf.put_slice(b"\"></script></body></html>");
        }
        buf.freeze()
    }

    pub fn client_document(&self) -> Bytes {
        let doc = DocumentAttributes {
            lang: "en".into(),
            ..Default::default()
        };
        self.render_buffered(&[], &[], b"{}", &doc)
    }
}

fn open_tag(doc: &DocumentAttributes) -> String {
    let lang = if doc.lang.is_empty() { "en" } else { &doc.lang };
    let mut s = String::with_capacity(140);
    s.push_str(r#"<!doctype html><html lang=""#);
    push_escaped(&mut s, lang);
    s.push('"');
    if !doc.class.is_empty() {
        s.push_str(r#" class=""#);
        push_escaped(&mut s, &doc.class);
        s.push('"');
    }
    if !doc.dir.is_empty() {
        s.push_str(r#" dir=""#);
        push_escaped(&mut s, &doc.dir);
        s.push('"');
    }
    s.push_str(
        r#"><head><meta charset="utf-8"><meta name="viewport" content="width=device-width,initial-scale=1">"#,
    );
    s
}

pub fn asset_url(path: &str, base: &str) -> String {
    if path.starts_with('/') || path.starts_with("http://") || path.starts_with("https://") {
        path.to_string()
    } else if !base.is_empty() {
        format!("{base}{ASSET_PREFIX}{path}")
    } else {
        format!("{ASSET_PREFIX}{path}")
    }
}

/// Validates and normalizes an optional external asset base URL (such as
/// `https://cdn.example.com`) used to prefix `/_bifrost/dist/` URLs.
pub fn normalize_asset_base(value: &str) -> Result<String, Error> {
    let trimmed = value.trim();
    if trimmed.is_empty() {
        return Ok(String::new());
    }
    if !trimmed.starts_with("https://")
        && !trimmed.starts_with("http://")
        && !trimmed.starts_with('/')
    {
        return Err(Error::new(
            "asset base must start with https://, http://, or /",
        ));
    }
    if trimmed.chars().any(|c| {
        matches!(
            c,
            ' ' | '\t' | '\r' | '\n' | '"' | '\'' | '<' | '>' | '?' | '#'
        )
    }) {
        return Err(Error::new("asset base contains an invalid character"));
    }
    Ok(trimmed.trim_end_matches('/').to_string())
}

fn push_escaped(dst: &mut String, s: &str) {
    for ch in s.chars() {
        match ch {
            '&' => dst.push_str("&amp;"),
            '<' => dst.push_str("&lt;"),
            '>' => dst.push_str("&gt;"),
            '"' => dst.push_str("&quot;"),
            '\'' => dst.push_str("&#39;"),
            _ => dst.push(ch),
        }
    }
}

/// Escapes `<`, U+2028, and U+2029 so JSON can be safely embedded inside `<script>`.
pub fn escape_script_json(raw: &[u8]) -> Cow<'_, [u8]> {
    if !raw.contains(&b'<')
        && !raw
            .windows(3)
            .any(|w| w == [0xe2, 0x80, 0xa8] || w == [0xe2, 0x80, 0xa9])
    {
        return Cow::Borrowed(raw);
    }
    let mut out = Vec::with_capacity(raw.len() + 16);
    let mut i = 0;
    while i < raw.len() {
        if raw[i] == b'<' {
            out.extend_from_slice(br"\u003c");
            i += 1;
        } else if i + 2 < raw.len() && raw[i] == 0xe2 && raw[i + 1] == 0x80 && raw[i + 2] == 0xa8 {
            out.extend_from_slice(br"\u2028");
            i += 3;
        } else if i + 2 < raw.len() && raw[i] == 0xe2 && raw[i + 1] == 0x80 && raw[i + 2] == 0xa9 {
            out.extend_from_slice(br"\u2029");
            i += 3;
        } else {
            out.push(raw[i]);
            i += 1;
        }
    }
    Cow::Owned(out)
}
