//! MCP Streamable HTTP surface served at `/mcp`.
//!
//! Exposes the agent operations as MCP tools over the stateless Streamable
//! HTTP runtime from `hydra-mcp-http` v0.4.0. Every tool calls the same
//! `agent_api` implementation the REST handlers use, so the two surfaces
//! cannot drift. Authentication is the existing bearer-key middleware —
//! the router is nested behind it in `api::build_router_from_arc`.

use std::sync::Arc;

use axum::Router;
use serde::Deserialize;
use serde_json::{json, Value};

use crate::agent_api::{
    calendar_impl, create_draft_impl, delete_post_impl, format_content_impl, get_post_impl,
    list_posts_impl, publish_content_impl, schedule_post_impl, update_post_impl,
    CreateDraftRequest, ListPostsQuery, SchedulePostRequest, UpdatePostRequest,
};
use crate::api::{AppState, FormatContentRequest};

/// Server name reported by `server/discover`.
const SERVER_NAME: &str = "postghost";

/// The nine agent operations, described as MCP tools. The manifest is
/// hand-written because PostGhost is not Hydra-projected; it mirrors the
/// `/agent/*` request types.
#[must_use]
pub fn tool_manifest() -> Value {
    json!({
        "tools": [
            {
                "name": "create_draft",
                "description": "Create a PostGhost draft. Repeat calls with the same title and body within 60 seconds return the existing draft.",
                "inputSchema": {
                    "type": "object",
                    "properties": {
                        "title": { "type": "string", "description": "Draft title" },
                        "body": { "type": "string", "description": "Draft body" },
                        "format": {
                            "type": "string",
                            "enum": ["markdown", "outline", "rich_text"],
                            "description": "Source content format (default markdown)"
                        },
                        "platform_targets": {
                            "type": "array",
                            "items": { "type": "string" },
                            "description": "Platforms this draft targets for formatting"
                        },
                        "tags": {
                            "type": "array",
                            "items": { "type": "string" },
                            "description": "Content tags"
                        }
                    },
                    "required": ["title", "body"],
                    "additionalProperties": false
                }
            },
            {
                "name": "list_posts",
                "description": "List PostGhost posts with optional workflow-state and platform filters.",
                "inputSchema": {
                    "type": "object",
                    "properties": {
                        "state": { "type": "string", "description": "Filter by workflow state (draft, in_review, approved, ...)" },
                        "platform": { "type": "string", "description": "Filter by platform db key (twitter, linked_in, instagram, blog, other:<name>)" },
                        "limit": { "type": "integer", "minimum": 1, "maximum": 200, "description": "Maximum posts to return (default 50)" }
                    },
                    "additionalProperties": false
                }
            },
            {
                "name": "get_post",
                "description": "Fetch one PostGhost post by id.",
                "inputSchema": {
                    "type": "object",
                    "properties": {
                        "id": { "type": "string", "description": "Post UUID" }
                    },
                    "required": ["id"],
                    "additionalProperties": false
                }
            },
            {
                "name": "update_post",
                "description": "Update the title, body and/or tags of an existing PostGhost post.",
                "inputSchema": {
                    "type": "object",
                    "properties": {
                        "id": { "type": "string", "description": "Post UUID" },
                        "title": { "type": "string", "description": "New title" },
                        "body": { "type": "string", "description": "New body" },
                        "tags": {
                            "type": "array",
                            "items": { "type": "string" },
                            "description": "Replacement tags"
                        }
                    },
                    "required": ["id"],
                    "additionalProperties": false
                }
            },
            {
                "name": "delete_post",
                "description": "Delete a PostGhost post by id.",
                "inputSchema": {
                    "type": "object",
                    "properties": {
                        "id": { "type": "string", "description": "Post UUID" }
                    },
                    "required": ["id"],
                    "additionalProperties": false
                }
            },
            {
                "name": "schedule_post",
                "description": "Schedule a PostGhost post for a platform. Records the schedule; publishing stays with the scheduler.",
                "inputSchema": {
                    "type": "object",
                    "properties": {
                        "id": { "type": "string", "description": "Post UUID" },
                        "platform": { "type": "string", "description": "Platform db key (twitter, linked_in, instagram, blog, other:<name>)" },
                        "scheduled_for": { "type": "string", "format": "date-time", "description": "RFC 3339 datetime, e.g. 2026-07-24T15:30:00Z" }
                    },
                    "required": ["id", "platform", "scheduled_for"],
                    "additionalProperties": false
                }
            },
            {
                "name": "calendar",
                "description": "List upcoming scheduled PostGhost content.",
                "inputSchema": {
                    "type": "object",
                    "properties": {},
                    "additionalProperties": false
                }
            },
            {
                "name": "format_content",
                "description": "Format a PostGhost post for a platform using the non-LLM baseline and persist the platform variant.",
                "inputSchema": {
                    "type": "object",
                    "properties": {
                        "id": { "type": "string", "description": "Post UUID" },
                        "platform": { "type": "string", "description": "Target platform db key (twitter, linked_in, instagram, blog, other:<name>)" },
                        "include_hashtags": { "type": "boolean", "description": "Append hashtags derived from content tags (default true)" },
                        "include_call_to_action": { "type": "boolean", "description": "Append the call-to-action suffix (default false)" },
                        "max_length": { "type": "integer", "minimum": 1, "description": "Override the platform's default max length" },
                        "tone": { "type": "string", "description": "Reserved for future LLM formatting; ignored by the baseline" }
                    },
                    "required": ["id", "platform"],
                    "additionalProperties": false
                }
            },
            {
                "name": "publish",
                "description": "Publish a PostGhost post through Iris, splitting threads per platform. Uses the saved platform variant when one exists.",
                "inputSchema": {
                    "type": "object",
                    "properties": {
                        "id": { "type": "string", "description": "Post UUID" },
                        "platform": { "type": "string", "description": "Target platform db key; omit to publish the raw body as one message" }
                    },
                    "required": ["id"],
                    "additionalProperties": false
                }
            }
        ]
    })
}

/// Build the `/mcp` router. The returned router serves one POST endpoint at
/// `/`; the host nests it at the explicit `/mcp` path behind bearer auth.
pub fn mcp_router(state: Arc<AppState>) -> anyhow::Result<Router> {
    let config = hydra_mcp_http::ServerConfig::new(
        SERVER_NAME,
        env!("CARGO_PKG_VERSION"),
        tool_manifest(),
        hydra_mcp_http::OriginPolicy::RejectPresented,
    );
    let router = hydra_mcp_http::router(config, move |name, arguments| {
        let state = state.clone();
        async move { dispatch(state, name, arguments).await }
    })
    .map_err(|error| anyhow::anyhow!("MCP HTTP configuration error: {error}"))?;
    Ok(router)
}

/// Dispatch one MCP tool call to the shared agent implementation.
async fn dispatch(state: Arc<AppState>, name: String, arguments: Value) -> Result<Value, String> {
    match name.as_str() {
        "create_draft" => {
            let req: CreateDraftRequest = parse_arguments(arguments)?;
            let (_status, value) = create_draft_impl(&state, &req).map_err(format_error)?;
            Ok(value)
        }
        "list_posts" => {
            let query: ListPostsQuery = parse_arguments(arguments)?;
            list_posts_impl(&state, &query).map_err(format_error)
        }
        "get_post" => {
            let args: IdArguments = parse_arguments(arguments)?;
            get_post_impl(&state, &args.id).map_err(format_error)
        }
        "update_post" => {
            let args: UpdatePostArguments = parse_arguments(arguments)?;
            let req = UpdatePostRequest {
                title: args.title,
                body: args.body,
                tags: args.tags,
            };
            update_post_impl(&state, &args.id, &req).map_err(format_error)
        }
        "delete_post" => {
            let args: IdArguments = parse_arguments(arguments)?;
            delete_post_impl(&state, &args.id).map_err(format_error)?;
            Ok(json!({ "id": args.id, "deleted": true }))
        }
        "schedule_post" => {
            let args: SchedulePostArguments = parse_arguments(arguments)?;
            let req = SchedulePostRequest {
                platform: args.platform,
                scheduled_for: args.scheduled_for,
            };
            let (_status, value) =
                schedule_post_impl(&state, &args.id, &req).map_err(format_error)?;
            Ok(value)
        }
        "calendar" => calendar_impl(&state).map_err(format_error),
        "format_content" => {
            let args: FormatContentArguments = parse_arguments(arguments)?;
            let (_status, value) = format_content_impl(&state, &args.id, &args.req)
                .await
                .map_err(format_error)?;
            Ok(value)
        }
        "publish" => {
            let args: PublishArguments = parse_arguments(arguments)?;
            publish_content_impl(&state, &args.id, args.platform.as_deref())
                .await
                .map_err(format_error)
        }
        other => Err(format!("unknown tool: {other}")),
    }
}

fn parse_arguments<T: serde::de::DeserializeOwned>(arguments: Value) -> Result<T, String> {
    serde_json::from_value(arguments).map_err(|error| format!("invalid tool arguments: {error}"))
}

fn format_error(error: (axum::http::StatusCode, String)) -> String {
    format!("{}: {}", error.0.as_u16(), error.1)
}

#[derive(Debug, Deserialize)]
struct IdArguments {
    id: String,
}

#[derive(Debug, Deserialize)]
struct UpdatePostArguments {
    id: String,
    title: Option<String>,
    body: Option<String>,
    tags: Option<Vec<String>>,
}

#[derive(Debug, Deserialize)]
struct SchedulePostArguments {
    id: String,
    platform: String,
    scheduled_for: String,
}

#[derive(Debug, Deserialize)]
struct FormatContentArguments {
    id: String,
    #[serde(flatten)]
    req: FormatContentRequest,
}

#[derive(Debug, Deserialize)]
struct PublishArguments {
    id: String,
    platform: Option<String>,
}
