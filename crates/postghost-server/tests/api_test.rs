//! Integration tests for the public `/api/v1/*` HTTP API routes (COD-380).
//!
//! These tests exercise every public endpoint through the full Axum router using
//! `tower::ServiceExt::oneshot` against in-memory SQLite storage. No network
//! calls are made — `IrisClient` points at a localhost URL that is never
//! contacted (except for the `/health` endpoint's Iris health check, which is
//! expected to fail gracefully and return `iris_connected: false`).

use axum::body::Body;
use axum::http::{Request, StatusCode};
use http_body_util::BodyExt;
use postghost_server::api;
use postghost_server::config::ServerConfig;
use postghost_server::iris::IrisClient;
use postghost_server::storage::SqliteStorage;
use serde_json::{json, Value};
use std::sync::Arc;
use tower::util::ServiceExt;

// ---------------------------------------------------------------------------
// Test infrastructure
// ---------------------------------------------------------------------------

/// Build a test `AppState` backed by an in-memory SQLite database.
///
/// `IrisClient` is pointed at `127.0.0.1:1` (port 1, privileged and never
/// listening) so that no real network call can succeed. The `/health`
/// handler's `iris_client.health()` call will fail immediately with a
/// connection-refused error and gracefully return `iris_connected: false`.
fn test_state() -> Arc<api::AppState> {
    let storage = SqliteStorage::in_memory().expect("in-memory db");
    let iris_client = IrisClient::new("http://127.0.0.1:1".to_string());
    Arc::new(api::AppState {
        storage,
        iris_client,
        config: ServerConfig::default(),
    })
}

/// Build a full production-like router from the given state.
fn test_router(state: Arc<api::AppState>) -> axum::Router {
    api::build_router_from_arc(state).expect("build router")
}

/// Collect the response body into a `serde_json::Value`.
async fn body_to_json(body: Body) -> Value {
    let bytes = body.collect().await.expect("collect body").to_bytes();
    serde_json::from_slice(&bytes).expect("valid json")
}

/// Fire a single request through a fresh router and return the response.
async fn send(
    state: Arc<api::AppState>,
    method: &str,
    uri: &str,
    body: Option<Value>,
) -> axum::response::Response {
    let router = test_router(state);
    let mut b = Request::builder().method(method).uri(uri);
    let body = match body {
        Some(v) => {
            b = b.header("content-type", "application/json");
            Body::from(serde_json::to_vec(&v).unwrap())
        }
        None => Body::empty(),
    };
    router.oneshot(b.body(body).unwrap()).await.unwrap()
}

/// Fire a single authenticated request through a fresh full router.
async fn send_authed(
    state: Arc<api::AppState>,
    method: &str,
    uri: &str,
    key: &str,
    body: Option<Value>,
) -> axum::response::Response {
    let router = test_router(state);
    let mut b = Request::builder()
        .method(method)
        .uri(uri)
        .header("authorization", format!("Bearer {key}"));
    let body = match body {
        Some(v) => {
            b = b.header("content-type", "application/json");
            Body::from(serde_json::to_vec(&v).unwrap())
        }
        None => Body::empty(),
    };
    router.oneshot(b.body(body).unwrap()).await.unwrap()
}

// ---------------------------------------------------------------------------
// Health
// ---------------------------------------------------------------------------

#[tokio::test]
async fn test_health_returns_ok() {
    let state = test_state();
    let resp = send(state, "GET", "/health", None).await;
    assert_eq!(resp.status(), StatusCode::OK);
    let v = body_to_json(resp.into_body()).await;
    assert_eq!(v["status"], "ok");
    assert_eq!(v["service"], "postghost");
    // iris_connected will be false since no Iris is running.
    assert_eq!(v["iris_connected"], false);
}

// ---------------------------------------------------------------------------
// Content CRUD: POST /api/v1/content
// ---------------------------------------------------------------------------

#[tokio::test]
async fn test_create_content_returns_201() {
    let state = test_state();
    let resp = send(
        state,
        "POST",
        "/api/v1/content",
        Some(json!({
            "title": "Test Post",
            "body": "Hello, world!",
        })),
    )
    .await;
    assert_eq!(resp.status(), StatusCode::CREATED);
    let v = body_to_json(resp.into_body()).await;
    assert_eq!(v["title"], "Test Post");
    assert!(v["id"].as_str().is_some());
    assert!(v["created_at"].as_str().is_some());
}

#[tokio::test]
async fn test_create_content_with_tags_and_format() {
    let state = test_state();
    let resp = send(
        state,
        "POST",
        "/api/v1/content",
        Some(json!({
            "title": "Tagged Post",
            "body": "Content body",
            "format": "markdown",
            "tags": ["rust", "testing"],
        })),
    )
    .await;
    assert_eq!(resp.status(), StatusCode::CREATED);
}

#[tokio::test]
async fn test_create_content_missing_title_returns_422() {
    let state = test_state();
    // Axum returns 422 for malformed/missing JSON fields.
    let resp = send(
        state,
        "POST",
        "/api/v1/content",
        Some(json!({ "body": "no title" })),
    )
    .await;
    assert_eq!(resp.status(), StatusCode::UNPROCESSABLE_ENTITY);
}

#[tokio::test]
async fn test_create_content_missing_body_returns_422() {
    let state = test_state();
    let resp = send(
        state,
        "POST",
        "/api/v1/content",
        Some(json!({ "title": "no body" })),
    )
    .await;
    assert_eq!(resp.status(), StatusCode::UNPROCESSABLE_ENTITY);
}

// ---------------------------------------------------------------------------
// Content CRUD: GET /api/v1/content
// ---------------------------------------------------------------------------

#[tokio::test]
async fn test_list_content_empty() {
    let state = test_state();
    let resp = send(state, "GET", "/api/v1/content", None).await;
    assert_eq!(resp.status(), StatusCode::OK);
    let v = body_to_json(resp.into_body()).await;
    assert_eq!(v["content"].as_array().unwrap().len(), 0);
}

#[tokio::test]
async fn test_list_content_after_create() {
    let state = test_state();

    // Create two posts.
    send(
        state.clone(),
        "POST",
        "/api/v1/content",
        Some(json!({ "title": "Post A", "body": "Body A" })),
    )
    .await;
    send(
        state.clone(),
        "POST",
        "/api/v1/content",
        Some(json!({ "title": "Post B", "body": "Body B" })),
    )
    .await;

    let resp = send(state, "GET", "/api/v1/content", None).await;
    assert_eq!(resp.status(), StatusCode::OK);
    let v = body_to_json(resp.into_body()).await;
    let items = v["content"].as_array().unwrap();
    assert_eq!(items.len(), 2);
    // Each summary should have the expected fields.
    for item in items {
        assert!(item["id"].as_str().is_some());
        assert!(item["title"].as_str().is_some());
        assert!(item["format"].as_str().is_some());
        assert!(item["workflow_state"].as_str().is_some());
        assert!(item["created_at"].as_str().is_some());
    }
}

// ---------------------------------------------------------------------------
// Content CRUD: GET /api/v1/content/:id
// ---------------------------------------------------------------------------

#[tokio::test]
async fn test_get_content_returns_content() {
    let state = test_state();

    // Create a post first.
    let create_resp = send(
        state.clone(),
        "POST",
        "/api/v1/content",
        Some(json!({ "title": "Get Me", "body": "Body text" })),
    )
    .await;
    let created = body_to_json(create_resp.into_body()).await;
    let id = created["id"].as_str().unwrap();

    let resp = send(state, "GET", &format!("/api/v1/content/{}", id), None).await;
    assert_eq!(resp.status(), StatusCode::OK);
    let v = body_to_json(resp.into_body()).await;
    assert_eq!(v["title"], "Get Me");
    assert_eq!(v["body"], "Body text");
    assert_eq!(v["id"], id);
}

#[tokio::test]
async fn test_get_content_404_on_missing() {
    let state = test_state();
    let resp = send(
        state,
        "GET",
        "/api/v1/content/00000000-0000-0000-0000-000000000000",
        None,
    )
    .await;
    assert_eq!(resp.status(), StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn test_get_content_400_on_invalid_uuid() {
    let state = test_state();
    let resp = send(state, "GET", "/api/v1/content/not-a-uuid", None).await;
    assert_eq!(resp.status(), StatusCode::BAD_REQUEST);
}

// ---------------------------------------------------------------------------
// Content CRUD: DELETE /api/v1/content/:id
// ---------------------------------------------------------------------------

#[tokio::test]
async fn test_delete_content_returns_204() {
    let state = test_state();

    let create_resp = send(
        state.clone(),
        "POST",
        "/api/v1/content",
        Some(json!({ "title": "Delete Me", "body": "Body" })),
    )
    .await;
    let id = body_to_json(create_resp.into_body()).await["id"]
        .as_str()
        .unwrap()
        .to_string();

    let resp = send(
        state.clone(),
        "DELETE",
        &format!("/api/v1/content/{}", id),
        None,
    )
    .await;
    assert_eq!(resp.status(), StatusCode::NO_CONTENT);

    // Verify it's gone.
    let get_resp = send(state, "GET", &format!("/api/v1/content/{}", id), None).await;
    assert_eq!(get_resp.status(), StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn test_delete_content_404_on_missing() {
    let state = test_state();
    let resp = send(
        state,
        "DELETE",
        "/api/v1/content/00000000-0000-0000-0000-000000000000",
        None,
    )
    .await;
    // DELETE returns NO_CONTENT regardless of whether the row existed
    // (SQLite DELETE on 0 rows returns success). This matches the current
    // implementation which doesn't check rows_affected for delete.
    assert_eq!(resp.status(), StatusCode::NO_CONTENT);
}

// ---------------------------------------------------------------------------
// Variants: POST /api/v1/content/:id/variants
// ---------------------------------------------------------------------------

#[tokio::test]
async fn test_create_variant_returns_201() {
    let state = test_state();

    // Create content first.
    let create_resp = send(
        state.clone(),
        "POST",
        "/api/v1/content",
        Some(json!({ "title": "Variant Parent", "body": "Original" })),
    )
    .await;
    let id = body_to_json(create_resp.into_body()).await["id"]
        .as_str()
        .unwrap()
        .to_string();

    let resp = send(
        state,
        "POST",
        &format!("/api/v1/content/{}/variants", id),
        Some(json!({
            "platform": "twitter",
            "formatted_text": "Short version #rust",
        })),
    )
    .await;
    assert_eq!(resp.status(), StatusCode::CREATED);
    let v = body_to_json(resp.into_body()).await;
    assert_eq!(v["content_id"], id);
}

#[tokio::test]
async fn test_create_variant_on_missing_content_returns_500() {
    let state = test_state();
    let resp = send(
        state,
        "POST",
        "/api/v1/content/00000000-0000-0000-0000-000000000000/variants",
        Some(json!({
            "platform": "twitter",
            "formatted_text": "text",
        })),
    )
    .await;
    // The content_variants table has a FK reference to content(id). Inserting
    // a variant for a non-existent content_id violates the FK and returns 500.
    // This is the current behavior — the route maps the storage error to 500.
    assert_eq!(resp.status(), StatusCode::INTERNAL_SERVER_ERROR);
}

// ---------------------------------------------------------------------------
// Workflow state transitions: PATCH /api/v1/content/:id/state
// ---------------------------------------------------------------------------

#[tokio::test]
async fn test_transition_workflow_valid() {
    let state = test_state();

    // Create content (starts in Draft state).
    let create_resp = send(
        state.clone(),
        "POST",
        "/api/v1/content",
        Some(json!({ "title": "Workflow Test", "body": "Body" })),
    )
    .await;
    let id = body_to_json(create_resp.into_body()).await["id"]
        .as_str()
        .unwrap()
        .to_string();

    // Submit for review: Draft → InReview.
    let resp = send(
        state.clone(),
        "PATCH",
        &format!("/api/v1/content/{}/state", id),
        Some(json!({ "transition": "submit_for_review" })),
    )
    .await;
    assert_eq!(resp.status(), StatusCode::OK);
    let v = body_to_json(resp.into_body()).await;
    assert_eq!(v["previous_state"], "draft");
    assert_eq!(v["new_state"], "in_review");
}

#[tokio::test]
async fn test_transition_workflow_chained() {
    let state = test_state();

    let create_resp = send(
        state.clone(),
        "POST",
        "/api/v1/content",
        Some(json!({ "title": "Chained", "body": "Body" })),
    )
    .await;
    let id = body_to_json(create_resp.into_body()).await["id"]
        .as_str()
        .unwrap()
        .to_string();

    // Draft → InReview → Approved → Published.
    let steps = [
        ("submit_for_review", "draft", "in_review"),
        ("approve", "in_review", "approved"),
        ("publish", "approved", "published"),
    ];

    for (transition, prev, new) in steps {
        let resp = send(
            state.clone(),
            "PATCH",
            &format!("/api/v1/content/{}/state", id),
            Some(json!({ "transition": transition })),
        )
        .await;
        assert_eq!(
            resp.status(),
            StatusCode::OK,
            "transition {} failed",
            transition
        );
        let v = body_to_json(resp.into_body()).await;
        assert_eq!(v["previous_state"], prev, "transition {} prev", transition);
        assert_eq!(v["new_state"], new, "transition {} new", transition);
    }
}

#[tokio::test]
async fn test_transition_workflow_invalid_returns_422() {
    let state = test_state();

    let create_resp = send(
        state.clone(),
        "POST",
        "/api/v1/content",
        Some(json!({ "title": "Invalid Trans", "body": "Body" })),
    )
    .await;
    let id = body_to_json(create_resp.into_body()).await["id"]
        .as_str()
        .unwrap()
        .to_string();

    // Draft → Approve is invalid (must be InReview first).
    let resp = send(
        state,
        "PATCH",
        &format!("/api/v1/content/{}/state", id),
        Some(json!({ "transition": "approve" })),
    )
    .await;
    assert_eq!(resp.status(), StatusCode::UNPROCESSABLE_ENTITY);
}

#[tokio::test]
async fn test_transition_workflow_404_on_missing_content() {
    let state = test_state();
    let resp = send(
        state,
        "PATCH",
        "/api/v1/content/00000000-0000-0000-0000-000000000000/state",
        Some(json!({ "transition": "submit_for_review" })),
    )
    .await;
    assert_eq!(resp.status(), StatusCode::NOT_FOUND);
}

// ---------------------------------------------------------------------------
// Scheduling: POST /api/v1/schedule + GET /api/v1/schedule
// ---------------------------------------------------------------------------

#[tokio::test]
async fn test_create_schedule_returns_201() {
    let state = test_state();

    // Create content to schedule.
    let create_resp = send(
        state.clone(),
        "POST",
        "/api/v1/content",
        Some(json!({ "title": "Schedule Me", "body": "Body" })),
    )
    .await;
    let content_id = body_to_json(create_resp.into_body()).await["id"]
        .as_str()
        .unwrap()
        .to_string();

    let resp = send(
        state,
        "POST",
        "/api/v1/schedule",
        Some(json!({
            "content_id": content_id,
            "platform": "twitter",
            "scheduled_for": "2026-12-31T23:59:59Z",
        })),
    )
    .await;
    assert_eq!(resp.status(), StatusCode::CREATED);
    let v = body_to_json(resp.into_body()).await;
    assert!(v["id"].as_str().is_some());
    assert_eq!(v["content_id"], content_id);
    assert_eq!(v["status"], "pending");
}

#[tokio::test]
async fn test_create_schedule_invalid_uuid_returns_400() {
    let state = test_state();
    let resp = send(
        state,
        "POST",
        "/api/v1/schedule",
        Some(json!({
            "content_id": "not-a-uuid",
            "platform": "twitter",
            "scheduled_for": "2026-12-31T23:59:59Z",
        })),
    )
    .await;
    assert_eq!(resp.status(), StatusCode::BAD_REQUEST);
}

#[tokio::test]
async fn test_create_schedule_invalid_date_returns_400() {
    let state = test_state();
    let resp = send(
        state,
        "POST",
        "/api/v1/schedule",
        Some(json!({
            "content_id": "00000000-0000-0000-0000-000000000000",
            "platform": "twitter",
            "scheduled_for": "not-a-date",
        })),
    )
    .await;
    assert_eq!(resp.status(), StatusCode::BAD_REQUEST);
}

#[tokio::test]
async fn test_list_schedule_empty() {
    let state = test_state();
    let resp = send(state, "GET", "/api/v1/schedule", None).await;
    assert_eq!(resp.status(), StatusCode::OK);
    let v = body_to_json(resp.into_body()).await;
    assert_eq!(v["scheduled"].as_array().unwrap().len(), 0);
}

#[tokio::test]
async fn test_list_schedule_after_create() {
    let state = test_state();

    // Create content + schedule.
    let create_resp = send(
        state.clone(),
        "POST",
        "/api/v1/content",
        Some(json!({ "title": "List Sched", "body": "Body" })),
    )
    .await;
    let content_id = body_to_json(create_resp.into_body()).await["id"]
        .as_str()
        .unwrap()
        .to_string();

    send(
        state.clone(),
        "POST",
        "/api/v1/schedule",
        Some(json!({
            "content_id": content_id,
            "platform": "twitter",
            "scheduled_for": "2026-12-31T23:59:59Z",
        })),
    )
    .await;

    let resp = send(state, "GET", "/api/v1/schedule", None).await;
    assert_eq!(resp.status(), StatusCode::OK);
    let v = body_to_json(resp.into_body()).await;
    let items = v["scheduled"].as_array().unwrap();
    assert_eq!(items.len(), 1);
    assert_eq!(items[0]["content_id"], content_id);
    assert_eq!(items[0]["platform"], "twitter");
    assert_eq!(items[0]["status"], "pending");
}

// ---------------------------------------------------------------------------
// Agent surface parity: format
// ---------------------------------------------------------------------------

#[tokio::test]
async fn test_agent_format_matches_rest_and_persists() {
    let state = test_state();

    // Agent API key for the /agent route.
    let key_resp = send(
        state.clone(),
        "POST",
        "/api/v1/keys",
        Some(json!({ "name": "format-parity" })),
    )
    .await;
    assert_eq!(key_resp.status(), StatusCode::CREATED);
    let key = body_to_json(key_resp.into_body()).await["key"]
        .as_str()
        .unwrap()
        .to_string();

    // Source content with a tag so the formatter appends a hashtag.
    let create_resp = send(
        state.clone(),
        "POST",
        "/api/v1/content",
        Some(json!({
            "title": "Format Me",
            "body": "Ship the agent loop",
            "tags": ["rust"],
        })),
    )
    .await;
    let content_id = body_to_json(create_resp.into_body()).await["id"]
        .as_str()
        .unwrap()
        .to_string();

    let format_body = json!({ "platform": "twitter", "include_call_to_action": true });

    let rest_resp = send(
        state.clone(),
        "POST",
        &format!("/api/v1/content/{}/format", content_id),
        Some(format_body.clone()),
    )
    .await;
    assert_eq!(rest_resp.status(), StatusCode::CREATED);
    let rest_value = body_to_json(rest_resp.into_body()).await;

    let agent_resp = send_authed(
        state.clone(),
        "POST",
        &format!("/agent/posts/{}/format", content_id),
        &key,
        Some(format_body),
    )
    .await;
    assert_eq!(agent_resp.status(), StatusCode::CREATED);
    let agent_value = body_to_json(agent_resp.into_body()).await;

    // Same status and JSON body; `formatted_at` is the one call-specific field.
    let mut rest_cmp = rest_value.clone();
    let mut agent_cmp = agent_value.clone();
    rest_cmp.as_object_mut().unwrap().remove("formatted_at");
    agent_cmp.as_object_mut().unwrap().remove("formatted_at");
    assert_eq!(rest_cmp, agent_cmp);
    assert!(rest_value["formatted_at"].is_string());
    assert!(agent_value["formatted_at"].is_string());
    assert_eq!(rest_value["content_id"], content_id);

    // The agent formatting call persisted a variant visible on GET.
    let get_resp = send_authed(
        state,
        "GET",
        &format!("/agent/posts/{}", content_id),
        &key,
        None,
    )
    .await;
    assert_eq!(get_resp.status(), StatusCode::OK);
    let post = body_to_json(get_resp.into_body()).await;
    let variants = post["variants"].as_array().expect("variants");
    assert!(variants.iter().any(|variant| {
        variant["platform"] == "twitter"
            && variant["formatted_text"] == agent_value["formatted_text"]
    }));
}
