//! Integration tests for the agent API surface (COD-379).
//!
//! These tests exercise the `/agent/*` routes and `/api/v1/keys*` routes
//! through the full Axum router using `tower::ServiceExt::oneshot` against
//! in-memory SQLite storage. No network calls.

use axum::body::Body;
use axum::http::{Request, StatusCode};
use http_body_util::BodyExt;
use postghost_server::agent_api::{agent_routes, key_management_routes};
use postghost_server::api::AppState;
use postghost_server::auth;
use postghost_server::iris::IrisClient;
use postghost_server::storage::SqliteStorage;
use std::sync::Arc;
use tower::util::ServiceExt;

use serde_json::{json, Value};

fn test_state() -> Arc<AppState> {
    let storage = SqliteStorage::in_memory().expect("in-memory db");
    let iris_client = IrisClient::new("http://localhost:8090".to_string());
    Arc::new(AppState {
        storage,
        iris_client,
        config: postghost_server::config::ServerConfig::default(),
    })
}

/// Build a test router that mirrors the production wiring: agent routes behind
/// auth middleware, key management routes unauthenticated.
fn test_router(state: Arc<AppState>) -> axum::Router {
    use axum::routing::Router;
    Router::new()
        .merge(agent_routes().layer(axum::middleware::from_fn_with_state(
            state.clone(),
            auth::require_api_key,
        )))
        .merge(key_management_routes())
        .with_state(state)
}

async fn body_to_json(body: Body) -> Value {
    let bytes = body.collect().await.expect("collect body").to_bytes();
    serde_json::from_slice(&bytes).expect("valid json")
}

/// Build a router and fire a single request through it, returning the response.
/// Each call builds a fresh router because `oneshot` consumes it.
async fn send(
    state: Arc<AppState>,
    method: &str,
    uri: &str,
    key: Option<&str>,
    body: Option<Value>,
) -> axum::response::Response {
    let router = test_router(state);
    let mut b = Request::builder().method(method).uri(uri);
    if let Some(k) = key {
        b = b.header("authorization", format!("Bearer {}", k));
    }
    let body = match body {
        Some(v) => {
            b = b.header("content-type", "application/json");
            Body::from(serde_json::to_vec(&v).unwrap())
        }
        None => Body::empty(),
    };
    router.oneshot(b.body(body).unwrap()).await.unwrap()
}

/// Convenience wrapper that uses a created key for auth.
async fn send_authed(
    state: Arc<AppState>,
    method: &str,
    uri: &str,
    key: &str,
    body: Option<Value>,
) -> axum::response::Response {
    send(state, method, uri, Some(key), body).await
}

/// Create a key via the management API and return (id, raw_key).
async fn create_key(state: Arc<AppState>) -> (String, String) {
    let resp = send(
        state,
        "POST",
        "/api/v1/keys",
        None,
        Some(json!({ "name": "test-key" })),
    )
    .await;
    assert_eq!(resp.status(), StatusCode::CREATED);
    let v = body_to_json(resp.into_body()).await;
    (
        v["id"].as_str().unwrap().to_string(),
        v["key"].as_str().unwrap().to_string(),
    )
}

// ---------------------------------------------------------------------------
// Auth
// ---------------------------------------------------------------------------

#[tokio::test]
async fn test_missing_auth_returns_401() {
    let state = test_state();
    let resp = send(state, "GET", "/agent/posts", None, None).await;
    assert_eq!(resp.status(), StatusCode::UNAUTHORIZED);
}

#[tokio::test]
async fn test_invalid_key_returns_401() {
    let state = test_state();
    let resp = send_authed(state, "GET", "/agent/posts", "pgk_bogus", None).await;
    assert_eq!(resp.status(), StatusCode::UNAUTHORIZED);
}

#[tokio::test]
async fn test_valid_key_passes_auth() {
    let state = test_state();
    let (_id, key) = create_key(state.clone()).await;
    let resp = send_authed(state, "GET", "/agent/posts", &key, None).await;
    assert_eq!(resp.status(), StatusCode::OK);
}

#[tokio::test]
async fn test_malformed_auth_header_returns_401() {
    let state = test_state();
    // Not a Bearer token.
    let resp = send(state, "GET", "/agent/posts", Some("Basic abc123"), None).await;
    // The middleware extracts Bearer; "Basic abc123" doesn't match Bearer prefix
    // but extract_bearer will treat it as having no token → 401.
    assert_eq!(resp.status(), StatusCode::UNAUTHORIZED);
}

// ---------------------------------------------------------------------------
// Key management
// ---------------------------------------------------------------------------

#[tokio::test]
async fn test_key_hash_not_stored_plaintext() {
    let state = test_state();
    let (_id, raw_key) = create_key(state.clone()).await;
    let hashed = auth::hash_key(&raw_key);
    assert_ne!(hashed, raw_key);
    assert_eq!(hashed.len(), 64); // SHA-256 hex
}

#[tokio::test]
async fn test_list_keys_omits_hash() {
    let state = test_state();
    create_key(state.clone()).await;
    let resp = send(state, "GET", "/api/v1/keys", None, None).await;
    assert_eq!(resp.status(), StatusCode::OK);
    let v = body_to_json(resp.into_body()).await;
    assert_eq!(v["count"].as_u64(), Some(1));
    assert!(v["keys"][0].get("key_hash").is_none());
    assert!(v["keys"][0].get("key").is_none());
}

#[tokio::test]
async fn test_revoke_key_blocks_future_auth() {
    let state = test_state();
    let (id, key) = create_key(state.clone()).await;

    let resp = send_authed(state.clone(), "GET", "/agent/posts", &key, None).await;
    assert_eq!(resp.status(), StatusCode::OK);

    let resp = send(
        state.clone(),
        "DELETE",
        &format!("/api/v1/keys/{}", id),
        None,
        None,
    )
    .await;
    assert_eq!(resp.status(), StatusCode::NO_CONTENT);

    let resp = send_authed(state, "GET", "/agent/posts", &key, None).await;
    assert_eq!(resp.status(), StatusCode::UNAUTHORIZED);
}

#[tokio::test]
async fn test_create_key_rejects_empty_name() {
    let state = test_state();
    let resp = send(
        state,
        "POST",
        "/api/v1/keys",
        None,
        Some(json!({ "name": "  " })),
    )
    .await;
    assert_eq!(resp.status(), StatusCode::BAD_REQUEST);
}

// ---------------------------------------------------------------------------
// Draft creation + idempotency
// ---------------------------------------------------------------------------

#[tokio::test]
async fn test_create_draft_returns_201() {
    let state = test_state();
    let (_id, key) = create_key(state.clone()).await;
    let resp = send_authed(
        state,
        "POST",
        "/agent/draft",
        &key,
        Some(json!({ "title": "Hello", "body": "World" })),
    )
    .await;
    assert_eq!(resp.status(), StatusCode::CREATED);
    let v = body_to_json(resp.into_body()).await;
    assert!(v["id"].is_string());
    assert_eq!(v["title"].as_str(), Some("Hello"));
}

#[tokio::test]
async fn test_create_draft_idempotent_within_window() {
    let state = test_state();
    let (_id, key) = create_key(state.clone()).await;

    let resp = send_authed(
        state.clone(),
        "POST",
        "/agent/draft",
        &key,
        Some(json!({ "title": "Dup", "body": "Body" })),
    )
    .await;
    assert_eq!(resp.status(), StatusCode::CREATED);
    let first_id = body_to_json(resp.into_body()).await["id"]
        .as_str()
        .unwrap()
        .to_string();

    let resp = send_authed(
        state,
        "POST",
        "/agent/draft",
        &key,
        Some(json!({ "title": "Dup", "body": "Body" })),
    )
    .await;
    assert_eq!(resp.status(), StatusCode::OK);
    let v = body_to_json(resp.into_body()).await;
    assert_eq!(v["id"].as_str(), Some(first_id.as_str()));
    assert_eq!(v["duplicate"].as_bool(), Some(true));
}

#[tokio::test]
async fn test_create_draft_different_body_not_idempotent() {
    let state = test_state();
    let (_id, key) = create_key(state.clone()).await;

    let _ = send_authed(
        state.clone(),
        "POST",
        "/agent/draft",
        &key,
        Some(json!({ "title": "T", "body": "A" })),
    )
    .await;

    let resp = send_authed(
        state,
        "POST",
        "/agent/draft",
        &key,
        Some(json!({ "title": "T", "body": "B" })),
    )
    .await;
    assert_eq!(resp.status(), StatusCode::CREATED);
    let v = body_to_json(resp.into_body()).await;
    assert!(v.get("duplicate").is_none() || v["duplicate"].as_bool() == Some(false));
}

// ---------------------------------------------------------------------------
// List / get / update / delete posts
// ---------------------------------------------------------------------------

#[tokio::test]
async fn test_list_posts_filter_by_state() {
    let state = test_state();
    let (_id, key) = create_key(state.clone()).await;

    for i in 0..2 {
        let _ = send_authed(
            state.clone(),
            "POST",
            "/agent/draft",
            &key,
            Some(json!({ "title": format!("P{}", i), "body": "b" })),
        )
        .await;
    }

    let resp = send_authed(state.clone(), "GET", "/agent/posts?state=draft", &key, None).await;
    assert_eq!(resp.status(), StatusCode::OK);
    let v = body_to_json(resp.into_body()).await;
    assert_eq!(v["count"].as_u64(), Some(2));

    let resp = send_authed(state, "GET", "/agent/posts?state=published", &key, None).await;
    let v = body_to_json(resp.into_body()).await;
    assert_eq!(v["count"].as_u64(), Some(0));
}

#[tokio::test]
async fn test_get_post_404_on_missing() {
    let state = test_state();
    let (_id, key) = create_key(state.clone()).await;
    let bogus = uuid::Uuid::new_v4();
    let resp = send_authed(state, "GET", &format!("/agent/posts/{}", bogus), &key, None).await;
    assert_eq!(resp.status(), StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn test_update_post() {
    let state = test_state();
    let (_id, key) = create_key(state.clone()).await;

    let resp = send_authed(
        state.clone(),
        "POST",
        "/agent/draft",
        &key,
        Some(json!({ "title": "Old", "body": "old body" })),
    )
    .await;
    let id = body_to_json(resp.into_body()).await["id"]
        .as_str()
        .unwrap()
        .to_string();

    let resp = send_authed(
        state.clone(),
        "PUT",
        &format!("/agent/posts/{}", id),
        &key,
        Some(json!({ "title": "New Title" })),
    )
    .await;
    assert_eq!(resp.status(), StatusCode::OK);

    let resp = send_authed(state, "GET", &format!("/agent/posts/{}", id), &key, None).await;
    let v = body_to_json(resp.into_body()).await;
    assert_eq!(v["title"].as_str(), Some("New Title"));
    assert_eq!(v["body"].as_str(), Some("old body"));
}

#[tokio::test]
async fn test_delete_post() {
    let state = test_state();
    let (_id, key) = create_key(state.clone()).await;

    let resp = send_authed(
        state.clone(),
        "POST",
        "/agent/draft",
        &key,
        Some(json!({ "title": "ToDelete", "body": "x" })),
    )
    .await;
    let id = body_to_json(resp.into_body()).await["id"]
        .as_str()
        .unwrap()
        .to_string();

    let resp = send_authed(
        state.clone(),
        "DELETE",
        &format!("/agent/posts/{}", id),
        &key,
        None,
    )
    .await;
    assert_eq!(resp.status(), StatusCode::NO_CONTENT);

    let resp = send_authed(state, "GET", &format!("/agent/posts/{}", id), &key, None).await;
    assert_eq!(resp.status(), StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn test_delete_post_returns_404_on_missing() {
    // COD-379 review fix: delete on nonexistent ID must return 404, not 204.
    let state = test_state();
    let (_id, key) = create_key(state.clone()).await;
    let bogus = uuid::Uuid::new_v4();
    let resp = send_authed(
        state,
        "DELETE",
        &format!("/agent/posts/{}", bogus),
        &key,
        None,
    )
    .await;
    assert_eq!(resp.status(), StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn test_bearer_scheme_case_insensitive() {
    // COD-379 review fix: Bearer scheme is case-insensitive per RFC 7235.
    let state = test_state();
    let (_id, raw_key) = create_key(state.clone()).await;

    let router = test_router(state);
    let resp = router
        .oneshot(
            Request::builder()
                .method("GET")
                .uri("/agent/posts")
                .header("authorization", format!("bearer {}", raw_key))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
}

#[tokio::test]
async fn test_list_posts_platform_filter() {
    // COD-379 review fix: platform filter must actually filter.
    let state = test_state();
    let (_id, key) = create_key(state.clone()).await;

    let resp = send_authed(
        state.clone(),
        "POST",
        "/agent/draft",
        &key,
        Some(json!({ "title": "WithVariant", "body": "v" })),
    )
    .await;
    let content_id = body_to_json(resp.into_body()).await["id"]
        .as_str()
        .unwrap()
        .to_string();
    let content_uuid = uuid::Uuid::parse_str(&content_id).unwrap();

    // Add a twitter variant directly via storage (the variant route isn't on the
    // agent test router).
    use postghost::PlatformVariant;
    let variant = PlatformVariant {
        platform: postghost::Platform::Twitter,
        formatted_text: "thread".to_string(),
        metadata: serde_json::json!({}),
        formatted_at: chrono::Utc::now(),
    };
    state.storage.add_variant(content_uuid, &variant).unwrap();

    // Filter by platform=twitter → should find the content.
    let resp = send_authed(
        state.clone(),
        "GET",
        "/agent/posts?platform=twitter",
        &key,
        None,
    )
    .await;
    assert_eq!(resp.status(), StatusCode::OK);
    let v = body_to_json(resp.into_body()).await;
    assert_eq!(v["count"].as_u64(), Some(1));

    // Filter by platform=linked_in → should find nothing.
    let resp = send_authed(state, "GET", "/agent/posts?platform=linked_in", &key, None).await;
    let v = body_to_json(resp.into_body()).await;
    assert_eq!(v["count"].as_u64(), Some(0));
}

// ---------------------------------------------------------------------------
// Schedule + calendar
// ---------------------------------------------------------------------------

#[tokio::test]
async fn test_schedule_post() {
    let state = test_state();
    let (_id, key) = create_key(state.clone()).await;

    let resp = send_authed(
        state.clone(),
        "POST",
        "/agent/draft",
        &key,
        Some(json!({ "title": "Sched", "body": "y" })),
    )
    .await;
    let content_id = body_to_json(resp.into_body()).await["id"]
        .as_str()
        .unwrap()
        .to_string();

    let resp = send_authed(
        state,
        "POST",
        &format!("/agent/posts/{}/schedule", content_id),
        &key,
        Some(json!({
            "platform": "twitter",
            "scheduled_for": "2026-12-01T09:00:00Z",
        })),
    )
    .await;
    assert_eq!(resp.status(), StatusCode::CREATED);
    let v = body_to_json(resp.into_body()).await;
    assert_eq!(v["status"].as_str(), Some("pending"));
    assert_eq!(v["platform"].as_str(), Some("twitter"));
}

#[tokio::test]
async fn test_schedule_post_404_on_missing_content() {
    let state = test_state();
    let (_id, key) = create_key(state.clone()).await;
    let bogus = uuid::Uuid::new_v4();
    let resp = send_authed(
        state,
        "POST",
        &format!("/agent/posts/{}/schedule", bogus),
        &key,
        Some(json!({
            "platform": "twitter",
            "scheduled_for": "2026-12-01T09:00:00Z",
        })),
    )
    .await;
    assert_eq!(resp.status(), StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn test_calendar_lists_upcoming() {
    let state = test_state();
    let (_id, key) = create_key(state.clone()).await;

    let resp = send_authed(
        state.clone(),
        "POST",
        "/agent/draft",
        &key,
        Some(json!({ "title": "Cal", "body": "z" })),
    )
    .await;
    let content_id = body_to_json(resp.into_body()).await["id"]
        .as_str()
        .unwrap()
        .to_string();

    let _ = send_authed(
        state.clone(),
        "POST",
        &format!("/agent/posts/{}/schedule", content_id),
        &key,
        Some(json!({
            "platform": "linked_in",
            "scheduled_for": "2026-11-01T10:00:00Z",
        })),
    )
    .await;

    let resp = send_authed(state, "GET", "/agent/calendar", &key, None).await;
    assert_eq!(resp.status(), StatusCode::OK);
    let v = body_to_json(resp.into_body()).await;
    assert_eq!(v["count"].as_u64(), Some(1));
}
