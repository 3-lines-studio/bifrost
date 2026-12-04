use axum::Router;
use axum::http::HeaderValue;
use axum::routing::get;
use bifrost::{AppPlugin, AppRegistry, Builder, Error};

struct ExamplePlugin;

impl AppPlugin for ExamplePlugin {
    fn name(&self) -> &str {
        "example"
    }

    fn register(&self, registry: &mut AppRegistry) -> Result<(), Error> {
        registry.merge_router(Router::new().route("/_plugin/health", get(|| async { "ok" })));
        registry.asset_headers(|headers, _is_public| {
            headers.insert("x-bifrost-plugin", HeaderValue::from_static("active"));
        })?;
        Ok(())
    }
}

pub fn configure_builder(builder: Builder) -> Builder {
    builder.use_plugin(ExamplePlugin)
}
