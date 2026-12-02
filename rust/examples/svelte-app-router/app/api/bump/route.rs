use axum::Json;
use std::sync::atomic::Ordering;

pub async fn get() -> Json<serde_json::Value> {
    let count = crate::store::COUNTER.load(Ordering::Relaxed);
    Json(serde_json::json!({ "count": count }))
}

pub async fn post() -> Json<serde_json::Value> {
    let next = crate::store::COUNTER.fetch_add(1, Ordering::Relaxed) + 1;
    Json(serde_json::json!({ "count": next }))
}
