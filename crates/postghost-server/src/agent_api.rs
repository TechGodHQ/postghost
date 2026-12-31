//! Agent API surface — LLM-first endpoints protected by API key auth.
//!
//! All `/agent/*` routes require a valid bearer token (see `auth.rs`).
//! These endpoints are designed for programmatic consumption: structured
//! JSON responses, machine-readable errors, and idempotent draft creation.

use std::sync::Arc;

use axum::{
    extract::{Path, Query, State},
    http::StatusCode,
    response::Json,
    routing::{delete, get, post},
    Router,
};
use chrono::Utc;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use uuid::Uuid;

use crate::api::{AppState, FormatContentRequest, PublishQuery};
use crate::auth::AuthenticatedAgent;
use crate::storage::AgentKeyRow;

/// Idempotency window for `POST /agent/draft`: a repeat POST with the same
/// title+body within this window returns the existing content id instead of
/// creating a duplicate.
const IDEMPOTENCY_WINDOW_SECS: i64 = 60;

/// Error type shared by the agent operations and their HTTP wrappers.
pub(crate) type AgentError = (StatusCode, String);

// ============================================================================
// Router
// ============================================================================

/// Build the `/agent/*` router. Routes are layered with `require_api_key`
/// middleware by the caller (see `api::build_router_from_arc`).
pub fn agent_routes() -> Router<Arc<AppState>> {
    Router::new()
        .route("/agent/draft", post(create_draft))
        .route("/agent/posts", get(list_posts))
        .route(
            "/agent/posts/{id}",
            get(get_post).put(update_post).delete(delete_post),
        )
        .route("/agent/posts/{id}/schedule", post(schedule_post))
        .route("/agent/posts/{id}/format", post(format_content))
        .route("/agent/posts/{id}/publish", post(publish))
        .route("/agent/calendar", get(calendar))
}

/// Build the `/api/v1/keys*` router. These routes are NOT behind agent auth —
/// they are intended for the local operator (via CLI) to bootstrap keys.
/// In a production deployment you would put these behind a different auth
/// layer or restrict to localhost.
pub fn key_management_routes() -> Router<Arc<AppState>> {
    Router::new()
        .route("/api/v1/keys", get(list_keys).post(create_key))
        .route("/api/v1/keys/{id}", delete(delete_key))
}

// ============================================================================
// Agent endpoints
// ============================================================================

#[derive(Debug, Deserialize)]
pub struct CreateDraftRequest {
    pub title: String,
    pub body: String,
    #[serde(default = "default_format")]
    pub format: String,
    /// Optional platform targets for future formatting.
    #[serde(default)]
    pub platform_targets: Vec<String>,
    #[serde(default)]
    pub tags: Vec<String>,
}

fn default_format() -> String {
    "markdown".to_string()
}

/// `POST /agent/draft` — create a draft.
///
/// Idempotent: if a content item with the same title+body was created within
/// the last 60 seconds, returns the existing id with a 200 status instead of
/// creating a duplicate (which would return 201).
pub async fn create_draft(
    State(state): State<Arc<AppState>>,
    _auth: axum::Extension<AuthenticatedAgent>,
    Json(req): Json<CreateDraftRequest>,
) -> Result<(StatusCode, Json<Value>), (StatusCode, String)> {
    let (status, value) = create_draft_impl(&state, &req)?;
    Ok((status, Json(value)))
}

/// Shared implementation of draft creation used by both `POST /agent/draft`
/// and the `create_draft` MCP tool.
pub(crate) fn create_draft_impl(
    state: &AppState,
    req: &CreateDraftRequest,
) -> Result<(StatusCode, Value), AgentError> {
    let now = Utc::now();
    let id = Uuid::new_v4();
    let content = postghost::Content {
        id,
        title: req.title.clone(),
        body: req.body.clone(),
        format: serde_json::from_str(&format!("\"{}\"", req.format))
            .unwrap_or(postghost::ContentFormat::Markdown),
        tags: req.tags.clone(),
        created_at: now,
        updated_at: now,
        variants: vec![],
    };

    // Atomic idempotent save: lookup + insert under a single mutex lock.
    let (saved_id, was_duplicate) = state
        .storage
        .save_content_if_not_recent_duplicate(&content, IDEMPOTENCY_WINDOW_SECS)
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;

    let status = if was_duplicate {
        StatusCode::OK
    } else {
        StatusCode::CREATED
    };
    Ok((
        status,
        json!({
            "id": saved_id,
            "title": req.title,
            "format": content.format,
            "tags": content.tags,
            "platform_targets": req.platform_targets,
            "created_at": content.created_at.to_rfc3339(),
            "duplicate": was_duplicate,
            "message": if was_duplicate {
                "content with same title+body created within last 60s; returning existing id"
            } else {
                ""
            },
        }),
    ))
}

/// Query filters for `GET /agent/posts`.
#[derive(Debug, Deserialize)]
pub struct ListPostsQuery {
    /// Filter by workflow state (e.g. "draft", "in_review", "approved").
    pub state: Option<String>,
    /// Filter by platform (db key form, e.g. "twitter").
    pub platform: Option<String>,
    /// Maximum number of posts to return (default 50, max 200).
    #[serde(default = "default_limit")]
    pub limit: usize,
}

fn default_limit() -> usize {
    50
}

/// `GET /agent/posts` — list posts with optional filters.
pub async fn list_posts(
    State(state): State<Arc<AppState>>,
    _auth: axum::Extension<AuthenticatedAgent>,
    Query(query): Query<ListPostsQuery>,
) -> Result<Json<Value>, (StatusCode, String)> {
    Ok(Json(list_posts_impl(&state, &query)?))
}

/// Shared implementation of post listing used by both `GET /agent/posts` and
/// the `list_posts` MCP tool.
pub(crate) fn list_posts_impl(
    state: &AppState,
    query: &ListPostsQuery,
) -> Result<Value, AgentError> {
    // Convert platform from db_key form if provided.
    let platform_key = query
        .platform
        .as_deref()
        .map(postghost::Platform::from_db_key)
        .map(|p| p.to_db_key());

    let items = state
        .storage
        .list_content_filtered(
            query.state.as_deref(),
            platform_key.as_deref(),
            query.limit.min(200),
        )
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
    Ok(json!({ "posts": items, "count": items.len() }))
}

/// `GET /agent/posts/:id` — fetch a single post.
pub async fn get_post(
    State(state): State<Arc<AppState>>,
    _auth: axum::Extension<AuthenticatedAgent>,
    Path(id): Path<String>,
) -> Result<Json<Value>, (StatusCode, String)> {
    Ok(Json(get_post_impl(&state, &id)?))
}

/// Shared implementation of single-post lookup used by both
/// `GET /agent/posts/:id` and the `get_post` MCP tool.
pub(crate) fn get_post_impl(state: &AppState, id: &str) -> Result<Value, AgentError> {
    let uuid = Uuid::parse_str(id).map_err(|e| (StatusCode::BAD_REQUEST, e.to_string()))?;
    let content = state
        .storage
        .get_content(uuid)
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
    match content {
        Some(c) => Ok(serde_json::to_value(&c).unwrap_or_default()),
        None => Err((StatusCode::NOT_FOUND, "content not found".to_string())),
    }
}

#[derive(Debug, Deserialize)]
pub struct UpdatePostRequest {
    pub title: Option<String>,
    pub body: Option<String>,
    pub tags: Option<Vec<String>>,
}

/// `PUT /agent/posts/:id` — update mutable fields of a draft.
pub async fn update_post(
    State(state): State<Arc<AppState>>,
    _auth: axum::Extension<AuthenticatedAgent>,
    Path(id): Path<String>,
    Json(req): Json<UpdatePostRequest>,
) -> Result<Json<Value>, (StatusCode, String)> {
    Ok(Json(update_post_impl(&state, &id, &req)?))
}

/// Shared implementation of post updates used by both `PUT /agent/posts/:id`
/// and the `update_post` MCP tool.
pub(crate) fn update_post_impl(
    state: &AppState,
    id: &str,
    req: &UpdatePostRequest,
) -> Result<Value, AgentError> {
    let uuid = Uuid::parse_str(id).map_err(|e| (StatusCode::BAD_REQUEST, e.to_string()))?;

    // Verify existence first so we can return 404 distinctly from "0 rows updated".
    let exists = state
        .storage
        .get_content(uuid)
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?
        .is_some();
    if !exists {
        return Err((StatusCode::NOT_FOUND, "content not found".to_string()));
    }

    let tags_ref = req.tags.as_deref();
    let updated = state
        .storage
        .update_content_fields(uuid, req.title.as_deref(), req.body.as_deref(), tags_ref)
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
    if !updated {
        return Err((
            StatusCode::INTERNAL_SERVER_ERROR,
            "update reported no rows changed despite existence check".to_string(),
        ));
    }
    Ok(json!({
        "id": uuid,
        "updated": {
            "title": req.title.is_some(),
            "body": req.body.is_some(),
            "tags": req.tags.is_some(),
        },
    }))
}

/// `DELETE /agent/posts/:id` — delete a post.
pub async fn delete_post(
    State(state): State<Arc<AppState>>,
    _auth: axum::Extension<AuthenticatedAgent>,
    Path(id): Path<String>,
) -> Result<StatusCode, (StatusCode, String)> {
    delete_post_impl(&state, &id)?;
    Ok(StatusCode::NO_CONTENT)
}

/// Shared implementation of post deletion used by both `DELETE /agent/posts/:id`
/// and the `delete_post` MCP tool.
pub(crate) fn delete_post_impl(state: &AppState, id: &str) -> Result<(), AgentError> {
    let uuid = Uuid::parse_str(id).map_err(|e| (StatusCode::BAD_REQUEST, e.to_string()))?;
    let deleted = state
        .storage
        .delete_content(uuid)
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
    if deleted {
        Ok(())
    } else {
        Err((StatusCode::NOT_FOUND, "content not found".to_string()))
    }
}

#[derive(Debug, Deserialize)]
pub struct SchedulePostRequest {
    pub platform: String,
    /// RFC 3339 datetime, e.g. "2026-07-24T15:30:00Z".
    pub scheduled_for: String,
}

/// `POST /agent/posts/:id/schedule` — schedule a post for a platform.
pub async fn schedule_post(
    State(state): State<Arc<AppState>>,
    _auth: axum::Extension<AuthenticatedAgent>,
    Path(id): Path<String>,
    Json(req): Json<SchedulePostRequest>,
) -> Result<(StatusCode, Json<Value>), (StatusCode, String)> {
    let (status, value) = schedule_post_impl(&state, &id, &req)?;
    Ok((status, Json(value)))
}

/// Shared implementation of scheduling used by both
/// `POST /agent/posts/:id/schedule` and the `schedule_post` MCP tool. It only
/// records the schedule — publishing remains the scheduler's job.
pub(crate) fn schedule_post_impl(
    state: &AppState,
    id: &str,
    req: &SchedulePostRequest,
) -> Result<(StatusCode, Value), AgentError> {
    let content_id = Uuid::parse_str(id).map_err(|e| (StatusCode::BAD_REQUEST, e.to_string()))?;

    // Verify content exists.
    let exists = state
        .storage
        .get_content(content_id)
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?
        .is_some();
    if !exists {
        return Err((StatusCode::NOT_FOUND, "content not found".to_string()));
    }

    let scheduled_for = chrono::DateTime::parse_from_rfc3339(&req.scheduled_for)
        .map_err(|e| (StatusCode::BAD_REQUEST, e.to_string()))?
        .with_timezone(&Utc);
    let platform = postghost::Platform::from_db_key(&req.platform);
    let now = Utc::now();
    let schedule = postghost::Schedule {
        id: Uuid::new_v4(),
        content_id,
        platform: platform.clone(),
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
        json!({
            "id": schedule.id,
            "content_id": content_id,
            "platform": platform.to_db_key(),
            "scheduled_for": schedule.scheduled_for.to_rfc3339(),
            "status": "pending",
            "created_at": schedule.created_at.to_rfc3339(),
        }),
    ))
}

/// Per-segment Iris dispatch result returned by the publish operations.
#[derive(Debug, Serialize)]
struct SegmentResult {
    index: usize,
    total: usize,
    status: String,
    iris_response: Option<Value>,
    error: Option<String>,
}

/// `POST /agent/posts/:id/format` — format a post for a platform.
pub async fn format_content(
    State(state): State<Arc<AppState>>,
    _auth: axum::Extension<AuthenticatedAgent>,
    Path(id): Path<String>,
    Json(req): Json<FormatContentRequest>,
) -> Result<(StatusCode, Json<Value>), (StatusCode, String)> {
    let (status, value) = format_content_impl(&state, &id, &req).await?;
    Ok((status, Json(value)))
}

/// Shared implementation of platform formatting used by both
/// `POST /agent/posts/:id/format` and the `format_content` MCP tool.
pub(crate) async fn format_content_impl(
    state: &AppState,
    id: &str,
    req: &FormatContentRequest,
) -> Result<(StatusCode, Value), AgentError> {
    let content_id = Uuid::parse_str(id).map_err(|e| (StatusCode::BAD_REQUEST, e.to_string()))?;
    let content = state
        .storage
        .get_content(content_id)
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?
        .ok_or((StatusCode::NOT_FOUND, "Content not found".to_string()))?;

    let platform: postghost::Platform = postghost::Platform::from_db_key(&req.platform);

    let spec = postghost::PlatformSpec {
        platform: platform.clone(),
        tone: req.tone.clone(),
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
        json!({
            "content_id": content_id,
            "platform": serde_json::to_value(&platform).unwrap_or(Value::Null),
            "segment_count": result.segment_count,
            "formatted_text": result.variant.formatted_text,
            "metadata": result.variant.metadata,
            "formatted_at": result.variant.formatted_at.to_rfc3339(),
        }),
    ))
}

/// `POST /agent/posts/:id/publish` — publish a post through Iris.
pub async fn publish(
    State(state): State<Arc<AppState>>,
    _auth: axum::Extension<AuthenticatedAgent>,
    Path(id): Path<String>,
    Query(query): Query<PublishQuery>,
) -> Result<Json<Value>, (StatusCode, String)> {
    let value = publish_content_impl(&state, &id, query.platform.as_deref()).await?;
    Ok(Json(value))
}

/// Shared implementation of publishing used by both
/// `POST /agent/posts/:id/publish` and the `publish` MCP tool.
pub(crate) async fn publish_content_impl(
    state: &AppState,
    id: &str,
    platform: Option<&str>,
) -> Result<Value, AgentError> {
    let content_id = Uuid::parse_str(id).map_err(|e| (StatusCode::BAD_REQUEST, e.to_string()))?;
    let content = state
        .storage
        .get_content(content_id)
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?
        .ok_or((StatusCode::NOT_FOUND, "Content not found".to_string()))?;

    // Determine the platform and select the best text.
    // Parse via from_db_key (handles "other:<name>" round-trip; serde JSON
    // parsing cannot reconstruct Platform::Other and would silently default).
    let platform = platform.map(postghost::Platform::from_db_key);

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
    let run_id = Utc::now().timestamp_millis();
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

    Ok(json!({
        "content_id": id,
        "platform": platform.as_ref().map(serde_json::to_value).and_then(Result::ok),
        "status": overall_status,
        "segments": results,
    }))
}

/// `GET /agent/calendar` — upcoming scheduled content.
pub async fn calendar(
    State(state): State<Arc<AppState>>,
    _auth: axum::Extension<AuthenticatedAgent>,
) -> Result<Json<Value>, (StatusCode, String)> {
    Ok(Json(calendar_impl(&state)?))
}

/// Shared implementation of the calendar query used by both
/// `GET /agent/calendar` and the `calendar` MCP tool.
pub(crate) fn calendar_impl(state: &AppState) -> Result<Value, AgentError> {
    let upcoming = state
        .storage
        .list_upcoming_schedules()
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
    Ok(json!({ "upcoming": upcoming, "count": upcoming.len() }))
}

// ============================================================================
// Key management (unauthenticated — for local operator via CLI)
// ============================================================================

#[derive(Debug, Deserialize)]
pub struct CreateKeyRequest {
    pub name: String,
}

#[derive(Debug, Serialize)]
pub struct CreateKeyResponse {
    /// The raw key — ONLY returned at creation time. Never stored.
    pub key: String,
    pub id: String,
    pub name: String,
    pub created_at: String,
}

/// `POST /api/v1/keys` — generate a new agent API key.
///
/// The raw key is returned exactly once. Only its SHA-256 hash is persisted.
pub async fn create_key(
    State(state): State<Arc<AppState>>,
    Json(req): Json<CreateKeyRequest>,
) -> Result<(StatusCode, Json<CreateKeyResponse>), (StatusCode, String)> {
    if req.name.trim().is_empty() {
        return Err((
            StatusCode::BAD_REQUEST,
            "name must not be empty".to_string(),
        ));
    }
    // Generate a raw key with a recognizable prefix.
    let raw_key = format!("pgk_{}", Uuid::new_v4().simple());
    let hashed = crate::auth::hash_key(&raw_key);
    let id = Uuid::new_v4().to_string();
    let created_at = Utc::now().to_rfc3339();

    let row = AgentKeyRow {
        id: id.clone(),
        key_hash: hashed,
        name: req.name.clone(),
        created_at: created_at.clone(),
        last_used_at: None,
    };
    state
        .storage
        .create_agent_key(&row)
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;

    Ok((
        StatusCode::CREATED,
        Json(CreateKeyResponse {
            key: raw_key,
            id,
            name: req.name,
            created_at,
        }),
    ))
}

/// `GET /api/v1/keys` — list agent keys (without raw key values).
///
/// Returns id, name, created_at, and last_used_at. Hashes are omitted from
/// the API response (they're internal) but the CLI may print them for debugging.
pub async fn list_keys(
    State(state): State<Arc<AppState>>,
) -> Result<Json<Value>, (StatusCode, String)> {
    let keys = state
        .storage
        .list_agent_keys()
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
    let safe: Vec<Value> = keys
        .into_iter()
        .map(|k| {
            json!({
                "id": k.id,
                "name": k.name,
                "created_at": k.created_at,
                "last_used_at": k.last_used_at,
            })
        })
        .collect();
    Ok(Json(json!({ "keys": safe, "count": safe.len() })))
}

/// `DELETE /api/v1/keys/:id` — revoke an agent key.
pub async fn delete_key(
    State(state): State<Arc<AppState>>,
    Path(id): Path<String>,
) -> Result<StatusCode, (StatusCode, String)> {
    let removed = state
        .storage
        .delete_agent_key(&id)
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
    if removed {
        Ok(StatusCode::NO_CONTENT)
    } else {
        Err((StatusCode::NOT_FOUND, "key not found".to_string()))
    }
}
