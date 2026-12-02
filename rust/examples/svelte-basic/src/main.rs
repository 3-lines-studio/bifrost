use axum::extract::{Path, Query, Request};
use axum::routing::get;
use axum::{Json, RequestExt, Router};
use bifrost::{Bifrost, Document, LoaderError, PageData, StaticPage, TS};
use include_dir::{include_dir, Dir};
use serde::Serialize;
use std::collections::HashMap;

static ASSETS: Dir<'_> = include_dir!("$CARGO_MANIFEST_DIR/.bifrost");

#[derive(Serialize, TS)]
#[ts(crate = "bifrost::ts_rs")]
struct HomeProps {
    name: String,
    items: Vec<String>,
}

#[derive(Serialize, TS)]
#[ts(crate = "bifrost::ts_rs")]
struct PostProps {
    slug: String,
    title: String,
    body: String,
}

async fn load_home(mut req: Request) -> Result<PageData<HomeProps>, LoaderError> {
    let Query(query) = req
        .extract_parts::<Query<HashMap<String, String>>>()
        .await
        .unwrap_or(Query(HashMap::new()));
    let name = query
        .get("name")
        .filter(|s| !s.is_empty())
        .cloned()
        .unwrap_or_else(|| "World".to_string());
    let items = vec![
        "Axum + Tokio HTTP server".into(),
        "Bun IPC SSR behind trait Renderer".into(),
        "Svelte 5 compiled by Vite".into(),
    ];
    Ok(PageData::new(HomeProps { name, items }).document(Document {
        lang: "en".into(),
        ..Default::default()
    }))
}

async fn load_post(mut req: Request) -> Result<PageData<PostProps>, LoaderError> {
    let Path(slug) = req
        .extract_parts::<Path<String>>()
        .await
        .map_err(|_| LoaderError::not_found("missing slug"))?;
    Ok(PageData::new(PostProps {
        title: format!("Post: {slug}"),
        body: format!("Server-rendered by Rust + Svelte 5 for slug `{slug}`."),
        slug,
    }))
}

async fn generate_blog() -> Result<Vec<StaticPage>, bifrost::Error> {
    let slugs = ["welcome", "rust-and-svelte"];
    let mut pages = Vec::with_capacity(slugs.len());
    for slug in slugs {
        let props = PostProps {
            slug: slug.into(),
            title: format!("Static Blog: {slug}"),
            body: format!("Prerendered at build time for `{slug}`."),
        };
        pages.push(StaticPage::with_props(format!("/blog/{slug}"), &props)?);
    }
    Ok(pages)
}

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let app = Bifrost::builder()
        .framework("svelte")
        .assets(&ASSETS)
        .server_typed("/{$}", "pages/home.svelte", load_home)
        .with_navigation()
        .server_typed("/post/{slug}", "pages/post.svelte", load_post)
        .with_navigation()
        .static_page("/about", "pages/about.svelte")
        .static_pages("/blog/{slug}", "pages/post.svelte", generate_blog)
        .with_props_type::<PostProps>()
        .client("/app", "pages/app.svelte")
        .build()
        .await?;

    if bifrost::building() {
        return Ok(());
    }

    let router = Router::new()
        .route(
            "/api/health",
            get(|| async { Json(serde_json::json!({"ok": true, "runtime": "rust"})) }),
        )
        .merge(app.router());

    bifrost::serve(app.resolve_markdown(router)).await?;
    Ok(())
}
