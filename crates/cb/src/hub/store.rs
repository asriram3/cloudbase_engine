//! Every hub operation, written once. `serve` calls these for HTTP; `admin` for direct use.
//!
//! Rules kept here, not in the callers:
//! - a session holds one roster slot under a lease; a heartbeat renews it and the work it holds;
//! - a lapsed lease ends the session and puts its claimed work back in the queue;
//! - only a session's owner (or an admin) may act through it;
//! - every change is also recorded as an event.

use super::agents::{AgentSettings, Facts};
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

pub(crate) fn bad(m: impl Into<String>) -> HubError {
    HubError::BadRequest(m.into())
}

/// Who is calling, from their token.
#[derive(Debug, Clone, Serialize)]
pub struct Actor {
    pub kind: String,
    pub id: String,
    pub admin: bool,
    pub clearance: String,
    /// Which token it was; never sent to anyone.
    #[serde(skip)]
    pub token: i64,
}

impl Actor {
    pub fn label(&self) -> String {
        format!("{}:{}", self.kind, self.id)
    }

    /// The sensitivities this actor may read: everything up to its clearance.
    pub fn readable(&self) -> Vec<String> {
        readable_up_to(&self.clearance)
    }

    pub fn may_read(&self, sensitivity: &str) -> bool {
        level(sensitivity) <= level(&self.clearance)
    }
}

pub const LEVELS: [&str; 3] = ["open", "personal", "private"];
pub const DEFAULT_SENSITIVITY: &str = "personal";

/// open 0, personal 1, private 2; anything unknown counts as private, so it is never shown by mistake.
pub fn level(s: &str) -> usize {
    LEVELS.iter().position(|l| *l == s).unwrap_or(LEVELS.len() - 1)
}

pub fn readable_up_to(clearance: &str) -> Vec<String> {
    LEVELS[..=level(clearance)].iter().map(|s| s.to_string()).collect()
}

/// The higher of two sensitivities.
pub fn higher<'a>(a: &'a str, b: &'a str) -> &'a str {
    if level(a) >= level(b) {
        a
    } else {
        b
    }
}

pub(crate) fn check_sensitivity(s: Option<&str>) -> HResult<String> {
    match s {
        None => Ok(DEFAULT_SENSITIVITY.into()),
        Some(s) if LEVELS.contains(&s) => Ok(s.into()),
        Some(s) => Err(bad(format!("sensitivity {s:?} must be open, personal or private"))),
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
    pub name: Option<String>,
    pub parent: Option<String>,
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
pub(crate) struct SessionRow {
    pub id: String,
    pub instance: String,
    pub owner_kind: String,
    pub owner: String,
    pub ended: Option<DateTime<Utc>>,
    pub end_reason: Option<String>,
    pub role: String,
    pub ephemeral: bool,
    pub kind: String,
    pub token: Option<i64>,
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
    pub sensitivity: String,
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
    pub sensitivity: String,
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
    pub sensitivity: String,
    /// The task the message is about, when it names one (a message to `task:<id>` always does).
    pub task: Option<String>,
    /// Where answers go, as a recipient: e.g. `chat:discord.<channel>.<message>`.
    pub reply_to: Option<String>,
    /// Who wrote it on a chat surface, e.g. `discord:<user id> (<name>)`; the sender is the adapter.
    pub author: Option<String>,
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
    /// Put the slot under this agent (a slot id or name) and give it this name.
    pub parent: Option<String>,
    pub name: Option<String>,
    #[serde(flatten)]
    pub facts: Facts,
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
    /// open, personal (default) or private.
    pub sensitivity: Option<String>,
    /// The session queueing it, so a runner's agent goes under that session's slot in the tree.
    pub session: Option<String>,
}

#[derive(Debug, Default, Deserialize)]
pub struct WorkFilter {
    pub status: Option<String>,
    pub role: Option<String>,
    pub session: Option<String>,
    /// Only work that belongs to this task.
    pub task: Option<String>,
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
    /// Raises the event's sensitivity above that of its work.
    pub sensitivity: Option<String>,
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
    pub sensitivity: Option<String>,
    /// The task it is about; set on its own for a message to `task:<id>`.
    pub task: Option<String>,
    /// Where answers should go: a recipient such as `chat:discord.<channel>.<message>`.
    pub reply_to: Option<String>,
    /// Who wrote it on a chat surface (short text, one line).
    pub author: Option<String>,
}

const WORK_COLS: &str =
    "id, kind, title, role, instance, project, task, priority, status, session, result, created_by, created, updated, sensitivity";
pub(crate) const EVENT_COLS: &str = "id, at, kind, actor, instance, session, work, task, data, sensitivity";
pub(crate) const MESSAGE_COLS: &str = "id, at, sender, to_kind, to_id, body, work, sensitivity, task, reply_to, author";

#[derive(Clone)]
pub struct Store {
    pub pool: PgPool,
    pub lease: Duration,
    pub heartbeat: Duration,
    /// The root slot and the limits of the agent tree.
    pub agents: AgentSettings,
}

impl Store {
    pub fn new(pool: PgPool, lease: Duration, heartbeat: Duration, agents: AgentSettings) -> Store {
        Store { pool, lease, heartbeat, agents }
    }

    // ---- identity ----

    pub async fn authenticate(&self, token: &str) -> HResult<Actor> {
        let hash = super::hash_token(token);
        let row: Option<(i64, String, String)> =
            sqlx::query_as("update tokens set last_used = now() where hash = $1 and revoked is null returning id, subject_kind, subject")
                .bind(&hash)
                .fetch_optional(&self.pool)
                .await?;
        let (token, kind, id) = row.ok_or_else(|| HubError::Unauthorized("unknown or revoked token".into()))?;
        match kind.as_str() {
            "user" => {
                let u: Option<(bool, String)> =
                    sqlx::query_as("select admin, clearance from users where id = $1").bind(&id).fetch_optional(&self.pool).await?;
                let (admin, clearance) = u.ok_or_else(|| HubError::Unauthorized(format!("token's user {id} no longer exists")))?;
                Ok(Actor { kind, id, admin, clearance, token })
            }
            _ => {
                let n: Option<(String,)> = sqlx::query_as("update nodes set last_seen = now() where id = $1 returning clearance")
                    .bind(&id)
                    .fetch_optional(&self.pool)
                    .await?;
                let (clearance,) = n.ok_or_else(|| HubError::Unauthorized(format!("token's node {id} no longer exists")))?;
                Ok(Actor { kind, id, admin: false, clearance, token })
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
            event(&mut tx, "session.lapsed", "hub", Some(inst), Some(sid), None, None, json!({ "requeued": freed }), DEFAULT_SENSITIVITY)
                .await?;
        }
        self.sweep_agents(&mut tx).await?;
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
            DEFAULT_SENSITIVITY,
        )
        .await?;
        tx.commit().await?;
        Ok(inst)
    }

    /// Every slot, but for those of agents that went away: such a slot waits for its own agent only.
    pub async fn roster(&self, actor: &Actor) -> HResult<Vec<RosterRow>> {
        self.sweep().await?;
        Ok(sqlx::query_as(
            "select i.id, i.role, i.runtime, i.node, i.name, i.parent, s.id as session, s.owner_kind || ':' || s.owner as owner, s.client,
                    s.heartbeat, s.lease_until,
                    (select count(*) from messages m where m.read_at is null and m.to_kind = 'instance' and m.to_id = i.id
                       and m.sensitivity = any($1)) as unread
             from instances i left join sessions s on s.instance = i.id and s.ended is null
             where i.retired is null and (s.id is not null or not i.ephemeral) order by i.role, i.node, i.id",
        )
        .bind(actor.readable())
        .fetch_all(&self.pool)
        .await?)
    }

    // ---- sessions ----

    pub async fn start_session(&self, actor: &Actor, req: StartSession) -> HResult<SessionInfo> {
        self.sweep().await?;
        let mut tx = self.pool.begin().await?;
        if req.parent.is_some() || req.name.is_some() {
            // Before any row is locked: everyone who changes the tree takes this first.
            super::agents::lock(&mut tx).await?;
        }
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
                     where retired is null and not ephemeral and role = $1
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
        if req.parent.is_some() || req.name.is_some() {
            self.place(&mut tx, &inst.id, req.parent.as_deref(), req.name.as_deref()).await?;
        }
        let info = self.open_session(&mut tx, actor, inst, req.client.as_deref(), None, &req.facts).await?;
        tx.commit().await?;
        Ok(info)
    }

    /// Inserts a session on a free slot, with its live facts. The caller checked who may take the slot.
    pub(crate) async fn open_session(
        &self,
        tx: &mut Transaction<'_, Postgres>,
        actor: &Actor,
        inst: Instance,
        client: Option<&str>,
        key: Option<&str>,
        facts: &Facts,
    ) -> HResult<SessionInfo> {
        facts.check()?;
        let sid = format!("s-{}", random_id(10));
        let lease_until: (DateTime<Utc>,) = sqlx::query_as(
            "insert into sessions (id, instance, owner_kind, owner, client, lease_until, token, key, kind, terminal, os_user, cwd, status,
                                   task, task_sensitivity)
             values ($1, $2, $3, $4, $5, now() + $6::interval, $7, $8, coalesce($9, 'joined'), $10, $11, $12, coalesce($13, 'unknown'),
                     $14, coalesce($15, 'personal')) returning lease_until",
        )
        .bind(&sid)
        .bind(&inst.id)
        .bind(&actor.kind)
        .bind(&actor.id)
        .bind(client)
        .bind(self.lease)
        .bind(actor.token)
        .bind(key)
        .bind(&facts.kind)
        .bind(&facts.terminal)
        .bind(&facts.os_user)
        .bind(&facts.cwd)
        .bind(&facts.status)
        .bind(&facts.task)
        .bind(&facts.task_sensitivity)
        .fetch_one(&mut **tx)
        .await?;
        event(
            tx,
            "session.started",
            &actor.label(),
            Some(&inst.id),
            Some(&sid),
            None,
            None,
            json!({ "client": client }),
            DEFAULT_SENSITIVITY,
        )
        .await?;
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
    pub(crate) async fn session(&self, actor: &Actor, sid: &str) -> HResult<SessionRow> {
        let s = self.session_any(actor, sid).await?;
        if s.ended.is_some() {
            return Err(HubError::Gone(format!(
                "session {sid} ended ({}); join again",
                s.end_reason.clone().unwrap_or_else(|| "released".into())
            )));
        }
        Ok(s)
    }

    /// Loads a session the actor may use, live or ended.
    pub(crate) async fn session_any(&self, actor: &Actor, sid: &str) -> HResult<SessionRow> {
        let s: SessionRow = sqlx::query_as(
            "select s.id, s.instance, s.owner_kind, s.owner, s.ended, s.end_reason, i.role, i.ephemeral, s.kind, s.token
             from sessions s join instances i on i.id = s.instance where s.id = $1",
        )
        .bind(sid)
        .fetch_optional(&self.pool)
        .await?
        .ok_or_else(|| HubError::NotFound(format!("no session {sid}")))?;
        if !actor.admin && !(s.owner_kind == actor.kind && s.owner == actor.id) {
            return Err(HubError::Forbidden(format!("session {sid} belongs to {}:{}", s.owner_kind, s.owner)));
        }
        Ok(s)
    }

    /// Renews the lease, and updates the live facts it is given. With `facts.resume`, a session whose
    /// lease lapsed comes back if nobody took its slot meanwhile.
    pub async fn heartbeat(&self, actor: &Actor, sid: &str, facts: &Facts) -> HResult<Value> {
        facts.check()?;
        self.sweep().await?;
        if facts.resume {
            self.resume(actor, sid).await?;
        }
        let s = self.session(actor, sid).await?;
        let (lease_until,): (DateTime<Utc>,) = sqlx::query_as(
            "update sessions set heartbeat = now(), lease_until = now() + $2::interval, kind = coalesce($3, kind),
                        terminal = coalesce($4, terminal), os_user = coalesce($5, os_user), cwd = coalesce($6, cwd),
                        status_at = case when $7 is null or $7 = status then status_at else now() end, status = coalesce($7, status),
                        task = coalesce($8, task), task_sensitivity = coalesce($9, task_sensitivity)
                 where id = $1 and ended is null returning lease_until",
        )
        .bind(sid)
        .bind(self.lease)
        .bind(&facts.kind)
        .bind(&facts.terminal)
        .bind(&facts.os_user)
        .bind(&facts.cwd)
        .bind(&facts.status)
        .bind(&facts.task)
        .bind(&facts.task_sensitivity)
        .fetch_optional(&self.pool)
        .await?
        .ok_or_else(|| HubError::Gone(format!("session {sid} ended; join again")))?;
        let unread = self.unread(actor, &s).await?;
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
        if s.ephemeral {
            super::agents::retire(&mut tx, &actor.label(), &s.instance).await?;
        }
        event(
            &mut tx,
            "session.ended",
            &actor.label(),
            Some(&s.instance),
            Some(sid),
            None,
            None,
            json!({ "requeued": freed }),
            DEFAULT_SENSITIVITY,
        )
        .await?;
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
        if let Some(t) = &req.task {
            if !valid_id(t) {
                return Err(bad(format!("task {t:?} must be a task id such as base-1")));
            }
        }
        let queued_by = match &req.session {
            Some(sid) => Some(self.session(actor, sid).await?.instance),
            None => None,
        };
        // Anyone may queue work above their own clearance; they just cannot read it back.
        let sensitivity = check_sensitivity(req.sensitivity.as_deref())?;
        let mut tx = self.pool.begin().await?;
        let w: Work = sqlx::query_as(&format!(
            "insert into work (id, kind, title, role, instance, project, task, priority, created_by, sensitivity, queued_by)
             values ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11) on conflict (id) do nothing returning {WORK_COLS}"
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
        .bind(&sensitivity)
        .bind(&queued_by)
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
            &w.sensitivity,
        )
        .await?;
        tx.commit().await?;
        Ok(w)
    }

    pub async fn list_work(&self, actor: &Actor, f: WorkFilter) -> HResult<Vec<Work>> {
        self.sweep().await?;
        let status = f.status.unwrap_or_else(|| "open".into());
        let statuses: Vec<String> = match status.as_str() {
            "open" => vec!["queued".into(), "claimed".into()],
            "all" => vec!["queued".into(), "claimed".into(), "done".into(), "failed".into(), "cancelled".into()],
            s => s.split(',').map(str::to_string).collect(),
        };
        Ok(sqlx::query_as(&format!(
            "select {WORK_COLS} from work where status = any($1) and ($2::text is null or role = $2) and ($3::text is null or session = $3)
               and ($5::text is null or task = $5 or (kind = 'task' and id = $5)) and sensitivity = any($6)
             order by status = 'claimed' desc, priority desc, created limit $4"
        ))
        .bind(&statuses)
        .bind(&f.role)
        .bind(&f.session)
        .bind(f.limit.unwrap_or(100).clamp(1, 1000))
        .bind(&f.task)
        .bind(actor.readable())
        .fetch_all(&self.pool)
        .await?)
    }

    /// One piece of work. Work above the actor's clearance is reported as missing, so its existence
    /// and title stay hidden.
    pub async fn get_work(&self, actor: &Actor, id: &str) -> HResult<Work> {
        let w: Option<Work> =
            sqlx::query_as(&format!("select {WORK_COLS} from work where id = $1")).bind(id).fetch_optional(&self.pool).await?;
        match w {
            Some(w) if actor.may_read(&w.sensitivity) => Ok(w),
            _ => Err(HubError::NotFound(format!("no work {id}"))),
        }
    }

    /// Claims the best waiting work for the session: assigned to its slot first, then its role's queue.
    pub async fn next_work(&self, actor: &Actor, sid: &str) -> HResult<Option<Work>> {
        self.sweep().await?;
        let s = self.session(actor, sid).await?;
        let mut tx = self.pool.begin().await?;
        let w: Option<Work> = sqlx::query_as(&format!(
            "update work set status = 'claimed', session = $1, updated = now()
             where id = (select id from work where status = 'queued' and (instance = $2 or (instance is null and role = $3))
                           and sensitivity = any($4)
                         order by instance is not null desc, priority desc, created limit 1 for update skip locked)
             returning {WORK_COLS}"
        ))
        .bind(sid)
        .bind(&s.instance)
        .bind(&s.role)
        .bind(actor.readable())
        .fetch_optional(&mut *tx)
        .await?;
        if let Some(w) = &w {
            if s.kind == "runner" {
                self.place_under_queuer(&mut tx, &s.instance, &w.id).await?;
            }
            event(
                &mut tx,
                "work.claimed",
                &s.instance,
                Some(&s.instance),
                Some(sid),
                Some(&w.id),
                w.task.as_deref(),
                json!({}),
                &w.sensitivity,
            )
            .await?;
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
            .filter(|w: &Work| actor.may_read(&w.sensitivity))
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
        event(&mut tx, "work.claimed", &s.instance, Some(&s.instance), Some(sid), Some(id), w.task.as_deref(), json!({}), &w.sensitivity)
            .await?;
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
        event(
            &mut tx,
            kind,
            &s.instance,
            Some(&s.instance),
            Some(sid),
            Some(id),
            w.task.as_deref(),
            json!({ "result": result }),
            &w.sensitivity,
        )
        .await?;
        tx.commit().await?;
        Ok(w)
    }

    pub async fn cancel_work(&self, actor: &Actor, id: &str) -> HResult<Work> {
        let cur = self.get_work(actor, id).await?;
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
        event(&mut tx, "work.cancelled", &actor.label(), None, None, Some(id), w.task.as_deref(), json!({}), &w.sensitivity).await?;
        tx.commit().await?;
        Ok(w)
    }

    // ---- events ----

    pub async fn record(&self, actor: &Actor, req: NewEvent) -> HResult<Event> {
        let kind = req.kind.clone().unwrap_or_else(|| "log".into());
        if !kind.split('.').all(valid_id) {
            return Err(bad(format!("event kind {kind:?} must be dotted lowercase words, e.g. log or log.decision")));
        }
        if matches!(kind.split('.').next(), Some("session" | "work" | "roster" | "message" | "agent")) {
            return Err(bad(format!("{kind:?}: session.*, work.*, roster.*, message.* and agent.* events are recorded by the hub itself")));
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
        // The event is at least as sensitive as its work, and takes the work's task when none is named.
        let mut task = req.task.clone();
        let mut sensitivity = check_sensitivity(req.sensitivity.as_deref())?;
        if let Some(w) = &work {
            let t: Option<(Option<String>, String)> =
                sqlx::query_as("select task, sensitivity from work where id = $1").bind(w).fetch_optional(&self.pool).await?;
            if let Some((t, sens)) = t {
                if task.is_none() {
                    task = t;
                }
                sensitivity = higher(&sensitivity, &sens).to_string();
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
        let e = event(
            &mut tx,
            &kind,
            &actor_label,
            instance.as_deref(),
            req.session.as_deref(),
            work.as_deref(),
            task.as_deref(),
            data,
            &sensitivity,
        )
        .await?;
        tx.commit().await?;
        Ok(e)
    }

    /// Events up to the actor's clearance.
    pub async fn events(&self, actor: &Actor, f: EventFilter) -> HResult<Vec<Event>> {
        let limit = f.limit.unwrap_or(50).clamp(1, 1000);
        let (kind_eq, kind_prefix) = kind_parts(f.kind.as_deref());
        let mut rows: Vec<Event> = sqlx::query_as(&format!(
            "select {EVENT_COLS} from events
             where ($1::bigint is null or id > $1)
               and ($2::text is null and $3::text is null or kind = $2 or starts_with(kind, $3))
               and ($4::text is null or work = $4) and ($5::text is null or task = $5) and sensitivity = any($7)
             order by case when $1::bigint is null then -id else id end limit $6"
        ))
        .bind(f.since)
        .bind(&kind_eq)
        .bind(&kind_prefix)
        .bind(&f.work)
        .bind(&f.task)
        .bind(limit)
        .bind(actor.readable())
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
        let task = match (&to_kind[..], &req.task) {
            ("task", _) => Some(to_id.clone()),
            (_, Some(t)) if valid_id(t) => Some(t.clone()),
            (_, Some(t)) => return Err(bad(format!("task {t:?} must be a task id such as base-1"))),
            (_, None) => None,
        };
        let reply_to = match &req.reply_to {
            Some(r) => {
                let (k, v) = self.resolve_recipient(r).await?;
                Some(format!("{k}:{v}"))
            }
            None => None,
        };
        let author = match &req.author {
            Some(a) if a.chars().count() > 200 || a.contains(['\n', '\r']) => return Err(bad("author must be one short line")),
            Some(a) if a.trim().is_empty() => None,
            Some(a) => Some(a.trim().to_string()),
            None => None,
        };
        // A message about work is at least as sensitive as the work.
        let mut sensitivity = check_sensitivity(req.sensitivity.as_deref())?;
        if let Some(w) = &req.work {
            let ws: Option<(String,)> =
                sqlx::query_as("select sensitivity from work where id = $1").bind(w).fetch_optional(&self.pool).await?;
            if let Some((ws,)) = ws {
                sensitivity = higher(&sensitivity, &ws).to_string();
            }
        }
        let sender = match &req.session {
            Some(sid) => self.session(actor, sid).await?.instance,
            None => actor.label(),
        };
        let mut tx = self.pool.begin().await?;
        let m: Message = sqlx::query_as(&format!(
            "insert into messages (sender, to_kind, to_id, body, work, sensitivity, task, reply_to, author)
             values ($1, $2, $3, $4, $5, $6, $7, $8, $9) returning {MESSAGE_COLS}"
        ))
        .bind(&sender)
        .bind(&to_kind)
        .bind(&to_id)
        .bind(req.body.trim())
        .bind(&req.work)
        .bind(&sensitivity)
        .bind(&task)
        .bind(&reply_to)
        .bind(&author)
        .fetch_one(&mut *tx)
        .await?;
        let mut data = json!({ "message": m.id, "to": format!("{to_kind}:{to_id}") });
        if let Some(r) = &m.reply_to {
            data["reply_to"] = json!(r);
        }
        if let Some(a) = &m.author {
            data["author"] = json!(a);
        }
        event(&mut tx, "message.sent", &sender, None, req.session.as_deref(), req.work.as_deref(), task.as_deref(), data, &m.sensitivity)
            .await?;
        tx.commit().await?;
        Ok(m)
    }

    /// `instance:x`, `role:x`, `task:x` or `chat:<adapter>.<place>`; a bare name is a slot if one has it,
    /// else a role in the roster, else a live agent's name, else a task.
    async fn resolve_recipient(&self, to: &str) -> HResult<(String, String)> {
        if let Some((k, v)) = to.split_once(':') {
            if !["instance", "role", "task", "chat"].contains(&k) {
                return Err(bad(format!("{to:?}: send to instance:<id>, role:<role>, task:<id> or chat:<adapter>.<place>")));
            }
            if k == "chat" && !v.contains('.') {
                return Err(bad(format!("{to:?}: a chat address is chat:<adapter>.<place>, e.g. chat:discord.<channel id>")));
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
        let named: Option<(String,)> =
            sqlx::query_as("select id from instances where name = $1 and retired is null").bind(to).fetch_optional(&self.pool).await?;
        if let Some((id,)) = named {
            return Ok(("instance".into(), id));
        }
        Ok(("task".into(), to.into()))
    }

    pub(crate) const INBOX_WHERE: &'static str = "read_at is null and sensitivity = any($4) and (
            (to_kind = 'instance' and to_id = $1)
         or (to_kind = 'role' and to_id = $2)
         or (to_kind = 'task' and to_id in (select id from work where session = $3 and status = 'claimed'
                                            union select task from work where session = $3 and status = 'claimed' and task is not null)))";

    pub(crate) async fn unread(&self, actor: &Actor, s: &SessionRow) -> HResult<i64> {
        let (n,): (i64,) = sqlx::query_as(&format!("select count(*) from messages where {}", Self::INBOX_WHERE))
            .bind(&s.instance)
            .bind(&s.role)
            .bind(&s.id)
            .bind(actor.readable())
            .fetch_one(&self.pool)
            .await?;
        Ok(n)
    }

    /// Waiting messages for the session's slot, its role and the work it holds. Reading marks them read
    /// (so a message to a role reaches one instance), unless `peek`. Messages above the actor's
    /// clearance stay waiting for a reader who may see them.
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
        let mut rows: Vec<Message> =
            sqlx::query_as(&sql).bind(&s.instance).bind(&s.role).bind(&s.id).bind(actor.readable()).fetch_all(&self.pool).await?;
        rows.sort_by_key(|m| m.id);
        Ok(rows)
    }
}

impl Store {
    /// One message by id, without marking it read: for the chat adapter, which posts messages it
    /// sees in the event record. A message above the actor's clearance is reported as missing.
    pub async fn get_message(&self, actor: &Actor, id: i64) -> HResult<Message> {
        let m: Option<Message> =
            sqlx::query_as(&format!("select {MESSAGE_COLS} from messages where id = $1")).bind(id).fetch_optional(&self.pool).await?;
        match m {
            Some(m) if actor.may_read(&m.sensitivity) => Ok(m),
            _ => Err(HubError::NotFound(format!("no message {id}"))),
        }
    }

    // ---- chat places ----

    fn may_chat(actor: &Actor) -> HResult<()> {
        if actor.admin || actor.kind == "node" {
            Ok(())
        } else {
            Err(HubError::Forbidden("only a node (the chat adapter's) or an admin may read or change chat places".into()))
        }
    }

    /// Chat places of one adapter, by kind and key, or by the place itself.
    pub async fn chat_places(&self, actor: &Actor, q: ChatPlaceQuery) -> HResult<Vec<ChatPlace>> {
        Self::may_chat(actor)?;
        Ok(sqlx::query_as(
            "select adapter, kind, key, place, parent from chat_places
             where adapter = $1 and ($2::text is null or kind = $2) and ($3::text is null or key = $3) and ($4::text is null or place = $4)
             order by kind, key limit 1000",
        )
        .bind(&q.adapter)
        .bind(&q.kind)
        .bind(&q.key)
        .bind(&q.place)
        .fetch_all(&self.pool)
        .await?)
    }

    /// Saves (or replaces) where a project, task or the home channel lives in a chat.
    pub async fn save_chat_place(&self, actor: &Actor, p: ChatPlace) -> HResult<ChatPlace> {
        Self::may_chat(actor)?;
        if !valid_id(&p.adapter) {
            return Err(bad(format!("adapter {:?} must be a lowercase name such as discord", p.adapter)));
        }
        if !["project", "task", "home"].contains(&p.kind.as_str()) {
            return Err(bad(format!("kind {:?} must be project, task or home", p.kind)));
        }
        if !valid_id(&p.key) {
            return Err(bad(format!("key {:?} must be a project code or task id", p.key)));
        }
        if p.place.trim().is_empty() || p.place.len() > 200 {
            return Err(bad("place must be the chat's id for the channel or thread"));
        }
        Ok(sqlx::query_as(
            "insert into chat_places (adapter, kind, key, place, parent) values ($1, $2, $3, $4, $5)
             on conflict (adapter, kind, key) do update set place = excluded.place, parent = excluded.parent, created = now()
             returning adapter, kind, key, place, parent",
        )
        .bind(&p.adapter)
        .bind(&p.kind)
        .bind(&p.key)
        .bind(&p.place)
        .bind(&p.parent)
        .fetch_one(&self.pool)
        .await?)
    }

    pub async fn chat_cursor(&self, actor: &Actor, adapter: &str) -> HResult<Option<i64>> {
        Self::may_chat(actor)?;
        let r: Option<(i64,)> =
            sqlx::query_as("select last_event from chat_cursors where adapter = $1").bind(adapter).fetch_optional(&self.pool).await?;
        Ok(r.map(|r| r.0))
    }

    pub async fn save_chat_cursor(&self, actor: &Actor, adapter: &str, last_event: i64) -> HResult<i64> {
        Self::may_chat(actor)?;
        if !valid_id(adapter) {
            return Err(bad(format!("adapter {adapter:?} must be a lowercase name such as discord")));
        }
        sqlx::query(
            "insert into chat_cursors (adapter, last_event) values ($1, $2)
             on conflict (adapter) do update set last_event = excluded.last_event, updated = now()",
        )
        .bind(adapter)
        .bind(last_event)
        .execute(&self.pool)
        .await?;
        Ok(last_event)
    }

    // ---- hooks ----

    /// Records an accepted incoming webhook as an event, with actor `hook:<name>`. The caller (the
    /// hooks listener) has already checked the hook's signature and that `kind` starts with `hook.`.
    pub async fn record_hook(&self, name: &str, kind: &str, task: Option<&str>, data: Value, sensitivity: &str) -> HResult<Event> {
        if !kind.starts_with("hook.") || !kind.split('.').all(valid_id) {
            return Err(bad(format!("hook event kind {kind:?} must be hook.<words>")));
        }
        let sensitivity = check_sensitivity(Some(sensitivity))?;
        let mut tx = self.pool.begin().await?;
        let e = event(&mut tx, kind, &format!("hook:{name}"), None, None, None, task, data, &sensitivity).await?;
        tx.commit().await?;
        Ok(e)
    }
}

/// Where a project, task or the home channel lives in one chat adapter.
#[derive(Debug, Clone, Serialize, Deserialize, sqlx::FromRow, PartialEq, Eq)]
pub struct ChatPlace {
    pub adapter: String,
    /// project, task or home.
    pub kind: String,
    /// The project code, the task id, or `home`.
    pub key: String,
    /// The chat's own id for the channel or thread.
    pub place: String,
    /// For a thread, its channel.
    pub parent: Option<String>,
}

#[derive(Debug, Default, Deserialize)]
pub struct ChatPlaceQuery {
    pub adapter: String,
    pub kind: Option<String>,
    pub key: Option<String>,
    pub place: Option<String>,
}

/// A task's log.md, rendered by the hub from its events.
#[derive(Debug, Clone, Serialize)]
pub struct TaskLog {
    pub task: String,
    /// The sensitivity the log is labelled with, and the highest it includes.
    pub sensitivity: String,
    /// True when the caller's clearance is below `sensitivity`, so some events may be missing.
    pub capped: bool,
    pub events: usize,
    pub last_event: Option<i64>,
    pub markdown: String,
}

impl Store {
    /// Renders the log of a task: every event naming the task, or naming work that belongs to it
    /// (work whose `task` is the task, or work of kind `task` whose id is the task's id). Only events
    /// up to both the caller's clearance and `sensitivity` (the task's own, default personal) are
    /// included. The output depends only on the events, so rendering again changes nothing.
    pub async fn task_log(&self, actor: &Actor, task: &str, sensitivity: Option<&str>) -> HResult<TaskLog> {
        if !valid_id(task) {
            return Err(bad(format!("task {task:?} must be a task id such as base-1")));
        }
        let label = check_sensitivity(sensitivity)?;
        let cap = if level(&actor.clearance) < level(&label) { actor.clearance.clone() } else { label.clone() };
        let allowed = readable_up_to(&cap);
        let work: Vec<(String, String, String)> = sqlx::query_as(
            "select id, status, title from work where (task = $1 or (kind = 'task' and id = $1)) and sensitivity = any($2) order by created, id",
        )
        .bind(task)
        .bind(&allowed)
        .fetch_all(&self.pool)
        .await?;
        let events: Vec<Event> = sqlx::query_as(&format!(
            "select {EVENT_COLS} from events
             where (task = $1 or work in (select id from work where task = $1 or (kind = 'task' and id = $1))) and sensitivity = any($2)
             order by id"
        ))
        .bind(task)
        .bind(&allowed)
        .fetch_all(&self.pool)
        .await?;
        let message_ids: Vec<i64> =
            events.iter().filter(|e| e.kind == "message.sent").filter_map(|e| e.data.get("message").and_then(Value::as_i64)).collect();
        let bodies: Vec<(i64, String)> = sqlx::query_as("select id, body from messages where id = any($1) and sensitivity = any($2)")
            .bind(&message_ids)
            .bind(&allowed)
            .fetch_all(&self.pool)
            .await?;
        let bodies: std::collections::HashMap<i64, String> = bodies.into_iter().collect();
        Ok(TaskLog {
            task: task.to_string(),
            capped: cap != label,
            events: events.len(),
            last_event: events.last().map(|e| e.id),
            markdown: render_log(task, &label, &work, &events, &bodies),
            sensitivity: label,
        })
    }
}

fn render_log(
    task: &str,
    sensitivity: &str,
    work: &[(String, String, String)],
    events: &[Event],
    bodies: &std::collections::HashMap<i64, String>,
) -> String {
    use std::fmt::Write;
    let today = Utc::now().format("%Y-%m-%d").to_string();
    let created = events.first().map(|e| e.at.format("%Y-%m-%d").to_string()).unwrap_or_else(|| today.clone());
    let updated = events.last().map(|e| e.at.format("%Y-%m-%d").to_string()).unwrap_or(today);
    let mut out = String::new();
    let _ = write!(
        out,
        "---\nid: {task}-log\ntype: log\ntitle: {task} log\ntask: \"[[{task}]]\"\ncreated: {created}\nupdated: {updated}\nsensitivity: {sensitivity}\n---\n\n"
    );
    let _ = write!(
        out,
        "# {task} log\n\nWritten by the hub from its events: do not edit by hand. Refresh it with `cb task log {task} --write`. Times are UTC.\n"
    );
    if !work.is_empty() {
        out.push_str("\n## Work\n\n| Work | Status | Title |\n|---|---|---|\n");
        for (id, status, title) in work {
            let _ = writeln!(out, "| {id} | {status} | {} |", title.replace('|', "\\|"));
        }
    }
    if events.is_empty() {
        out.push_str("\nNo events yet.\n");
    }
    let mut day = String::new();
    for e in events {
        let d = e.at.format("%Y-%m-%d").to_string();
        if d != day {
            let _ = write!(out, "\n## {d}\n\n");
            day = d;
        }
        let about = e.work.as_deref().map(|w| format!(" **{w}**")).unwrap_or_default();
        let line = describe(e, bodies);
        let line = if line.is_empty() { String::new() } else { format!(": {line}") };
        // Continuation lines are indented so a multi-line note stays inside its list item.
        let line = line.trim_end().replace('\n', "\n  ");
        let _ = writeln!(out, "- {} `{}`{about} {}{line}", e.at.format("%H:%M:%S"), e.kind, e.actor);
    }
    out
}

/// One event in words, for the log.
fn describe(e: &Event, bodies: &std::collections::HashMap<i64, String>) -> String {
    let get = |k: &str| e.data.get(k).and_then(Value::as_str).unwrap_or("").to_string();
    match e.kind.as_str() {
        "work.queued" => format!("queued \"{}\" for {}", get("title"), get("role")),
        "work.claimed" => "claimed".into(),
        "work.released" => "released back to the queue".into(),
        "work.cancelled" => "cancelled".into(),
        "work.done" | "work.failed" => get("result"),
        "message.sent" => {
            let id = e.data.get("message").and_then(Value::as_i64).unwrap_or(0);
            match bodies.get(&id) {
                Some(b) => format!("to {}: {b}", get("to")),
                None => format!("to {}", get("to")),
            }
        }
        _ => {
            let mut rest = e.data.clone();
            let text = get("text");
            if let Value::Object(m) = &mut rest {
                m.remove("text");
                m.retain(|_, v| !v.is_null());
            }
            let rest = match &rest {
                Value::Object(m) if m.is_empty() => String::new(),
                Value::Object(_) => rest.to_string(),
                _ => String::new(),
            };
            [text, rest].into_iter().filter(|x| !x.is_empty()).collect::<Vec<_>>().join(" ")
        }
    }
}

pub(crate) fn short_runtime(runtime: &str) -> &str {
    runtime.split('-').next().unwrap_or(runtime)
}

/// Puts a session's claimed work back in the queue; returns the work ids.
pub(crate) async fn requeue(tx: &mut Transaction<'_, Postgres>, sid: &str) -> HResult<Vec<String>> {
    let rows: Vec<(String,)> = sqlx::query_as(
        "update work set status = 'queued', session = null, updated = now() where session = $1 and status = 'claimed' returning id",
    )
    .bind(sid)
    .fetch_all(&mut **tx)
    .await?;
    Ok(rows.into_iter().map(|r| r.0).collect())
}

#[allow(clippy::too_many_arguments)]
pub(crate) async fn event(
    tx: &mut Transaction<'_, Postgres>,
    kind: &str,
    actor: &str,
    instance: Option<&str>,
    session: Option<&str>,
    work: Option<&str>,
    task: Option<&str>,
    data: Value,
    sensitivity: &str,
) -> HResult<Event> {
    Ok(sqlx::query_as(&format!(
        "insert into events (kind, actor, instance, session, work, task, data, sensitivity)
         values ($1, $2, $3, $4, $5, $6, $7, $8) returning {EVENT_COLS}"
    ))
    .bind(kind)
    .bind(actor)
    .bind(instance)
    .bind(session)
    .bind(work)
    .bind(task)
    .bind(data)
    .bind(sensitivity)
    .fetch_one(&mut **tx)
    .await?)
}

/// A kind filter: `work.*` (or a bare family such as `work`) matches the family; returns (exact, prefix).
fn kind_parts(kind: Option<&str>) -> (Option<String>, Option<String>) {
    match kind {
        Some(k) if k.ends_with(".*") => (None, Some(format!("{}.", &k[..k.len() - 2]))),
        Some(k) => (Some(k.to_string()), Some(format!("{k}."))),
        None => (None, None),
    }
}

/// The same kind filter as `events`, for events already in hand (the live stream).
pub fn kind_matches(filter: Option<&str>, kind: &str) -> bool {
    match kind_parts(filter) {
        (None, None) => true,
        (eq, prefix) => eq.as_deref() == Some(kind) || prefix.is_some_and(|p| kind.starts_with(&p)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn levels_and_kinds() {
        assert_eq!(readable_up_to("open"), vec!["open"]);
        assert_eq!(readable_up_to("personal"), vec!["open", "personal"]);
        assert_eq!(readable_up_to("private").len(), 3);
        assert_eq!(level("bogus"), 2, "an unknown sensitivity counts as private");
        assert_eq!(higher("open", "private"), "private");
        assert_eq!(higher("personal", "open"), "personal");
        let a = Actor { kind: "user".into(), id: "x".into(), admin: true, clearance: "personal".into(), token: 1 };
        assert!(a.may_read("personal") && !a.may_read("private"), "admin does not lift clearance");
        assert!(kind_matches(None, "work.done"));
        assert!(kind_matches(Some("work"), "work.done") && kind_matches(Some("work.*"), "work.done"));
        assert!(kind_matches(Some("log"), "log") && !kind_matches(Some("log"), "logbook"));
        assert!(!kind_matches(Some("work.*"), "work"));
    }
}
