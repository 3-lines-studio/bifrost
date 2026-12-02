use axum::extract::{Query, Request};
use axum::RequestExt;
use bifrost::{LoaderError, PageData, TS};
use serde::Serialize;
use std::collections::HashMap;
use std::sync::atomic::Ordering;

#[derive(Serialize, TS)]
#[ts(crate = "bifrost::ts_rs")]
pub struct HomeProps {
    pub name: String,
    pub count: i64,
}

pub async fn load(mut req: Request) -> Result<PageData<HomeProps>, LoaderError> {
    let Query(query) = req
        .extract_parts::<Query<HashMap<String, String>>>()
        .await
        .unwrap_or(Query(HashMap::new()));
    let name = query
        .get("name")
        .filter(|s| !s.is_empty())
        .cloned()
        .unwrap_or_else(|| "World".to_string());
    Ok(PageData::new(HomeProps {
        name,
        count: crate::store::COUNTER.load(Ordering::Relaxed),
    }))
}
