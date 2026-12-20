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

pub fn build_router(state: AppState) -> anyhow::Result<Router> {
    build_router_from_arc(Arc::new(state))
}

/// Build a router from an already-Arc'd state. Used when the server shares
/// the state with the background scheduler task.
///
/// # Errors
///
/// Returns an error if the static MCP tool manifest is rejected by the
/// `hydra-mcp-http` runtime.
pub fn build_router_from_arc(state: Arc<AppState>) -> anyhow::Result<Router> {
    // Both the agent REST surface and the MCP surface sit behind the same
    // bearer-key middleware.
    let agent_routes = crate::agent_api::agent_routes().layer(
        axum::middleware::from_fn_with_state(state.clone(), crate::auth::require_api_key),
    );
    let mcp_router = crate::mcp::mcp_router(state.clone())?.layer(
        axum::middleware::from_fn_with_state(state.clone(), crate::auth::require_api_key),
    );

    Ok(Router::new()
        .route("/health", get(health))
        .route("/api/v1/content", get(list_content).post(create_content))
        .route(
            "/api/v1/content/{id}",
            get(get_content).delete(delete_content),
        )
        .route("/api/v1/content/{id}/variants", post(create_variant))
        .route(
            "/api/v1/content/{id}/state",
            patch(transition_workflow_state),
        )
        .route("/api/v1/content/{id}/format", post(format_content_route))
        .route("/api/v1/schedule", get(list_schedule).post(create_schedule))
        .route("/api/v1/publish/{id}", post(publish_content))
        // Agent API surface — protected by API key middleware.
        .merge(agent_routes)
        // MCP Streamable HTTP surface — same auth layer.
        .nest_service("/mcp", mcp_router)
        // Key management (unauthenticated — for local operator via CLI).
        .merge(crate::agent_api::key_management_routes())
        .with_state(state))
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

/// Query parameters for the publish endpoint.
#[derive(Debug, Deserialize)]
pub struct PublishQuery {
    /// Target platform (snake_case, e.g. "twitter", "linked_in").
    /// If omitted, publishes the raw body as a single message.
    pub platform: Option<String>,
}

/// Per-segment Iris dispatch result.
#[derive(Debug, Serialize)]
pub struct SegmentResult {
    pub index: usize,
    pub total: usize,
    pub status: String,
    pub iris_response: Option<Value>,
    pub error: Option<String>,
}

async fn publish_content(
    State(state): State<Arc<AppState>>,
    Path(id): Path<String>,
    axum::extract::Query(query): axum::extract::Query<PublishQuery>,
) -> Result<Json<Value>, (StatusCode, String)> {
    let content_id = Uuid::parse_str(&id).map_err(|e| (StatusCode::BAD_REQUEST, e.to_string()))?;
    let content = state
        .storage
        .get_content(content_id)
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?
        .ok_or((StatusCode::NOT_FOUND, "Content not found".to_string()))?;

    // Determine the platform and select the best text.
    // Parse via from_db_key (handles "other:<name>" round-trip; serde JSON
    // parsing cannot reconstruct Platform::Other and would silently default).
    let platform = query
        .platform
        .as_deref()
        .map(postghost::Platform::from_db_key);

    // 1. Look up the saved PlatformVariant for the target platform.
    //    Fall back to raw body if no variant exists.
    let (text, variant_limit) = match &platform {
        Some(p) => content
            .variants
            .iter()
            .find(|v| &v.platform == p)
            .map(|v| {
                // Prefer the char_limit recorded when the variant was formatted,
                // so max_length overrides survive to publish-time splitting.
                let limit = v
                    .metadata
                    .get("char_limit")
                    .and_then(Value::as_u64)
                    .map(|n| n as usize);
                (v.formatted_text.clone(), limit)
            })
            .unwrap_or_else(|| (content.body.clone(), None)),
        None => (content.body.clone(), None),
    };

    if text.trim().is_empty() {
        return Err((
            StatusCode::BAD_REQUEST,
            "Content body is empty; nothing to publish".to_string(),
        ));
    }

    // 2. Split into segments based on platform char limit and thread support.
    let segments = match &platform {
        Some(p) => crate::format::split_for_platform(&text, p, variant_limit),
        None => vec![text],
    };

    let total = segments.len();

    // 3. Dispatch each segment to Iris individually.
    //    A per-run nonce prevents conversation_id collisions on re-publish.
    let run_id = chrono::Utc::now().timestamp_millis();
    let mut results = Vec::with_capacity(total);
    let mut all_ok = true;

    for (index, seg) in segments.into_iter().enumerate() {
        let conversation_id = if total > 1 {
            format!("{}/{}#{}", id, index, run_id)
        } else {
            format!("{}#{}", id, run_id)
        };

        match state.iris_client.send_message(&conversation_id, &seg).await {
            Ok(resp) => {
                results.push(SegmentResult {
                    index,
                    total,
                    status: "published".to_string(),
                    iris_response: Some(resp),
                    error: None,
                });
            }
            Err(e) => {
                all_ok = false;
                results.push(SegmentResult {
                    index,
                    total,
                    status: "failed".to_string(),
                    iris_response: None,
                    error: Some(e.to_string()),
                });
            }
        }
    }

    let overall_status = if all_ok { "published" } else { "partial" };

    Ok(Json(json!({
        "content_id": id,
        "platform": platform.as_ref().map(serde_json::to_value).and_then(Result::ok),
        "status": overall_status,
        "segments": results,
    })))
}

// --- Formatting ---

/// Request body for the format endpoint.
#[derive(Debug, Deserialize)]
pub struct FormatContentRequest {
    /// Target platform (snake_case).
    pub platform: String,
    /// Include hashtags derived from content tags.
    #[serde(default = "default_include_hashtags")]
    pub include_hashtags: bool,
    /// Include a call-to-action suffix.
    #[serde(default)]
    pub include_call_to_action: bool,
    /// Override the platform's default max length.
    pub max_length: Option<usize>,
    /// Optional tone (reserved for future LLM formatting — ignored by baseline).
    #[serde(default)]
    pub tone: Option<String>,
}

fn default_include_hashtags() -> bool {
    true
}

/// Generate a platform variant from raw content using PlatformSpec constraints.
///
/// This is the non-LLM formatting baseline. It applies char limits, hashtags,
/// and CTA. The variant is persisted to storage.
async fn format_content_route(
    State(state): State<Arc<AppState>>,
    Path(id): Path<String>,
    Json(req): Json<FormatContentRequest>,
) -> Result<(StatusCode, Json<Value>), (StatusCode, String)> {
    let content_id = Uuid::parse_str(&id).map_err(|e| (StatusCode::BAD_REQUEST, e.to_string()))?;
    let content = state
        .storage
        .get_content(content_id)
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?
        .ok_or((StatusCode::NOT_FOUND, "Content not found".to_string()))?;

    let platform: postghost::Platform = postghost::Platform::from_db_key(&req.platform);

    let spec = postghost::PlatformSpec {
        platform: platform.clone(),
        tone: req.tone,
        max_length: req.max_length,
        include_hashtags: req.include_hashtags,
        include_call_to_action: req.include_call_to_action,
    };

    let result = crate::format::format_content(&content, &spec);

    // Persist the variant.
    state
        .storage
        .add_variant(content_id, &result.variant)
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;

    Ok((
        StatusCode::CREATED,
        Json(json!({
            "content_id": content_id,
            "platform": serde_json::to_value(&platform).unwrap_or(Value::Null),
            "segment_count": result.segment_count,
            "formatted_text": result.variant.formatted_text,
            "metadata": result.variant.metadata,
            "formatted_at": result.variant.formatted_at.to_rfc3339(),
        })),
    ))
}
