//! Integration tests for the MCP Streamable HTTP surface at `/mcp` (POSTGHOST-1).
//!
//! These tests exercise the production router built by
//! `api::build_router_from_arc` against in-memory SQLite storage with
//! `IrisClient` pointed at a closed port, so no Iris or platform network call
//! can succeed. Every MCP request carries the headers the `hydra-mcp-http`
//! v0.4.0 runtime requires: `MCP-Protocol-Version`, `Mcp-Method`, and
//! `Mcp-Name` for `tools/call`.

use axum::body::Body;
use axum::http::{Request, StatusCode};
use http_body_util::BodyExt;
use postghost_server::api::{build_router_from_arc, AppState};
use postghost_server::config::ServerConfig;
use postghost_server::iris::IrisClient;
use postghost_server::storage::SqliteStorage;
use serde_json::{json, Value};
use std::sync::Arc;
use tower::util::ServiceExt;

const PROTOCOL_VERSION: &str = "2026-07-28";

fn test_state() -> Arc<AppState> {
    let storage = SqliteStorage::in_memory().expect("in-memory db");
    let iris_client = IrisClient::new("http://127.0.0.1:1".to_string());
    Arc::new(AppState {
        storage,
        iris_client,
        config: ServerConfig::default(),
    })
}

fn test_router(state: &Arc<AppState>) -> axum::Router {
    build_router_from_arc(state.clone()).expect("build router")
}

async fn body_to_json(body: Body) -> Value {
    let bytes = body.collect().await.expect("collect body").to_bytes();
    serde_json::from_slice(&bytes).expect("valid json")
}

/// Create an agent key through the management API and return the raw key.
async fn create_key(state: &Arc<AppState>) -> String {
    let request = Request::builder()
        .method("POST")
        .uri("/api/v1/keys")
        .header("content-type", "application/json")
        .body(Body::from(r#"{"name":"mcp-test"}"#))
        .expect("request");
    let response = test_router(state).oneshot(request).await.expect("response");
    assert_eq!(response.status(), StatusCode::CREATED);
    let value = body_to_json(response.into_body()).await;
    value["key"].as_str().expect("raw key").to_string()
}

fn protocol_meta() -> Value {
    json!({
        "io.modelcontextprotocol/protocolVersion": PROTOCOL_VERSION,
        "io.modelcontextprotocol/clientCapabilities": {}
    })
}

/// POST one JSON-RPC request to `/mcp` through the full production router.
async fn mcp_request(
    state: &Arc<AppState>,
    key: Option<&str>,
    method: &str,
    extra_params: Value,
    tool_name: Option<&str>,
    extra_headers: &[(&str, &str)],
) -> axum::response::Response {
    let mut params = match extra_params {
        Value::Object(map) => map,
        other => panic!("params must be an object, got {other}"),
    };
    params.insert("_meta".to_string(), protocol_meta());
    let body = json!({
        "jsonrpc": "2.0",
        "id": 1,
        "method": method,
        "params": Value::Object(params),
    });

    let mut builder = Request::builder()
        .method("POST")
        .uri("/mcp")
        .header("content-type", "application/json")
        .header("accept", "application/json, text/event-stream")
        .header("MCP-Protocol-Version", PROTOCOL_VERSION)
        .header("Mcp-Method", method);
    if let Some(name) = tool_name {
        builder = builder.header("Mcp-Name", name);
    }
    for (name, value) in extra_headers {
        builder = builder.header(*name, *value);
    }
    if let Some(key) = key {
        builder = builder.header("authorization", format!("Bearer {key}"));
    }
    let request = builder
        .body(Body::from(serde_json::to_vec(&body).expect("json")))
        .expect("request");
    test_router(state).oneshot(request).await.expect("response")
}

async fn tool_call(
    state: &Arc<AppState>,
    key: &str,
    name: &str,
    arguments: Value,
) -> axum::response::Response {
    mcp_request(
        state,
        Some(key),
        "tools/call",
        json!({ "name": name, "arguments": arguments }),
        Some(name),
        &[],
    )
    .await
}

// ---------------------------------------------------------------------------
// Protocol surface
// ---------------------------------------------------------------------------

#[tokio::test]
async fn test_mcp_server_discover_returns_postghost() {
    let state = test_state();
    let key = create_key(&state).await;
    let response = mcp_request(&state, Some(&key), "server/discover", json!({}), None, &[]).await;
    assert_eq!(response.status(), StatusCode::OK);
    let value = body_to_json(response.into_body()).await;
    assert_eq!(
        value["result"]["supportedVersions"],
        json!([PROTOCOL_VERSION])
    );
    assert_eq!(
        value["result"]["_meta"]["io.modelcontextprotocol/serverInfo"]["name"],
        "postghost"
    );
}

#[tokio::test]
async fn test_mcp_tools_list_returns_nine_tools() {
    let state = test_state();
    let key = create_key(&state).await;
    let response = mcp_request(&state, Some(&key), "tools/list", json!({}), None, &[]).await;
    assert_eq!(response.status(), StatusCode::OK);
    let value = body_to_json(response.into_body()).await;
    let tools = value["result"]["tools"].as_array().expect("tools array");
    assert_eq!(tools.len(), 9);
    let names: Vec<&str> = tools
        .iter()
        .map(|tool| tool["name"].as_str().expect("tool name"))
        .collect();
    assert_eq!(
        names,
        vec![
            "create_draft",
            "list_posts",
            "get_post",
            "update_post",
            "delete_post",
            "schedule_post",
            "calendar",
            "format_content",
            "publish",
        ]
    );
    for tool in tools {
        let schema = tool["inputSchema"].as_object().expect("inputSchema object");
        assert!(!schema.is_empty(), "inputSchema must not be empty");
    }
}

#[tokio::test]
async fn test_mcp_rejects_method_header_mismatch() {
    let state = test_state();
    let key = create_key(&state).await;
    let body = json!({
        "jsonrpc": "2.0",
        "id": 1,
        "method": "tools/list",
        "params": { "_meta": protocol_meta() },
    });
    let request = Request::builder()
        .method("POST")
        .uri("/mcp")
        .header("content-type", "application/json")
        .header("accept", "application/json, text/event-stream")
        .header("MCP-Protocol-Version", PROTOCOL_VERSION)
        .header("Mcp-Method", "server/discover")
        .header("authorization", format!("Bearer {key}"))
        .body(Body::from(serde_json::to_vec(&body).expect("json")))
        .expect("request");
    let response = test_router(&state)
        .oneshot(request)
        .await
        .expect("response");
    assert_eq!(response.status(), StatusCode::BAD_REQUEST);
    let value = body_to_json(response.into_body()).await;
    assert_eq!(value["error"]["code"], -32020);
}

// ---------------------------------------------------------------------------
// Auth and origin policy
// ---------------------------------------------------------------------------

#[tokio::test]
async fn test_mcp_without_key_returns_401() {
    let state = test_state();
    let response = mcp_request(&state, None, "tools/list", json!({}), None, &[]).await;
    assert_eq!(response.status(), StatusCode::UNAUTHORIZED);
}

#[tokio::test]
async fn test_mcp_with_origin_header_is_rejected() {
    let state = test_state();
    let key = create_key(&state).await;
    let response = mcp_request(
        &state,
        Some(&key),
        "tools/list",
        json!({}),
        None,
        &[("origin", "https://example.com")],
    )
    .await;
    assert_eq!(response.status(), StatusCode::FORBIDDEN);
}

// ---------------------------------------------------------------------------
// Tools
// ---------------------------------------------------------------------------

#[tokio::test]
async fn test_mcp_create_draft_then_get_post_round_trips() {
    let state = test_state();
    let key = create_key(&state).await;

    let created = tool_call(
        &state,
        &key,
        "create_draft",
        json!({ "title": "MCP hello", "body": "MCP body" }),
    )
    .await;
    assert_eq!(created.status(), StatusCode::OK);
    let created = body_to_json(created.into_body()).await;
    let id = created["result"]["structuredContent"]["id"]
        .as_str()
        .expect("created id")
        .to_string();

    let fetched = tool_call(&state, &key, "get_post", json!({ "id": id })).await;
    assert_eq!(fetched.status(), StatusCode::OK);
    let fetched = body_to_json(fetched.into_body()).await;
    assert_eq!(fetched["result"]["structuredContent"]["title"], "MCP hello");
    assert_eq!(fetched["result"]["structuredContent"]["body"], "MCP body");

    let listed = tool_call(&state, &key, "list_posts", json!({})).await;
    let listed = body_to_json(listed.into_body()).await;
    assert_eq!(listed["result"]["structuredContent"]["count"], 1);
}

#[tokio::test]
async fn test_mcp_update_and_delete_post() {
    let state = test_state();
    let key = create_key(&state).await;

    let created = tool_call(
        &state,
        &key,
        "create_draft",
        json!({ "title": "Before", "body": "Body" }),
    )
    .await;
    let created = body_to_json(created.into_body()).await;
    let id = created["result"]["structuredContent"]["id"]
        .as_str()
        .expect("created id")
        .to_string();

    let updated = tool_call(
        &state,
        &key,
        "update_post",
        json!({ "id": id, "title": "After", "tags": ["mcp"] }),
    )
    .await;
    assert_eq!(updated.status(), StatusCode::OK);
    let updated = body_to_json(updated.into_body()).await;
    assert_eq!(
        updated["result"]["structuredContent"]["updated"]["title"],
        true
    );

    let fetched = tool_call(&state, &key, "get_post", json!({ "id": id })).await;
    let fetched = body_to_json(fetched.into_body()).await;
    assert_eq!(fetched["result"]["structuredContent"]["title"], "After");
    assert_eq!(
        fetched["result"]["structuredContent"]["tags"],
        json!(["mcp"])
    );

    let deleted = tool_call(&state, &key, "delete_post", json!({ "id": id })).await;
    assert_eq!(deleted.status(), StatusCode::OK);
    let deleted = body_to_json(deleted.into_body()).await;
    assert_eq!(deleted["result"]["structuredContent"]["deleted"], true);

    let missing = tool_call(&state, &key, "get_post", json!({ "id": id })).await;
    let missing = body_to_json(missing.into_body()).await;
    assert_eq!(missing["result"]["isError"], true);
}

#[tokio::test]
async fn test_mcp_schedule_post_records_without_publishing() {
    let state = test_state();
    let key = create_key(&state).await;

    let created = tool_call(
        &state,
        &key,
        "create_draft",
        json!({ "title": "Scheduled", "body": "Body" }),
    )
    .await;
    let created = body_to_json(created.into_body()).await;
    let id = created["result"]["structuredContent"]["id"]
        .as_str()
        .expect("created id")
        .to_string();

    let scheduled = tool_call(
        &state,
        &key,
        "schedule_post",
        json!({
            "id": id,
            "platform": "twitter",
            "scheduled_for": "2030-01-01T12:00:00Z"
        }),
    )
    .await;
    assert_eq!(scheduled.status(), StatusCode::OK);
    let scheduled = body_to_json(scheduled.into_body()).await;
    assert_eq!(
        scheduled["result"]["structuredContent"]["status"],
        "pending"
    );

    let calendar = tool_call(&state, &key, "calendar", json!({})).await;
    assert_eq!(calendar.status(), StatusCode::OK);
    let calendar = body_to_json(calendar.into_body()).await;
    assert_eq!(calendar["result"]["structuredContent"]["count"], 1);
    assert_eq!(
        calendar["result"]["structuredContent"]["upcoming"][0]["content_id"],
        id
    );
}

#[tokio::test]
async fn test_mcp_unknown_tool_is_a_jsonrpc_error() {
    let state = test_state();
    let key = create_key(&state).await;
    let response = tool_call(&state, &key, "delete_everything", json!({})).await;
    assert_eq!(response.status(), StatusCode::BAD_REQUEST);
    let value = body_to_json(response.into_body()).await;
    assert_eq!(value["error"]["code"], -32602);
    assert_eq!(
        value["error"]["message"],
        "tools/call names an undeclared tool"
    );
}

// ---------------------------------------------------------------------------
// Existing surfaces still answer
// ---------------------------------------------------------------------------

#[tokio::test]
async fn test_rest_health_and_agent_posts_still_answer() {
    let state = test_state();
    let key = create_key(&state).await;

    let health = test_router(&state)
        .oneshot(
            Request::builder()
                .method("GET")
                .uri("/health")
                .body(Body::empty())
                .expect("request"),
        )
        .await
        .expect("response");
    assert_eq!(health.status(), StatusCode::OK);

    let posts = test_router(&state)
        .oneshot(
            Request::builder()
                .method("GET")
                .uri("/agent/posts")
                .header("authorization", format!("Bearer {key}"))
                .body(Body::empty())
                .expect("request"),
        )
        .await
        .expect("response");
    assert_eq!(posts.status(), StatusCode::OK);
    let value = body_to_json(posts.into_body()).await;
    assert_eq!(value["count"], 0);
}

// ---------------------------------------------------------------------------
// Format + publish parity with the /agent routes
// ---------------------------------------------------------------------------

/// POST to an `/agent/*` route through the same full router the MCP surface
/// uses, so parity assertions compare identical production wiring.
async fn agent_request(
    state: &Arc<AppState>,
    uri: &str,
    key: &str,
    body: Option<Value>,
) -> axum::response::Response {
    let mut builder = Request::builder()
        .method("POST")
        .uri(uri)
        .header("authorization", format!("Bearer {key}"));
    let body = match body {
        Some(value) => {
            builder = builder.header("content-type", "application/json");
            Body::from(serde_json::to_vec(&value).expect("json"))
        }
        None => Body::empty(),
    };
    test_router(state)
        .oneshot(builder.body(body).expect("request"))
        .await
        .expect("response")
}

#[tokio::test]
async fn test_mcp_format_content_matches_agent_route() {
    let state = test_state();
    let key = create_key(&state).await;

    let created = tool_call(
        &state,
        &key,
        "create_draft",
        json!({ "title": "MCP format", "body": "Format this body", "tags": ["mcp"] }),
    )
    .await;
    let created = body_to_json(created.into_body()).await;
    let id = created["result"]["structuredContent"]["id"]
        .as_str()
        .expect("created id")
        .to_string();

    let args = json!({
        "id": id,
        "platform": "twitter",
        "include_call_to_action": true
    });

    let mcp_response = tool_call(&state, &key, "format_content", args.clone()).await;
    assert_eq!(mcp_response.status(), StatusCode::OK);
    let mcp_value = body_to_json(mcp_response.into_body()).await;
    assert!(mcp_value["result"]["isError"].is_null());
    let mcp_body = mcp_value["result"]["structuredContent"].clone();

    let agent_response = agent_request(
        &state,
        &format!("/agent/posts/{id}/format"),
        &key,
        Some(args),
    )
    .await;
    assert_eq!(agent_response.status(), StatusCode::CREATED);
    let agent_body = body_to_json(agent_response.into_body()).await;

    let mut mcp_cmp = mcp_body;
    let mut agent_cmp = agent_body;
    mcp_cmp.as_object_mut().unwrap().remove("formatted_at");
    agent_cmp.as_object_mut().unwrap().remove("formatted_at");
    assert_eq!(mcp_cmp, agent_cmp);
}

#[tokio::test]
async fn test_mcp_publish_matches_agent_route() {
    let state = test_state(); // Iris at 127.0.0.1:1 — unreachable by construction
    let key = create_key(&state).await;

    let created = tool_call(
        &state,
        &key,
        "create_draft",
        json!({ "title": "MCP publish", "body": "Publish this body" }),
    )
    .await;
    let created = body_to_json(created.into_body()).await;
    let id = created["result"]["structuredContent"]["id"]
        .as_str()
        .expect("created id")
        .to_string();

    let args = json!({ "id": id, "platform": "twitter" });

    let mcp_response = tool_call(&state, &key, "publish", args).await;
    assert_eq!(mcp_response.status(), StatusCode::OK);
    let mcp_value = body_to_json(mcp_response.into_body()).await;
    assert!(mcp_value["result"]["isError"].is_null());
    let mcp_body = mcp_value["result"]["structuredContent"].clone();
    assert_eq!(mcp_body["status"], "partial");

    let agent_response = agent_request(
        &state,
        &format!("/agent/posts/{id}/publish?platform=twitter"),
        &key,
        None,
    )
    .await;
    assert_eq!(agent_response.status(), StatusCode::OK);
    let agent_body = body_to_json(agent_response.into_body()).await;
    assert_eq!(mcp_body, agent_body);
}

#[tokio::test]
async fn test_mcp_format_and_publish_invalid_arguments_keep_error_text() {
    let state = test_state();
    let key = create_key(&state).await;

    let created = tool_call(
        &state,
        &key,
        "create_draft",
        json!({ "title": "Bad args", "body": "Body" }),
    )
    .await;
    let created = body_to_json(created.into_body()).await;
    let id = created["result"]["structuredContent"]["id"]
        .as_str()
        .expect("created id")
        .to_string();

    // Missing required `platform`.
    let response = tool_call(&state, &key, "format_content", json!({ "id": id })).await;
    let value = body_to_json(response.into_body()).await;
    assert_eq!(value["result"]["isError"], true);
    let text = value["result"]["content"][0]["text"]
        .as_str()
        .expect("error text");
    assert!(
        text.starts_with("invalid tool arguments:"),
        "unexpected error text: {text}"
    );

    // Wrong type for `platform`.
    let response = tool_call(&state, &key, "publish", json!({ "id": id, "platform": 5 })).await;
    let value = body_to_json(response.into_body()).await;
    assert_eq!(value["result"]["isError"], true);
    let text = value["result"]["content"][0]["text"]
        .as_str()
        .expect("error text");
    assert!(
        text.starts_with("invalid tool arguments:"),
        "unexpected error text: {text}"
    );
}
