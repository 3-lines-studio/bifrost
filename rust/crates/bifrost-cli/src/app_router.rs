use crate::navigation::path_to_slash;
use crate::view::{Framework, Import, Metadata, Spec, Wrapper, js_quote};
use bifrost::protocol::{
    DescribeResult, DocumentAttributes, GenerateResult, GeneratedPage, RouteSpec, RuntimeLimits,
    make_build_spec,
};
use regex::Regex;
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, HashMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;
use std::time::UNIX_EPOCH;

#[derive(Debug, Clone)]
pub struct RouteRow {
    pub kind: String,
    pub pattern: String,
    pub source: String,
}

#[derive(Debug, Clone)]
pub struct RouteParam {
    pub name: String,
    pub value: String,
    pub segments: bool,
}

#[derive(Debug, Clone)]
pub struct AppRouter {
    pub output: PathBuf,
    pub route_params: HashMap<String, Vec<String>>,
    pub rows: Vec<RouteRow>,
    pub routes_describe: DescribeResult,
    pub static_describe: Option<DescribeResult>,
    pub static_generate: Option<GenerateResult>,
    pub static_props_ts: HashMap<String, String>,
}

#[derive(Debug, Clone, Default)]
struct RustPageMeta {
    has_loader: bool,
    loader_is_async: bool,
    loader_uses_ctx: bool,
    has_action: bool,
    has_static: bool,
    mode: String,
    cache: String,
    has_cache_fn: bool,
    typed_props_name: String,
    static_props_ts: Option<String>,
}

#[derive(Debug, Clone)]
struct RustLayoutMeta {
    path: PathBuf,
    is_async: bool,
    uses_ctx: bool,
}

#[derive(Debug, Clone, Default)]
struct RustServerMeta {
    file: Option<PathBuf>,
    has_configure: bool,
    has_configure_builder: bool,
    has_serve: bool,
    has_state: bool,
    state_is_async: bool,
}

#[derive(Debug, Clone, Default)]
struct RustCommandsMeta {
    file: Option<PathBuf>,
    is_async: bool,
}

#[derive(Debug, Clone)]
struct RustDir {
    directory: String,
    pattern: String,
    route_file: Option<PathBuf>,
    middleware: Option<PathBuf>,
    http_methods: Vec<&'static str>,
}

#[derive(Debug, Clone)]
struct AppRoute {
    directory: String,
    pattern: String,
    params: Vec<RouteParam>,
    view: String,
    framework: Framework,
    has_loader: bool,
    has_static: bool,
    mode: String,
    has_head: bool,
    error_views: Vec<PathBuf>,
    not_found_view: Option<PathBuf>,
    loading_view: Option<PathBuf>,
    not_found_page: bool,
}

#[derive(Debug, Clone)]
struct MetadataSource {
    view: PathBuf,
    generate: bool,
}

#[derive(Debug, Clone)]
struct ViewWrapper {
    path: PathBuf,
    template: bool,
}

fn re_default_export() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"(?m)^\s*export\s+default\b").unwrap())
}

fn re_head_export() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"(?m)^\s*export\s+(?:function|const|let|var)\s+Head\b").unwrap())
}

fn re_metadata_export() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"(?m)^\s*export\s+(?:const|let|var)\s+metadata\b").unwrap())
}

fn re_generate_metadata_export() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(r"(?m)^\s*export\s+(?:async\s+)?(?:function|const|let|var)\s+generateMetadata\b")
            .unwrap()
    })
}

fn re_rust_pub_load() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"(?m)^\s*pub\s+(?:async\s+)?fn\s+load\b").unwrap())
}

fn re_rust_pub_async_load() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"(?m)^\s*pub\s+async\s+fn\s+load\b").unwrap())
}

fn re_rust_pub_action() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"(?m)^\s*pub\s+async\s+fn\s+action\b").unwrap())
}

fn re_rust_load_uses_ctx() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(r"pub\s+(?:async\s+)?fn\s+load\s*\([^)]*:\s*(?:bifrost::(?:ctx::|prelude::)?)?Ctx\b").unwrap()
    })
}

fn re_rust_load_props_type() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(r"pub\s+(?:async\s+)?fn\s+load\b[^{]*->\s*(?:(?:bifrost::)?LoaderResult|Result)\s*<\s*(?:(?:bifrost::)?PageData\s*<\s*)?([A-Z][A-Za-z0-9_]*)\s*[>,]").unwrap()
    })
}

fn re_rust_derive_ts() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(r"#\[\s*derive\s*\([^)]*\b(?:bifrost::)?TS\b[^)]*\)\s*\]").unwrap()
    })
}

fn re_rust_pub_static() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"(?m)^\s*pub\s+(?:async\s+)?fn\s+static_pages\b").unwrap())
}

fn re_rust_pub_mode() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(r#"(?m)^\s*pub\s+const\s+MODE\s*:\s*&str\s*=\s*"([^"]*)""#).unwrap()
    })
}

fn re_rust_pub_cache() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(r#"(?m)^\s*pub\s+const\s+CACHE\s*:\s*&str\s*=\s*"([^"]*)""#).unwrap()
    })
}

fn re_rust_pub_cache_fn() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"(?m)^\s*pub\s+fn\s+cache\b").unwrap())
}

fn re_rust_pub_middleware() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"(?m)^\s*pub\s+(?:async\s+)?fn\s+middleware\b").unwrap())
}

fn re_rust_pub_configure() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"(?m)^\s*pub\s+fn\s+configure\b").unwrap())
}

fn re_rust_pub_configure_builder() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"(?m)^\s*pub\s+fn\s+configure_builder\b").unwrap())
}

fn re_rust_pub_serve() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"(?m)^\s*pub\s+async\s+fn\s+serve\b").unwrap())
}

fn re_rust_pub_state() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"(?m)^\s*pub\s+(?:async\s+)?fn\s+state\b").unwrap())
}

fn re_rust_pub_async_state() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"(?m)^\s*pub\s+async\s+fn\s+state\b").unwrap())
}

fn re_rust_pub_async_run() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"(?m)^\s*pub\s+async\s+fn\s+run\b").unwrap())
}

fn re_rust_pub_sync_run() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"(?m)^\s*pub\s+fn\s+run\b").unwrap())
}

fn has_rust_method(text: &str, method: &str) -> bool {
    let pattern = format!(r"(?m)^\s*pub\s+(?:async\s+)?fn\s+{method}\b");
    Regex::new(&pattern)
        .map(|re| re.is_match(text))
        .unwrap_or(false)
}

fn page_framework(name: &str, frameworks: &[Framework]) -> Option<Framework> {
    frameworks.iter().copied().find(|fw| name == fw.names().page)
}

fn not_found_framework(name: &str, frameworks: &[Framework]) -> Option<Framework> {
    frameworks
        .iter()
        .copied()
        .find(|fw| name == fw.names().not_found)
}

fn route_view_framework(name: &str, frameworks: &[Framework]) -> Option<Framework> {
    frameworks
        .iter()
        .copied()
        .find(|fw| is_route_view(name, *fw))
}

fn expected_page_names(frameworks: &[Framework]) -> String {
    frameworks
        .iter()
        .map(|fw| fw.names().page)
        .collect::<Vec<_>>()
        .join(" or ")
}

fn primary_route_framework(routes: &[AppRoute], frameworks: &[Framework]) -> Framework {
    let default_fw = frameworks.first().copied().unwrap_or(Framework::React);
    let Some(first) = routes.first().map(|r| r.framework) else {
        return default_fw;
    };
    let all_same = routes.iter().all(|r| r.framework == first);
    if all_same {
        return first;
    }
    if routes.iter().any(|r| r.framework == default_fw) {
        return default_fw;
    }
    first
}

pub fn is_rust_app_router(project_root: &Path) -> Option<PathBuf> {
    let frameworks = Framework::detect_all(project_root);
    let app_dir = project_root.join("app");
    if !app_dir.is_dir() {
        return None;
    }
    if frameworks.iter().any(|fw| app_dir.join(fw.names().page).is_file())
        || has_matching_file(&app_dir, |n| page_framework(n, &frameworks).is_some())
        || has_matching_file(&app_dir, |n| {
            matches!(n, "route.rs" | "middleware.rs" | "page.rs" | "layout.rs")
        })
    {
        return Some(app_dir);
    }
    None
}

fn has_matching_file<F: Fn(&str) -> bool>(root: &Path, pred: F) -> bool {
    fn walk<F: Fn(&str) -> bool>(dir: &Path, pred: &F) -> bool {
        let Ok(entries) = fs::read_dir(dir) else {
            return false;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            let name = entry.file_name();
            let Some(name_str) = name.to_str() else {
                continue;
            };
            if path.is_dir() {
                if name_str == ".bifrost" {
                    continue;
                }
                if walk(&path, pred) {
                    return true;
                }
            } else if pred(name_str) {
                return true;
            }
        }
        false
    }
    walk(root, &pred)
}

pub fn prepare_rust_app_router(
    project_root: &Path,
    route_root: &Path,
    render_concurrency: usize,
    render_queue: usize,
) -> Result<AppRouter, String> {
    let frameworks = Framework::detect_all(project_root);

    let mut routes = discover_routes(route_root, &frameworks)?;
    let rust_dirs = discover_rust_dirs(route_root, &frameworks)?;
    if routes.is_empty() && rust_dirs.is_empty() {
        return Err(format!(
            "bifrost: no {} or route.rs found under {}",
            expected_page_names(&frameworks),
            route_root.display()
        ));
    }
    append_not_found_routes(route_root, &frameworks, &mut routes)?;
    let primary_fw = primary_route_framework(&routes, &frameworks);

    let mut page_metas: Vec<RustPageMeta> = vec![RustPageMeta::default(); routes.len()];
    let mut page_files: Vec<Option<PathBuf>> = vec![None; routes.len()];

    for (i, route) in routes.iter_mut().enumerate() {
        if route.not_found_page {
            continue;
        }
        let dir = if route.directory == "." {
            route_root.to_path_buf()
        } else {
            route_root.join(&route.directory)
        };
        let page_rs = dir.join("page.rs");
        if !page_rs.is_file() {
            continue;
        }
        let meta = inspect_rust_page(&page_rs)?;
        if !matches!(meta.mode.as_str(), "" | "server" | "static" | "client") {
            return Err(format!(
                "bifrost: {}/page.rs has unsupported MODE {:?} (use \"server\", \"static\", or \"client\")",
                route.directory, meta.mode
            ));
        }
        if meta.has_loader && meta.has_static {
            return Err(format!(
                "bifrost: {}/page.rs exports both load and static_pages; keep one",
                route.directory
            ));
        }
        if meta.has_loader && matches!(meta.mode.as_str(), "static" | "client") {
            return Err(format!(
                "bifrost: {}/page.rs exports load with MODE {:?}",
                route.directory, meta.mode
            ));
        }
        if meta.has_static && meta.mode == "client" {
            return Err(format!(
                "bifrost: {}/page.rs exports static_pages with MODE \"client\"",
                route.directory
            ));
        }
        if meta.mode == "static" && !meta.has_static && !route.params.is_empty() {
            return Err(format!(
                "bifrost: dynamic static route {} requires static_pages in page.rs",
                route.directory
            ));
        }
        if !meta.cache.is_empty() && meta.has_cache_fn {
            return Err(format!(
                "bifrost: {}/page.rs exports both CACHE and cache(); keep one",
                route.directory
            ));
        }
        route.has_loader = meta.has_loader;
        route.has_static = meta.has_static;
        route.mode = meta.mode.clone();
        page_metas[i] = meta;
        page_files[i] = Some(page_rs);
    }

    let action_patterns: HashSet<&str> = routes
        .iter()
        .zip(page_metas.iter())
        .filter(|(_, m)| m.has_action)
        .map(|(r, _)| r.pattern.as_str())
        .collect();
    let page_patterns: HashMap<&str, Framework> = routes
        .iter()
        .map(|r| (r.pattern.as_str(), r.framework))
        .collect();
    for dir in &rust_dirs {
        if let Some(&route_fw) = page_patterns.get(dir.pattern.as_str()) {
            for &method in &dir.http_methods {
                if method == "get" || method == "head" {
                    return Err(format!(
                        "bifrost: {method} in {}/route.rs conflicts with {}",
                        dir.directory,
                        route_fw.names().page
                    ));
                }
            }
        }
        if action_patterns.contains(dir.pattern.as_str()) && dir.http_methods.contains(&"post") {
            return Err(format!(
                "bifrost: post in {}/route.rs conflicts with action() in {}/page.rs",
                dir.directory, dir.directory
            ));
        }
    }

    write_views(project_root, route_root, &mut routes)?;
    write_app_router_types(project_root, &routes)?;

    let generated = project_root.join(".bifrost").join("app");
    let build_dir = generated.join("build");
    fs::create_dir_all(&build_dir)
        .map_err(|e| format!("bifrost: create {}: {e}", build_dir.display()))?;
    let placeholder = build_dir.join("embed.placeholder");
    if !placeholder.exists() {
        fs::write(&placeholder, "generated by bifrost\n")
            .map_err(|e| format!("bifrost: write {}: {e}", placeholder.display()))?;
    }

    let mut layout_index_by_path: BTreeMap<PathBuf, usize> = BTreeMap::new();
    let mut layout_files: Vec<RustLayoutMeta> = Vec::new();
    let mut route_layouts: Vec<Vec<usize>> = vec![Vec::new(); routes.len()];
    for (i, route) in routes.iter().enumerate() {
        if route.not_found_page
            || route.has_static
            || matches!(route.mode.as_str(), "static" | "client")
        {
            continue;
        }
        let candidates = inherited_files(route_root, &route.directory, "layout.rs");
        for path in candidates {
            let text = fs::read_to_string(&path)
                .map_err(|e| format!("bifrost: read {}: {e}", path.display()))?;
            if !re_rust_pub_load().is_match(&text) {
                continue;
            }
            let idx = *layout_index_by_path.entry(path.clone()).or_insert_with(|| {
                let next = layout_files.len();
                layout_files.push(RustLayoutMeta {
                    path,
                    is_async: re_rust_pub_async_load().is_match(&text),
                    uses_ctx: re_rust_load_uses_ctx().is_match(&text),
                });
                next
            });
            route_layouts[i].push(idx);
        }
    }

    let server_meta = inspect_rust_server(route_root)?;
    let commands_meta = inspect_rust_commands(project_root)?;
    write_rust_app_router_entry(
        project_root,
        &generated,
        primary_fw,
        &routes,
        &page_files,
        &page_metas,
        &layout_files,
        &route_layouts,
        &rust_dirs,
        &server_meta,
        &commands_meta,
        render_concurrency,
        render_queue,
    )?;

    let mut route_params = HashMap::new();
    for route in &routes {
        if !route.params.is_empty() {
            route_params.insert(
                route.pattern.clone(),
                route.params.iter().map(|p| p.name.clone()).collect(),
            );
        }
    }

    let mut rows = rust_route_rows(&rust_dirs);
    for (route, meta) in routes.iter().zip(page_metas.iter()) {
        if meta.has_action {
            let src = if route.directory == "." {
                "page.rs".to_string()
            } else {
                format!("{}/page.rs", route.directory)
            };
            rows.push(RouteRow {
                kind: "action".to_string(),
                pattern: format!("POST {}", route.pattern),
                source: src,
            });
        }
    }
    for layout in &layout_files {
        let layout_path = &layout.path;
        let rel = layout_path.strip_prefix(route_root).unwrap_or(layout_path);
        let rel_dir = rel
            .parent()
            .and_then(|p| {
                if p.as_os_str().is_empty() {
                    None
                } else {
                    Some(path_to_slash(p))
                }
            })
            .unwrap_or_else(|| ".".to_string());
        let (pattern, _) =
            route_pattern(&rel_dir).map_err(|e| format!("bifrost: layout {rel_dir}: {e}"))?;
        rows.push(RouteRow {
            kind: "layout".to_string(),
            pattern: middleware_scope(&pattern),
            source: path_to_slash(rel),
        });
    }

    let spec_routes: Vec<RouteSpec> = routes
        .iter()
        .map(|r| {
            let (kind, navigation) = if r.not_found_page {
                ("server", true)
            } else if r.mode == "client" {
                ("client", false)
            } else if r.has_static || r.mode == "static" {
                ("static", false)
            } else {
                ("server", true)
            };
            let route_fw = if r.framework == primary_fw {
                String::new()
            } else {
                r.framework.name().to_string()
            };
            RouteSpec {
                pattern: r.pattern.clone(),
                view: r.view.clone(),
                kind: kind.to_string(),
                framework: route_fw,
                navigation,
            }
        })
        .collect();
    let (spec, spec_hash) = make_build_spec(primary_fw.name(), spec_routes)
        .map_err(|e| format!("bifrost: build route spec: {e}"))?;
    let source_root = fs::canonicalize(project_root)
        .unwrap_or_else(|_| project_root.to_path_buf())
        .to_string_lossy()
        .into_owned();
    let limits = RuntimeLimits::default();
    let routes_describe = DescribeResult {
        spec,
        spec_hash: spec_hash.clone(),
        source_root,
        limits,
    };

    let mut static_props_ts = HashMap::new();
    for (route, meta) in routes.iter().zip(page_metas.iter()) {
        if let Some(ref ts) = meta.static_props_ts {
            static_props_ts.insert(route.pattern.clone(), ts.clone());
        }
    }
    let needs_runtime_ts = page_metas
        .iter()
        .any(|m| !m.typed_props_name.is_empty() && m.static_props_ts.is_none());
    let has_custom_static = routes.iter().any(|r| r.has_static);
    let static_describe = if !server_meta.has_configure_builder && !needs_runtime_ts {
        Some(routes_describe.clone())
    } else {
        None
    };
    let static_generate = if !server_meta.has_configure_builder && !has_custom_static {
        let mut pages = Vec::new();
        for r in &routes {
            if r.mode == "static" && !r.has_static {
                let exact = exact_static_path(&r.pattern).to_string();
                let props_str = serde_json::to_string(&serde_json::json!({
                    "params": {},
                    "searchParams": {},
                    "pathname": exact,
                }))
                .map_err(|e| format!("bifrost: encode static props: {e}"))?;
                let raw_props = serde_json::value::RawValue::from_string(props_str)
                    .map_err(|e| format!("bifrost: raw static props: {e}"))?;
                pages.push(GeneratedPage {
                    pattern: r.pattern.clone(),
                    path: exact,
                    props: raw_props,
                    document: DocumentAttributes {
                        lang: "en".into(),
                        ..Default::default()
                    },
                });
            }
        }
        pages.sort_by(|a, b| a.pattern.cmp(&b.pattern).then_with(|| a.path.cmp(&b.path)));
        Some(GenerateResult {
            spec_hash,
            limits,
            pages,
        })
    } else {
        None
    };

    Ok(AppRouter {
        output: build_dir,
        route_params,
        rows,
        routes_describe,
        static_describe,
        static_generate,
        static_props_ts,
    })
}

/// Strips `//` line comments and `/* ... */` block comments (including Rust nested
/// block comments) while preserving newlines and string literals (`"..."`, `'...'`,
/// `` `...` ``, and Rust `r#"..."#`), so regex-based route inspection is never fooled
/// by commented-out declarations.
fn strip_code_comments(src: &str) -> String {
    let bytes = src.as_bytes();
    let len = bytes.len();
    let mut out = String::with_capacity(len);
    let mut i = 0;
    while i < len {
        // Line comment: // ... \n
        if bytes[i] == b'/' && i + 1 < len && bytes[i + 1] == b'/' {
            i += 2;
            while i < len && bytes[i] != b'\n' {
                i += 1;
            }
            continue;
        }
        // Block comment: /* ... */ (supports nesting for Rust)
        if bytes[i] == b'/' && i + 1 < len && bytes[i + 1] == b'*' {
            i += 2;
            let mut depth = 1usize;
            while i < len && depth > 0 {
                if bytes[i] == b'/' && i + 1 < len && bytes[i + 1] == b'*' {
                    depth += 1;
                    i += 2;
                } else if bytes[i] == b'*' && i + 1 < len && bytes[i + 1] == b'/' {
                    depth -= 1;
                    i += 2;
                } else {
                    if bytes[i] == b'\n' {
                        out.push('\n');
                    }
                    i += 1;
                }
            }
            out.push(' ');
            continue;
        }
        // Rust raw string literal: r"..." or r#"..."#
        if bytes[i] == b'r'
            && (i == 0 || !bytes[i - 1].is_ascii_alphanumeric() && bytes[i - 1] != b'_')
        {
            let mut j = i + 1;
            while j < len && bytes[j] == b'#' {
                j += 1;
            }
            if j < len && bytes[j] == b'"' {
                let hashes = j - (i + 1);
                let start = i;
                i = j + 1;
                while i < len {
                    if bytes[i] == b'"' {
                        let mut h = 0;
                        while h < hashes && i + 1 + h < len && bytes[i + 1 + h] == b'#' {
                            h += 1;
                        }
                        if h == hashes {
                            i += 1 + hashes;
                            break;
                        }
                    }
                    i += 1;
                }
                out.push_str(&src[start..i]);
                continue;
            }
        }
        // Standard string or template literal ("..." or `...`)
        if bytes[i] == b'"' || bytes[i] == b'`' {
            let quote = bytes[i];
            let start = i;
            i += 1;
            while i < len {
                if bytes[i] == b'\\' && i + 1 < len {
                    i += 2;
                } else if bytes[i] == quote {
                    i += 1;
                    break;
                } else {
                    i += 1;
                }
            }
            out.push_str(&src[start..i]);
            continue;
        }
        let ch = src[i..].chars().next().unwrap();
        out.push(ch);
        i += ch.len_utf8();
    }
    out
}

fn inspect_rust_page(file_path: &Path) -> Result<RustPageMeta, String> {
    let raw = fs::read_to_string(file_path)
        .map_err(|e| format!("bifrost: read {}: {e}", file_path.display()))?;
    let text = strip_code_comments(&raw);
    let has_loader = re_rust_pub_load().is_match(&text);
    let mut meta = RustPageMeta {
        has_loader,
        loader_is_async: has_loader && re_rust_pub_async_load().is_match(&text),
        loader_uses_ctx: has_loader && re_rust_load_uses_ctx().is_match(&text),
        has_action: re_rust_pub_action().is_match(&text),
        has_static: re_rust_pub_static().is_match(&text),
        ..Default::default()
    };
    if let Some(cap) = re_rust_pub_mode().captures(&text) {
        meta.mode = cap[1].to_string();
    }
    if let Some(cap) = re_rust_pub_cache().captures(&text) {
        meta.cache = cap[1].to_string();
    }
    meta.has_cache_fn = re_rust_pub_cache_fn().is_match(&text);
    if meta.has_loader
        && let Some(cap) = re_rust_load_props_type().captures(&text)
    {
        let props_name = cap[1].to_string();
        if let Some(ts) = extract_rust_struct_ts(&text, &props_name) {
            meta.static_props_ts = Some(ts);
        }
        if re_rust_derive_ts().is_match(&text) {
            meta.typed_props_name = props_name;
        }
    }
    Ok(meta)
}

/// Statically translates a Rust props struct definition in `page.rs` into an inline
/// TypeScript object type (`{ name: string; count: number }`) without needing `ts-rs`
/// or compiling the app binary during `describe`.
fn extract_rust_struct_ts(source: &str, struct_name: &str) -> Option<String> {
    let pattern = format!(
        r"(?s)(?:#\[[^\]]*\]\s*)*pub\s+struct\s+{}\s*\{{([^}}]*)\}}",
        regex::escape(struct_name)
    );
    let re = Regex::new(&pattern).ok()?;
    let m = re.find(source)?;
    let full = m.as_str();
    let camel_case = full.contains(r#"rename_all = "camelCase""#);
    let caps = re.captures(source)?;
    let body = caps.get(1)?.as_str();

    let mut fields = Vec::new();
    let mut pending_rename: Option<String> = None;
    let mut pending_skip = false;
    for raw_line in body.lines() {
        let line = raw_line.trim();
        if line.is_empty() || line.starts_with("//") {
            continue;
        }
        if line.starts_with('#') {
            if line.contains("skip") {
                pending_skip = true;
            }
            if let Some(idx) = line.find(r#"rename = ""#) {
                let rest = &line[idx + 10..];
                if let Some(end) = rest.find('"') {
                    pending_rename = Some(rest[..end].to_string());
                }
            }
            continue;
        }
        let cleaned = line.trim_end_matches(',').trim();
        let cleaned = cleaned
            .strip_prefix("pub(crate)")
            .or_else(|| cleaned.strip_prefix("pub"))
            .unwrap_or(cleaned)
            .trim();
        let (fname, ftype) = cleaned.split_once(':')?;
        if pending_skip {
            pending_skip = false;
            pending_rename = None;
            continue;
        }
        let fname = fname.trim();
        let ts_name = if let Some(r) = pending_rename.take() {
            r
        } else if camel_case {
            to_camel_case(fname)
        } else {
            fname.to_string()
        };
        let ts_ty = rust_type_to_ts(ftype.trim())?;
        fields.push(format!("{ts_name}: {ts_ty}"));
    }
    if fields.is_empty() {
        Some("Record<string, never>".to_string())
    } else {
        Some(format!("{{ {} }}", fields.join(", ")))
    }
}

fn to_camel_case(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut upper_next = false;
    for ch in s.chars() {
        if ch == '_' {
            upper_next = true;
        } else if upper_next {
            out.push(ch.to_ascii_uppercase());
            upper_next = false;
        } else {
            out.push(ch);
        }
    }
    out
}

fn rust_type_to_ts(ty: &str) -> Option<String> {
    let t = ty.trim();
    match t {
        "String" | "&str" | "&'static str" | "char" => Some("string".into()),
        "bool" => Some("boolean".into()),
        "i8" | "i16" | "i32" | "i64" | "i128" | "isize" | "u8" | "u16" | "u32" | "u64"
        | "u128" | "usize" | "f32" | "f64" => Some("number".into()),
        "serde_json::Value" | "Value" => Some("unknown".into()),
        _ => {
            if let Some(inner) = strip_generic(t, "Option") {
                return Some(format!("{} | null", rust_type_to_ts(inner)?));
            }
            if let Some(inner) = strip_generic(t, "Vec") {
                return Some(format!("Array<{}>", rust_type_to_ts(inner)?));
            }
            if let Some(inner) = strip_generic(t, "HashMap")
                .or_else(|| strip_generic(t, "BTreeMap"))
                && let Some((k, v)) = split_top_level_comma(inner)
            {
                return Some(format!(
                    "Record<{}, {}>",
                    rust_type_to_ts(k)?,
                    rust_type_to_ts(v)?
                ));
            }
            None
        }
    }
}

fn strip_generic<'a>(ty: &'a str, name: &str) -> Option<&'a str> {
    let rest = ty.strip_prefix(name)?.trim_start();
    let rest = rest.strip_prefix('<')?;
    rest.strip_suffix('>')
}

fn split_top_level_comma(s: &str) -> Option<(&str, &str)> {
    let mut depth = 0usize;
    for (idx, ch) in s.char_indices() {
        match ch {
            '<' | '(' | '[' => depth += 1,
            '>' | ')' | ']' => depth = depth.saturating_sub(1),
            ',' if depth == 0 => return Some((&s[..idx], &s[idx + 1..])),
            _ => {}
        }
    }
    None
}

fn inspect_rust_server(route_root: &Path) -> Result<RustServerMeta, String> {
    let file = route_root.join("server.rs");
    if !file.is_file() {
        return Ok(RustServerMeta::default());
    }
    let raw =
        fs::read_to_string(&file).map_err(|e| format!("bifrost: read {}: {e}", file.display()))?;
    let text = strip_code_comments(&raw);
    let has_state = re_rust_pub_state().is_match(&text);
    Ok(RustServerMeta {
        file: Some(file),
        has_configure: re_rust_pub_configure().is_match(&text),
        has_configure_builder: re_rust_pub_configure_builder().is_match(&text),
        has_serve: re_rust_pub_serve().is_match(&text),
        has_state,
        state_is_async: has_state && re_rust_pub_async_state().is_match(&text),
    })
}

fn inspect_rust_commands(project_root: &Path) -> Result<RustCommandsMeta, String> {
    let candidates = [
        project_root.join("commands").join("mod.rs"),
        project_root.join("commands.rs"),
        project_root.join("src").join("commands").join("mod.rs"),
        project_root.join("src").join("commands.rs"),
    ];
    for file in candidates {
        if !file.is_file() {
            continue;
        }
        let raw = fs::read_to_string(&file)
            .map_err(|e| format!("bifrost: read {}: {e}", file.display()))?;
        let text = strip_code_comments(&raw);
        if re_rust_pub_async_run().is_match(&text) {
            return Ok(RustCommandsMeta {
                file: Some(file),
                is_async: true,
            });
        }
        if re_rust_pub_sync_run().is_match(&text) {
            return Ok(RustCommandsMeta {
                file: Some(file),
                is_async: false,
            });
        }
    }
    Ok(RustCommandsMeta::default())
}

fn discover_routes(root: &Path, frameworks: &[Framework]) -> Result<Vec<AppRoute>, String> {
    let mut routes = Vec::new();
    let mut patterns: HashMap<String, String> = HashMap::new();
    let mut files = Vec::new();
    collect_app_files(root, frameworks, &mut files)?;

    for file_path in files {
        let Some(name) = file_path.file_name().and_then(|s| s.to_str()) else {
            continue;
        };
        let Some(fw) = page_framework(name, frameworks) else {
            if let Some(view_fw) = route_view_framework(name, frameworks)
                && has_head_export(&file_path)
            {
                let rel = file_path.strip_prefix(root).unwrap_or(&file_path);
                return Err(format!(
                    "bifrost: {} exports Head; keep it in {}",
                    path_to_slash(rel),
                    view_fw.names().page
                ));
            }
            continue;
        };
        let dir = file_path.parent().unwrap_or(root);
        let rel_dir = dir.strip_prefix(root).unwrap_or(Path::new(""));
        let rel_str = if rel_dir.as_os_str().is_empty() {
            ".".to_string()
        } else {
            path_to_slash(rel_dir)
        };
        let (pattern, params) =
            route_pattern(&rel_str).map_err(|e| format!("bifrost: route {rel_str}: {e}"))?;
        let rel_view = path_to_slash(file_path.strip_prefix(root).unwrap_or(&file_path));
        if let Some(prev) = patterns.get(&pattern) {
            return Err(format!(
                "bifrost: duplicate route {pattern:?} from {prev} and {rel_view}"
            ));
        }
        patterns.insert(pattern.clone(), rel_view.clone());
        routes.push(AppRoute {
            directory: rel_str,
            pattern,
            params,
            view: rel_view,
            framework: fw,
            has_loader: false,
            has_static: false,
            mode: String::new(),
            has_head: has_head_export(&file_path),
            error_views: Vec::new(),
            not_found_view: None,
            loading_view: None,
            not_found_page: false,
        });
    }
    routes.sort_by(|a, b| a.pattern.cmp(&b.pattern));
    Ok(routes)
}

fn append_not_found_routes(
    root: &Path,
    frameworks: &[Framework],
    routes: &mut Vec<AppRoute>,
) -> Result<(), String> {
    let page_fw_by_dir: HashMap<String, Framework> = routes
        .iter()
        .filter(|r| !r.not_found_page)
        .map(|r| (r.directory.clone(), r.framework))
        .collect();
    let mut files = Vec::new();
    collect_app_files(root, frameworks, &mut files)?;
    let mut by_dir: BTreeMap<String, Vec<(String, Framework)>> = BTreeMap::new();
    for file_path in files {
        let Some(name) = file_path.file_name().and_then(|s| s.to_str()) else {
            continue;
        };
        let Some(fw) = not_found_framework(name, frameworks) else {
            continue;
        };
        let dir = file_path.parent().unwrap_or(root);
        let rel_dir = dir.strip_prefix(root).unwrap_or(Path::new(""));
        let rel_str = if rel_dir.as_os_str().is_empty() {
            ".".to_string()
        } else {
            path_to_slash(rel_dir)
        };
        let rel_view = path_to_slash(file_path.strip_prefix(root).unwrap_or(&file_path));
        by_dir.entry(rel_str).or_default().push((rel_view, fw));
    }
    for (dir, candidates) in by_dir {
        let chosen = if let Some(&preferred) = page_fw_by_dir.get(&dir) {
            candidates
                .iter()
                .find(|(_, fw)| *fw == preferred)
                .unwrap_or(&candidates[0])
        } else {
            frameworks
                .iter()
                .find_map(|fw| candidates.iter().find(|(_, cfw)| cfw == fw))
                .unwrap_or(&candidates[0])
        };
        let (base, _) = route_pattern(&dir)?;
        let pattern = format!("{}/{{path...}}", base.trim_end_matches("/{$}"));
        routes.push(AppRoute {
            directory: dir,
            pattern,
            params: Vec::new(),
            view: chosen.0.clone(),
            framework: chosen.1,
            has_loader: false,
            has_static: false,
            mode: String::new(),
            has_head: false,
            error_views: Vec::new(),
            not_found_view: None,
            loading_view: None,
            not_found_page: true,
        });
    }
    routes.sort_by(|a, b| a.pattern.cmp(&b.pattern));
    Ok(())
}

fn discover_rust_dirs(root: &Path, frameworks: &[Framework]) -> Result<Vec<RustDir>, String> {
    let mut files = Vec::new();
    collect_app_files(root, frameworks, &mut files)?;
    let mut by_dir: BTreeMap<String, RustDir> = BTreeMap::new();
    for file_path in files {
        let Some(name) = file_path.file_name().and_then(|s| s.to_str()) else {
            continue;
        };
        if name != "route.rs" && name != "middleware.rs" {
            continue;
        }
        let dir = file_path.parent().unwrap_or(root);
        let rel_dir = dir.strip_prefix(root).unwrap_or(Path::new(""));
        let rel_str = if rel_dir.as_os_str().is_empty() {
            ".".to_string()
        } else {
            path_to_slash(rel_dir)
        };
        let (pattern, _) =
            route_pattern(&rel_str).map_err(|e| format!("bifrost: route {rel_str}: {e}"))?;
        let raw = fs::read_to_string(&file_path)
            .map_err(|e| format!("bifrost: read {}: {e}", file_path.display()))?;
        let text = strip_code_comments(&raw);
        let rec = by_dir.entry(rel_str.clone()).or_insert_with(|| RustDir {
            directory: rel_str,
            pattern,
            route_file: None,
            middleware: None,
            http_methods: Vec::new(),
        });
        if name == "route.rs" {
            rec.route_file = Some(file_path);
            for method in ["get", "post", "put", "patch", "delete", "head", "options"] {
                if has_rust_method(&text, method) {
                    rec.http_methods.push(method);
                }
            }
        } else if name == "middleware.rs" && re_rust_pub_middleware().is_match(&text) {
            rec.middleware = Some(file_path);
        }
    }
    Ok(by_dir
        .into_values()
        .filter(|d| !d.http_methods.is_empty() || d.middleware.is_some())
        .collect())
}

fn collect_app_files(
    root: &Path,
    frameworks: &[Framework],
    out: &mut Vec<PathBuf>,
) -> Result<(), String> {
    fn walk(dir: &Path, frameworks: &[Framework], out: &mut Vec<PathBuf>) -> Result<(), String> {
        let mut entries: Vec<_> = fs::read_dir(dir)
            .map_err(|e| format!("bifrost: read dir {}: {e}", dir.display()))?
            .collect::<Result<Vec<_>, _>>()
            .map_err(|e| format!("bifrost: read dir {}: {e}", dir.display()))?;
        entries.sort_by_key(|e| e.file_name());
        for entry in entries {
            let path = entry.path();
            let name = entry.file_name();
            let Some(name_str) = name.to_str() else {
                continue;
            };
            if path.is_dir() {
                if name_str == ".bifrost" {
                    continue;
                }
                if name_str.starts_with('_') {
                    check_private_dir(&path, frameworks)?;
                    continue;
                }
                walk(&path, frameworks, out)?;
            } else {
                out.push(path);
            }
        }
        Ok(())
    }
    walk(root, frameworks, out)
}

fn check_private_dir(dir: &Path, frameworks: &[Framework]) -> Result<(), String> {
    fn walk(dir: &Path, frameworks: &[Framework]) -> Result<Option<PathBuf>, String> {
        let entries =
            fs::read_dir(dir).map_err(|e| format!("bifrost: read dir {}: {e}", dir.display()))?;
        for entry in entries {
            let entry = entry.map_err(|e| format!("bifrost: read dir {}: {e}", dir.display()))?;
            let path = entry.path();
            if path.is_dir() {
                if let Some(found) = walk(&path, frameworks)? {
                    return Ok(Some(found));
                }
            } else if let Some(n) = entry.file_name().to_str()
                && (page_framework(n, frameworks).is_some() || n == "route.rs")
            {
                return Ok(Some(path));
            }
        }
        Ok(None)
    }
    if let Some(offender) = walk(dir, frameworks)? {
        let parent = offender.parent().unwrap_or(dir);
        return Err(format!(
            "bifrost: {}: folders with a leading _ are never routed; rename {} to route it",
            path_to_slash(&offender),
            path_to_slash(parent)
        ));
    }
    Ok(())
}

fn write_views(
    project_root: &Path,
    route_root: &Path,
    routes: &mut [AppRoute],
) -> Result<(), String> {
    let views_dir = project_root.join(".bifrost").join("views");
    if views_dir.exists() {
        fs::remove_dir_all(&views_dir)
            .map_err(|e| format!("bifrost: clean {}: {e}", views_dir.display()))?;
    }
    fs::create_dir_all(&views_dir)
        .map_err(|e| format!("bifrost: create {}: {e}", views_dir.display()))?;
    let mut metadata_frameworks: BTreeMap<&'static str, Framework> = BTreeMap::new();
    let route_root_slash = path_to_slash(route_root);

    for (index, route) in routes.iter_mut().enumerate() {
        let fw = route.framework;
        let names = fw.names();
        let wrappers = inherited_wrappers(route_root, &route.directory, fw);
        let layouts: Vec<PathBuf> = wrappers
            .iter()
            .filter(|w| !w.template)
            .map(|w| w.path.clone())
            .collect();
        let (errors, not_found, loadings) = if route.not_found_page {
            (Vec::new(), Vec::new(), Vec::new())
        } else {
            (
                inherited_files(route_root, &route.directory, names.error),
                inherited_files(route_root, &route.directory, names.not_found),
                inherited_files(route_root, &route.directory, names.loading),
            )
        };
        route.error_views = errors;
        route.not_found_view = not_found.last().cloned();
        route.loading_view = loadings.last().cloned();

        let page_view = route_root.join(&route.view);
        let mut meta_candidates = layouts;
        meta_candidates.push(page_view.clone());
        let metadata = metadata_sources(&meta_candidates)?;
        if route.has_head && !metadata.is_empty() {
            return Err(format!(
                "bifrost: {} exports both Head and metadata; keep one",
                route.view
            ));
        }

        let page_export = if route.not_found_page {
            "NotFound"
        } else {
            "Page"
        };
        let page_import = source_import(&page_view, page_export, "RoutePage", fw)?;
        let metadata_uses_props = metadata.iter().any(|m| m.generate);
        let mut spec = Spec {
            page: page_import,
            wrappers: Vec::new(),
            errors: Vec::new(),
            not_found: None,
            loading: None,
            metadata: Vec::new(),
            metadata_uses_props,
            not_found_page: route.not_found_page,
        };
        for (mi, src) in metadata.iter().enumerate() {
            let (name, alias) = if src.generate {
                ("generateMetadata", format!("GenerateMetadata{mi}"))
            } else {
                ("metadata", format!("Metadata{mi}"))
            };
            spec.metadata.push(Metadata {
                import: Import {
                    path: path_to_slash(&src.view),
                    name: name.to_string(),
                    alias,
                    default: false,
                },
                generate: src.generate,
            });
        }
        if !metadata.is_empty() {
            metadata_frameworks.insert(fw.name(), fw);
        }
        for (wi, wrapper) in wrappers.iter().enumerate() {
            let name = if wrapper.template {
                "Template"
            } else {
                "Layout"
            };
            let imported = source_import(&wrapper.path, name, &format!("{name}{wi}"), fw)?;
            let wrapper_slash = path_to_slash(&wrapper.path);
            let key = wrapper_slash
                .strip_prefix(&format!("{route_root_slash}/"))
                .unwrap_or(&wrapper_slash)
                .to_string();
            spec.wrappers.push(Wrapper {
                import: imported,
                key,
                template: wrapper.template,
            });
        }
        for (ei, error_view) in route.error_views.iter().enumerate() {
            spec.errors.push(source_import(
                error_view,
                "Error",
                &format!("ErrorPage{ei}"),
                fw,
            )?);
        }
        if let Some(ref nf) = route.not_found_view {
            spec.not_found = Some(source_import(nf, "NotFound", "NotFound", fw)?);
        }
        if let Some(ref loading) = route.loading_view {
            spec.loading = Some(source_import(loading, "Loading", "RouteLoading", fw)?);
        }

        let output = fw.view_module(&spec);
        let ext = if output.ext.is_empty() {
            fw.extension()
        } else {
            output.ext
        };
        let name = format!("page-{index}{ext}");
        fs::write(views_dir.join(&name), &output.main)
            .map_err(|e| format!("bifrost: write view {name}: {e}"))?;
        route.view = format!(".bifrost/views/{name}");
        if !output.pending.is_empty() {
            let pending_name = format!("page-{index}-pending{ext}");
            fs::write(views_dir.join(&pending_name), &output.pending)
                .map_err(|e| format!("bifrost: write view {pending_name}: {e}"))?;
            let nav_name = format!("page-{index}-nav.ts");
            let nav = format!(
                "export {{ default }} from {};\nexport {{ default as renderPending }} from {};\n",
                js_quote(&format!("./{name}")),
                js_quote(&format!("./{pending_name}"))
            );
            fs::write(views_dir.join(&nav_name), nav)
                .map_err(|e| format!("bifrost: write view {nav_name}: {e}"))?;
            route.view = format!(".bifrost/views/{nav_name}");
        }
    }

    for (_, meta_fw) in metadata_frameworks {
        fs::write(
            views_dir.join(meta_fw.names().metadata),
            meta_fw.metadata_module(),
        )
        .map_err(|e| format!("bifrost: write metadata module: {e}"))?;
    }
    Ok(())
}

fn source_import(
    file_path: &Path,
    name: &str,
    local: &str,
    fw: Framework,
) -> Result<Import, String> {
    let text = fs::read_to_string(file_path)
        .map_err(|e| format!("bifrost: read {}: {e}", file_path.display()))?;
    let path_str = path_to_slash(file_path);
    let default_export = re_default_export().is_match(&text)
        || (fw.default_exports() && path_str.ends_with(fw.extension()));
    Ok(Import {
        path: path_str,
        name: name.to_string(),
        alias: local.to_string(),
        default: default_export,
    })
}

fn write_app_router_types(project_root: &Path, routes: &[AppRoute]) -> Result<(), String> {
    let mut out = String::new();
    out.push_str("// Code generated by bifrost. DO NOT EDIT.\n\n");
    out.push_str("declare module \"virtual:bifrost/routes\" {\n");
    out.push_str("  export interface BifrostRoute {\n");
    out.push_str("    pattern: string;\n");
    out.push_str("    view: string;\n");
    out.push_str("    kind: \"server\" | \"static\" | \"client\";\n");
    out.push_str("  }\n\n");
    out.push_str("  export interface BifrostRouteParams {\n");
    for route in routes {
        if route.not_found_page {
            continue;
        }
        out.push_str(&format!(
            "    {}: {};\n",
            js_quote(&route.pattern),
            route_params_ts(&route.params)
        ));
    }
    out.push_str("  }\n\n");
    out.push_str("  export interface BifrostPageProps {\n");
    for route in routes {
        if route.not_found_page {
            continue;
        }
        let base = format!(
            "{{ params: {}; searchParams: Record<string, string | string[]>; pathname: string }}",
            route_params_ts(&route.params)
        );
        out.push_str(&format!("    {}: {base};\n", js_quote(&route.pattern)));
    }
    out.push_str("  }\n\n");
    out.push_str(
        "  export type PageProps<P extends keyof BifrostPageProps> = BifrostPageProps[P];\n\n",
    );
    out.push_str("  export const routes: BifrostRoute[];\n\n");
    out.push_str("  export function href<P extends keyof BifrostRouteParams>(\n");
    out.push_str("    pattern: P,\n");
    out.push_str("    ...args: keyof BifrostRouteParams[P] extends never ? [] : [params: BifrostRouteParams[P]]\n");
    out.push_str("  ): string;\n");
    out.push_str("  export function href(pattern: string, params?: Record<string, string | string[]>): string;\n");
    out.push_str("}\n\n");
    out.push_str("declare module \"virtual:bifrost/navigation\" {\n");
    out.push_str("  export type SubmitOptions = {\n");
    out.push_str("    action?: string;\n");
    out.push_str("    method?: string;\n");
    out.push_str("    replace?: boolean;\n");
    out.push_str("    onSuccess?: (response: Response) => void;\n");
    out.push_str("    onError?: (error: unknown) => void;\n");
    out.push_str("  };\n");
    out.push_str("  export function navigate(href: string): Promise<void>;\n");
    out.push_str("  export function replace(href: string): Promise<void>;\n");
    out.push_str("  export function refresh(): Promise<void>;\n");
    out.push_str("  export function submit(target: HTMLFormElement | FormData, options?: SubmitOptions): Promise<Response>;\n");
    out.push_str("  export function Link(props: { href: string; children?: unknown } & Record<string, unknown>): any;\n");
    out.push_str("  export function Form(props: { action?: string; method?: string; replace?: boolean; onSuccess?: (response: Response) => void; onError?: (error: unknown) => void; children?: unknown } & Record<string, unknown>): any;\n");
    out.push_str("  export function usePathname(): string;\n");
    out.push_str("  export function useParams(): Record<string, string | string[]>;\n");
    out.push_str("  export function useSearchParams(): URLSearchParams;\n");
    out.push_str("  export function useRouter(): {\n");
    out.push_str("    push(href: string): Promise<void>;\n");
    out.push_str("    replace(href: string): Promise<void>;\n");
    out.push_str("    refresh(): Promise<void>;\n");
    out.push_str("    back(): void;\n");
    out.push_str("    forward(): void;\n");
    out.push_str("  };\n");
    out.push_str("}\n");

    let target = project_root.join(".bifrost").join("types.d.ts");
    if let Some(parent) = target.parent() {
        fs::create_dir_all(parent)
            .map_err(|e| format!("bifrost: create {}: {e}", parent.display()))?;
    }
    if fs::read_to_string(&target).ok().as_deref() == Some(out.as_str()) {
        return Ok(());
    }
    fs::write(&target, out).map_err(|e| format!("bifrost: write {}: {e}", target.display()))
}

fn route_params_ts(params: &[RouteParam]) -> String {
    if params.is_empty() {
        return "Record<string, never>".to_string();
    }
    let fields: Vec<String> = params
        .iter()
        .map(|p| {
            let typ = if p.segments { "string[]" } else { "string" };
            format!("{}: {typ}", js_quote(&p.name))
        })
        .collect();
    format!("{{ {} }}", fields.join("; "))
}

#[allow(clippy::too_many_arguments)]
fn write_rust_app_router_entry(
    project_root: &Path,
    generated: &Path,
    fw: Framework,
    routes: &[AppRoute],
    page_files: &[Option<PathBuf>],
    page_metas: &[RustPageMeta],
    layout_files: &[RustLayoutMeta],
    route_layouts: &[Vec<usize>],
    rust_dirs: &[RustDir],
    server_meta: &RustServerMeta,
    commands_meta: &RustCommandsMeta,
    render_concurrency: usize,
    render_queue: usize,
) -> Result<(), String> {
    let mut out = String::new();
    out.push_str("// Code generated by bifrost. DO NOT EDIT.\n\n");
    out.push_str("use bifrost::include_dir;\n");
    out.push_str("static BIFROST_ASSETS: bifrost::Dir<'_> = include_dir::include_dir!(\"$CARGO_MANIFEST_DIR/.bifrost/app/build\");\n\n");

    for (j, layout) in layout_files.iter().enumerate() {
        out.push_str(&format!(
            "#[allow(dead_code)]\n#[path = {}]\nmod __bifrost_layout_{j};\n",
            js_quote(&layout.path.to_string_lossy())
        ));
    }
    for (i, file) in page_files.iter().enumerate() {
        if let Some(path) = file {
            out.push_str(&format!(
                "#[allow(dead_code)]\n#[path = {}]\nmod __bifrost_page_{i};\n",
                js_quote(&path.to_string_lossy())
            ));
        }
    }
    for (i, dir) in rust_dirs.iter().enumerate() {
        if let Some(ref rf) = dir.route_file
            && !dir.http_methods.is_empty()
        {
            out.push_str(&format!(
                "#[path = {}]\nmod __bifrost_api_{i};\n",
                js_quote(&rf.to_string_lossy())
            ));
        }
        if let Some(ref mw) = dir.middleware {
            out.push_str(&format!(
                "#[path = {}]\nmod __bifrost_mw_{i};\n",
                js_quote(&mw.to_string_lossy())
            ));
        }
    }
    if let Some(ref sf) = server_meta.file
        && (server_meta.has_configure
            || server_meta.has_configure_builder
            || server_meta.has_serve
            || server_meta.has_state)
    {
        out.push_str(&format!(
            "#[allow(dead_code)]\n#[path = {}]\nmod __bifrost_server;\n#[allow(unused_imports)]\nuse __bifrost_server as server;\n",
            js_quote(&sf.to_string_lossy())
        ));
    }
    if let Some(ref cf) = commands_meta.file {
        out.push_str(&format!(
            "#[allow(dead_code)]\n#[path = {}]\nmod __bifrost_commands;\n",
            js_quote(&cf.to_string_lossy())
        ));
    }

    out.push_str("\n#[allow(clippy::collapsible_if)]\nfn main() -> Result<(), Box<dyn std::error::Error>> {\n    bifrost::run(async {\n");
    if commands_meta.file.is_some() {
        let await_suffix = if commands_meta.is_async { ".await" } else { "" };
        out.push_str("    let __bifrost_args: Vec<String> = std::env::args().skip(1).collect();\n");
        out.push_str("    if !bifrost::building() && !__bifrost_args.is_empty() {\n");
        out.push_str(&format!(
            "        if __bifrost_commands::run(&__bifrost_args){await_suffix}? {{\n"
        ));
        out.push_str("            return Ok(());\n");
        out.push_str("        }\n");
        out.push_str("    }\n");
    }
    out.push_str(&format!(
        "    let mut builder = bifrost::Bifrost::builder()\n        .framework({})\n        .source_root({})\n        .assets(&BIFROST_ASSETS);\n",
        js_quote(fw.name()),
        js_quote(&project_root.to_string_lossy())
    ));
    if render_concurrency > 0 {
        out.push_str(&format!(
            "    builder = builder.render_concurrency({render_concurrency});\n"
        ));
    }
    if render_queue > 0 {
        out.push_str(&format!(
            "    builder = builder.render_queue({render_queue});\n"
        ));
    }

    for (i, route) in routes.iter().enumerate() {
        let fw_opt = if route.framework != fw {
            format!(".with_framework({})", js_quote(route.framework.name()))
        } else {
            String::new()
        };
        if route.not_found_page {
            out.push_str(&format!(
                "    builder = builder.server_raw({}, {}, std::sync::Arc::new(|req: bifrost::axum::extract::Request| {{\n",
                js_quote(&route.pattern),
                js_quote(&route.view)
            ));
            out.push_str("        Box::pin(async move {\n");
            out.push_str("            bifrost::app_router::not_found_page(req.uri().path())\n");
            out.push_str("        })\n");
            out.push_str(&format!("    }})).with_navigation(){fw_opt};\n"));
            continue;
        }
        if route.mode == "client" {
            out.push_str(&format!(
                "    builder = builder.client({}, {}){fw_opt};\n",
                js_quote(&route.pattern),
                js_quote(&route.view)
            ));
            continue;
        }
        if route.has_static || route.mode == "static" {
            if route.has_static {
                out.push_str(&format!(
                    "    builder = builder.static_pages({}, {}, || async {{\n        bifrost::app_router::enrich_static_pages(__bifrost_page_{i}::static_pages().await?)\n    }}){fw_opt};\n",
                    js_quote(&route.pattern),
                    js_quote(&route.view)
                ));
            } else {
                let exact = exact_static_path(&route.pattern);
                out.push_str(&format!(
                    "    builder = builder.static_pages({}, {}, || async {{\n        bifrost::app_router::enrich_static_pages(vec![bifrost::StaticPage::new({})])\n    }}){fw_opt};\n",
                    js_quote(&route.pattern),
                    js_quote(&route.view),
                    js_quote(exact)
                ));
            }
            continue;
        }

        let has_not_found = route.not_found_view.is_some();
        let err_fallbacks = route.error_views.len();
        let req_binding = if !route.params.is_empty() {
            "mut req"
        } else {
            "req"
        };
        out.push_str(&format!(
            "    builder = builder.server_raw({}, {}, std::sync::Arc::new(|{req_binding}: bifrost::axum::extract::Request| {{\n",
            js_quote(&route.pattern),
            js_quote(&route.view)
        ));
        out.push_str("        Box::pin(async move {\n");
        out.push_str("            let pathname = req.uri().path().to_string();\n");
        out.push_str("            let raw_query = req.uri().query().map(|q| q.to_string());\n");
        if !route.params.is_empty() {
            out.push_str(
                "            let extracted_params: std::collections::HashMap<String, String> =\n",
            );
            out.push_str("                bifrost::axum::RequestExt::extract_parts::<bifrost::axum::extract::Path<std::collections::HashMap<String, String>>>(&mut req)\n");
            out.push_str("                    .await\n");
            out.push_str("                    .map(|bifrost::axum::extract::Path(m)| m)\n");
            out.push_str("                    .unwrap_or_default();\n");
            out.push_str("            let params_vec: Vec<(&str, bifrost::serde_json::Value)> = vec![\n");
            for p in &route.params {
                if p.segments {
                    out.push_str(&format!(
                        "                ({}, bifrost::app_router::request_segments(extracted_params.get({}).map(|s| s.as_str()).unwrap_or(\"\"))),\n",
                        js_quote(&p.name),
                        js_quote(&p.value)
                    ));
                } else {
                    out.push_str(&format!(
                        "                ({}, bifrost::serde_json::Value::String(extracted_params.get({}).cloned().unwrap_or_default())),\n",
                        js_quote(&p.name),
                        js_quote(&p.value)
                    ));
                }
            }
            out.push_str("            ];\n");
        } else {
            out.push_str(
                "            let extracted_params: std::collections::HashMap<String, String> = std::collections::HashMap::new();\n",
            );
            out.push_str(
                "            let params_vec: Vec<(&str, bifrost::serde_json::Value)> = Vec::new();\n",
            );
        }
        let layout_ids = &route_layouts[i];
        let page_await = if page_metas[i].loader_is_async { ".await" } else { "" };
        let total_loaders = layout_ids.len() + usize::from(route.has_loader);
        if !layout_ids.is_empty() && total_loaders >= 2 {
            // Run independent ancestor `layout.rs` loaders and `page.rs` concurrently
            // via `tokio::join!`, then merge in deterministic outermost -> innermost -> page order.
            let mut fut_names: Vec<String> = Vec::with_capacity(total_loaders);
            let mut res_names: Vec<String> = Vec::with_capacity(total_loaders);
            for (pos, &lid) in layout_ids.iter().enumerate() {
                let lay_await = if layout_files[lid].is_async { ".await" } else { "" };
                let fut_var = format!("__bifrost_lay_fut_{pos}");
                let res_var = format!("__bifrost_lay_res_{pos}");
                if layout_files[lid].uses_ctx {
                    out.push_str(&format!(
                        "            let __bifrost_lay_ctx_{pos} = bifrost::Ctx::from_request(&req, extracted_params.clone());\n"
                    ));
                    out.push_str(&format!(
                        "            let {fut_var} = async move {{ __bifrost_layout_{lid}::load(__bifrost_lay_ctx_{pos}){lay_await} }};\n"
                    ));
                } else {
                    out.push_str(&format!(
                        "            let __bifrost_lay_req_{pos} = bifrost::app_router::clone_request_head(&req);\n"
                    ));
                    out.push_str(&format!(
                        "            let {fut_var} = async move {{ __bifrost_layout_{lid}::load(__bifrost_lay_req_{pos}){lay_await} }};\n"
                    ));
                }
                fut_names.push(fut_var);
                res_names.push(res_var);
            }
            if route.has_loader {
                let fut_var = "__bifrost_page_fut".to_string();
                let res_var = "__bifrost_page_res".to_string();
                if page_metas[i].loader_uses_ctx {
                    out.push_str(
                        "            let __bifrost_page_ctx = bifrost::Ctx::from_request(&req, extracted_params);\n",
                    );
                    out.push_str(&format!(
                        "            let {fut_var} = async move {{ __bifrost_page_{i}::load(__bifrost_page_ctx){page_await} }};\n"
                    ));
                } else {
                    out.push_str("            let _ = &extracted_params;\n");
                    out.push_str(&format!(
                        "            let {fut_var} = async move {{ __bifrost_page_{i}::load(req){page_await} }};\n"
                    ));
                }
                fut_names.push(fut_var);
                res_names.push(res_var);
            } else {
                out.push_str("            let _ = (&req, &extracted_params);\n");
            }
            out.push_str(&format!(
                "            let ({}) = bifrost::tokio::join!({});\n",
                res_names.join(", "),
                fut_names.join(", ")
            ));
            out.push_str(
                "            let mut acc = bifrost::app_router::PageAccumulator::new();\n",
            );
            for res_var in &res_names {
                out.push_str(&format!(
                    "            if let Err(err) = acc.merge({res_var}) {{\n"
                ));
                out.push_str(&format!(
                    "                return bifrost::app_router::handle_loader_error(&pathname, raw_query.as_deref(), &params_vec, err, {has_not_found}, {err_fallbacks});\n"
                ));
                out.push_str("            }\n");
            }
            out.push_str(&format!(
                "            acc.into_loaded_page(&pathname, raw_query.as_deref(), &params_vec, {err_fallbacks})\n"
            ));
        } else if !layout_ids.is_empty() {
            out.push_str(
                "            let mut acc = bifrost::app_router::PageAccumulator::new();\n",
            );
            for &lid in layout_ids {
                let lay_await = if layout_files[lid].is_async { ".await" } else { "" };
                if layout_files[lid].uses_ctx {
                    out.push_str(
                        "            let layout_ctx = bifrost::Ctx::from_request(&req, extracted_params.clone());\n",
                    );
                    out.push_str(&format!(
                        "            if let Err(err) = acc.merge(__bifrost_layout_{lid}::load(layout_ctx){lay_await}) {{\n"
                    ));
                } else {
                    out.push_str(
                        "            let layout_req = bifrost::app_router::clone_request_head(&req);\n",
                    );
                    out.push_str(&format!(
                        "            if let Err(err) = acc.merge(__bifrost_layout_{lid}::load(layout_req){lay_await}) {{\n"
                    ));
                }
                out.push_str(&format!(
                    "                return bifrost::app_router::handle_loader_error(&pathname, raw_query.as_deref(), &params_vec, err, {has_not_found}, {err_fallbacks});\n"
                ));
                out.push_str("            }\n");
            }
            out.push_str("            let _ = (&req, &extracted_params);\n");
            out.push_str(&format!(
                "            acc.into_loaded_page(&pathname, raw_query.as_deref(), &params_vec, {err_fallbacks})\n"
            ));
        } else if route.has_loader {
            if page_metas[i].loader_uses_ctx {
                out.push_str(
                    "            let page_ctx = bifrost::Ctx::from_request(&req, extracted_params);\n",
                );
                out.push_str(&format!(
                    "            let res = __bifrost_page_{i}::load(page_ctx){page_await};\n"
                ));
            } else {
                out.push_str("            let _ = &extracted_params;\n");
                out.push_str(&format!(
                    "            let res = __bifrost_page_{i}::load(req){page_await};\n"
                ));
            }
            out.push_str(&format!(
                "            bifrost::app_router::request_page(&pathname, raw_query.as_deref(), &params_vec, res, {has_not_found}, {err_fallbacks})\n"
            ));
        } else {
            out.push_str("            let _ = (&req, &extracted_params);\n");
            out.push_str(&format!(
                "            bifrost::app_router::empty_request_page(&pathname, raw_query.as_deref(), &params_vec, {err_fallbacks})\n"
            ));
        }
        out.push_str("        })\n");
        out.push_str(&format!("    }})).with_navigation(){fw_opt};\n"));
        if !page_metas[i].cache.is_empty() {
            out.push_str(&format!(
                "    builder = builder.with_cache({});\n",
                js_quote(&page_metas[i].cache)
            ));
        } else if page_metas[i].has_cache_fn {
            out.push_str(&format!(
                "    builder = builder.with_cache_fn(__bifrost_page_{i}::cache);\n"
            ));
        }
        if !page_metas[i].typed_props_name.is_empty() {
            out.push_str(&format!(
                "    builder = builder.with_props_type::<__bifrost_page_{i}::{}>();\n",
                page_metas[i].typed_props_name
            ));
        }
    }

    if server_meta.has_configure_builder {
        out.push_str("    builder = __bifrost_server::configure_builder(builder);\n");
    }
    out.push_str("\n    let app = builder.build().await?;\n");
    out.push_str("    if bifrost::building() {\n        return Ok(());\n    }\n\n");
    out.push_str("    let mut router = bifrost::axum::Router::new()\n");
    let mut action_by_pattern: HashMap<String, usize> = HashMap::new();
    for (i, (route, meta)) in routes.iter().zip(page_metas.iter()).enumerate() {
        if meta.has_action {
            action_by_pattern.insert(rust_axum_pattern(&route.pattern), i);
        }
    }
    let mut wired_actions: HashSet<String> = HashSet::new();
    for (i, dir) in rust_dirs.iter().enumerate() {
        if dir.route_file.is_none() || dir.http_methods.is_empty() {
            continue;
        }
        let axum_pat = rust_axum_pattern(&dir.pattern);
        let mut methods: String = dir
            .http_methods
            .iter()
            .map(|m| format!(".{m}(__bifrost_api_{i}::{m})"))
            .collect();
        if let Some(&page_idx) = action_by_pattern.get(&axum_pat) {
            methods.push_str(&format!(".post(__bifrost_page_{page_idx}::action)"));
            wired_actions.insert(axum_pat.clone());
        }
        out.push_str(&format!(
            "        .route({}, bifrost::axum::routing::MethodRouter::new(){methods})\n",
            js_quote(&axum_pat)
        ));
    }
    for (i, (route, meta)) in routes.iter().zip(page_metas.iter()).enumerate() {
        if !meta.has_action {
            continue;
        }
        let axum_pat = rust_axum_pattern(&route.pattern);
        if wired_actions.contains(&axum_pat) {
            continue;
        }
        out.push_str(&format!(
            "        .route({}, bifrost::axum::routing::post(__bifrost_page_{i}::action))\n",
            js_quote(&axum_pat)
        ));
    }
    out.push_str("        .merge(app.router());\n\n");

    if server_meta.has_configure {
        out.push_str("    router = __bifrost_server::configure(router);\n");
    }
    if server_meta.has_state {
        let state_await = if server_meta.state_is_async { ".await" } else { "" };
        out.push_str(&format!(
            "    let __bifrost_state = __bifrost_server::state(){state_await};\n"
        ));
        out.push_str("    router = router.layer(bifrost::axum::Extension(__bifrost_state));\n");
    }

    for (i, dir) in rust_dirs.iter().enumerate().rev() {
        if dir.middleware.is_none() {
            continue;
        }
        if dir.directory == "." {
            out.push_str(&format!(
                "    router = router.layer(bifrost::axum::middleware::from_fn(__bifrost_mw_{i}::middleware));\n"
            ));
        } else {
            out.push_str("    router = router.layer(bifrost::axum::middleware::from_fn(|req: bifrost::axum::extract::Request, next: bifrost::axum::middleware::Next| async move {\n");
            out.push_str(&format!(
                "        if bifrost::app_router::matches_scope(req.uri().path(), {}) {{\n",
                js_quote(&dir.pattern)
            ));
            out.push_str(&format!(
                "            __bifrost_mw_{i}::middleware(req, next).await\n"
            ));
            out.push_str("        } else {\n");
            out.push_str("            next.run(req).await\n");
            out.push_str("        }\n");
            out.push_str("    }));\n");
        }
    }

    out.push_str(
        "    router = router.layer(bifrost::axum::middleware::from_fn(bifrost::redirect_trailing_slash));\n",
    );
    if server_meta.has_serve {
        out.push_str("\n    __bifrost_server::serve(app.resolve_markdown(router)).await?;\n");
    } else {
        out.push_str("\n    bifrost::serve(app.resolve_markdown(router)).await?;\n");
    }
    out.push_str("    Ok(())\n    })\n");
    out.push_str("}\n");

    let target = generated.join("app_router.rs");
    if fs::read_to_string(&target).ok().as_deref() == Some(out.as_str()) {
        return Ok(());
    }
    fs::write(&target, out).map_err(|e| format!("bifrost: write {}: {e}", target.display()))
}

fn rust_route_rows(dirs: &[RustDir]) -> Vec<RouteRow> {
    let mut rows = Vec::new();
    for dir in dirs {
        for &method in &dir.http_methods {
            let src = if dir.directory == "." {
                "route.rs".to_string()
            } else {
                format!("{}/route.rs", dir.directory)
            };
            rows.push(RouteRow {
                kind: "api".to_string(),
                pattern: format!("{} {}", method.to_uppercase(), dir.pattern),
                source: src,
            });
        }
        if dir.middleware.is_some() {
            let src = if dir.directory == "." {
                "middleware.rs".to_string()
            } else {
                format!("{}/middleware.rs", dir.directory)
            };
            rows.push(RouteRow {
                kind: "middleware".to_string(),
                pattern: middleware_scope(&dir.pattern),
                source: src,
            });
        }
    }
    rows
}

fn middleware_scope(pattern: &str) -> String {
    let prefix = pattern.trim_end_matches("/{$}");
    if prefix.is_empty() {
        "/*".to_string()
    } else {
        format!("{prefix}/*")
    }
}

fn exact_static_path(pattern: &str) -> &str {
    if pattern == "/{$}" {
        "/"
    } else {
        pattern.trim_end_matches("/{$}")
    }
}

fn rust_axum_pattern(pattern: &str) -> String {
    if pattern == "/{$}" {
        return "/".to_string();
    }
    let mut base = pattern.trim_end_matches("/{$}");
    if base.is_empty() {
        base = "/";
    }
    if let Some(idx) = base.find('{')
        && let Some(stripped) = base.strip_suffix("...}")
    {
        let name = &stripped[idx + 1..];
        return format!("{}{{*{name}}}", &base[..idx]);
    }
    base.to_string()
}

fn is_route_view(name: &str, fw: Framework) -> bool {
    let n = fw.names();
    name == n.layout
        || name == n.template
        || name == n.error
        || name == n.not_found
        || name == n.loading
}

fn has_head_export(file_path: &Path) -> bool {
    fs::read_to_string(file_path)
        .map(|s| re_head_export().is_match(&strip_code_comments(&s)))
        .unwrap_or(false)
}

fn metadata_sources(views: &[PathBuf]) -> Result<Vec<MetadataSource>, String> {
    let mut sources = Vec::new();
    for view in views {
        let Ok(raw) = fs::read_to_string(view) else {
            continue;
        };
        let text = strip_code_comments(&raw);
        let is_static = re_metadata_export().is_match(&text);
        let is_gen = re_generate_metadata_export().is_match(&text);
        if is_static && is_gen {
            return Err(format!(
                "bifrost: {} exports both metadata and generateMetadata; keep one",
                path_to_slash(view)
            ));
        }
        if is_static || is_gen {
            sources.push(MetadataSource {
                view: view.clone(),
                generate: is_gen,
            });
        }
    }
    Ok(sources)
}

fn inherited_wrappers(root: &Path, directory: &str, fw: Framework) -> Vec<ViewWrapper> {
    let names = fw.names();
    let mut wrappers = Vec::new();
    let mut append_dir = |current: &Path| {
        for (name, is_template) in [(names.layout, false), (names.template, true)] {
            let p = current.join(name);
            if p.is_file() {
                wrappers.push(ViewWrapper {
                    path: p,
                    template: is_template,
                });
            }
        }
    };
    append_dir(root);
    if directory != "." {
        let mut cur = root.to_path_buf();
        for part in directory.split('/') {
            cur = cur.join(part);
            append_dir(&cur);
        }
    }
    wrappers
}

fn inherited_files(root: &Path, directory: &str, name: &str) -> Vec<PathBuf> {
    let mut files = Vec::new();
    let p = root.join(name);
    if p.is_file() {
        files.push(p);
    }
    if directory == "." {
        return files;
    }
    let mut cur = root.to_path_buf();
    for part in directory.split('/') {
        cur = cur.join(part);
        let fp = cur.join(name);
        if fp.is_file() {
            files.push(fp);
        }
    }
    files
}

pub fn route_pattern(relative: &str) -> Result<(String, Vec<RouteParam>), String> {
    if relative == "." || relative.is_empty() {
        return Ok(("/{$}".to_string(), Vec::new()));
    }
    let parts: Vec<&str> = relative.split('/').collect();
    let mut segments = Vec::with_capacity(parts.len());
    let mut params: Vec<RouteParam> = Vec::new();
    for (index, &part) in parts.iter().enumerate() {
        let (segment, param) = route_segment(part, index == parts.len() - 1)?;
        match param {
            None => {
                if !segment.is_empty() {
                    segments.push(segment);
                }
            }
            Some(p) => {
                for existing in &params {
                    if existing.name == p.name {
                        return Err(format!("duplicate parameter {}", p.name));
                    }
                    if existing.value == p.value {
                        return Err(format!(
                            "parameters {} and {} share the name {}",
                            p.name, existing.name, p.value
                        ));
                    }
                }
                params.push(p);
                segments.push(segment);
            }
        }
    }
    if segments.is_empty() {
        Ok(("/{$}".to_string(), params))
    } else {
        Ok((format!("/{}", segments.join("/")), params))
    }
}

fn route_segment(part: &str, last: bool) -> Result<(String, Option<RouteParam>), String> {
    check_segment_name(part)?;
    if let Some(name) = part.strip_suffix('~') {
        if name.is_empty() || name.ends_with('_') {
            return Err(format!("invalid route group {part}"));
        }
        return Ok((String::new(), None));
    }
    let trimmed = part.trim_end_matches('_');
    let trailing = part.len() - trimmed.len();
    if trailing == 0 {
        return Ok((part.to_string(), None));
    }
    if trailing > 2 {
        return Err(format!(
            "{part}: use one _ for a parameter and __ for the remaining path"
        ));
    }
    if trimmed.is_empty() {
        return Err(format!("invalid parameter {part}"));
    }
    if trailing == 2 && !last {
        return Err(format!("the {part} parameter must be the last segment"));
    }
    let value = path_value_name(trimmed);
    let suffix = if trailing == 2 { "..." } else { "" };
    Ok((
        format!("{{{value}{suffix}}}"),
        Some(RouteParam {
            name: trimmed.to_string(),
            value,
            segments: trailing == 2,
        }),
    ))
}

fn check_segment_name(part: &str) -> Result<(), String> {
    if part.is_empty() || part == "." || part == ".." {
        return Err(format!("invalid segment {part:?}"));
    }
    for ch in part.chars() {
        if is_ident_char(ch) || matches!(ch, '-' | '.' | '+' | '~') {
            continue;
        }
        return match ch {
            '[' | ']' => Err(format!(
                "{part}: brackets are not valid; name the folder {}",
                parameter_folder(part)
            )),
            '(' | ')' => Err(format!(
                "{part}: parentheses are not valid; name the folder {}~",
                part.trim_matches(|c| c == '(' || c == ')')
            )),
            '@' => Err(format!("{part}: parallel route folders are not supported")),
            other => Err(format!("invalid character {other:?} in segment {part}")),
        };
    }
    Ok(())
}

fn parameter_folder(part: &str) -> String {
    let name = part.trim_start_matches('[').trim_end_matches(']');
    if let Some(rest) = name.strip_prefix("...") {
        format!("{rest}__")
    } else {
        format!("{name}_")
    }
}

fn path_value_name(name: &str) -> String {
    if is_ident(name) {
        return name.to_string();
    }
    let mapped: String = name
        .chars()
        .map(|c| if is_ident_char(c) { c } else { '_' })
        .collect();
    if !is_ident(&mapped) {
        format!("_{mapped}")
    } else {
        mapped
    }
}

fn is_ident(value: &str) -> bool {
    !value.is_empty()
        && value
            .chars()
            .enumerate()
            .all(|(i, c)| is_ident_char(c) && !(i == 0 && c.is_ascii_digit()))
}

fn is_ident_char(c: char) -> bool {
    c.is_ascii_alphanumeric() || c == '_'
}

pub fn rust_tree_stamp(root: &Path) -> Result<String, String> {
    let abs = fs::canonicalize(root).unwrap_or_else(|_| root.to_path_buf());
    let mut latest: u128 = 0;
    let mut count: u64 = 0;
    fn walk(dir: &Path, root: &Path, latest: &mut u128, count: &mut u64) -> Result<(), String> {
        let entries =
            fs::read_dir(dir).map_err(|e| format!("bifrost: watch {}: {e}", dir.display()))?;
        for entry in entries {
            let entry = entry.map_err(|e| format!("bifrost: watch {}: {e}", dir.display()))?;
            let path = entry.path();
            let name = entry.file_name();
            let Some(name_str) = name.to_str() else {
                continue;
            };
            if path.is_dir() {
                if path != root
                    && matches!(name_str, ".git" | ".bifrost" | "node_modules" | "target")
                {
                    continue;
                }
                walk(&path, root, latest, count)?;
                continue;
            }
            let is_watched = path.extension().and_then(|e| e.to_str()) == Some("rs")
                || matches!(
                    name_str,
                    "Cargo.toml" | "Cargo.lock" | "package.json" | "bun.lock"
                );
            if !is_watched {
                continue;
            }
            if let Ok(meta) = entry.metadata()
                && let Ok(modified) = meta.modified()
                && let Ok(dur) = modified.duration_since(UNIX_EPOCH)
            {
                let nanos = dur.as_nanos();
                if nanos > *latest {
                    *latest = nanos;
                }
            }
            *count += 1;
        }
        Ok(())
    }
    walk(&abs, &abs, &mut latest, &mut count)?;
    Ok(format!("{latest}:{count}"))
}

pub fn app_router_view_stamp(route_root: &Path, frameworks: &[Framework]) -> Result<String, String> {
    let abs = fs::canonicalize(route_root).unwrap_or_else(|_| route_root.to_path_buf());
    let mut hasher = Sha256::new();
    fn walk(
        dir: &Path,
        root: &Path,
        frameworks: &[Framework],
        hasher: &mut Sha256,
    ) -> Result<(), String> {
        let mut entries: Vec<_> = fs::read_dir(dir)
            .map_err(|e| format!("bifrost: watch {}: {e}", dir.display()))?
            .collect::<Result<Vec<_>, _>>()
            .map_err(|e| format!("bifrost: watch {}: {e}", dir.display()))?;
        entries.sort_by_key(|e| e.file_name());
        for entry in entries {
            let path = entry.path();
            let name = entry.file_name();
            let Some(name_str) = name.to_str() else {
                continue;
            };
            if path.is_dir() {
                if path != root && matches!(name_str, ".git" | ".bifrost" | "node_modules") {
                    continue;
                }
                if name_str.starts_with('_') {
                    continue;
                }
                walk(&path, root, frameworks, hasher)?;
                continue;
            }
            if page_framework(name_str, frameworks).is_none()
                && route_view_framework(name_str, frameworks).is_none()
            {
                continue;
            }
            let rel = path.strip_prefix(root).unwrap_or(&path);
            let data = fs::read_to_string(&path).unwrap_or_default();
            let mut flags = 0u8;
            if re_default_export().is_match(&data) {
                flags |= 1;
            }
            if re_head_export().is_match(&data) {
                flags |= 2;
            }
            if re_metadata_export().is_match(&data) {
                flags |= 4;
            }
            if re_generate_metadata_export().is_match(&data) {
                flags |= 8;
            }
            hasher.update(path_to_slash(rel).as_bytes());
            hasher.update([0, flags, b'\n']);
        }
        Ok(())
    }
    walk(&abs, &abs, frameworks, &mut hasher)?;
    Ok(hex::encode(hasher.finalize()))
}
