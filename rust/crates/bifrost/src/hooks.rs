//! Lightweight observability hooks and asset header / error customization.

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

/// Event emitted after a renderer call completes.
#[derive(Debug, Clone)]
pub struct RenderEvent {
    pub pattern: String,
    pub duration: Duration,
    pub error: Option<String>,
}

pub type LoadHook = Arc<dyn Fn(&LoadEvent) + Send + Sync>;
pub type RenderHook = Arc<dyn Fn(&RenderEvent) + Send + Sync>;
pub type AssetHeaderHook = Arc<dyn Fn(&mut HeaderMap, bool) + Send + Sync>;
pub type ErrorHandler = Arc<dyn Fn(&str, &str) -> Response + Send + Sync>;

#[derive(Clone, Default)]
pub struct Hooks {
    pub load_hooks: Vec<LoadHook>,
    pub render_hooks: Vec<RenderHook>,
    pub asset_headers: Option<AssetHeaderHook>,
    pub error_handler: Option<ErrorHandler>,
}

impl Hooks {
    pub fn observe_load(&self, event: &LoadEvent) {
        for hook in &self.load_hooks {
            hook(event);
        }
    }

    pub fn observe_render(&self, event: &RenderEvent) {
        for hook in &self.render_hooks {
            hook(event);
        }
    }
}
