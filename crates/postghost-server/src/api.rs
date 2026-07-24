use std::sync::Arc;

use axum::{
    extract::{Path, State},
    http::StatusCode,
    response::Json,
    routing::{get, patch, post},
    Router,
};
use chrono::Utc;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use uuid::Uuid;

use crate::config::ServerConfig;
use crate::iris::IrisClient;
use crate::storage::{ContentSummary, SqliteStorage};

pub struct AppState {
    pub storage: SqliteStorage,
    pub iris_client: IrisClient,
    pub config: ServerConfig,
}

pub fn build_router(state: AppState) -> Router {
    build_router_from_arc(Arc::new(state))
}

/// Build a router from an already-Arc'd state. Used when the server shares
/// the state with the background scheduler task.
pub fn build_router_from_arc(state: Arc<AppState>) -> Router {
    Router::new()
        .route("/health", get(health))
        .route("/api/v1/content", get(list_content).post(create_content))
        .route(
            "/api/v1/content/:id",
            get(get_content).delete(delete_content),
        )
        .route("/api/v1/content/:id/variants", post(create_variant))
        .route(
            "/api/v1/content/:id/state",
            patch(transition_workflow_state),
        )
        .route("/api/v1/schedule", get(list_schedule).post(create_schedule))
        .route("/api/v1/publish/:id", post(publish_content))
        .with_state(state)
}

// --- Health ---

async fn health(State(state): State<Arc<AppState>>) -> Json<Value> {
    let iris_ok = state.iris_client.health().await.unwrap_or(false);
    Json(json!({
        "status": "ok",
        "service": "postghost",
        "version": env!("CARGO_PKG_VERSION"),
        "iris_connected": iris_ok,
    }))
}

// --- Content CRUD ---

#[derive(Debug, Deserialize)]
pub struct CreateContentRequest {
    pub title: String,
    pub body: String,
    #[serde(default = "default_format")]
    pub format: String,
    #[serde(default)]
    pub tags: Vec<String>,
}

fn default_format() -> String {
    "markdown".to_string()
}

async fn create_content(
    State(state): State<Arc<AppState>>,
    Json(req): Json<CreateContentRequest>,
) -> Result<(StatusCode, Json<Value>), (StatusCode, String)> {
    let now = Utc::now();
    let id = Uuid::new_v4();
    let content = postghost::Content {
        id,
        title: req.title,
        body: req.body,
        format: serde_json::from_str(&format!("\"{}\"", req.format))
            .unwrap_or(postghost::ContentFormat::Markdown),
        tags: req.tags,
        created_at: now,
        updated_at: now,
        variants: vec![],
    };
    state
        .storage
        .save_content(&content)
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
    Ok((
        StatusCode::CREATED,
        Json(json!({
            "id": id,
            "title": content.title,
            "created_at": content.created_at.to_rfc3339(),
        })),
    ))
}

async fn list_content(
    State(state): State<Arc<AppState>>,
) -> Result<Json<Value>, (StatusCode, String)> {
    let items: Vec<ContentSummary> = state
        .storage
        .list_content()
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
    Ok(Json(json!({ "content": items })))
}

async fn get_content(
    State(state): State<Arc<AppState>>,
    Path(id): Path<String>,
) -> Result<Json<Value>, (StatusCode, String)> {
    let uuid = Uuid::parse_str(&id).map_err(|e| (StatusCode::BAD_REQUEST, e.to_string()))?;
    let content = state
        .storage
        .get_content(uuid)
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
    match content {
        Some(c) => Ok(Json(serde_json::to_value(&c).unwrap_or_default())),
        None => Err((StatusCode::NOT_FOUND, "Content not found".to_string())),
    }
}

async fn delete_content(
    State(state): State<Arc<AppState>>,
    Path(id): Path<String>,
) -> Result<StatusCode, (StatusCode, String)> {
    let uuid = Uuid::parse_str(&id).map_err(|e| (StatusCode::BAD_REQUEST, e.to_string()))?;
    state
        .storage
        .delete_content(uuid)
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
    Ok(StatusCode::NO_CONTENT)
}

// --- Workflow state transitions ---

#[derive(Debug, Deserialize)]
pub struct TransitionStateRequest {
    pub transition: postghost::WorkflowTransition,
}

/// Transition the workflow state of a content item.
///
/// Validates the transition using `WorkflowTransition::apply()`.
/// Returns 422 for invalid transitions, 404 if content not found.
async fn transition_workflow_state(
    State(state): State<Arc<AppState>>,
    Path(id): Path<String>,
    Json(req): Json<TransitionStateRequest>,
) -> Result<Json<Value>, (StatusCode, String)> {
    let content_id = Uuid::parse_str(&id).map_err(|e| (StatusCode::BAD_REQUEST, e.to_string()))?;

    // Atomically read-validate-write under a single storage lock.
    match state
        .storage
        .apply_workflow_transition(content_id, req.transition)
    {
        Ok(Some((prev, new))) => Ok(Json(json!({
            "content_id": content_id,
            "previous_state": prev,
            "new_state": new,
        }))),
        Ok(None) => Err((StatusCode::NOT_FOUND, "Content not found".to_string())),
        Err(e) => {
            let msg = e.to_string();
            if msg.contains("invalid transition") {
                Err((StatusCode::UNPROCESSABLE_ENTITY, msg))
            } else {
                Err((StatusCode::INTERNAL_SERVER_ERROR, msg))
            }
        }
    }
}

// --- Variants ---

#[derive(Debug, Deserialize)]
pub struct CreateVariantRequest {
    pub platform: String,
    pub formatted_text: String,
    #[serde(default)]
    pub metadata: Value,
}

async fn create_variant(
    State(state): State<Arc<AppState>>,
    Path(id): Path<String>,
    Json(req): Json<CreateVariantRequest>,
) -> Result<(StatusCode, Json<Value>), (StatusCode, String)> {
    let content_id = Uuid::parse_str(&id).map_err(|e| (StatusCode::BAD_REQUEST, e.to_string()))?;
    let platform: postghost::Platform =
        serde_json::from_str(&format!("\"{}\"", req.platform)).unwrap_or_default();
    let variant = postghost::PlatformVariant {
        platform: platform.clone(),
        formatted_text: req.formatted_text,
        metadata: req.metadata,
        formatted_at: Utc::now(),
    };
    state
        .storage
        .add_variant(content_id, &variant)
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
    Ok((
        StatusCode::CREATED,
        Json(json!({
            "content_id": content_id,
            "platform": serde_json::to_string(&platform).unwrap_or_default(),
            "formatted_at": variant.formatted_at.to_rfc3339(),
        })),
    ))
}

// --- Scheduling ---

#[derive(Debug, Deserialize)]
pub struct CreateScheduleRequest {
    pub content_id: String,
    pub platform: String,
    pub scheduled_for: String,
}

#[derive(Debug, Serialize)]
pub struct ScheduleResponse {
    pub id: String,
    pub content_id: String,
    pub platform: String,
    pub scheduled_for: String,
    pub status: String,
    pub created_at: String,
}

async fn create_schedule(
    State(state): State<Arc<AppState>>,
    Json(req): Json<CreateScheduleRequest>,
) -> Result<(StatusCode, Json<Value>), (StatusCode, String)> {
    let content_id =
        Uuid::parse_str(&req.content_id).map_err(|e| (StatusCode::BAD_REQUEST, e.to_string()))?;
    let scheduled_for = chrono::DateTime::parse_from_rfc3339(&req.scheduled_for)
        .map_err(|e| (StatusCode::BAD_REQUEST, e.to_string()))?
        .with_timezone(&Utc);
    let platform: postghost::Platform =
        serde_json::from_str(&format!("\"{}\"", req.platform)).unwrap_or_default();
    let now = Utc::now();
    let schedule = postghost::Schedule {
        id: Uuid::new_v4(),
        content_id,
        platform,
        scheduled_for,
        status: postghost::ScheduleStatus::Pending,
        created_at: now,
    };
    state
        .storage
        .save_schedule(&schedule)
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
    Ok((
        StatusCode::CREATED,
        Json(json!({
            "id": schedule.id,
            "content_id": schedule.content_id,
            "platform": serde_json::to_string(&schedule.platform).unwrap_or_default(),
            "scheduled_for": schedule.scheduled_for.to_rfc3339(),
            "status": "pending",
            "created_at": schedule.created_at.to_rfc3339(),
        })),
    ))
}

async fn list_schedule(
    State(state): State<Arc<AppState>>,
) -> Result<Json<Value>, (StatusCode, String)> {
    let pending = state
        .storage
        .list_pending_schedules()
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
    Ok(Json(json!({ "scheduled": pending })))
}

// --- Publishing via Iris ---

async fn publish_content(
    State(state): State<Arc<AppState>>,
    Path(id): Path<String>,
) -> Result<Json<Value>, (StatusCode, String)> {
    let content_id = Uuid::parse_str(&id).map_err(|e| (StatusCode::BAD_REQUEST, e.to_string()))?;
    let content = state
        .storage
        .get_content(content_id)
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?
        .ok_or((StatusCode::NOT_FOUND, "Content not found".to_string()))?;

    match state.iris_client.send_message(&id, &content.body).await {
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
