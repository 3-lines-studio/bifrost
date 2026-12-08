//! Bifrost for Rust — serve Vite-built Svelte, React, and SolidJS pages from
//! an ordinary Axum application with Bun SSR, static prerendering, typegen,
//! Markdown resolution, observability hooks, systemd socket activation, and
//! single-binary asset embedding.
//!
//! Most applications should use the file-based **App Router** under `app/`
//! (scaffolded with `bifrost init`), where `app/**/page.svelte` (or `page.tsx`),
//! `page.rs`, `layout.rs`, `route.rs`, `middleware.rs`, and `server.rs` are
//! discovered automatically and `src/main.rs` simply includes the generated
//! router. [`Bifrost::builder`] is the low-level programmatic runtime API
//! targeted by the App Router code generator and advanced custom embeddings.

pub mod app_router;
pub mod circuit_breaker;
pub mod ctx;
pub mod dochtml;
pub mod error;
pub mod hooks;
pub mod markdown;
pub mod phase;
pub mod protocol;
pub mod renderer;
pub mod runtime;
pub mod serve;
pub mod typegen;

pub use axum;
pub use circuit_breaker::{BinomialBreaker, BinomialBreakerConfig, BreakerState};
pub use ctx::{Ctx, IntoPageData, LoaderResult, prelude};
pub use dochtml::Document;
pub use error::{Error, LoaderError};
pub use hooks::{
    AppPlugin, AppRegistry, AssetHeaderHook, ErrorHandler, Hooks, LoadEvent, LoadHook, QueueEvent,
    QueueHook, RenderEvent, RenderHook, ResponseEvent, ResponseHook,
};
pub use include_dir::{self, Dir};
pub use phase::building;
pub use protocol::RuntimeLimits as Limits;
pub use renderer::{
    BunIpcRenderer, PressureSnapshot, RenderError, RenderOutput, RenderRequest, Renderer,
};
pub use runtime::redirect_trailing_slash;
pub use serde;
pub use serde_json;
pub use serve::serve;
pub use tokio;
#[cfg(feature = "typegen")]
pub use ts_rs;
#[cfg(feature = "typegen")]
pub use ts_rs::TS;

/// Runs a Bifrost application future on a Tokio runtime.
/// Automatically uses a lightweight single-threaded runtime (`current_thread`)
/// on 1-vCPU containers or when `BIFROST_SINGLE_THREAD=1`, and `multi_thread`
/// otherwise. Used by generated App Router entrypoints so user crates don't
/// need a direct `tokio` dependency in `Cargo.toml`.
pub fn run<F>(fut: F) -> Result<(), Box<dyn std::error::Error>>
where
    F: Future<Output = Result<(), Box<dyn std::error::Error>>>,
{
    let single_thread = std::env::var("BIFROST_SINGLE_THREAD")
        .ok()
        .as_deref()
        == Some("1")
        || std::thread::available_parallelism()
            .map(|n| n.get() <= 1)
            .unwrap_or(false);
    let rt = if single_thread {
        tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()?
    } else {
        tokio::runtime::Builder::new_multi_thread()
            .enable_all()
            .build()?
    };
    rt.block_on(fut)
}

use axum::Router;
use axum::extract::Request;
use axum::http::{HeaderMap, StatusCode};
use markdown::ResolveMarkdown;
use protocol::{GeneratedPage, RouteSpec, make_build_spec};
use runtime::{BoxLoader, CacheControlFn, LoadedPage, RouteDecl, RouteKind, Runtime};
use serde::Serialize;
use std::collections::{HashMap, HashSet};
use std::future::Future;
use std::path::PathBuf;
use std::pin::Pin;
use std::sync::Arc;

/// Data returned from a Server route loader.
pub struct PageData<T: Serialize> {
    pub props: T,
    pub document: Document,
    pub status: StatusCode,
    pub headers: HeaderMap,
}

impl<T: Serialize> PageData<T> {
    pub fn new(props: T) -> Self {
        Self {
            props,
            document: Document::default(),
            status: StatusCode::OK,
            headers: HeaderMap::new(),
        }
    }

    pub fn document(mut self, document: Document) -> Self {
        self.document = document;
        self
    }

    pub fn status(mut self, status: StatusCode) -> Self {
        self.status = status;
        self
    }

    pub fn headers(mut self, headers: HeaderMap) -> Self {
        self.headers = headers;
        self
    }
}

/// Static page specification emitted during `bifrost build` (`generate` phase).
pub struct StaticPage {
    pub path: String,
    pub props_json: Vec<u8>,
    pub document: Document,
}

impl StaticPage {
    pub fn new(path: impl Into<String>) -> Self {
        Self {
            path: path.into(),
            props_json: b"{}".to_vec(),
            document: Document::default(),
        }
    }

    pub fn with_props<T: Serialize>(path: impl Into<String>, props: &T) -> Result<Self, Error> {
        let props_json = serde_json::to_vec(props)?;
        if props_json.first() != Some(&b'{') {
            return Err(Error::new("page props must be a JSON object"));
        }
        Ok(Self {
            path: path.into(),
            props_json,
            document: Document::default(),
        })
    }

    pub fn document(mut self, document: Document) -> Self {
        self.document = document;
        self
    }
}

type BoxGenerator = Arc<
    dyn Fn() -> Pin<Box<dyn Future<Output = Result<Vec<StaticPage>, Error>> + Send>> + Send + Sync,
>;

struct PendingRoute {
    pattern: String,
    view: String,
    kind: RouteKind,
    framework: Option<String>,
    generator: Option<BoxGenerator>,
    props_ts: Option<String>,
    max_concurrency: Option<usize>,
}

/// Low-level programmatic builder for a [`Bifrost`] application.
///
/// Most applications should use the file-based App Router (`app/`) instead of
/// wiring routes manually with `Bifrost::builder()`. This builder is the
/// underlying runtime API used by generated App Router mains and advanced
/// custom host embeddings.
pub struct Builder {
    framework: String,
    source_root: Option<PathBuf>,
    assets: Option<&'static Dir<'static>>,
    routes: Vec<PendingRoute>,
    render_concurrency: usize,
    render_queue: usize,
    max_route_concurrency: usize,
    limits: Limits,
    hooks: Hooks,
    plugins: Vec<Box<dyn AppPlugin>>,
    custom_renderer: Option<Arc<dyn Renderer>>,
}

impl Default for Builder {
    fn default() -> Self {
        Self::new()
    }
}

impl Builder {
    pub fn new() -> Self {
        Self {
            framework: "svelte".to_string(),
            source_root: None,
            assets: None,
            routes: Vec::new(),
            render_concurrency: 2,
            render_queue: 64,
            max_route_concurrency: 0,
            limits: Limits::default(),
            hooks: Hooks::default(),
            plugins: Vec::new(),
            custom_renderer: None,
        }
    }

    /// Selects the frontend view framework (`"svelte"`, `"react"`, or `"solid"`).
    /// Defaults to `"svelte"`.
    pub fn framework(mut self, framework: impl Into<String>) -> Self {
        self.framework = framework.into();
        self
    }

    /// Sets the directory against which view paths resolve (defaults to current working dir).
    pub fn source_root(mut self, root: impl Into<PathBuf>) -> Self {
        self.source_root = Some(root.into());
        self
    }

    /// Supplies the embedded `.bifrost` asset directory produced by `bifrost build`.
    pub fn assets(mut self, assets: &'static Dir<'static>) -> Self {
        self.assets = Some(assets);
        self
    }

    /// Number of isolated production Bun renderer workers (defaults to 2).
    pub fn render_concurrency(mut self, count: usize) -> Self {
        self.render_concurrency = count.max(1);
        self
    }

    /// Maximum queued SSR requests waiting on worker capacity (defaults to 64).
    pub fn render_queue(mut self, queue: usize) -> Self {
        self.render_queue = queue;
        self
    }

    /// Default per-route concurrency cap (0 = unlimited). Prevents a single slow
    /// SSR route from starving fast routes under load.
    pub fn max_route_concurrency(mut self, limit: usize) -> Self {
        self.max_route_concurrency = limit;
        self
    }

    /// Overrides the default props/head/frame byte limits.
    pub fn limits(mut self, limits: Limits) -> Self {
        self.limits = limits;
        self
    }

    /// Registers an observability hook invoked after each Server route loader completes.
    pub fn on_load<F>(mut self, hook: F) -> Self
    where
        F: Fn(&LoadEvent) + Send + Sync + 'static,
    {
        self.hooks.load_hooks.push(Arc::new(hook));
        self
    }

    /// Registers an observability hook invoked after renderer queue admission completes.
    pub fn on_queue<F>(mut self, hook: F) -> Self
    where
        F: Fn(&QueueEvent) + Send + Sync + 'static,
    {
        self.hooks.queue_hooks.push(Arc::new(hook));
        self
    }

    /// Registers an observability hook invoked after each SSR renderer call completes.
    pub fn on_render<F>(mut self, hook: F) -> Self
    where
        F: Fn(&RenderEvent) + Send + Sync + 'static,
    {
        self.hooks.render_hooks.push(Arc::new(hook));
        self
    }

    /// Registers an observability hook invoked after each Server page response completes.
    pub fn on_response<F>(mut self, hook: F) -> Self
    where
        F: Fn(&ResponseEvent) + Send + Sync + 'static,
    {
        self.hooks.response_hooks.push(Arc::new(hook));
        self
    }

    /// Registers an [`AppPlugin`] whose hooks and routers are applied during [`Builder::build`].
    pub fn use_plugin<P: AppPlugin + 'static>(mut self, plugin: P) -> Self {
        self.plugins.push(Box::new(plugin));
        self
    }

    /// Registers a hook that can add or modify headers on built and public assets.
    pub fn asset_headers<F>(mut self, hook: F) -> Self
    where
        F: Fn(&mut HeaderMap, bool) + Send + Sync + 'static,
    {
        self.hooks.asset_headers = Some(Arc::new(hook));
        self
    }

    /// Registers a custom error response handler for SSR failures.
    pub fn on_error<F>(mut self, handler: F) -> Self
    where
        F: Fn(&str, &str) -> axum::response::Response + Send + Sync + 'static,
    {
        self.hooks.error_handler = Some(Arc::new(handler));
        self
    }

    /// Plugs in a custom [`Renderer`] implementation (for testing or alternative JS engines).
    pub fn renderer(mut self, renderer: Arc<dyn Renderer>) -> Self {
        self.custom_renderer = Some(renderer);
        self
    }

    /// Registers a Server-rendered (SSR) route with an async loader.
    pub fn server<F, Fut, T>(
        mut self,
        pattern: impl Into<String>,
        view: impl Into<String>,
        loader: F,
    ) -> Self
    where
        F: Fn(Request) -> Fut + Send + Sync + 'static,
        Fut: Future<Output = Result<PageData<T>, LoaderError>> + Send + 'static,
        T: Serialize + Send + 'static,
    {
        let boxed = box_loader(loader);
        self.routes.push(PendingRoute {
            pattern: pattern.into(),
            view: view.into(),
            kind: RouteKind::Server {
                loader: Some(boxed),
                cache_control: None,
                cache_fn: None,
                navigation: false,
            },
            framework: None,
            generator: None,
            props_ts: None,
            max_concurrency: None,
        });
        self
    }

    /// Registers a Server-rendered (SSR) route whose props implement [`TS`],
    /// automatically generating typed `PageProps<P>` in `bifrost.d.ts` for Svelte/TS.
    #[cfg(feature = "typegen")]
    pub fn server_typed<F, Fut, T>(
        mut self,
        pattern: impl Into<String>,
        view: impl Into<String>,
        loader: F,
    ) -> Self
    where
        F: Fn(Request) -> Fut + Send + Sync + 'static,
        Fut: Future<Output = Result<PageData<T>, LoaderError>> + Send + 'static,
        T: Serialize + TS + Send + 'static,
    {
        let boxed = box_loader(loader);
        self.routes.push(PendingRoute {
            pattern: pattern.into(),
            view: view.into(),
            kind: RouteKind::Server {
                loader: Some(boxed),
                cache_control: None,
                cache_fn: None,
                navigation: false,
            },
            framework: None,
            generator: None,
            props_ts: Some(T::inline()),
            max_concurrency: None,
        });
        self
    }

    /// Registers a Server-rendered (SSR) route using a pre-boxed [`runtime::BoxLoader`]
    /// (used by generated App Router entrypoints).
    pub fn server_raw(
        mut self,
        pattern: impl Into<String>,
        view: impl Into<String>,
        loader: BoxLoader,
    ) -> Self {
        self.routes.push(PendingRoute {
            pattern: pattern.into(),
            view: view.into(),
            kind: RouteKind::Server {
                loader: Some(loader),
                cache_control: None,
                cache_fn: None,
                navigation: false,
            },
            framework: None,
            generator: None,
            props_ts: None,
            max_concurrency: None,
        });
        self
    }

    /// Registers a Server-rendered (SSR) route without a loader (renders with `{}`).
    pub fn server_page(mut self, pattern: impl Into<String>, view: impl Into<String>) -> Self {
        self.routes.push(PendingRoute {
            pattern: pattern.into(),
            view: view.into(),
            kind: RouteKind::Server {
                loader: None,
                cache_control: None,
                cache_fn: None,
                navigation: false,
            },
            framework: None,
            generator: None,
            props_ts: None,
            max_concurrency: None,
        });
        self
    }

    /// Registers a Static prerendered route at its exact path.
    pub fn static_page(mut self, pattern: impl Into<String>, view: impl Into<String>) -> Self {
        self.routes.push(PendingRoute {
            pattern: pattern.into(),
            view: view.into(),
            kind: RouteKind::Static,
            framework: None,
            generator: None,
            props_ts: None,
            max_concurrency: None,
        });
        self
    }

    /// Registers a Static prerendered route with an async page generator.
    pub fn static_pages<F, Fut>(
        mut self,
        pattern: impl Into<String>,
        view: impl Into<String>,
        generator: F,
    ) -> Self
    where
        F: Fn() -> Fut + Send + Sync + 'static,
        Fut: Future<Output = Result<Vec<StaticPage>, Error>> + Send + 'static,
    {
        let boxed: BoxGenerator = Arc::new(move || Box::pin(generator()));
        self.routes.push(PendingRoute {
            pattern: pattern.into(),
            view: view.into(),
            kind: RouteKind::Static,
            framework: None,
            generator: Some(boxed),
            props_ts: None,
            max_concurrency: None,
        });
        self
    }

    /// Registers a Client-only (SPA mount) route.
    pub fn client(mut self, pattern: impl Into<String>, view: impl Into<String>) -> Self {
        self.routes.push(PendingRoute {
            pattern: pattern.into(),
            view: view.into(),
            kind: RouteKind::Client,
            framework: None,
            generator: None,
            props_ts: None,
            max_concurrency: None,
        });
        self
    }

    /// Enables client-side navigation (`virtual:bifrost/navigation`) on the most
    /// recently added Server route.
    pub fn with_navigation(mut self) -> Self {
        if let Some(last) = self.routes.last_mut()
            && let RouteKind::Server {
                ref mut navigation, ..
            } = last.kind
        {
            *navigation = true;
        }
        self
    }

    /// Overrides the view framework (`"svelte"`, `"react"`, or `"solid"`) on the most
    /// recently added route when mixing frameworks in one application.
    pub fn with_framework(mut self, framework: impl Into<String>) -> Self {
        if let Some(last) = self.routes.last_mut() {
            last.framework = Some(framework.into());
        }
        self
    }

    /// Sets a custom `Cache-Control` header on the most recently added Server route
    /// (for example `"public, s-maxage=60"`).
    pub fn with_cache(mut self, value: impl Into<String>) -> Self {
        if let Some(last) = self.routes.last_mut()
            && let RouteKind::Server {
                ref mut cache_control,
                ..
            } = last.kind
        {
            *cache_control = Some(value.into());
        }
        self
    }

    /// Sets a per-request dynamic `Cache-Control` resolver on the most recently added Server route.
    /// Returning `None` or an empty string falls back to the route's static/default `Cache-Control`.
    pub fn with_cache_fn<F>(mut self, resolver: F) -> Self
    where
        F: Fn(&Request) -> Option<String> + Send + Sync + 'static,
    {
        let boxed: CacheControlFn = Arc::new(resolver);
        if let Some(last) = self.routes.last_mut()
            && let RouteKind::Server {
                ref mut cache_fn, ..
            } = last.kind
        {
            *cache_fn = Some(boxed);
        }
        self
    }

    /// Sets a per-route SSR concurrency cap on the most recently added route
    /// (overrides [`Builder::max_route_concurrency`]).
    pub fn with_max_concurrency(mut self, limit: usize) -> Self {
        if let Some(last) = self.routes.last_mut() {
            last.max_concurrency = Some(limit);
        }
        self
    }

    /// Attaches a TypeScript props type (`T: TS`) to the most recently added route.
    #[cfg(feature = "typegen")]
    pub fn with_props_type<T: TS>(mut self) -> Self {
        if let Some(last) = self.routes.last_mut() {
            last.props_ts = Some(T::inline());
        }
        self
    }

    /// Validates declarations, handles `BIFROST_PHASE=describe|generate` if active,
    /// emits `bifrost.d.ts` during `describe`, and compiles the production or
    /// development runtime.
    pub async fn build(self) -> Result<Bifrost, Error> {
        let source_root = match self.source_root {
            Some(p) => std::fs::canonicalize(&p).unwrap_or(p),
            None => std::env::current_dir()?,
        };
        let source_root_str = source_root.to_string_lossy().into_owned();

        let default_fw = normalize_framework(&self.framework)?;
        let mut seen = HashSet::with_capacity(self.routes.len());
        let mut spec_routes = Vec::with_capacity(self.routes.len());
        let mut props_ts = HashMap::new();
        let mut has_react = false;
        let mut has_solid = false;

        for r in &self.routes {
            if !r.pattern.starts_with('/') {
                return Err(Error::new(format!(
                    "route pattern {:?} must start with /",
                    r.pattern
                )));
            }
            if !seen.insert(r.pattern.clone()) {
                return Err(Error::new(format!(
                    "duplicate route pattern {:?}",
                    r.pattern
                )));
            }
            let route_fw = match r.framework.as_deref() {
                Some(raw) if !raw.is_empty() => normalize_framework(raw)?,
                _ => default_fw,
            };
            match route_fw {
                "react" => has_react = true,
                "solid" => has_solid = true,
                _ => {}
            }
            if has_react && has_solid {
                return Err(Error::new(
                    "cannot mix \"react\" and \"solid\" routes in the same app",
                ));
            }
            let spec_framework = if route_fw == default_fw {
                String::new()
            } else {
                route_fw.to_string()
            };
            let (kind, navigation) = match r.kind {
                RouteKind::Server { navigation, .. } => ("server", navigation),
                RouteKind::Static => ("static", false),
                RouteKind::Client => ("client", false),
            };
            if let Some(ref ts) = r.props_ts {
                props_ts.insert(r.pattern.clone(), ts.clone());
            }
            spec_routes.push(RouteSpec {
                pattern: r.pattern.clone(),
                view: r.view.clone(),
                kind: kind.to_string(),
                framework: spec_framework,
                navigation,
            });
        }

        let (spec, spec_hash) = make_build_spec(default_fw, spec_routes)?;

        if let Some(active) = phase::active_phase() {
            match active.as_str() {
                "describe" => {
                    typegen::write_types(&source_root, &spec.routes, &props_ts)?;
                    phase::write_describe(spec, spec_hash, source_root_str, self.limits)?;
                    return Ok(Bifrost { runtime: None });
                }
                "generate" => {
                    let mut pages = Vec::new();
                    for r in &self.routes {
                        if !matches!(r.kind, RouteKind::Static) {
                            continue;
                        }
                        let raw_pages = match &r.generator {
                            Some(generator) => generator().await?,
                            None => vec![StaticPage::new(exact_pattern_path(&r.pattern))],
                        };
                        for page in raw_pages {
                            let doc = page.document.normalize()?;
                            let raw_str = String::from_utf8(page.props_json)
                                .map_err(|e| Error::new(e.to_string()))?;
                            let raw_val = serde_json::value::RawValue::from_string(raw_str)?;
                            pages.push(GeneratedPage {
                                pattern: r.pattern.clone(),
                                path: page.path,
                                props: raw_val,
                                document: doc,
                            });
                        }
                    }
                    pages.sort_by(|a, b| {
                        a.pattern.cmp(&b.pattern).then_with(|| a.path.cmp(&b.path))
                    });
                    phase::write_generate(spec_hash, self.limits, pages)?;
                    return Ok(Bifrost { runtime: None });
                }
                other => {
                    return Err(Error::new(format!("unknown build phase {other:?}")));
                }
            }
        }

        let assets = self
            .assets
            .ok_or_else(|| Error::new("Builder::assets is required outside build phases"))?;

        let default_route_cap = (self.max_route_concurrency > 0).then_some(self.max_route_concurrency);
        let decls = self
            .routes
            .into_iter()
            .map(|r| RouteDecl {
                pattern: r.pattern,
                view: r.view,
                kind: r.kind,
                framework: r.framework,
                max_concurrency: r.max_concurrency.or(default_route_cap),
            })
            .collect();

        let mut registry = AppRegistry::new(self.hooks);
        let mut plugin_names = HashSet::with_capacity(self.plugins.len());
        for plugin in &self.plugins {
            let name = plugin.name().trim();
            if name.is_empty() {
                return Err(Error::new("plugin name is required"));
            }
            if !plugin_names.insert(name.to_string()) {
                return Err(Error::new(format!("duplicate plugin {name:?}")));
            }
            plugin
                .register(&mut registry)
                .map_err(|e| Error::new(format!("plugin {name:?}: {e}")))?;
        }
        let hooks = registry.hooks;
        let plugin_routers = registry.routers;

        let runtime = runtime::compile_runtime(
            assets,
            &self.framework,
            &spec_hash,
            decls,
            self.render_concurrency,
            self.render_queue,
            self.limits,
            hooks,
            plugin_routers,
            self.custom_renderer,
        )
        .await?;

        Ok(Bifrost {
            runtime: Some(runtime),
        })
    }
}

fn box_loader<F, Fut, T>(loader: F) -> BoxLoader
where
    F: Fn(Request) -> Fut + Send + Sync + 'static,
    Fut: Future<Output = Result<PageData<T>, LoaderError>> + Send + 'static,
    T: Serialize + Send + 'static,
{
    Arc::new(move |req| {
        let fut = loader(req);
        Box::pin(async move {
            let page = fut.await?;
            let props_json = serde_json::to_vec(&page.props)
                .map_err(|e| LoaderError::internal(format!("encode page props: {e}")))?;
            if props_json.first() != Some(&b'{') {
                return Err(LoaderError::internal("page props must be a JSON object"));
            }
            let document = page
                .document
                .normalize()
                .map_err(|e| LoaderError::internal(e.to_string()))?;
            Ok(LoadedPage {
                props_json,
                document,
                status: page.status,
                headers: page.headers,
                error_fallbacks: 0,
            })
        })
    })
}

fn normalize_framework(raw: &str) -> Result<&'static str, Error> {
    match raw {
        "" | "svelte" => Ok("svelte"),
        "react" => Ok("react"),
        "solid" => Ok("solid"),
        other => Err(Error::new(format!("unsupported view framework {other:?}"))),
    }
}

fn exact_pattern_path(pattern: &str) -> String {
    if pattern == "/{$}" {
        "/".to_string()
    } else if let Some(prefix) = pattern.strip_suffix("{$}") {
        prefix.to_string()
    } else {
        pattern.to_string()
    }
}

/// Compiled Bifrost application ready to mount onto an `axum::Router`.
pub struct Bifrost {
    runtime: Option<Runtime>,
}

impl Bifrost {
    pub fn builder() -> Builder {
        Builder::new()
    }

    /// Returns the `axum::Router` serving all Bifrost pages, assets, and health
    /// endpoints. Merge this into your own `axum::Router`, then wrap with
    /// [`Bifrost::resolve_markdown`] to also enable `.md` path suffixes.
    pub fn router(&self) -> Router {
        self.runtime
            .as_ref()
            .expect(
                "bifrost: cannot call router() during build phase; check bifrost::building() first",
            )
            .router
            .clone()
    }

    /// Returns a point-in-time autoscaling pressure snapshot from the SSR renderer
    /// (Little's Law offered load per slot).
    pub fn pressure(&self) -> PressureSnapshot {
        self.runtime
            .as_ref()
            .and_then(|rt| rt.renderer.as_ref())
            .map(|r| r.pressure())
            .unwrap_or_default()
    }

    /// Wraps a composed `axum::Router` so `<server-route>.md` requests are
    /// rewritten before Axum routing (matching Go's `app.ResolveMarkdown(mux)`).
    pub fn resolve_markdown<S>(&self, service: S) -> ResolveMarkdown<S> {
        let matcher = Arc::clone(
            &self
                .runtime
                .as_ref()
                .expect("bifrost: cannot call resolve_markdown() during build phase")
                .markdown_matcher,
        );
        ResolveMarkdown::new(service, matcher)
    }
}
