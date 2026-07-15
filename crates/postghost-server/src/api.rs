use axum::{
    extract::State,
    http::StatusCode,
    response::Json,
    routing::{get, post},
    Router,
};
use serde_json::{json, Value};
use std::sync::Arc;

use crate::config::ServerConfig;
use crate::iris::IrisClient;

pub struct AppState {
    pub iris_client: IrisClient,
    pub config: ServerConfig,
}

pub fn build_router(state: AppState) -> Router {
    let state = Arc::new(state);
    Router::new()
        .route("/health", get(health))
        .route("/api/v1/content", get(list_content).post(create_content))
        .route("/api/v1/content/:id", get(get_content))
        .route("/api/v1/content/:id/variants", post(create_variant))
        .route("/api/v1/schedule", get(list_schedule).post(create_schedule))
        .route("/api/v1/publish/:id", post(publish_content))
        .with_state(state)
}

async fn health(State(_state): State<Arc<AppState>>) -> Json<Value> {
    Json(json!({
        "status": "ok",
        "service": "postghost",
        "version": env!("CARGO_PKG_VERSION"),
    }))
}

async fn list_content(State(_state): State<Arc<AppState>>) -> Json<Value> {
    Json(json!({ "content": [] }))
}

async fn create_content(
    State(_state): State<Arc<AppState>>,
    Json(body): Json<Value>,
) -> Result<Json<Value>, StatusCode> {
    Ok(Json(json!({
        "id": uuid::Uuid::new_v4(),
        "received": body,
    })))
}

async fn get_content(
    State(_state): State<Arc<AppState>>,
    axum::extract::Path(id): axum::extract::Path<String>,
) -> Json<Value> {
    Json(json!({ "id": id, "message": "not found" }))
}

async fn create_variant(
    State(_state): State<Arc<AppState>>,
    axum::extract::Path(id): axum::extract::Path<String>,
    Json(body): Json<Value>,
) -> Result<Json<Value>, StatusCode> {
    Ok(Json(json!({
        "content_id": id,
        "variant": body,
    })))
}

async fn list_schedule(State(_state): State<Arc<AppState>>) -> Json<Value> {
    Json(json!({ "scheduled": [] }))
}

async fn create_schedule(
    State(_state): State<Arc<AppState>>,
    Json(body): Json<Value>,
) -> Result<Json<Value>, StatusCode> {
    Ok(Json(json!({
        "id": uuid::Uuid::new_v4(),
        "schedule": body,
    })))
}

async fn publish_content(
    State(state): State<Arc<AppState>>,
    axum::extract::Path(id): axum::extract::Path<String>,
) -> Result<Json<Value>, (StatusCode, String)> {
    match state.iris_client.send_message(&id, "").await {
        Ok(resp) => Ok(Json(json!({
            "content_id": id,
            "status": "published",
            "iris_response": resp,
        }))),
        Err(e) => Err((
            StatusCode::BAD_GATEWAY,
            format!("Iris publish failed: {}", e),
        )),
    }
}
