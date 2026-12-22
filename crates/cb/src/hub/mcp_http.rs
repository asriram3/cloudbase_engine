//! MCP over HTTP on the hub itself: `POST /mcp` (MCP's streamable HTTP transport), with the same
//! tools as `cb mcp`, so a runtime in a container, or on a machine without the `cb` binary, can use
//! the hub with nothing but its token.
//!
//! - Every request carries `Authorization: Bearer <token>` (a node's or a user's); the tools act as
//!   that token, exactly as `cb mcp` would.
//! - `initialize` starts an MCP session and answers with an `Mcp-Session-Id` header; later requests
//!   send it back. A session belongs to the token that started it.
//! - Answers are plain JSON (no server-sent stream); notifications get 202. `GET /mcp` is 405, as
//!   the hub sends nothing unasked; `DELETE /mcp` ends the MCP session and its hub session.
//! - While a client keeps calling, the hub renews the lease of the hub session it joined, as
//!   `cb mcp` does in the background. An MCP session unused for 30 minutes is forgotten; its hub
//!   session's lease then lapses and its work goes back to the queue.

use super::client::Client;
use super::mcp::{error_reply, handle, State as Tools};
use super::store::Store;
use crate::config::Config;
use axum::body::Bytes;
use axum::extract::State;
use axum::http::{HeaderMap, HeaderValue, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::post;
use axum::{Json, Router};
use serde_json::{json, Value};
use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

/// An MCP session unused this long is forgotten.
pub const IDLE: Duration = Duration::from_secs(30 * 60);
const HEADER: &str = "mcp-session-id";

struct Session {
    token_hash: String,
    tools: Arc<Tools>,
    last_used: Mutex<Instant>,
}

#[derive(Clone)]
pub struct McpHttp {
    store: Store,
    /// Where the tools reach the hub's own API: its listen address.
    hub_url: String,
    sessions: Arc<Mutex<HashMap<String, Arc<Session>>>>,
    /// Engine defaults: the tools read no base here.
    cfg: Config,
}

impl McpHttp {
    pub fn new(store: Store, hub_url: String) -> anyhow::Result<McpHttp> {
        Ok(McpHttp { store, hub_url, sessions: Default::default(), cfg: Config::without_base(&[])? })
    }

    /// Renews the leases of hub sessions joined through live MCP sessions, and forgets idle ones.
    pub fn keep_alive(&self, every: Duration) {
        let me = self.clone();
        tokio::spawn(async move {
            let mut tick = tokio::time::interval(every);
            loop {
                tick.tick().await;
                let live: Vec<Arc<Session>> = {
                    let mut all = me.sessions.lock().unwrap();
                    all.retain(|_, s| s.last_used.lock().unwrap().elapsed() < IDLE);
                    all.values().cloned().collect()
                };
                for s in live {
                    let Some(sid) = s.tools.session.lock().unwrap().clone() else { continue };
                    let tools = s.tools.clone();
                    let _ = tokio::task::spawn_blocking(move || {
                        if let Err(e) = tools.client.post(&format!("/v1/sessions/{sid}/heartbeat"), &json!({})) {
                            if super::client::status_of(&e) == Some(410) {
                                *tools.session.lock().unwrap() = None;
                            }
                        }
                    })
                    .await;
                }
            }
        });
    }
}

pub fn router(m: McpHttp) -> Router {
    Router::new()
        .route(
            "/mcp",
            post(post_mcp)
                .get(|| async {
                    (StatusCode::METHOD_NOT_ALLOWED, Json(json!({ "error": "this hub sends nothing unasked; POST requests" })))
                })
                .delete(delete_mcp),
        )
        .with_state(m)
}

fn refuse(status: StatusCode, msg: &str) -> Response {
    let mut r = (status, Json(json!({ "error": msg }))).into_response();
    if status == StatusCode::UNAUTHORIZED {
        r.headers_mut().insert("www-authenticate", HeaderValue::from_static("Bearer"));
    }
    r
}

/// The caller's token, once the hub accepts it.
async fn token(m: &McpHttp, h: &HeaderMap) -> Result<(String, super::store::Actor), Response> {
    let t = h
        .get("authorization")
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.strip_prefix("Bearer "))
        .map(|t| t.trim().to_string())
        .ok_or_else(|| refuse(StatusCode::UNAUTHORIZED, "send a token: Authorization: Bearer <token>"))?;
    let actor = m.store.authenticate(&t).await.map_err(|_| refuse(StatusCode::UNAUTHORIZED, "unknown or revoked token"))?;
    Ok((t, actor))
}

fn session_of(m: &McpHttp, h: &HeaderMap, token: &str) -> Result<(String, Arc<Session>), Response> {
    let id = h
        .get(HEADER)
        .and_then(|v| v.to_str().ok())
        .ok_or_else(|| refuse(StatusCode::BAD_REQUEST, "no Mcp-Session-Id: send initialize first"))?;
    let s = m.sessions.lock().unwrap().get(id).cloned();
    match s {
        Some(s) if s.token_hash == super::hash_token(token) => {
            *s.last_used.lock().unwrap() = Instant::now();
            Ok((id.to_string(), s))
        }
        // Unknown, expired, or another token's: the client starts over with initialize.
        _ => Err(refuse(StatusCode::NOT_FOUND, "no such MCP session; send initialize again")),
    }
}

async fn post_mcp(State(m): State<McpHttp>, h: HeaderMap, body: Bytes) -> Response {
    let (token, actor) = match token(&m, &h).await {
        Ok(t) => t,
        Err(r) => return r,
    };
    let msg: Value = match serde_json::from_slice(&body) {
        Ok(v) => v,
        Err(e) => return (StatusCode::BAD_REQUEST, Json(error_reply(&Value::Null, -32700, &format!("parse error: {e}")))).into_response(),
    };
    if msg.is_array() {
        return (StatusCode::BAD_REQUEST, Json(error_reply(&Value::Null, -32600, "send one message per request"))).into_response();
    }
    let new_session = msg.get("method").and_then(Value::as_str) == Some("initialize");
    let (id, session) = if new_session {
        let tools = Tools {
            cfg: m.cfg.clone(),
            client: Client::new(m.hub_url.clone(), token.clone()),
            session: Default::default(),
            files: false,
            default_node: (actor.kind == "node").then(|| actor.id.clone()),
        };
        let s = Arc::new(Session { token_hash: super::hash_token(&token), tools: Arc::new(tools), last_used: Mutex::new(Instant::now()) });
        let id = super::random_id(24);
        m.sessions.lock().unwrap().insert(id.clone(), s.clone());
        (id, s)
    } else {
        match session_of(&m, &h, &token) {
            Ok(s) => s,
            Err(r) => return r,
        }
    };
    let tools = session.tools.clone();
    let answer = tokio::task::spawn_blocking(move || handle(&tools, &msg)).await.ok().flatten();
    let mut r = match answer {
        None => StatusCode::ACCEPTED.into_response(),
        Some(v) => Json(v).into_response(),
    };
    if new_session {
        r.headers_mut().insert(HEADER, HeaderValue::from_str(&id).expect("ids are plain text"));
    }
    r
}

async fn delete_mcp(State(m): State<McpHttp>, h: HeaderMap) -> Response {
    let (token, _) = match token(&m, &h).await {
        Ok(t) => t,
        Err(r) => return r,
    };
    let (id, session) = match session_of(&m, &h, &token) {
        Ok(s) => s,
        Err(r) => return r,
    };
    m.sessions.lock().unwrap().remove(&id);
    let tools = session.tools.clone();
    let _ = tokio::task::spawn_blocking(move || {
        if let Some(sid) = tools.session.lock().unwrap().take() {
            let _ = tools.client.delete(&format!("/v1/sessions/{sid}"));
        }
    })
    .await;
    StatusCode::NO_CONTENT.into_response()
}
