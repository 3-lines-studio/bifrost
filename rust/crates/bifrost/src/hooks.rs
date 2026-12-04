//! Lightweight observability hooks, `AppPlugin` extension point, and
//! asset header / error customization.

use crate::error::Error;
use axum::Router;
use axum::http::HeaderMap;
use axum::response::Response;
use std::sync::Arc;
use std::time::Duration;

/// Event emitted after a Server route loader completes.
#[derive(Debug, Clone)]
pub struct LoadEvent {
    pub pattern: String,
    pub duration: Duration,
    pub error: Option<String>,
}

/// Event emitted after renderer queue admission completes (or rejects on overload).
#[derive(Debug, Clone)]
pub struct QueueEvent {
    pub pattern: String,
    pub wait: Duration,
    pub error: Option<String>,
}

/// Event emitted after a renderer call completes.
#[derive(Debug, Clone)]
pub struct RenderEvent {
    pub pattern: String,
    pub duration: Duration,
    pub error: Option<String>,
}

/// Event emitted after a Server page response completes (buffered or streamed).
#[derive(Debug, Clone)]
pub struct ResponseEvent {
    pub pattern: String,
    pub status: u16,
    pub bytes: usize,
    pub duration: Duration,
    pub error: Option<String>,
}

pub type LoadHook = Arc<dyn Fn(&LoadEvent) + Send + Sync>;
pub type QueueHook = Arc<dyn Fn(&QueueEvent) + Send + Sync>;
pub type RenderHook = Arc<dyn Fn(&RenderEvent) + Send + Sync>;
pub type ResponseHook = Arc<dyn Fn(&ResponseEvent) + Send + Sync>;
pub type AssetHeaderHook = Arc<dyn Fn(&mut HeaderMap, bool) + Send + Sync>;
pub type ErrorHandler = Arc<dyn Fn(&str, &str) -> Response + Send + Sync>;

#[derive(Clone, Default)]
pub struct Hooks {
    pub load_hooks: Vec<LoadHook>,
    pub queue_hooks: Vec<QueueHook>,
    pub render_hooks: Vec<RenderHook>,
    pub response_hooks: Vec<ResponseHook>,
    pub asset_headers: Option<AssetHeaderHook>,
    pub error_handler: Option<ErrorHandler>,
}

impl Hooks {
    pub fn observe_load(&self, event: &LoadEvent) {
        for hook in &self.load_hooks {
            hook(event);
        }
    }

    pub fn observe_queue(&self, event: &QueueEvent) {
        for hook in &self.queue_hooks {
            hook(event);
        }
    }

    pub fn observe_render(&self, event: &RenderEvent) {
        for hook in &self.render_hooks {
            hook(event);
        }
    }

    pub fn observe_response(&self, event: &ResponseEvent) {
        for hook in &self.response_hooks {
            hook(event);
        }
    }
}

/// Extension point for adding Axum routes and runtime hooks during app
/// construction (Rust counterpart to Go's `bifrost.AppPlugin`).
///
/// Frontend plugins belong in `vite.config.ts`.
pub trait AppPlugin: Send + Sync {
    fn name(&self) -> &str;
    fn register(&self, registry: &mut AppRegistry) -> Result<(), Error>;
}

/// Typed server extension points passed to [`AppPlugin::register`].
pub struct AppRegistry {
    pub(crate) hooks: Hooks,
    pub(crate) routers: Vec<Router>,
}

impl AppRegistry {
    pub(crate) fn new(hooks: Hooks) -> Self {
        Self {
            hooks,
            routers: Vec::new(),
        }
    }

    /// Merges an `axum::Router` (API routes, health checks, or layered sub-routers)
    /// into the Bifrost application router.
    pub fn merge_router(&mut self, router: Router) -> &mut Self {
        self.routers.push(router);
        self
    }

    /// Registers a loader observation hook.
    pub fn on_load<F>(&mut self, hook: F) -> &mut Self
    where
        F: Fn(&LoadEvent) + Send + Sync + 'static,
    {
        self.hooks.load_hooks.push(Arc::new(hook));
        self
    }

    /// Registers a renderer queue admission observation hook.
    pub fn on_queue<F>(&mut self, hook: F) -> &mut Self
    where
        F: Fn(&QueueEvent) + Send + Sync + 'static,
    {
        self.hooks.queue_hooks.push(Arc::new(hook));
        self
    }

    /// Registers a renderer execution observation hook.
    pub fn on_render<F>(&mut self, hook: F) -> &mut Self
    where
        F: Fn(&RenderEvent) + Send + Sync + 'static,
    {
        self.hooks.render_hooks.push(Arc::new(hook));
        self
    }

    /// Registers a page response observation hook.
    pub fn on_response<F>(&mut self, hook: F) -> &mut Self
    where
        F: Fn(&ResponseEvent) + Send + Sync + 'static,
    {
        self.hooks.response_hooks.push(Arc::new(hook));
        self
    }

    /// Installs an asset response header hook. Only one hook may be registered.
    pub fn asset_headers<F>(&mut self, hook: F) -> Result<&mut Self, Error>
    where
        F: Fn(&mut HeaderMap, bool) + Send + Sync + 'static,
    {
        if self.hooks.asset_headers.is_some() {
            return Err(Error::new("asset header hook already registered"));
        }
        self.hooks.asset_headers = Some(Arc::new(hook));
        Ok(self)
    }

    /// Installs a custom SSR error response handler. Only one handler may be registered.
    pub fn handle_errors<F>(&mut self, handler: F) -> Result<&mut Self, Error>
    where
        F: Fn(&str, &str) -> Response + Send + Sync + 'static,
    {
        if self.hooks.error_handler.is_some() {
            return Err(Error::new("error handler already registered"));
        }
        self.hooks.error_handler = Some(Arc::new(handler));
        Ok(self)
    }
}
