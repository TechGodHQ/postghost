//! API key authentication for the agent API surface.
//!
//! Agent API routes (`/agent/*`) are protected by a bearer-token middleware
//! that hashes the incoming key with SHA-256 and looks it up in the
//! `agent_keys` table. Keys are never stored in plaintext — only their
//! SHA-256 hex digest.

use axum::{
    extract::State,
    http::{Request, StatusCode},
    middleware::Next,
    response::Response,
};
use sha2::{Digest, Sha256};

use crate::api::AppState;

/// Compute the SHA-256 hex digest of a raw API key string.
pub fn hash_key(raw: &str) -> String {
    let mut hasher = Sha256::new();
    hasher.update(raw.as_bytes());
    hex::encode(hasher.finalize())
}

/// Extract the bearer token from an `Authorization` header.
/// Returns `None` if the header is missing or not a `Bearer <token>` value.
///
/// The scheme is matched case-insensitively per RFC 7235 — `bearer x`,
/// `BEARER x`, and `Bearer x` are all accepted.
pub fn extract_bearer(headers: &axum::http::HeaderMap) -> Option<String> {
    let value = headers.get(axum::http::header::AUTHORIZATION)?;
    let s = value.to_str().ok()?;
    // Split into scheme + token on the first space.
    let (scheme, rest) = s.split_once(' ')?;
    if !scheme.eq_ignore_ascii_case("bearer") {
        return None;
    }
    let token = rest.trim();
    if token.is_empty() {
        None
    } else {
        Some(token.to_string())
    }
}

/// Middleware: require a valid agent API key on `/agent/*` requests.
///
/// - Missing/malformed `Authorization` header → 401
/// - Unknown key (no matching hash) → 401
/// - Valid key → request proceeds; `last_used_at` is stamped by the storage lookup
pub async fn require_api_key(
    State(state): State<std::sync::Arc<AppState>>,
    mut req: Request<axum::body::Body>,
    next: Next,
) -> Result<Response, (StatusCode, String)> {
    let token = extract_bearer(req.headers()).ok_or((
        StatusCode::UNAUTHORIZED,
        "missing or malformed Authorization header (expected 'Bearer <key>')".to_string(),
    ))?;

    let hashed = hash_key(&token);
    let found = state
        .storage
        .lookup_agent_key(&hashed)
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;

    match found {
        Some(_) => {
            req.extensions_mut().insert(AuthenticatedAgent);
            Ok(next.run(req).await)
        }
        None => Err((StatusCode::UNAUTHORIZED, "invalid API key".to_string())),
    }
}

/// Extension inserted into the request after successful auth.
/// Handlers can extract it to confirm the request was authenticated.
#[derive(Debug, Clone, Copy)]
pub struct AuthenticatedAgent;
