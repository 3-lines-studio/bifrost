use axum::extract::{Path, Request};
use axum::RequestExt;
use bifrost::{LoaderError, PageData};
use serde::Serialize;

#[derive(Serialize)]
pub struct PostProps {
    pub slug: String,
    pub title: String,
}

pub async fn load(mut req: Request) -> Result<PageData<PostProps>, LoaderError> {
    let Path(slug) = req
        .extract_parts::<Path<String>>()
        .await
        .map_err(|_| LoaderError::not_found("missing slug"))?;
    if slug == "missing" {
        return Err(LoaderError::not_found("post not found"));
    }
    if slug == "boom" {
        return Err(LoaderError::internal("simulated loader crash"));
    }
    Ok(PageData::new(PostProps {
        title: format!("App Router Post: {slug}"),
        slug,
    }))
}
