//! Every hub operation, written once. `serve` calls these for HTTP; `admin` for direct use.
//!
//! Rules kept here, not in the callers:
//! - a session holds one roster slot under a lease; a heartbeat renews it and the work it holds;
//! - a lapsed lease ends the session and puts its claimed work back in the queue;
//! - only a session's owner (or an admin) may act through it;
//! - every change is also recorded as an event.

use super::{random_id, valid_id};
use chrono::{DateTime, Duration, Utc};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use sqlx::{PgPool, Postgres, Transaction};

#[derive(Debug)]
pub enum HubError {
    BadRequest(String),
    Unauthorized(String),
    Forbidden(String),
    NotFound(String),
    Conflict(String),
    /// The session's lease lapsed; join again.
    Gone(String),
    Internal(anyhow::Error),
}

impl std::fmt::Display for HubError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            HubError::BadRequest(m)
            | HubError::Unauthorized(m)
            | HubError::Forbidden(m)
            | HubError::NotFound(m)
            | HubError::Conflict(m)
            | HubError::Gone(m) => f.write_str(m),
            HubError::Internal(e) => write!(f, "internal error: {e:#}"),
        }
    }
}

impl From<sqlx::Error> for HubError {
    fn from(e: sqlx::Error) -> Self {
        HubError::Internal(e.into())
    }
}

pub type HResult<T> = Result<T, HubError>;

fn bad(m: impl Into<String>) -> HubError {
    HubError::BadRequest(m.into())
}

/// Who is calling, from their token.
#[derive(Debug, Clone, Serialize)]
pub struct Actor {
    pub kind: String,
    pub id: String,
    pub admin: bool,
    pub clearance: String,
}

impl Actor {
    pub fn label(&self) -> String {
        format!("{}:{}", self.kind, self.id)
    }
}

#[derive(Debug, Clone, Serialize, sqlx::FromRow)]
pub struct Instance {
    pub id: String,
    pub role: String,
    pub runtime: String,
    pub node: String,
    pub created: DateTime<Utc>,
}

#[derive(Debug, Clone, Serialize, sqlx::FromRow)]
pub struct RosterRow {
    pub id: String,
    pub role: String,
    pub runtime: String,
    pub node: String,
    pub session: Option<String>,
    pub owner: Option<String>,
    pub client: Option<String>,
    pub heartbeat: Option<DateTime<Utc>>,
    pub lease_until: Option<DateTime<Utc>>,
    pub unread: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SessionInfo {
    pub session: String,
    pub instance: String,
    pub role: String,
    pub runtime: String,
    pub node: String,
    pub lease_until: DateTime<Utc>,
    pub heartbeat_secs: i64,
}

#[derive(Debug, Clone, sqlx::FromRow)]
struct SessionRow {
    id: String,
    instance: String,
    owner_kind: String,
    owner: String,
    ended: Option<DateTime<Utc>>,
    end_reason: Option<String>,
    role: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, sqlx::FromRow)]
pub struct Work {
    pub id: String,
    pub kind: String,
    pub title: String,
    pub role: String,
    pub instance: Option<String>,
    pub project: Option<String>,
    pub task: Option<String>,
    pub priority: i32,
    pub status: String,
    pub session: Option<String>,
    pub result: Option<String>,
    pub created_by: String,
    pub created: DateTime<Utc>,
    pub updated: DateTime<Utc>,
}

#[derive(Debug, Clone, Serialize, Deserialize, sqlx::FromRow)]
pub struct Event {
    pub id: i64,
    pub at: DateTime<Utc>,
    pub kind: String,
    pub actor: String,
    pub instance: Option<String>,
    pub session: Option<String>,
    pub work: Option<String>,
    pub task: Option<String>,
    pub data: Value,
}

#[derive(Debug, Clone, Serialize, Deserialize, sqlx::FromRow)]
pub struct Message {
    pub id: i64,
    pub at: DateTime<Utc>,
    pub sender: String,
    pub to_kind: String,
    pub to_id: String,
    pub body: String,
    pub work: Option<String>,
}

#[derive(Debug, Default, Deserialize)]
pub struct StartSession {
    pub instance: Option<String>,
    pub role: Option<String>,
    pub runtime: Option<String>,
    pub node: Option<String>,
    pub client: Option<String>,
    /// Add a slot when none is free (needs role, runtime and node).
    #[serde(default)]
    pub create: bool,
}

#[derive(Debug, Default, Deserialize)]
pub struct NewWork {
    pub id: Option<String>,
    pub kind: Option<String>,
    pub title: String,
    pub role: Option<String>,
    pub instance: Option<String>,
    pub project: Option<String>,
    pub task: Option<String>,
    pub priority: Option<i32>,
}

#[derive(Debug, Default, Deserialize)]
pub struct WorkFilter {
    pub status: Option<String>,
    pub role: Option<String>,
    pub session: Option<String>,
    pub limit: Option<i64>,
}

#[derive(Debug, Default, Deserialize)]
pub struct NewEvent {
    pub kind: Option<String>,
    pub session: Option<String>,
    pub work: Option<String>,
    pub task: Option<String>,
    pub text: Option<String>,
    pub data: Option<Value>,
}

#[derive(Debug, Default, Deserialize)]
pub struct EventFilter {
    pub since: Option<i64>,
    pub kind: Option<String>,
    pub work: Option<String>,
    pub task: Option<String>,
    pub limit: Option<i64>,
}

#[derive(Debug, Default, Deserialize)]
pub struct NewMessage {
    pub to: String,
    pub body: String,
    pub session: Option<String>,
    pub work: Option<String>,
}

const WORK_COLS: &str = "id, kind, title, role, instance, project, task, priority, status, session, result, created_by, created, updated";
const EVENT_COLS: &str = "id, at, kind, actor, instance, session, work, task, data";
const MESSAGE_COLS: &str = "id, at, sender, to_kind, to_id, body, work";

#[derive(Clone)]
pub struct Store {
    pub pool: PgPool,
    pub lease: Duration,
    pub heartbeat: Duration,
}

impl Store {
    pub fn new(pool: PgPool, lease: Duration, heartbeat: Duration) -> Store {
        Store { pool, lease, heartbeat }
    }

    // ---- identity ----

    pub async fn authenticate(&self, token: &str) -> HResult<Actor> {
        let hash = super::hash_token(token);
        let row: Option<(String, String)> =
            sqlx::query_as("update tokens set last_used = now() where hash = $1 and revoked is null returning subject_kind, subject")
                .bind(&hash)
                .fetch_optional(&self.pool)
                .await?;
        let (kind, id) = row.ok_or_else(|| HubError::Unauthorized("unknown or revoked token".into()))?;
        match kind.as_str() {
            "user" => {
                let u: Option<(bool, String)> =
                    sqlx::query_as("select admin, clearance from users where id = $1").bind(&id).fetch_optional(&self.pool).await?;
                let (admin, clearance) = u.ok_or_else(|| HubError::Unauthorized(format!("token's user {id} no longer exists")))?;
                Ok(Actor { kind, id, admin, clearance })
            }
            _ => {
                let n = sqlx::query("update nodes set last_seen = now() where id = $1").bind(&id).execute(&self.pool).await?;
                if n.rows_affected() == 0 {
                    return Err(HubError::Unauthorized(format!("token's node {id} no longer exists")));
                }
                Ok(Actor { kind, id, admin: false, clearance: "personal".into() })
            }
        }
    }

    // ---- leases ----

    /// Ends sessions whose lease lapsed and puts their claimed work back in the queue.
    pub async fn sweep(&self) -> HResult<Vec<String>> {
        let mut tx = self.pool.begin().await?;
        let lapsed: Vec<(String, String)> = sqlx::query_as(
            "update sessions set ended = now(), end_reason = 'lease lapsed'
             where id in (select id from sessions where ended is null and lease_until < now() for update skip locked)
             returning id, instance",
        )
        .fetch_all(&mut *tx)
        .await?;
        for (sid, inst) in &lapsed {
            let freed = requeue(&mut tx, sid).await?;
            event(&mut tx, "session.lapsed", "hub", Some(inst), Some(sid), None, None, json!({ "requeued": freed })).await?;
        }
        tx.commit().await?;
        Ok(lapsed.into_iter().map(|(s, _)| s).collect())
    }

    // ---- roster ----

    pub async fn add_instance(&self, actor: &Actor, role: &str, runtime: &str, node: &str, id: Option<&str>) -> HResult<Instance> {
        for (what, v) in [("role", role), ("runtime", runtime), ("node", node)] {
            if !valid_id(v) {
                return Err(bad(format!("{what} {v:?} must be lowercase letters, digits, dots and dashes")));
            }
        }
        if !actor.admin && !(actor.kind == "node" && actor.id == node) {
            return Err(HubError::Forbidden(format!("only an admin or node {node} itself may add slots on {node}")));
        }
        let known: Option<(String,)> = sqlx::query_as("select id from nodes where id = $1").bind(node).fetch_optional(&self.pool).await?;
        if known.is_none() {
            return Err(HubError::NotFound(format!("no node {node}; an admin adds it with `cb hub node add {node}`")));
        }
        let id = match id {
            Some(i) if valid_id(i) => i.to_string(),
            Some(i) => return Err(bad(format!("instance id {i:?} must be lowercase letters, digits, dots and dashes"))),
            None => format!("{role}.{}.{node}.{}", short_runtime(runtime), random_id(4)),
        };
        let mut tx = self.pool.begin().await?;
        let inst: Instance = sqlx::query_as(
            "insert into instances (id, role, runtime, node) values ($1, $2, $3, $4)
             on conflict (id) do nothing returning id, role, runtime, node, created",
        )
        .bind(&id)
        .bind(role)
        .bind(runtime)
        .bind(node)
        .fetch_optional(&mut *tx)
        .await?
        .ok_or_else(|| HubError::Conflict(format!("slot {id} already exists")))?;
        event(
            &mut tx,
            "roster.added",
            &actor.label(),
            Some(&id),
            None,
            None,
            None,
            json!({ "role": role, "runtime": runtime, "node": node }),
        )
        .await?;
        tx.commit().await?;
        Ok(inst)
    }

    pub async fn roster(&self) -> HResult<Vec<RosterRow>> {
        self.sweep().await?;
        Ok(sqlx::query_as(
            "select i.id, i.role, i.runtime, i.node, s.id as session, s.owner_kind || ':' || s.owner as owner, s.client,
                    s.heartbeat, s.lease_until,
                    (select count(*) from messages m where m.read_at is null and m.to_kind = 'instance' and m.to_id = i.id) as unread
             from instances i left join sessions s on s.instance = i.id and s.ended is null
             where i.retired is null order by i.role, i.node, i.id",
        )
        .fetch_all(&self.pool)
        .await?)
    }

    // ---- sessions ----

    pub async fn start_session(&self, actor: &Actor, req: StartSession) -> HResult<SessionInfo> {
        self.sweep().await?;
        let mut tx = self.pool.begin().await?;
        let inst: Option<Instance> = match &req.instance {
            Some(id) => {
                let i: Instance =
                    sqlx::query_as("select id, role, runtime, node, created from instances where id = $1 and retired is null for update")
                        .bind(id)
                        .fetch_optional(&mut *tx)
                        .await?
                        .ok_or_else(|| HubError::NotFound(format!("no slot {id}; `cb roster` lists them")))?;
                let live: Option<(String,)> = sqlx::query_as("select id from sessions where instance = $1 and ended is null")
                    .bind(id)
                    .fetch_optional(&mut *tx)
                    .await?;
                if let Some((sid,)) = live {
                    return Err(HubError::Conflict(format!("slot {id} is held by session {sid}")));
                }
                Some(i)
            }
            None => {
                let role = req.role.as_deref().ok_or_else(|| bad("give an instance or a role"))?;
                sqlx::query_as(
                    "select id, role, runtime, node, created from instances i
                     where retired is null and role = $1
                       and ($2::text is null or runtime = $2) and ($3::text is null or node = $3)
                       and not exists (select 1 from sessions s where s.instance = i.id and s.ended is null)
                     order by id limit 1 for update skip locked",
                )
                .bind(role)
                .bind(&req.runtime)
                .bind(&req.node)
                .fetch_optional(&mut *tx)
                .await?
            }
        };
        let inst = match inst {
            Some(i) => i,
            None if req.create => {
                tx.rollback().await?;
                let (role, runtime, node) = match (&req.role, &req.runtime, &req.node) {
                    (Some(r), Some(rt), Some(n)) => (r.clone(), rt.clone(), n.clone()),
                    _ => return Err(bad("adding a slot needs role, runtime and node")),
                };
                self.add_instance(actor, &role, &runtime, &node, None).await?;
                return Box::pin(self.start_session(actor, StartSession { create: false, ..req })).await;
            }
            None => {
                let role = req.role.clone().unwrap_or_default();
                let mut where_ = String::new();
                if let Some(n) = &req.node {
                    where_.push_str(&format!(" on {n}"));
                }
                return Err(HubError::NotFound(format!(
                    "no free {role} slot{where_}; add one with `cb roster add {role}` or join with --new"
                )));
            }
        };
        if actor.kind == "node" && actor.id != inst.node {
            return Err(HubError::Forbidden(format!("node {} may not take slot {} on {}", actor.id, inst.id, inst.node)));
        }
        let sid = format!("s-{}", random_id(10));
        let lease_until: (DateTime<Utc>,) = sqlx::query_as(
            "insert into sessions (id, instance, owner_kind, owner, client, lease_until)
             values ($1, $2, $3, $4, $5, now() + $6::interval) returning lease_until",
        )
        .bind(&sid)
        .bind(&inst.id)
        .bind(&actor.kind)
        .bind(&actor.id)
        .bind(&req.client)
        .bind(self.lease)
        .fetch_one(&mut *tx)
        .await?;
        event(&mut tx, "session.started", &actor.label(), Some(&inst.id), Some(&sid), None, None, json!({ "client": req.client })).await?;
        tx.commit().await?;
        Ok(SessionInfo {
            session: sid,
            instance: inst.id,
            role: inst.role,
            runtime: inst.runtime,
            node: inst.node,
            lease_until: lease_until.0,
            heartbeat_secs: self.heartbeat.num_seconds(),
        })
    }

    /// Loads a live session the actor may use.
    async fn session(&self, actor: &Actor, sid: &str) -> HResult<SessionRow> {
        let s: SessionRow = sqlx::query_as(
            "select s.id, s.instance, s.owner_kind, s.owner, s.ended, s.end_reason, i.role
             from sessions s join instances i on i.id = s.instance where s.id = $1",
        )
        .bind(sid)
        .fetch_optional(&self.pool)
        .await?
        .ok_or_else(|| HubError::NotFound(format!("no session {sid}")))?;
        if !actor.admin && !(s.owner_kind == actor.kind && s.owner == actor.id) {
            return Err(HubError::Forbidden(format!("session {sid} belongs to {}:{}", s.owner_kind, s.owner)));
        }
        if s.ended.is_some() {
            return Err(HubError::Gone(format!(
                "session {sid} ended ({}); join again",
                s.end_reason.clone().unwrap_or_else(|| "released".into())
            )));
        }
        Ok(s)
    }

    pub async fn heartbeat(&self, actor: &Actor, sid: &str) -> HResult<Value> {
        self.sweep().await?;
        let s = self.session(actor, sid).await?;
        let (lease_until,): (DateTime<Utc>,) =
            sqlx::query_as("update sessions set heartbeat = now(), lease_until = now() + $2::interval where id = $1 and ended is null returning lease_until")
                .bind(sid)
                .bind(self.lease)
                .fetch_one(&self.pool)
                .await?;
        let unread = self.unread(&s).await?;
        Ok(json!({ "session": sid, "instance": s.instance, "lease_until": lease_until, "unread": unread }))
    }

    pub async fn end_session(&self, actor: &Actor, sid: &str) -> HResult<Value> {
        let s = self.session(actor, sid).await?;
        let mut tx = self.pool.begin().await?;
        sqlx::query("update sessions set ended = now(), end_reason = 'released' where id = $1 and ended is null")
            .bind(sid)
            .execute(&mut *tx)
            .await?;
        let freed = requeue(&mut tx, sid).await?;
        event(&mut tx, "session.ended", &actor.label(), Some(&s.instance), Some(sid), None, None, json!({ "requeued": freed })).await?;
        tx.commit().await?;
        Ok(json!({ "session": sid, "instance": s.instance, "requeued": freed }))
    }

    // ---- work ----

    pub async fn add_work(&self, actor: &Actor, req: NewWork) -> HResult<Work> {
        if req.title.trim().is_empty() {
            return Err(bad("work needs a title"));
        }
        let id = match &req.id {
            Some(i) if valid_id(i) => i.clone(),
            Some(i) => return Err(bad(format!("work id {i:?} must be lowercase letters, digits, dots and dashes, e.g. base-23"))),
            None => format!("w-{}", random_id(8)),
        };
        let kind = req.kind.clone().unwrap_or_else(|| "ticket".into());
        if !["ticket", "task", "side-quest", "run"].contains(&kind.as_str()) {
            return Err(bad(format!("kind {kind:?} must be ticket, task, side-quest or run")));
        }
        let role = match (&req.role, &req.instance) {
            (Some(r), _) => r.clone(),
            (None, Some(i)) => {
                let r: Option<(String,)> =
                    sqlx::query_as("select role from instances where id = $1").bind(i).fetch_optional(&self.pool).await?;
                r.ok_or_else(|| HubError::NotFound(format!("no slot {i}")))?.0
            }
            (None, None) => return Err(bad("work needs a role (or an instance)")),
        };
        if !valid_id(&role) {
            return Err(bad(format!("role {role:?} must be lowercase letters, digits and dashes")));
        }
        let mut tx = self.pool.begin().await?;
        let w: Work = sqlx::query_as(&format!(
            "insert into work (id, kind, title, role, instance, project, task, priority, created_by)
             values ($1, $2, $3, $4, $5, $6, $7, $8, $9) on conflict (id) do nothing returning {WORK_COLS}"
        ))
        .bind(&id)
        .bind(&kind)
        .bind(req.title.trim())
        .bind(&role)
        .bind(&req.instance)
        .bind(&req.project)
        .bind(&req.task)
        .bind(req.priority.unwrap_or(0))
        .bind(actor.label())
        .fetch_optional(&mut *tx)
        .await
        .map_err(|e| match &e {
            sqlx::Error::Database(d) if d.is_foreign_key_violation() => {
                bad(format!("no slot {}", req.instance.clone().unwrap_or_default()))
            }
            _ => e.into(),
        })?
        .ok_or_else(|| HubError::Conflict(format!("work {id} already exists")))?;
        event(
            &mut tx,
            "work.queued",
            &actor.label(),
            None,
            None,
            Some(&w.id),
            w.task.as_deref(),
            json!({ "title": w.title, "role": w.role }),
        )
        .await?;
        tx.commit().await?;
        Ok(w)
    }

    pub async fn list_work(&self, f: WorkFilter) -> HResult<Vec<Work>> {
        self.sweep().await?;
        let status = f.status.unwrap_or_else(|| "open".into());
        let statuses: Vec<String> = match status.as_str() {
            "open" => vec!["queued".into(), "claimed".into()],
            "all" => vec!["queued".into(), "claimed".into(), "done".into(), "failed".into(), "cancelled".into()],
            s => s.split(',').map(str::to_string).collect(),
        };
        Ok(sqlx::query_as(&format!(
            "select {WORK_COLS} from work where status = any($1) and ($2::text is null or role = $2) and ($3::text is null or session = $3)
             order by status = 'claimed' desc, priority desc, created limit $4"
        ))
        .bind(&statuses)
        .bind(&f.role)
        .bind(&f.session)
        .bind(f.limit.unwrap_or(100).clamp(1, 1000))
        .fetch_all(&self.pool)
        .await?)
    }

    pub async fn get_work(&self, id: &str) -> HResult<Work> {
        sqlx::query_as(&format!("select {WORK_COLS} from work where id = $1"))
            .bind(id)
            .fetch_optional(&self.pool)
            .await?
            .ok_or_else(|| HubError::NotFound(format!("no work {id}")))
    }

    /// Claims the best waiting work for the session: assigned to its slot first, then its role's queue.
    pub async fn next_work(&self, actor: &Actor, sid: &str) -> HResult<Option<Work>> {
        self.sweep().await?;
        let s = self.session(actor, sid).await?;
        let mut tx = self.pool.begin().await?;
        let w: Option<Work> = sqlx::query_as(&format!(
            "update work set status = 'claimed', session = $1, updated = now()
             where id = (select id from work where status = 'queued' and (instance = $2 or (instance is null and role = $3))
                         order by instance is not null desc, priority desc, created limit 1 for update skip locked)
             returning {WORK_COLS}"
        ))
        .bind(sid)
        .bind(&s.instance)
        .bind(&s.role)
        .fetch_optional(&mut *tx)
        .await?;
        if let Some(w) = &w {
            event(&mut tx, "work.claimed", &s.instance, Some(&s.instance), Some(sid), Some(&w.id), w.task.as_deref(), json!({})).await?;
        }
        tx.commit().await?;
        Ok(w)
    }

    pub async fn claim_work(&self, actor: &Actor, sid: &str, id: &str) -> HResult<Work> {
        self.sweep().await?;
        let s = self.session(actor, sid).await?;
        let mut tx = self.pool.begin().await?;
        let cur: Work = sqlx::query_as(&format!("select {WORK_COLS} from work where id = $1 for update"))
            .bind(id)
            .fetch_optional(&mut *tx)
            .await?
            .ok_or_else(|| HubError::NotFound(format!("no work {id}")))?;
        if cur.status != "queued" {
            let by = cur.session.map(|s| format!(" by {s}")).unwrap_or_default();
            return Err(HubError::Conflict(format!("work {id} is {}{by}", cur.status)));
        }
        if let Some(i) = &cur.instance {
            if i != &s.instance {
                return Err(HubError::Forbidden(format!("work {id} is assigned to {i}")));
            }
        }
        let w: Work = sqlx::query_as(&format!(
            "update work set status = 'claimed', session = $2, updated = now() where id = $1 returning {WORK_COLS}"
        ))
        .bind(id)
        .bind(sid)
        .fetch_one(&mut *tx)
        .await?;
        event(&mut tx, "work.claimed", &s.instance, Some(&s.instance), Some(sid), Some(id), w.task.as_deref(), json!({})).await?;
        tx.commit().await?;
        Ok(w)
    }

    /// Done, failed or released (back to the queue). The work must be held by this session.
    pub async fn finish_work(&self, actor: &Actor, sid: &str, id: &str, outcome: &str, result: Option<String>) -> HResult<Work> {
        let status = match outcome {
            "done" | "failed" => outcome,
            "release" => "queued",
            _ => return Err(bad(format!("outcome {outcome:?} must be done, failed or release"))),
        };
        let s = self.session(actor, sid).await?;
        let mut tx = self.pool.begin().await?;
        let w: Work = sqlx::query_as(&format!(
            "update work set status = $3, session = case when $3 = 'queued' then null else session end,
                    result = coalesce($4, result), updated = now()
             where id = $1 and session = $2 and status = 'claimed' returning {WORK_COLS}"
        ))
        .bind(id)
        .bind(sid)
        .bind(status)
        .bind(&result)
        .fetch_optional(&mut *tx)
        .await?
        .ok_or_else(|| HubError::Conflict(format!("work {id} is not held by session {sid}")))?;
        let kind = match outcome {
            "release" => "work.released",
            "done" => "work.done",
            _ => "work.failed",
        };
        event(&mut tx, kind, &s.instance, Some(&s.instance), Some(sid), Some(id), w.task.as_deref(), json!({ "result": result })).await?;
        tx.commit().await?;
        Ok(w)
    }

    pub async fn cancel_work(&self, actor: &Actor, id: &str) -> HResult<Work> {
        let cur = self.get_work(id).await?;
        if !actor.admin && cur.created_by != actor.label() {
            return Err(HubError::Forbidden(format!("only {} or an admin may cancel {id}", cur.created_by)));
        }
        let mut tx = self.pool.begin().await?;
        let w: Work = sqlx::query_as(&format!(
            "update work set status = 'cancelled', session = null, updated = now() where id = $1 and status in ('queued', 'claimed') returning {WORK_COLS}"
        ))
        .bind(id)
        .fetch_optional(&mut *tx)
        .await?
        .ok_or_else(|| HubError::Conflict(format!("work {id} is already {}", cur.status)))?;
        event(&mut tx, "work.cancelled", &actor.label(), None, None, Some(id), w.task.as_deref(), json!({})).await?;
        tx.commit().await?;
        Ok(w)
    }

    // ---- events ----

    pub async fn record(&self, actor: &Actor, req: NewEvent) -> HResult<Event> {
        let kind = req.kind.clone().unwrap_or_else(|| "log".into());
        if !kind.split('.').all(valid_id) {
            return Err(bad(format!("event kind {kind:?} must be dotted lowercase words, e.g. log or log.decision")));
        }
        if matches!(kind.split('.').next(), Some("session" | "work" | "roster" | "message")) {
            return Err(bad(format!("{kind:?}: session.*, work.*, roster.* and message.* events are recorded by the hub itself")));
        }
        let (actor_label, instance, mut work) = match &req.session {
            Some(sid) => {
                let s = self.session(actor, sid).await?;
                (s.instance.clone(), Some(s.instance), req.work.clone())
            }
            None => (actor.label(), None, req.work.clone()),
        };
        // Attach the session's only held work when none is named.
        if work.is_none() {
            if let Some(sid) = &req.session {
                let held: Vec<(String,)> =
                    sqlx::query_as("select id from work where session = $1 and status = 'claimed'").bind(sid).fetch_all(&self.pool).await?;
                if held.len() == 1 {
                    work = Some(held[0].0.clone());
                }
            }
        }
        let mut task = req.task.clone();
        if task.is_none() {
            if let Some(w) = &work {
                let t: Option<(Option<String>,)> =
                    sqlx::query_as("select task from work where id = $1").bind(w).fetch_optional(&self.pool).await?;
                task = t.and_then(|t| t.0);
            }
        }
        let mut data = req.data.clone().unwrap_or_else(|| json!({}));
        if !data.is_object() {
            return Err(bad("event data must be a JSON object"));
        }
        if let Some(t) = &req.text {
            data["text"] = json!(t);
        }
        let mut tx = self.pool.begin().await?;
        let e = event(&mut tx, &kind, &actor_label, instance.as_deref(), req.session.as_deref(), work.as_deref(), task.as_deref(), data)
            .await?;
        tx.commit().await?;
        Ok(e)
    }

    pub async fn events(&self, f: EventFilter) -> HResult<Vec<Event>> {
        let limit = f.limit.unwrap_or(50).clamp(1, 1000);
        // A kind ending in .* (or a bare family such as "work") matches the whole family.
        let (kind_eq, kind_prefix) = match f.kind.as_deref() {
            Some(k) if k.ends_with(".*") => (None, Some(format!("{}.", &k[..k.len() - 2]))),
            Some(k) => (Some(k.to_string()), Some(format!("{k}."))),
            None => (None, None),
        };
        let mut rows: Vec<Event> = sqlx::query_as(&format!(
            "select {EVENT_COLS} from events
             where ($1::bigint is null or id > $1)
               and ($2::text is null and $3::text is null or kind = $2 or starts_with(kind, $3))
               and ($4::text is null or work = $4) and ($5::text is null or task = $5)
             order by case when $1::bigint is null then -id else id end limit $6"
        ))
        .bind(f.since)
        .bind(&kind_eq)
        .bind(&kind_prefix)
        .bind(&f.work)
        .bind(&f.task)
        .bind(limit)
        .fetch_all(&self.pool)
        .await?;
        if f.since.is_none() {
            rows.reverse();
        }
        Ok(rows)
    }

    // ---- messages ----

    pub async fn send(&self, actor: &Actor, req: NewMessage) -> HResult<Message> {
        if req.body.trim().is_empty() {
            return Err(bad("the message is empty"));
        }
        let (to_kind, to_id) = self.resolve_recipient(&req.to).await?;
        let sender = match &req.session {
            Some(sid) => self.session(actor, sid).await?.instance,
            None => actor.label(),
        };
        let mut tx = self.pool.begin().await?;
        let m: Message = sqlx::query_as(&format!(
            "insert into messages (sender, to_kind, to_id, body, work) values ($1, $2, $3, $4, $5) returning {MESSAGE_COLS}"
        ))
        .bind(&sender)
        .bind(&to_kind)
        .bind(&to_id)
        .bind(req.body.trim())
        .bind(&req.work)
        .fetch_one(&mut *tx)
        .await?;
        let task = if to_kind == "task" { Some(to_id.as_str()) } else { None };
        event(
            &mut tx,
            "message.sent",
            &sender,
            None,
            req.session.as_deref(),
            req.work.as_deref(),
            task,
            json!({ "message": m.id, "to": format!("{to_kind}:{to_id}") }),
        )
        .await?;
        tx.commit().await?;
        Ok(m)
    }

    /// `instance:x`, `role:x` or `task:x`; a bare name is a slot if one has it, else a role in the roster, else a task.
    async fn resolve_recipient(&self, to: &str) -> HResult<(String, String)> {
        if let Some((k, v)) = to.split_once(':') {
            if !["instance", "role", "task"].contains(&k) {
                return Err(bad(format!("{to:?}: send to instance:<id>, role:<role> or task:<id>")));
            }
            if !valid_id(v) {
                return Err(bad(format!("{to:?} is not a valid id")));
            }
            return Ok((k.into(), v.into()));
        }
        if !valid_id(to) {
            return Err(bad(format!("{to:?} is not a valid id")));
        }
        let inst: Option<(String,)> = sqlx::query_as("select id from instances where id = $1").bind(to).fetch_optional(&self.pool).await?;
        if inst.is_some() {
            return Ok(("instance".into(), to.into()));
        }
        let role: Option<(String,)> =
            sqlx::query_as("select role from instances where role = $1 limit 1").bind(to).fetch_optional(&self.pool).await?;
        if role.is_some() {
            return Ok(("role".into(), to.into()));
        }
        Ok(("task".into(), to.into()))
    }

    const INBOX_WHERE: &'static str = "read_at is null and (
            (to_kind = 'instance' and to_id = $1)
         or (to_kind = 'role' and to_id = $2)
         or (to_kind = 'task' and to_id in (select id from work where session = $3 and status = 'claimed'
                                            union select task from work where session = $3 and status = 'claimed' and task is not null)))";

    async fn unread(&self, s: &SessionRow) -> HResult<i64> {
        let (n,): (i64,) = sqlx::query_as(&format!("select count(*) from messages where {}", Self::INBOX_WHERE))
            .bind(&s.instance)
            .bind(&s.role)
            .bind(&s.id)
            .fetch_one(&self.pool)
            .await?;
        Ok(n)
    }

    /// Waiting messages for the session's slot, its role and the work it holds. Reading marks them read
    /// (so a message to a role reaches one instance), unless `peek`.
    pub async fn inbox(&self, actor: &Actor, sid: &str, peek: bool) -> HResult<Vec<Message>> {
        let s = self.session(actor, sid).await?;
        let sql = if peek {
            format!("select {MESSAGE_COLS} from messages where {} order by id", Self::INBOX_WHERE)
        } else {
            format!(
                "update messages set read_at = now(), read_by = $1
                 where id in (select id from messages where {} for update skip locked) returning {MESSAGE_COLS}",
                Self::INBOX_WHERE
            )
        };
        let mut rows: Vec<Message> = sqlx::query_as(&sql).bind(&s.instance).bind(&s.role).bind(&s.id).fetch_all(&self.pool).await?;
        rows.sort_by_key(|m| m.id);
        Ok(rows)
    }
}

fn short_runtime(runtime: &str) -> &str {
    runtime.split('-').next().unwrap_or(runtime)
}

/// Puts a session's claimed work back in the queue; returns the work ids.
async fn requeue(tx: &mut Transaction<'_, Postgres>, sid: &str) -> HResult<Vec<String>> {
    let rows: Vec<(String,)> = sqlx::query_as(
        "update work set status = 'queued', session = null, updated = now() where session = $1 and status = 'claimed' returning id",
    )
    .bind(sid)
    .fetch_all(&mut **tx)
    .await?;
    Ok(rows.into_iter().map(|r| r.0).collect())
}

#[allow(clippy::too_many_arguments)]
async fn event(
    tx: &mut Transaction<'_, Postgres>,
    kind: &str,
    actor: &str,
    instance: Option<&str>,
    session: Option<&str>,
    work: Option<&str>,
    task: Option<&str>,
    data: Value,
) -> HResult<Event> {
    Ok(sqlx::query_as(&format!(
        "insert into events (kind, actor, instance, session, work, task, data) values ($1, $2, $3, $4, $5, $6, $7) returning {EVENT_COLS}"
    ))
    .bind(kind)
    .bind(actor)
    .bind(instance)
    .bind(session)
    .bind(work)
    .bind(task)
    .bind(data)
    .fetch_one(&mut **tx)
    .await?)
}
