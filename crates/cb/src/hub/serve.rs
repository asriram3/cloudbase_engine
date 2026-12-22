//! `cb serve`: the hub's HTTP API. JSON in and out, a bearer token on every call but /v1/health.

use super::store::{
    Actor, ChatPlace, ChatPlaceQuery, EventFilter, HubError, NewEvent, NewMessage, NewWork, StartSession, Store, WorkFilter,
};
use super::HubSettings;
use anyhow::{bail, Context, Result};
use axum::extract::{Path, Query, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use serde::Deserialize;
use serde_json::{json, Value};

impl IntoResponse for HubError {
    fn into_response(self) -> Response {
        let status = match &self {
            HubError::BadRequest(_) => StatusCode::BAD_REQUEST,
            HubError::Unauthorized(_) => StatusCode::UNAUTHORIZED,
            HubError::Forbidden(_) => StatusCode::FORBIDDEN,
            HubError::NotFound(_) => StatusCode::NOT_FOUND,
            HubError::Conflict(_) => StatusCode::CONFLICT,
            HubError::Gone(_) => StatusCode::GONE,
            HubError::Internal(e) => {
                eprintln!("cb serve: {e:#}");
                StatusCode::INTERNAL_SERVER_ERROR
            }
        };
        let msg = match &self {
            HubError::Internal(_) => "internal error; see the hub's log".to_string(),
            other => other.to_string(),
        };
        (status, Json(json!({ "error": msg }))).into_response()
    }
}

pub(crate) type R = Result<Json<Value>, HubError>;

pub(crate) fn ok<T: serde::Serialize>(v: T) -> R {
    serde_json::to_value(v).map(Json).map_err(|e| HubError::Internal(e.into()))
}

pub(crate) async fn auth(store: &Store, headers: &HeaderMap) -> Result<Actor, HubError> {
    let token = headers
        .get("authorization")
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.strip_prefix("Bearer "))
        .ok_or_else(|| HubError::Unauthorized("send a token: Authorization: Bearer <token>".into()))?;
    store.authenticate(token.trim()).await
}

/// Refuses to start against a database whose schema is behind this engine.
pub async fn pending_migrations(store: &Store) -> Result<Vec<i64>> {
    let exists: (bool,) = sqlx::query_as("select to_regclass('_sqlx_migrations') is not null").fetch_one(&store.pool).await?;
    let applied: Vec<i64> = if exists.0 {
        sqlx::query_as::<_, (i64,)>("select version from _sqlx_migrations where success")
            .fetch_all(&store.pool)
            .await?
            .into_iter()
            .map(|r| r.0)
            .collect()
    } else {
        Vec::new()
    };
    Ok(super::MIGRATOR.iter().map(|m| m.version).filter(|v| !applied.contains(v)).collect())
}

pub fn router(store: Store, feed: super::stream::Feed, mcp: super::mcp_http::McpHttp) -> Router {
    let stream = Router::new().route("/v1/events/stream", get(super::stream::handler)).with_state(feed);
    Router::new()
        .route("/v1/health", get(health))
        .route("/v1/whoami", get(whoami))
        .route("/v1/roster", get(roster).post(roster_add))
        .route("/v1/sessions", post(session_start))
        .route("/v1/sessions/{id}/heartbeat", post(session_heartbeat))
        .route("/v1/sessions/{id}", axum::routing::delete(session_end))
        .route("/v1/work", get(work_list).post(work_add))
        .route("/v1/work/next", post(work_next))
        .route("/v1/work/{id}", get(work_get))
        .route("/v1/work/{id}/claim", post(work_claim))
        .route("/v1/work/{id}/finish", post(work_finish))
        .route("/v1/work/{id}/cancel", post(work_cancel))
        .route("/v1/events", get(events_list).post(events_add))
        .route("/v1/messages", post(message_send))
        .route("/v1/messages/{id}", get(message_get))
        .route("/v1/chat/places", get(chat_places).post(chat_place_save))
        .route("/v1/chat/cursors/{adapter}", get(chat_cursor).post(chat_cursor_save))
        .route("/v1/inbox", get(inbox))
        .route("/v1/tasks/{id}/log", get(task_log))
        .merge(super::agents::router())
        .with_state(store)
        .merge(stream)
        .merge(super::mcp_http::router(mcp))
}

pub async fn run(settings: HubSettings) -> Result<()> {
    let pool = super::connect(&settings.database).await?;
    let store = Store::new(pool, settings.lease, settings.heartbeat, settings.agents.clone());
    let pending = pending_migrations(&store).await?;
    if !pending.is_empty() {
        bail!("the database is missing {} migration(s) ({pending:?}); run `cb hub migrate` first", pending.len());
    }
    let listener =
        tokio::net::TcpListener::bind(&settings.listen).await.with_context(|| format!("cannot listen on {}", settings.listen))?;
    eprintln!("cb serve {}: listening on {}, lease {}s", env!("CARGO_PKG_VERSION"), listener.local_addr()?, settings.lease.num_seconds());

    let hooks = match &settings.hooks_listen {
        None => None,
        Some(addr) => {
            let base = settings.hooks_base.clone().with_context(|| {
                "hub.hooks.listen is set, but there is no base to read hooks from: set hub.hooks.base to a copy of the base this user can read"
            })?;
            let l = tokio::net::TcpListener::bind(addr).await.with_context(|| format!("cannot listen for hooks on {addr}"))?;
            let n = super::hooks::list(&base, &settings.hook_limits, &settings.default_sensitivity)
                .iter()
                .filter(|(_, h)| h.as_ref().is_ok_and(|h| h.enabled))
                .count();
            eprintln!("cb serve: hooks on {} (POST /hooks/<name>), {n} enabled in {}", l.local_addr()?, base.display());
            Some((l, base))
        }
    };

    let sweeper = store.clone();
    tokio::spawn(async move {
        let mut tick = tokio::time::interval(std::time::Duration::from_secs(30));
        loop {
            tick.tick().await;
            match sweeper.sweep().await {
                Ok(l) if !l.is_empty() => eprintln!("cb serve: lease lapsed for {}", l.join(", ")),
                Ok(_) => {}
                Err(e) => eprintln!("cb serve: sweep failed: {e}"),
            }
        }
    });

    // Open event streams never end on their own, so shutdown tells them to.
    let (stop_tx, stop_rx) = tokio::sync::watch::channel(false);
    let feed = super::stream::Feed::start(store.clone(), stop_rx.clone());
    let hooks_task = hooks.map(|(l, base)| {
        let state = super::hooks::HooksState {
            store: store.clone(),
            base,
            limits: settings.hook_limits.clone(),
            default_sensitivity: settings.default_sensitivity.clone(),
            limiter: Default::default(),
        };
        let mut stop = stop_rx.clone();
        tokio::spawn(async move {
            let r = axum::serve(l, super::hooks::router(state))
                .with_graceful_shutdown(async move {
                    let _ = stop.wait_for(|s| *s).await;
                })
                .await;
            if let Err(e) = r {
                eprintln!("cb serve: the hooks listener failed: {e}");
            }
        })
    });
    // The MCP tools reach the hub's own API on its listen address (loopback when it binds every address).
    let mut own = listener.local_addr()?;
    if own.ip().is_unspecified() {
        own.set_ip(if own.is_ipv4() { std::net::Ipv4Addr::LOCALHOST.into() } else { std::net::Ipv6Addr::LOCALHOST.into() });
    }
    let mcp = super::mcp_http::McpHttp::new(store.clone(), format!("http://{own}"))?;
    mcp.keep_alive(std::time::Duration::from_secs(settings.heartbeat.num_seconds().max(5) as u64));
    axum::serve(listener, router(store, feed, mcp))
        .with_graceful_shutdown(async move {
            shutdown().await;
            let _ = stop_tx.send(true);
        })
        .await?;
    if let Some(t) = hooks_task {
        let _ = t.await;
    }
    eprintln!("cb serve: stopped");
    Ok(())
}

async fn shutdown() {
    let ctrl_c = async {
        let _ = tokio::signal::ctrl_c().await;
    };
    #[cfg(unix)]
    let term = async {
        if let Ok(mut s) = tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate()) {
            s.recv().await;
        }
    };
    #[cfg(not(unix))]
    let term = std::future::pending::<()>();
    tokio::select! { _ = ctrl_c => {}, _ = term => {} }
}

// ---- handlers ----

async fn health(State(s): State<Store>) -> R {
    let db = sqlx::query("select 1").execute(&s.pool).await.is_ok();
    ok(json!({ "ok": db, "version": env!("CARGO_PKG_VERSION"), "database": if db { "up" } else { "down" } }))
}

async fn whoami(State(s): State<Store>, h: HeaderMap) -> R {
    ok(auth(&s, &h).await?)
}

async fn roster(State(s): State<Store>, h: HeaderMap) -> R {
    let a = auth(&s, &h).await?;
    ok(s.roster(&a).await?)
}

#[derive(Deserialize)]
struct RosterAdd {
    role: String,
    runtime: String,
    node: String,
    id: Option<String>,
}

async fn roster_add(State(s): State<Store>, h: HeaderMap, Json(b): Json<RosterAdd>) -> R {
    let a = auth(&s, &h).await?;
    ok(s.add_instance(&a, &b.role, &b.runtime, &b.node, b.id.as_deref()).await?)
}

async fn session_start(State(s): State<Store>, h: HeaderMap, Json(b): Json<StartSession>) -> R {
    let a = auth(&s, &h).await?;
    ok(s.start_session(&a, b).await?)
}

/// The body is optional: older clients send none, or `{}`.
async fn session_heartbeat(State(s): State<Store>, h: HeaderMap, Path(id): Path<String>, body: axum::body::Bytes) -> R {
    let a = auth(&s, &h).await?;
    let facts: super::agents::Facts = if body.is_empty() {
        Default::default()
    } else {
        serde_json::from_slice(&body).map_err(|e| HubError::BadRequest(format!("the heartbeat's body does not read: {e}")))?
    };
    ok(s.heartbeat(&a, &id, &facts).await?)
}

async fn session_end(State(s): State<Store>, h: HeaderMap, Path(id): Path<String>) -> R {
    let a = auth(&s, &h).await?;
    ok(s.end_session(&a, &id).await?)
}

async fn work_list(State(s): State<Store>, h: HeaderMap, Query(f): Query<WorkFilter>) -> R {
    let a = auth(&s, &h).await?;
    ok(s.list_work(&a, f).await?)
}

async fn work_add(State(s): State<Store>, h: HeaderMap, Json(b): Json<NewWork>) -> R {
    let a = auth(&s, &h).await?;
    ok(s.add_work(&a, b).await?)
}

async fn work_get(State(s): State<Store>, h: HeaderMap, Path(id): Path<String>) -> R {
    let a = auth(&s, &h).await?;
    ok(s.get_work(&a, &id).await?)
}

#[derive(Deserialize)]
struct BySession {
    session: String,
}

async fn work_next(State(s): State<Store>, h: HeaderMap, Json(b): Json<BySession>) -> R {
    let a = auth(&s, &h).await?;
    ok(json!({ "work": s.next_work(&a, &b.session).await? }))
}

async fn work_claim(State(s): State<Store>, h: HeaderMap, Path(id): Path<String>, Json(b): Json<BySession>) -> R {
    let a = auth(&s, &h).await?;
    ok(s.claim_work(&a, &b.session, &id).await?)
}

#[derive(Deserialize)]
struct Finish {
    session: String,
    outcome: String,
    result: Option<String>,
}

async fn work_finish(State(s): State<Store>, h: HeaderMap, Path(id): Path<String>, Json(b): Json<Finish>) -> R {
    let a = auth(&s, &h).await?;
    ok(s.finish_work(&a, &b.session, &id, &b.outcome, b.result).await?)
}

async fn work_cancel(State(s): State<Store>, h: HeaderMap, Path(id): Path<String>) -> R {
    let a = auth(&s, &h).await?;
    ok(s.cancel_work(&a, &id).await?)
}

async fn events_list(State(s): State<Store>, h: HeaderMap, Query(f): Query<EventFilter>) -> R {
    let a = auth(&s, &h).await?;
    ok(s.events(&a, f).await?)
}

async fn events_add(State(s): State<Store>, h: HeaderMap, Json(b): Json<NewEvent>) -> R {
    let a = auth(&s, &h).await?;
    ok(s.record(&a, b).await?)
}

async fn message_send(State(s): State<Store>, h: HeaderMap, Json(b): Json<NewMessage>) -> R {
    let a = auth(&s, &h).await?;
    ok(s.send(&a, b).await?)
}

async fn message_get(State(s): State<Store>, h: HeaderMap, Path(id): Path<i64>) -> R {
    let a = auth(&s, &h).await?;
    ok(s.get_message(&a, id).await?)
}

async fn chat_places(State(s): State<Store>, h: HeaderMap, Query(q): Query<ChatPlaceQuery>) -> R {
    let a = auth(&s, &h).await?;
    ok(s.chat_places(&a, q).await?)
}

async fn chat_place_save(State(s): State<Store>, h: HeaderMap, Json(b): Json<ChatPlace>) -> R {
    let a = auth(&s, &h).await?;
    ok(s.save_chat_place(&a, b).await?)
}

async fn chat_cursor(State(s): State<Store>, h: HeaderMap, Path(adapter): Path<String>) -> R {
    let a = auth(&s, &h).await?;
    ok(json!({ "adapter": adapter, "last_event": s.chat_cursor(&a, &adapter).await? }))
}

#[derive(Deserialize)]
struct CursorBody {
    last_event: i64,
}

async fn chat_cursor_save(State(s): State<Store>, h: HeaderMap, Path(adapter): Path<String>, Json(b): Json<CursorBody>) -> R {
    let a = auth(&s, &h).await?;
    ok(json!({ "adapter": adapter, "last_event": s.save_chat_cursor(&a, &adapter, b.last_event).await? }))
}

#[derive(Deserialize)]
struct InboxQuery {
    session: String,
    #[serde(default)]
    peek: bool,
}

async fn inbox(State(s): State<Store>, h: HeaderMap, Query(q): Query<InboxQuery>) -> R {
    let a = auth(&s, &h).await?;
    ok(s.inbox(&a, &q.session, q.peek).await?)
}

#[derive(Deserialize)]
struct LogQuery {
    /// The task's own sensitivity: the log is labelled with it and holds nothing above it.
    sensitivity: Option<String>,
    /// md (default): the file itself, as text/markdown; json: the file plus what went into it.
    format: Option<String>,
}

async fn task_log(State(s): State<Store>, h: HeaderMap, Path(id): Path<String>, Query(q): Query<LogQuery>) -> Result<Response, HubError> {
    let a = auth(&s, &h).await?;
    let log = s.task_log(&a, &id, q.sensitivity.as_deref()).await?;
    Ok(match q.format.as_deref() {
        Some("json") => Json(log).into_response(),
        None | Some("md") => ([(axum::http::header::CONTENT_TYPE, "text/markdown; charset=utf-8")], log.markdown).into_response(),
        Some(f) => return Err(HubError::BadRequest(format!("format {f:?} must be md or json"))),
    })
}
