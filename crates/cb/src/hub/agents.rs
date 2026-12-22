//! The agent tree in the hub: parents and names on roster slots, live facts on sessions, who may
//! control whom, the limits, and requests from one account to another (spawn, kill, read, interrupt).
//!
//! Rules kept here:
//! - a slot without a parent hangs under the root slot (`agents.root`), or is top level without one;
//! - no cycles; the root never moves; when a slot goes, its children move to its parent;
//! - a caller that names a session acts as that agent and controls only what is below it; a user's
//!   token without a session controls everything; a node's token without one controls only the
//!   agents it started itself;
//! - every change to the tree holds one lock, so limits, names and cycles cannot be raced.

use super::serve::{auth, ok, R};
use super::store::{
    bad, check_sensitivity, event, higher, level, requeue, short_runtime, Actor, HResult, HubError, Instance, Message, SessionInfo, Store,
    DEFAULT_SENSITIVITY, MESSAGE_COLS,
};
use super::{random_id, valid_id};
use crate::config::Config;
use axum::extract::{Path, Query, State};
use axum::http::HeaderMap;
use axum::routing::{get, post};
use axum::{Json, Router};
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use sqlx::{Postgres, Transaction};
use std::collections::{BTreeMap, BTreeSet};

/// Any number: the advisory lock every change to the tree takes.
const TREE_LOCK: i64 = 740_005;
/// How long the slot of an agent whose lease lapsed stays, in case the agent comes back.
const LINGER: &str = "1 hour";
/// An account not heard from for this long cannot be asked for anything.
const HOST_FRESH: &str = "2 minutes";
/// Longest task text and name.
pub const MAX_TASK: usize = 64 * 1024;
pub const MAX_NAME: usize = 32;
pub const STATUSES: [&str; 5] = ["working", "idle", "blocked", "error", "unknown"];

/// `agents.*` settings the hub itself uses.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AgentSettings {
    /// The slot (id or name) at the top of the tree.
    pub root: Option<String>,
    /// Levels in the tree, counting the top one.
    pub max_depth: usize,
    /// Live agents one agent may have started.
    pub max_children: usize,
    /// Live started agents per machine.
    pub max_live: usize,
}

impl AgentSettings {
    pub fn from_config(cfg: &Config) -> anyhow::Result<AgentSettings> {
        let n = |k: &str, d: usize| -> anyhow::Result<usize> {
            match cfg.get_str(k) {
                None => Ok(d),
                Some(t) => t.parse().map_err(|_| anyhow::anyhow!("{k} {t:?} is not a whole number")),
            }
        };
        Ok(AgentSettings {
            root: cfg.get_str("agents.root").map(|r| r.trim().to_string()).filter(|r| !r.is_empty()),
            max_depth: n("agents.max_depth", 5)?,
            max_children: n("agents.max_children", 8)?,
            max_live: n("agents.max_live", 16)?,
        })
    }
}

/// The live facts of a session. Everything is optional; what is missing stays as it was.
#[derive(Debug, Clone, Default, Deserialize)]
pub struct Facts {
    /// joined, herdr (started by cb in herdr), hook (a person's own session) or runner.
    pub kind: Option<String>,
    pub terminal: Option<String>,
    pub os_user: Option<String>,
    pub cwd: Option<String>,
    pub status: Option<String>,
    pub task: Option<String>,
    pub task_sensitivity: Option<String>,
    /// Bring a lapsed session back, if its slot is still free.
    #[serde(default)]
    pub resume: bool,
}

impl Facts {
    pub fn check(&self) -> HResult<()> {
        if let Some(k) = &self.kind {
            if !["joined", "herdr", "hook", "runner"].contains(&k.as_str()) {
                return Err(bad(format!("session kind {k:?} must be joined, herdr, hook or runner")));
            }
        }
        if let Some(s) = &self.status {
            if !STATUSES.contains(&s.as_str()) {
                return Err(bad(format!("status {s:?} must be one of {}", STATUSES.join(", "))));
            }
        }
        check_sensitivity(self.task_sensitivity.as_deref())?;
        if self.task.as_ref().is_some_and(|t| t.len() > MAX_TASK) {
            return Err(bad("the task text is too long; put it in a file and name the file"));
        }
        for (what, v) in [("terminal", &self.terminal), ("os_user", &self.os_user), ("cwd", &self.cwd)] {
            if v.as_ref().is_some_and(|v| v.len() > 4096 || v.chars().any(char::is_control)) {
                return Err(bad(format!("{what} must be one line of text")));
            }
        }
        Ok(())
    }
}

/// A readable name: what herdr also accepts, so terminals can carry it.
pub fn valid_name(n: &str) -> bool {
    !n.is_empty()
        && n.len() <= MAX_NAME
        && n.chars().all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || matches!(c, '-' | '_'))
        && n.chars().next().is_some_and(|c| c.is_ascii_alphanumeric())
}

/// Turns any text (a folder, a role) into the start of a name, leaving room for a number.
pub fn name_from(text: &str) -> String {
    let mut out = String::new();
    for c in text.to_lowercase().chars() {
        if c.is_ascii_alphanumeric() {
            out.push(c);
        } else if !out.is_empty() && !out.ends_with('-') {
            out.push('-');
        }
    }
    out.truncate(MAX_NAME - 4);
    let out = out.trim_end_matches('-').to_string();
    if out.is_empty() {
        "agent".into()
    } else {
        out
    }
}

/// Whether an account's `agents.accept` list lets this caller ask it for things: `box2` or
/// `node:box2` for a node's token, `user:alex` for a user's.
pub fn accepts(list: &[String], kind: &str, id: &str) -> bool {
    list.iter().any(|e| match e.split_once(':') {
        Some((k, v)) => k == kind && v == id,
        None => kind == "node" && e == id,
    })
}

// ---- the tree ----

#[derive(Debug, Clone, Serialize, sqlx::FromRow)]
pub struct Slot {
    pub id: String,
    pub name: Option<String>,
    pub parent: Option<String>,
    pub role: String,
    pub runtime: String,
    pub node: String,
    pub ephemeral: bool,
    pub spawned_by: Option<String>,
}

impl Slot {
    pub fn label(&self) -> &str {
        self.name.as_deref().unwrap_or(&self.id)
    }
}

/// Every slot not retired, and which one is the root.
#[derive(Debug, Default)]
pub struct Tree {
    slots: BTreeMap<String, Slot>,
    root: Option<String>,
}

impl Tree {
    pub fn new(slots: Vec<Slot>, root: Option<&str>) -> Tree {
        let slots: BTreeMap<String, Slot> = slots.into_iter().map(|s| (s.id.clone(), s)).collect();
        let root = root.and_then(|r| slots.get(r).or_else(|| slots.values().find(|s| s.name.as_deref() == Some(r)))).map(|s| s.id.clone());
        Tree { slots, root }
    }

    pub fn get(&self, id: &str) -> Option<&Slot> {
        self.slots.get(id)
    }

    /// The parent in effect: the slot's own, else the root; the root has none.
    pub fn parent(&self, id: &str) -> Option<&str> {
        if self.root.as_deref() == Some(id) {
            return None;
        }
        match self.slots.get(id)?.parent.as_deref() {
            Some(p) if self.slots.contains_key(p) => Some(p),
            _ => self.root.as_deref(),
        }
    }

    /// From the parent up to the top.
    pub fn ancestors(&self, id: &str) -> Vec<&str> {
        let mut out: Vec<&str> = Vec::new();
        let mut cur = self.parent(id);
        while let Some(p) = cur {
            if p == id || out.contains(&p) {
                break; // never happens while the lock is held; a guard against a hand-edited table
            }
            out.push(p);
            cur = self.parent(p);
        }
        out
    }

    pub fn is_below(&self, id: &str, above: &str) -> bool {
        self.ancestors(id).contains(&above)
    }

    /// 1 for the top level.
    pub fn depth(&self, id: &str) -> usize {
        self.ancestors(id).len() + 1
    }

    /// Everything below, deepest first.
    pub fn descendants(&self, id: &str) -> Vec<&str> {
        let mut out: Vec<(usize, &str)> = self.slots.keys().filter(|k| self.is_below(k, id)).map(|k| (self.depth(k), k.as_str())).collect();
        out.sort_by(|a, b| b.cmp(a));
        out.into_iter().map(|(_, k)| k).collect()
    }

    pub fn children(&self, id: &str) -> Vec<&str> {
        self.slots.keys().map(String::as_str).filter(|k| self.parent(k) == Some(id)).collect()
    }

    /// A slot by id, by name, or by an unambiguous start of either.
    pub fn resolve(&self, text: &str) -> HResult<&Slot> {
        let t = text.strip_prefix("instance:").unwrap_or(text);
        if t.is_empty() {
            return Err(bad("name an agent"));
        }
        if let Some(s) = self.slots.get(t).or_else(|| self.slots.values().find(|s| s.name.as_deref() == Some(t))) {
            return Ok(s);
        }
        let found: Vec<&Slot> =
            self.slots.values().filter(|s| s.id.starts_with(t) || s.name.as_ref().is_some_and(|n| n.starts_with(t))).collect();
        match found.as_slice() {
            [one] => Ok(one),
            [] => Err(HubError::NotFound(format!("no agent {text:?}; `cb agent tree` lists them"))),
            many => {
                let names: Vec<&str> = many.iter().take(6).map(|s| s.label()).collect();
                Err(HubError::Conflict(format!("{text:?} could be {} of them: {}", many.len(), names.join(", "))))
            }
        }
    }

    /// Whether `id` may go under `parent` (None: the root, or top level).
    fn check_move(&self, id: &str, parent: Option<&str>) -> HResult<()> {
        if self.root.as_deref() == Some(id) && parent.is_some() {
            return Err(HubError::Conflict(format!("{id} is the root (agents.root) and stays at the top")));
        }
        if let Some(p) = parent {
            if p == id || self.is_below(p, id) {
                return Err(HubError::Conflict(format!("{p} is {id} itself or below it: that would be a circle")));
            }
        }
        Ok(())
    }
}

/// Who a call acts as.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Who {
    /// An agent: the slot its session holds.
    Agent(String),
    User(String),
    /// A node's token with no session: `node:<id>`.
    Node(String),
}

impl Who {
    fn label(&self) -> &str {
        match self {
            Who::Agent(s) | Who::User(s) | Who::Node(s) => s,
        }
    }

    /// Whether this caller may kill, read, interrupt or move `target`.
    pub fn controls(&self, tree: &Tree, target: &str) -> bool {
        match self {
            Who::User(_) => true,
            Who::Agent(me) => tree.is_below(target, me),
            Who::Node(label) => {
                let mine = |id: &str| tree.get(id).and_then(|s| s.spawned_by.as_deref()) == Some(label);
                mine(target) || tree.ancestors(target).into_iter().any(mine)
            }
        }
    }

    fn need(&self, tree: &Tree, target: &str) -> HResult<()> {
        if self.controls(tree, target) {
            return Ok(());
        }
        Err(HubError::Forbidden(match self {
            Who::Agent(me) if me == target => "an agent controls only the agents below it, not itself".into(),
            Who::Agent(me) => format!(
                "{target} is not below {me} in the tree; an agent controls only the agents below it. (A person in a folder where an agent joined: set CB_SESSION=none to act as yourself)"
            ),
            _ => format!(
                "a node's token controls only agents it started; {target} is not one. Use a user's token, or call from the session of an agent above it"
            ),
        }))
    }
}

// ---- rows ----

#[derive(Debug, Clone, Serialize, sqlx::FromRow)]
pub struct AgentRow {
    pub id: String,
    pub name: Option<String>,
    pub role: String,
    pub runtime: String,
    pub node: String,
    /// The parent in effect, by id and by name.
    pub parent: Option<String>,
    #[sqlx(default)]
    pub parent_name: Option<String>,
    pub ephemeral: bool,
    pub spawned_by: Option<String>,
    pub session: Option<String>,
    /// How the session came to be: joined, herdr, hook or runner.
    pub kind: Option<String>,
    pub owner: Option<String>,
    pub os_user: Option<String>,
    pub terminal: Option<String>,
    pub cwd: Option<String>,
    /// working, idle, blocked, error, unknown, or offline with no live session.
    pub status: String,
    pub status_at: Option<DateTime<Utc>>,
    pub started: Option<DateTime<Utc>>,
    pub lease_until: Option<DateTime<Utc>>,
    pub task: Option<String>,
    #[serde(skip)]
    pub task_sensitivity: Option<String>,
    /// The task is above the caller's clearance, so it is left out.
    #[sqlx(default)]
    pub task_hidden: bool,
    /// Messages to the slot not read or typed in yet (up to the caller's clearance).
    pub unread: i64,
}

#[derive(Debug, Default, Deserialize)]
pub struct AgentQuery {
    pub node: Option<String>,
    pub os_user: Option<String>,
    /// Free slots too.
    #[serde(default)]
    pub all: bool,
}

#[derive(Debug, Default, Deserialize)]
pub struct NewAgent {
    pub role: String,
    pub runtime: String,
    pub node: String,
    pub name: Option<String>,
    /// What to build a name from when none is given; otherwise the role.
    pub name_hint: Option<String>,
    pub parent: Option<String>,
    /// The caller's own session, when an agent asks.
    pub session: Option<String>,
    /// Ask the node's `cb agent serve` to start it, instead of the caller doing so itself.
    #[serde(default)]
    pub remote: bool,
    pub client: Option<String>,
    /// Asking again with the same key gives the same agent.
    pub key: Option<String>,
    #[serde(flatten)]
    pub facts: Facts,
}

#[derive(Debug, Default, Deserialize)]
pub struct Control {
    pub action: String,
    #[serde(default)]
    pub tree: bool,
    pub lines: Option<u32>,
    pub session: Option<String>,
    /// The caller's own machine and account: what runs there it does itself.
    pub node: Option<String>,
    pub os_user: Option<String>,
}

#[derive(Debug, Default, Deserialize)]
pub struct Change {
    pub session: Option<String>,
    /// A slot id or name; `none` or `root` for the top.
    pub parent: Option<String>,
    pub name: Option<String>,
    pub task: Option<String>,
    pub sensitivity: Option<String>,
}

#[derive(Debug, Default, Deserialize)]
pub struct HostReport {
    pub node: String,
    pub os_user: String,
    #[serde(default)]
    pub accept: Vec<String>,
    #[serde(default)]
    pub runtimes: Vec<String>,
    #[serde(default)]
    pub herdr: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, sqlx::FromRow)]
pub struct Request {
    pub id: String,
    pub kind: String,
    pub node: String,
    pub os_user: String,
    pub from_kind: String,
    pub from_id: String,
    pub from_slot: Option<String>,
    #[serde(skip)]
    pub from_token: Option<i64>,
    pub instance: String,
    pub session: Option<String>,
    pub payload: Value,
    pub sensitivity: String,
    pub status: String,
    pub result: Option<Value>,
    pub error: Option<String>,
}

const REQUEST_COLS: &str =
    "id, kind, node, os_user, from_kind, from_id, from_slot, from_token, instance, session, payload, sensitivity, status, result, error";

#[derive(Debug, Default, Deserialize)]
pub struct Finish {
    /// done, refused or failed.
    pub status: String,
    pub result: Option<Value>,
    pub error: Option<String>,
}

/// A message on its way into a terminal, with who it is from in words.
#[derive(Debug, Clone, Serialize)]
pub struct Delivery {
    #[serde(flatten)]
    pub message: Message,
    pub from_name: String,
    /// parent, above, below, other agent, user or system: where the sender stands to the receiver.
    pub relation: String,
}

pub(crate) async fn lock(tx: &mut Transaction<'_, Postgres>) -> HResult<()> {
    sqlx::query("select pg_advisory_xact_lock($1)").bind(TREE_LOCK).execute(&mut **tx).await?;
    Ok(())
}

/// Retires a slot: its children move to its parent, its name is free again.
pub(crate) async fn retire(tx: &mut Transaction<'_, Postgres>, by: &str, id: &str) -> HResult<()> {
    lock(tx).await?;
    let done: Option<(Option<String>,)> =
        sqlx::query_as("update instances set retired = now() where id = $1 and retired is null returning parent")
            .bind(id)
            .fetch_optional(&mut **tx)
            .await?;
    let Some((parent,)) = done else { return Ok(()) };
    let moved: Vec<(String,)> = sqlx::query_as("update instances set parent = $2 where parent = $1 and retired is null returning id")
        .bind(id)
        .bind(&parent)
        .fetch_all(&mut **tx)
        .await?;
    let moved: Vec<String> = moved.into_iter().map(|m| m.0).collect();
    event(tx, "roster.retired", by, Some(id), None, None, None, json!({ "children_moved": moved, "to": parent }), DEFAULT_SENSITIVITY)
        .await?;
    Ok(())
}

fn name_error(e: sqlx::Error, name: &str) -> HubError {
    match &e {
        sqlx::Error::Database(d) if d.is_unique_violation() => HubError::Conflict(format!("an agent is already called {name}")),
        _ => e.into(),
    }
}

fn is_top(parent: &str) -> bool {
    matches!(parent.trim(), "" | "none" | "root" | "-")
}

impl Store {
    async fn load_tree(&self, tx: &mut Transaction<'_, Postgres>) -> HResult<Tree> {
        let slots: Vec<Slot> =
            sqlx::query_as("select id, name, parent, role, runtime, node, ephemeral, spawned_by from instances where retired is null")
                .fetch_all(&mut **tx)
                .await?;
        Ok(Tree::new(slots, self.agents.root.as_deref()))
    }

    /// Who the call acts as. Naming a session means acting as its agent, with an agent's limits,
    /// whatever the token; and the session must have been started with this same token.
    async fn who(&self, actor: &Actor, session: Option<&str>) -> HResult<Who> {
        match session {
            Some(sid) => {
                let s = self.session(actor, sid).await?;
                if !actor.admin && s.token.is_some_and(|t| t != actor.token) {
                    return Err(HubError::Forbidden(format!("session {sid} was started with another token")));
                }
                Ok(Who::Agent(s.instance))
            }
            None if actor.kind == "user" => Ok(Who::User(actor.label())),
            None => Ok(Who::Node(actor.label())),
        }
    }

    /// Retires slots whose agent is gone for good, gives up on requests nobody answered, and drops
    /// old answers (a read holds a screen).
    pub(crate) async fn sweep_agents(&self, tx: &mut Transaction<'_, Postgres>) -> HResult<()> {
        let stale: Vec<(String, String, String)> = sqlx::query_as(
            "update agent_requests set updated = now(), status = case when status = 'pending' then 'expired' else 'failed' end,
                    error = case when status = 'pending' then 'nobody answered: is cb agent serve running there?'
                                 else 'cb agent serve stopped before it finished' end
             where id in (select id from agent_requests where (status = 'pending' and updated < now() - interval '2 minutes')
                            or (status = 'running' and updated < now() - interval '10 minutes') for update skip locked)
             returning id, kind, instance",
        )
        .fetch_all(&mut **tx)
        .await?;
        for (_, kind, instance) in &stale {
            if kind == "spawn" {
                self.retire_if_free(tx, instance).await?;
            }
        }
        sqlx::query("update agent_requests set result = null where result is not null and updated < now() - interval '1 hour'")
            .execute(&mut **tx)
            .await?;
        let gone: Vec<(String,)> = sqlx::query_as(&format!(
            "select i.id from instances i where i.ephemeral and i.retired is null
               and not exists (select 1 from sessions s where s.instance = i.id and s.ended is null)
               and not exists (select 1 from agent_requests r where r.instance = i.id and r.kind = 'spawn' and r.status in ('pending', 'running'))
               and coalesce((select max(ended) from sessions s where s.instance = i.id), i.created) < now() - interval '{LINGER}'"
        ))
        .fetch_all(&mut **tx)
        .await?;
        for (id,) in gone {
            retire(tx, "hub", &id).await?;
        }
        Ok(())
    }

    async fn retire_if_free(&self, tx: &mut Transaction<'_, Postgres>, instance: &str) -> HResult<()> {
        let live: Option<(String,)> = sqlx::query_as(
            "select s.id from instances i join sessions s on s.instance = i.id and s.ended is null where i.id = $1
             union all select id from instances where id = $1 and not ephemeral",
        )
        .bind(instance)
        .fetch_optional(&mut **tx)
        .await?;
        if live.is_none() {
            retire(tx, "hub", instance).await?;
        }
        Ok(())
    }

    /// Brings a session whose lease lapsed back, with its slot, if the slot is still free.
    pub(crate) async fn resume(&self, actor: &Actor, sid: &str) -> HResult<()> {
        let s = self.session_any(actor, sid).await?;
        if s.ended.is_none() || s.end_reason.as_deref() != Some("lease lapsed") {
            return Ok(());
        }
        let mut tx = self.pool.begin().await?;
        lock(&mut tx).await?;
        let taken: Option<(String,)> = sqlx::query_as("select id from sessions where instance = $1 and ended is null")
            .bind(&s.instance)
            .fetch_optional(&mut *tx)
            .await?;
        if let Some((other,)) = taken {
            return Err(HubError::Gone(format!("session {sid} lapsed and its slot went to {other}; join again")));
        }
        // A retired slot comes back too, without its name if that was given away meanwhile.
        sqlx::query(
            "update instances i set retired = null,
                    name = case when exists (select 1 from instances o where o.name = i.name and o.retired is null and o.id <> i.id)
                                then null else i.name end
             where i.id = $1 and i.retired is not null",
        )
        .bind(&s.instance)
        .execute(&mut *tx)
        .await?;
        // While it was away its old parent may have been moved below one of its old children.
        let tree = self.load_tree(&mut tx).await?;
        let raw = tree.get(&s.instance).and_then(|x| x.parent.clone());
        if raw.as_deref().is_some_and(|p| tree.get(p).is_none() || p == s.instance || tree.is_below(p, &s.instance)) {
            sqlx::query("update instances set parent = null where id = $1").bind(&s.instance).execute(&mut *tx).await?;
        }
        sqlx::query("update sessions set ended = null, end_reason = null, lease_until = now() + $2::interval where id = $1")
            .bind(sid)
            .bind(self.lease)
            .execute(&mut *tx)
            .await?;
        event(&mut tx, "session.resumed", &actor.label(), Some(&s.instance), Some(sid), None, None, json!({}), DEFAULT_SENSITIVITY).await?;
        tx.commit().await?;
        Ok(())
    }

    /// Sets a slot's parent and name for a session joining it (`cb join --parent --name`).
    pub(crate) async fn place(
        &self,
        tx: &mut Transaction<'_, Postgres>,
        id: &str,
        parent: Option<&str>,
        name: Option<&str>,
    ) -> HResult<()> {
        lock(tx).await?;
        let tree = self.load_tree(tx).await?;
        if let Some(p) = parent {
            let p = if is_top(p) { None } else { Some(tree.resolve(p)?.id.clone()) };
            tree.check_move(id, p.as_deref())?;
            sqlx::query("update instances set parent = $2 where id = $1").bind(id).bind(&p).execute(&mut **tx).await?;
        }
        if let Some(n) = name {
            self.set_name(tx, &tree, id, n).await?;
        }
        Ok(())
    }

    /// The root's name makes its bearer the root, so while it is free no agent may give it out.
    fn may_name(&self, who: &Who, name: &str) -> HResult<()> {
        if self.agents.root.as_deref() == Some(name) && !matches!(who, Who::User(_)) {
            return Err(HubError::Forbidden(format!("{name} is the root's name (agents.root); only a user's token may give it")));
        }
        Ok(())
    }

    async fn set_name(&self, tx: &mut Transaction<'_, Postgres>, tree: &Tree, id: &str, name: &str) -> HResult<()> {
        if !valid_name(name) {
            return Err(bad(format!("name {name:?} must be 1 to {MAX_NAME} lowercase letters, digits, dashes and underscores")));
        }
        if tree.get(name).is_some_and(|s| s.id != id) {
            return Err(HubError::Conflict(format!("{name} is another slot's id")));
        }
        sqlx::query("update instances set name = $2 where id = $1")
            .bind(id)
            .bind(name)
            .execute(&mut **tx)
            .await
            .map_err(|e| name_error(e, name))?;
        Ok(())
    }

    /// A runner's slot goes under the agent that queued the work it claimed, else under the root.
    pub(crate) async fn place_under_queuer(&self, tx: &mut Transaction<'_, Postgres>, slot: &str, work: &str) -> HResult<()> {
        lock(tx).await?;
        let by: Option<(Option<String>,)> =
            sqlx::query_as("select queued_by from work where id = $1").bind(work).fetch_optional(&mut **tx).await?;
        let tree = self.load_tree(tx).await?;
        let parent = by.and_then(|b| b.0).filter(|p| tree.get(p).is_some() && tree.check_move(slot, Some(p)).is_ok());
        sqlx::query("update instances set parent = $2 where id = $1").bind(slot).bind(&parent).execute(&mut **tx).await?;
        Ok(())
    }

    // ---- reading ----

    async fn agent_rows(&self, actor: &Actor) -> HResult<(Tree, Vec<AgentRow>)> {
        self.sweep().await?;
        let mut tx = self.pool.begin().await?;
        let tree = self.load_tree(&mut tx).await?;
        let mut rows: Vec<AgentRow> = sqlx::query_as(
            "select i.id, i.name, i.role, i.runtime, i.node, i.parent, i.ephemeral, i.spawned_by, s.id as session, s.kind,
                    s.owner_kind || ':' || s.owner as owner, s.os_user, s.terminal, s.cwd,
                    case when s.id is null then 'offline' else s.status end as status, s.status_at, s.started, s.lease_until,
                    coalesce(s.task, w.title) as task, case when s.task is null then w.sensitivity else s.task_sensitivity end as task_sensitivity,
                    (select count(*) from messages m where m.to_kind = 'instance' and m.to_id = i.id
                       and (m.read_at is null or m.delivery = 'typing') and m.sensitivity = any($1)) as unread
             from instances i
             left join sessions s on s.instance = i.id and s.ended is null
             left join lateral (select title, sensitivity from work where session = s.id and status = 'claimed' order by updated desc limit 1) w on true
             where i.retired is null order by i.name nulls last, i.id",
        )
        .bind(actor.readable())
        .fetch_all(&mut *tx)
        .await?;
        tx.commit().await?;
        for r in &mut rows {
            r.parent = tree.parent(&r.id).map(str::to_string);
            r.parent_name = r.parent.as_deref().and_then(|p| tree.get(p)).map(|s| s.label().to_string());
            if r.task.is_some() && !actor.may_read(r.task_sensitivity.as_deref().unwrap_or("private")) {
                r.task = None;
                r.task_hidden = true;
            }
            // Where a session runs is personal, like the session events.
            if !actor.may_read(DEFAULT_SENSITIVITY) {
                r.cwd = None;
                r.terminal = None;
                r.os_user = None;
            }
        }
        Ok((tree, rows))
    }

    /// Live agents and everything above them; with `all`, free slots too.
    pub async fn agents(&self, actor: &Actor, q: AgentQuery) -> HResult<Vec<AgentRow>> {
        let (tree, rows) = self.agent_rows(actor).await?;
        let picked =
            |r: &AgentRow| q.node.as_ref().is_none_or(|n| *n == r.node) && q.os_user.as_ref().is_none_or(|u| r.os_user.as_ref() == Some(u));
        let mut keep: BTreeSet<String> = BTreeSet::new();
        for r in rows.iter().filter(|r| (q.all || r.session.is_some()) && picked(r)) {
            keep.insert(r.id.clone());
            keep.extend(tree.ancestors(&r.id).into_iter().map(str::to_string));
        }
        Ok(rows.into_iter().filter(|r| keep.contains(&r.id)).collect())
    }

    /// One agent by id, name or prefix, with who is above and right below it.
    pub async fn agent(&self, actor: &Actor, name: &str) -> HResult<Value> {
        let (tree, rows) = self.agent_rows(actor).await?;
        let id = tree.resolve(name)?.id.clone();
        let label = |i: &str| tree.get(i).map(|s| s.label().to_string()).unwrap_or_else(|| i.to_string());
        let row = rows.into_iter().find(|r| r.id == id).ok_or_else(|| HubError::NotFound(format!("no agent {name:?}")))?;
        let mut v = serde_json::to_value(&row).map_err(|e| HubError::Internal(e.into()))?;
        v["children"] = tree.children(&id).into_iter().map(label).collect();
        v["above"] = tree.ancestors(&id).into_iter().map(label).collect();
        Ok(v)
    }

    // ---- starting ----

    /// Makes a slot for a new agent and, unless it is to run elsewhere, a session on it for the
    /// caller to start. With `remote`, a request for the node's service instead.
    pub async fn create_agent(&self, actor: &Actor, req: NewAgent) -> HResult<Value> {
        for (what, v) in [("role", &req.role), ("runtime", &req.runtime), ("node", &req.node)] {
            if !valid_id(v) {
                return Err(bad(format!("{what} {v:?} must be lowercase letters, digits, dots and dashes")));
            }
        }
        req.facts.check()?;
        self.sweep().await?;
        let hook = req.facts.kind.as_deref() == Some("hook");
        if !req.remote && !actor.admin && !(actor.kind == "node" && actor.id == req.node) {
            return Err(HubError::Forbidden(format!(
                "only an admin or node {0} itself may start agents on {0} directly; ask its service with --on {0}",
                req.node
            )));
        }
        let who = self.who(actor, req.session.as_deref()).await?;
        let mut tx = self.pool.begin().await?;
        lock(&mut tx).await?;
        let tree = self.load_tree(&mut tx).await?;
        if let Some(key) = &req.key {
            let have: Option<(String, String, DateTime<Utc>)> = sqlx::query_as(
                "select id, instance, lease_until from sessions where key = $1 and owner_kind = $2 and owner = $3 and ended is null",
            )
            .bind(key)
            .bind(&actor.kind)
            .bind(&actor.id)
            .fetch_optional(&mut *tx)
            .await?;
            if let Some((sid, slot, lease_until)) = have {
                if let Some(s) = tree.get(&slot) {
                    let info = SessionInfo {
                        session: sid,
                        instance: s.id.clone(),
                        role: s.role.clone(),
                        runtime: s.runtime.clone(),
                        node: s.node.clone(),
                        lease_until,
                        heartbeat_secs: self.heartbeat.num_seconds(),
                    };
                    return Ok(json!({ "agent": s, "session": info, "request": null }));
                }
            }
        }
        let clearance: Option<(String,)> =
            sqlx::query_as("select clearance from nodes where id = $1").bind(&req.node).fetch_optional(&mut *tx).await?;
        let (clearance,) = clearance.ok_or_else(|| HubError::NotFound(format!("no node {}", req.node)))?;

        // Where it goes: under the parent named, else under the agent that asks, else the top.
        let parent: Option<String> = match req.parent.as_deref() {
            Some(p) if !is_top(p) => {
                let p = tree.resolve(p)?.id.clone();
                if who != Who::Agent(p.clone()) {
                    who.need(&tree, &p)?;
                }
                Some(p)
            }
            Some(_) if matches!(who, Who::Agent(_)) => {
                return Err(HubError::Forbidden("an agent starts agents under itself or below, not at the top".into()))
            }
            Some(_) => None,
            None => match &who {
                Who::Agent(me) => Some(me.clone()),
                _ => None,
            },
        };
        if !hook {
            self.check_limits(&tree, parent.as_deref(), &req.node)?;
        }

        let name = match &req.name {
            Some(n) => n.clone(),
            None => {
                let used = |n: &str| tree.get(n).is_some() || tree.slots.values().any(|s| s.name.as_deref() == Some(n));
                let hint = name_from(req.name_hint.as_deref().unwrap_or(&req.role));
                // A role's own name stays free, so a message to the role is never taken for one agent.
                let first = if req.name_hint.is_some() && !tree.slots.values().any(|s| s.role == hint) { Some(hint.clone()) } else { None };
                first
                    .into_iter()
                    .chain((1..1000).map(|i| format!("{hint}-{i}")))
                    .find(|n| !used(n))
                    .ok_or_else(|| HubError::Conflict(format!("too many agents called {hint}")))?
            }
        };
        let id = format!("{}.{}.{}.{}", req.role, short_runtime(&req.runtime), req.node, random_id(4));
        let inst: Instance = sqlx::query_as(
            "insert into instances (id, role, runtime, node, parent, ephemeral, spawned_by) values ($1, $2, $3, $4, $5, true, $6)
             returning id, role, runtime, node, created",
        )
        .bind(&id)
        .bind(&req.role)
        .bind(&req.runtime)
        .bind(&req.node)
        .bind(&parent)
        .bind(if hook { None } else { Some(who.label()) })
        .fetch_one(&mut *tx)
        .await?;
        self.may_name(&who, &name)?;
        self.set_name(&mut tx, &tree, &id, &name).await?;
        event(
            &mut tx,
            "roster.added",
            who.label(),
            Some(&id),
            None,
            None,
            None,
            json!({ "role": req.role, "runtime": req.runtime, "node": req.node, "name": name, "parent": parent }),
            DEFAULT_SENSITIVITY,
        )
        .await?;
        let tree = self.load_tree(&mut tx).await?;
        let above = tree.parent(&id).map(str::to_string);
        let mut agent = serde_json::to_value(tree.get(&id)).map_err(|e| HubError::Internal(e.into()))?;
        agent["parent"] = json!(above);
        agent["parent_name"] = json!(above.as_deref().and_then(|p| tree.get(p)).map(|s| s.label()));

        if !req.remote {
            let info = self.open_session(&mut tx, actor, inst, req.client.as_deref(), req.key.as_deref(), &req.facts).await?;
            tx.commit().await?;
            return Ok(json!({ "agent": agent, "session": info, "request": null }));
        }

        let sensitivity = check_sensitivity(req.facts.task_sensitivity.as_deref())?;
        if level(&sensitivity) > level(&clearance) {
            return Err(HubError::Forbidden(format!("{} is cleared up to {clearance}, and the task is {sensitivity}", req.node)));
        }
        let hosts: Vec<(String, Vec<String>)> = sqlx::query_as(&format!(
            "select os_user, accept from agent_hosts where node = $1 and ($2::text is null or os_user = $2)
               and last_seen > now() - interval '{HOST_FRESH}' order by os_user"
        ))
        .bind(&req.node)
        .bind(&req.facts.os_user)
        .fetch_all(&mut *tx)
        .await?;
        if hosts.is_empty() {
            return Err(HubError::Conflict(format!("cb agent serve is not running on {}, so nothing there can start an agent", req.node)));
        }
        let open: Vec<&String> = hosts.iter().filter(|(_, a)| accepts(a, &actor.kind, &actor.id)).map(|(u, _)| u).collect();
        let os_user = match open.as_slice() {
            [one] => (*one).clone(),
            [] => {
                return Err(HubError::Forbidden(format!(
                    "no account on {} accepts agents from {} (agents.accept in its config.local.yaml)",
                    req.node,
                    actor.label()
                )))
            }
            many => {
                let names: Vec<String> = many.iter().map(|u| format!("{}/{u}", req.node)).collect();
                return Err(bad(format!("several accounts on {} accept this; pick one: {}", req.node, names.join(", "))));
            }
        };
        let payload = json!({ "role": req.role, "name": name, "cwd": req.facts.cwd, "runtime": req.runtime, "task": req.facts.task });
        let r = self.insert_request(&mut tx, actor, &who, "spawn", &req.node, &os_user, &id, None, payload, &sensitivity).await?;
        tx.commit().await?;
        Ok(json!({ "agent": agent, "session": null, "request": r }))
    }

    fn check_limits(&self, tree: &Tree, parent: Option<&str>, node: &str) -> HResult<()> {
        let l = &self.agents;
        let parent = parent.or(tree.root.as_deref());
        let depth = parent.map(|p| tree.depth(p)).unwrap_or(0) + 1;
        if depth > l.max_depth {
            return Err(HubError::Conflict(format!(
                "the tree may be {} levels deep (agents.max_depth); this would be level {depth}",
                l.max_depth
            )));
        }
        let started = |s: &&Slot| s.ephemeral && s.spawned_by.is_some();
        if let Some(p) = parent {
            let n = tree.slots.values().filter(started).filter(|s| tree.parent(&s.id) == Some(p)).count();
            if n >= l.max_children {
                let p = tree.get(p).map(|s| s.label()).unwrap_or(p);
                return Err(HubError::Conflict(format!("{p} already has {n} agents under it (agents.max_children)")));
            }
        }
        let n = tree.slots.values().filter(started).filter(|s| s.node == node).count();
        if n >= l.max_live {
            return Err(HubError::Conflict(format!("{node} already has {n} started agents (agents.max_live)")));
        }
        Ok(())
    }

    // ---- changing ----

    /// Moves, renames, or sets the current task.
    pub async fn change_agent(&self, actor: &Actor, name: &str, c: Change) -> HResult<Value> {
        let who = self.who(actor, c.session.as_deref()).await?;
        let mut tx = self.pool.begin().await?;
        if c.parent.is_some() || c.name.is_some() {
            lock(&mut tx).await?;
        }
        let tree = self.load_tree(&mut tx).await?;
        let id = tree.resolve(name)?.id.clone();
        let own = who == Who::Agent(id.clone());
        if !own || c.parent.is_some() {
            who.need(&tree, &id)?;
        }
        if let Some(p) = &c.parent {
            let p = if is_top(p) { None } else { Some(tree.resolve(p)?.id.clone()) };
            match (&who, &p) {
                (Who::User(_), _) => {}
                (Who::Agent(me), Some(p)) if p == me => {}
                (_, Some(p)) => who.need(&tree, p)?,
                (Who::Agent(_), None) => return Err(HubError::Forbidden("an agent cannot move agents out from under itself".into())),
                (Who::Node(_), None) => {}
            }
            tree.check_move(&id, p.as_deref())?;
            let base = p.as_deref().or(tree.root.as_deref()).map(|p| tree.depth(p)).unwrap_or(0);
            let height = tree.descendants(&id).iter().map(|d| tree.depth(d)).max().unwrap_or(tree.depth(&id)) - tree.depth(&id) + 1;
            if base + height > self.agents.max_depth {
                return Err(HubError::Conflict(format!("that would make the tree {} levels deep (agents.max_depth)", base + height)));
            }
            sqlx::query("update instances set parent = $2 where id = $1").bind(&id).bind(&p).execute(&mut *tx).await?;
            event(&mut tx, "roster.moved", who.label(), Some(&id), None, None, None, json!({ "parent": p }), DEFAULT_SENSITIVITY).await?;
        }
        if let Some(n) = &c.name {
            self.may_name(&who, n)?;
            self.set_name(&mut tx, &tree, &id, n).await?;
            event(&mut tx, "roster.renamed", who.label(), Some(&id), None, None, None, json!({ "name": n }), DEFAULT_SENSITIVITY).await?;
        }
        if let Some(t) = &c.task {
            let facts = Facts { task: Some(t.clone()), task_sensitivity: c.sensitivity.clone(), ..Default::default() };
            facts.check()?;
            let n = sqlx::query("update sessions set task = nullif($2, ''), task_sensitivity = $3 where instance = $1 and ended is null")
                .bind(&id)
                .bind(t.trim())
                .bind(check_sensitivity(c.sensitivity.as_deref())?)
                .execute(&mut *tx)
                .await?;
            if n.rows_affected() == 0 {
                return Err(HubError::Conflict(format!("{id} has no live session")));
            }
        }
        tx.commit().await?;
        self.agent(actor, &id).await
    }

    // ---- control ----

    /// Checks who asks, then says for each agent what the caller does itself (`local`), what was
    /// asked of another account (`request`), or what the hub already did (`ended`).
    pub async fn control(&self, actor: &Actor, name: &str, c: Control) -> HResult<Value> {
        if !["kill", "read", "interrupt"].contains(&c.action.as_str()) {
            return Err(bad(format!("action {:?} must be kill, read or interrupt", c.action)));
        }
        let kill = c.action == "kill";
        self.sweep().await?;
        let who = self.who(actor, c.session.as_deref()).await?;
        let mut tx = self.pool.begin().await?;
        let tree = self.load_tree(&mut tx).await?;
        let id = tree.resolve(name)?.id.clone();
        who.need(&tree, &id)?;
        let mut ids: Vec<String> = Vec::new();
        if c.tree && kill {
            ids.extend(tree.descendants(&id).into_iter().map(str::to_string));
        }
        ids.push(id);
        let mut out = Vec::new();
        for id in ids {
            let slot = tree.get(&id).expect("listed");
            let row: Option<SessionFacts> = sqlx::query_as(
                "select id, kind, terminal, os_user, coalesce(task_sensitivity, 'private') as task_sensitivity, task is not null as has_task
                 from sessions where instance = $1 and ended is null",
            )
            .bind(&id)
            .fetch_optional(&mut *tx)
            .await?;
            let mut t = json!({ "id": id, "name": slot.label(), "node": slot.node });
            let Some(s) = row else {
                if kill && slot.ephemeral {
                    retire(&mut tx, who.label(), &id).await?;
                }
                t["action"] = json!("offline");
                out.push(t);
                continue;
            };
            t["session"] = json!(s.id);
            t["terminal"] = json!(s.terminal);
            if c.action == "read" && s.has_task && !actor.may_read(&s.task_sensitivity) {
                return Err(HubError::Forbidden(format!("{} works on something above your clearance", slot.label())));
            }
            let reachable = s.os_user.is_some() && (s.terminal.is_some() || (kill && s.kind == "hook"));
            if !reachable {
                if !kill {
                    return Err(HubError::Conflict(format!(
                        "{} does not run in a herdr terminal, so it cannot be {}",
                        slot.label(),
                        if c.action == "read" { "read" } else { "interrupted" }
                    )));
                }
                // A runner stops its agent when the session is gone; for others there is nothing to stop.
                end_killed(&mut tx, who.label(), &s.id).await?;
                t["action"] = json!("ended");
                t["kind"] = json!(s.kind);
                out.push(t);
                continue;
            }
            if c.node.as_deref() == Some(slot.node.as_str()) && c.os_user.is_some() && c.os_user == s.os_user {
                t["action"] = json!("local");
                out.push(t);
                continue;
            }
            let os_user = s.os_user.clone().unwrap_or_default();
            let host: Option<(Vec<String>,)> = sqlx::query_as(&format!(
                "select accept from agent_hosts where node = $1 and os_user = $2 and last_seen > now() - interval '{HOST_FRESH}'"
            ))
            .bind(&slot.node)
            .bind(&os_user)
            .fetch_optional(&mut *tx)
            .await?;
            let refused = match &host {
                None => Some(format!("cb agent serve is not running for {os_user} on {}", slot.node)),
                Some((a,)) if !accepts(a, &actor.kind, &actor.id) => {
                    Some(format!("{os_user} on {} does not accept requests from {} (agents.accept)", slot.node, actor.label()))
                }
                _ => None,
            };
            match refused {
                Some(why) => {
                    t["action"] = json!("refused");
                    t["error"] = json!(why);
                }
                None => {
                    let payload = if c.action == "read" { json!({ "lines": c.lines.unwrap_or(0).min(5000) }) } else { json!({}) };
                    let sens = higher(&s.task_sensitivity, DEFAULT_SENSITIVITY).to_string();
                    let r = self
                        .insert_request(&mut tx, actor, &who, &c.action, &slot.node, &os_user, &id, Some(&s.id), payload, &sens)
                        .await?;
                    t["action"] = json!("request");
                    t["request"] = json!(r);
                }
            }
            out.push(t);
        }
        tx.commit().await?;
        Ok(json!({ "targets": out }))
    }

    /// After a caller stopped an agent on its own machine: ends its session.
    pub async fn killed(&self, actor: &Actor, name: &str, session: Option<&str>) -> HResult<Value> {
        let who = self.who(actor, session).await?;
        let mut tx = self.pool.begin().await?;
        let tree = self.load_tree(&mut tx).await?;
        let id = tree.resolve(name)?.id.clone();
        who.need(&tree, &id)?;
        let live: Option<(String,)> =
            sqlx::query_as("select id from sessions where instance = $1 and ended is null").bind(&id).fetch_optional(&mut *tx).await?;
        if let Some((sid,)) = &live {
            end_killed(&mut tx, who.label(), sid).await?;
        }
        tx.commit().await?;
        Ok(json!({ "id": id, "session": live.map(|l| l.0) }))
    }

    // ---- requests ----

    #[allow(clippy::too_many_arguments)]
    async fn insert_request(
        &self,
        tx: &mut Transaction<'_, Postgres>,
        actor: &Actor,
        who: &Who,
        kind: &str,
        node: &str,
        os_user: &str,
        instance: &str,
        session: Option<&str>,
        payload: Value,
        sensitivity: &str,
    ) -> HResult<String> {
        let id = format!("r-{}", random_id(12));
        let slot = match who {
            Who::Agent(s) => Some(s.as_str()),
            _ => None,
        };
        sqlx::query(
            "insert into agent_requests (id, kind, node, os_user, from_kind, from_id, from_token, from_slot, instance, session, payload, sensitivity)
             values ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, $12)",
        )
        .bind(&id)
        .bind(kind)
        .bind(node)
        .bind(os_user)
        .bind(&actor.kind)
        .bind(&actor.id)
        .bind(actor.token)
        .bind(slot)
        .bind(instance)
        .bind(session)
        .bind(payload)
        .bind(sensitivity)
        .execute(&mut **tx)
        .await?;
        // The event says that something was asked, never the task.
        let data = json!({ "request": id, "action": kind, "node": node, "os_user": os_user });
        event(tx, "agent.requested", who.label(), Some(instance), None, None, None, data, DEFAULT_SENSITIVITY).await?;
        Ok(id)
    }

    fn may_host(actor: &Actor, node: &str) -> HResult<()> {
        if actor.admin || (actor.kind == "node" && actor.id == node) {
            Ok(())
        } else {
            Err(HubError::Forbidden(format!("only node {node}'s own token or an admin's may act for its accounts")))
        }
    }

    /// An account's service checks in: what it accepts, then what waits for it.
    pub async fn host(&self, actor: &Actor, h: HostReport) -> HResult<Value> {
        Self::may_host(actor, &h.node)?;
        self.sweep().await?;
        sqlx::query(
            "insert into agent_hosts (node, os_user, accept, runtimes, herdr) values ($1, $2, $3, $4, $5)
             on conflict (node, os_user) do update set accept = excluded.accept, runtimes = excluded.runtimes, herdr = excluded.herdr, last_seen = now()",
        )
        .bind(&h.node)
        .bind(&h.os_user)
        .bind(&h.accept)
        .bind(&h.runtimes)
        .bind(h.herdr)
        .execute(&self.pool)
        .await
        .map_err(|e| match &e {
            sqlx::Error::Database(d) if d.is_foreign_key_violation() => HubError::NotFound(format!("no node {}", h.node)),
            _ => e.into(),
        })?;
        let requests: Vec<(String,)> = sqlx::query_as(
            "select id from agent_requests where node = $1 and os_user = $2 and status = 'pending' and sensitivity = any($3) order by created",
        )
        .bind(&h.node)
        .bind(&h.os_user)
        .bind(actor.readable())
        .fetch_all(&self.pool)
        .await?;
        let live: Vec<(String,)> = sqlx::query_as(
            "select s.id from sessions s join instances i on i.id = s.instance
             where s.ended is null and i.node = $1 and s.os_user = $2 and s.terminal is not null",
        )
        .bind(&h.node)
        .bind(&h.os_user)
        .fetch_all(&self.pool)
        .await?;
        let mut waiting = serde_json::Map::new();
        for (sid,) in live {
            if let Ok(s) = self.session(actor, &sid).await {
                let n = self.unread(actor, &s).await?;
                let (typing,): (i64,) = sqlx::query_as("select count(*) from messages where delivery = 'typing' and delivery_session = $1")
                    .bind(&sid)
                    .fetch_one(&self.pool)
                    .await?;
                if n + typing > 0 {
                    waiting.insert(sid, json!(n + typing));
                }
            }
        }
        Ok(json!({ "requests": requests.into_iter().map(|r| r.0).collect::<Vec<_>>(), "messages": waiting }))
    }

    async fn load_request(&self, tx: &mut Transaction<'_, Postgres>, id: &str) -> HResult<Request> {
        sqlx::query_as(&format!("select {REQUEST_COLS} from agent_requests where id = $1 for update"))
            .bind(id)
            .fetch_optional(&mut **tx)
            .await?
            .ok_or_else(|| HubError::NotFound(format!("no request {id}")))
    }

    /// Takes a waiting request, once: a request is never carried out twice.
    pub async fn claim_request(&self, actor: &Actor, id: &str) -> HResult<Request> {
        let mut tx = self.pool.begin().await?;
        let mut r = self.load_request(&mut tx, id).await?;
        Self::may_host(actor, &r.node)?;
        if !actor.may_read(&r.sensitivity) {
            return Err(HubError::NotFound(format!("no request {id}")));
        }
        if r.status != "pending" {
            return Err(HubError::Conflict(format!("request {id} is {}", r.status)));
        }
        sqlx::query("update agent_requests set status = 'running', updated = now() where id = $1").bind(id).execute(&mut *tx).await?;
        r.status = "running".into();
        tx.commit().await?;
        Ok(r)
    }

    /// The service accepted a spawn: its session, owned by the service's own token.
    pub async fn start_request(&self, actor: &Actor, id: &str, cwd: Option<String>) -> HResult<Value> {
        let mut tx = self.pool.begin().await?;
        let r = self.load_request(&mut tx, id).await?;
        Self::may_host(actor, &r.node)?;
        if r.kind != "spawn" || r.status != "running" {
            return Err(HubError::Conflict(format!("request {id} is a {} and {}", r.kind, r.status)));
        }
        let inst: Instance = sqlx::query_as("select id, role, runtime, node, created from instances where id = $1 and retired is null")
            .bind(&r.instance)
            .fetch_optional(&mut *tx)
            .await?
            .ok_or_else(|| HubError::Conflict(format!("{} was removed meanwhile", r.instance)))?;
        let facts = Facts {
            kind: Some("herdr".into()),
            os_user: Some(r.os_user.clone()),
            cwd,
            status: Some("working".into()),
            task: r.payload.get("task").and_then(Value::as_str).map(str::to_string),
            task_sensitivity: Some(r.sensitivity.clone()),
            ..Default::default()
        };
        let info = self.open_session(&mut tx, actor, inst, Some("cb agent serve"), None, &facts).await?;
        let tree = self.load_tree(&mut tx).await?;
        let parent = tree.parent(&r.instance).and_then(|p| tree.get(p)).map(|s| s.label().to_string());
        let from = match r.from_slot.as_deref() {
            Some(s) => tree.get(s).map(|s| s.label().to_string()).unwrap_or_else(|| s.to_string()),
            None => format!("{}:{}", r.from_kind, r.from_id),
        };
        tx.commit().await?;
        Ok(json!({ "session": info, "parent_name": parent, "from": from, "from_agent": r.from_slot.is_some() }))
    }

    pub async fn finish_request(&self, actor: &Actor, id: &str, f: Finish) -> HResult<Value> {
        if !["done", "refused", "failed"].contains(&f.status.as_str()) {
            return Err(bad("status must be done, refused or failed"));
        }
        let mut tx = self.pool.begin().await?;
        let r = self.load_request(&mut tx, id).await?;
        Self::may_host(actor, &r.node)?;
        if r.status != "running" {
            return Err(HubError::Conflict(format!("request {id} is {}", r.status)));
        }
        sqlx::query("update agent_requests set status = $2, result = $3, error = $4, updated = now() where id = $1")
            .bind(id)
            .bind(&f.status)
            .bind(&f.result)
            .bind(&f.error)
            .execute(&mut *tx)
            .await?;
        let by = r.from_slot.clone().unwrap_or_else(|| format!("{}:{}", r.from_kind, r.from_id));
        match (r.kind.as_str(), f.status.as_str()) {
            ("kill", "done") => {
                if let Some(sid) = &r.session {
                    end_killed(&mut tx, &by, sid).await?;
                }
            }
            ("spawn", "refused" | "failed") => {
                let live: Option<(String,)> = sqlx::query_as("select id from sessions where instance = $1 and ended is null")
                    .bind(&r.instance)
                    .fetch_optional(&mut *tx)
                    .await?;
                match live {
                    Some((sid,)) => end_killed(&mut tx, &actor.label(), &sid).await?,
                    None => self.retire_if_free(&mut tx, &r.instance).await?,
                }
            }
            _ => {}
        }
        let data = json!({ "request": id, "action": r.kind, "outcome": f.status });
        event(&mut tx, "agent.finished", &actor.label(), Some(&r.instance), None, None, None, data, DEFAULT_SENSITIVITY).await?;
        tx.commit().await?;
        Ok(json!({ "id": id, "status": f.status }))
    }

    /// How a request went, for whoever made it (the same token), or an admin.
    pub async fn request(&self, actor: &Actor, id: &str) -> HResult<Value> {
        self.sweep().await?;
        let r: Option<Request> =
            sqlx::query_as(&format!("select {REQUEST_COLS} from agent_requests where id = $1")).bind(id).fetch_optional(&self.pool).await?;
        match r {
            Some(r) if (actor.admin || r.from_token == Some(actor.token)) && actor.may_read(&r.sensitivity) => ok(r).map(|Json(v)| v),
            _ => Err(HubError::NotFound(format!("no request {id}"))),
        }
    }

    // ---- typing messages in ----

    /// Takes the session's waiting messages for typing into its terminal. They leave the inbox at once.
    pub async fn take_deliveries(&self, actor: &Actor, sid: &str) -> HResult<Vec<Delivery>> {
        let s = self.session(actor, sid).await?;
        let rows: Vec<Message> = sqlx::query_as(&format!(
            "update messages set read_at = now(), read_by = $1, delivery = 'typing', delivery_session = $3
             where id in (select id from messages where {} for update skip locked) returning {MESSAGE_COLS}",
            Self::INBOX_WHERE
        ))
        .bind(&s.instance)
        .bind(&s.role)
        .bind(&s.id)
        .bind(actor.readable())
        .fetch_all(&self.pool)
        .await?;
        self.describe_deliveries(&s.instance, rows).await
    }

    /// Messages taken but never confirmed: left by a service that stopped in between.
    pub async fn open_deliveries(&self, actor: &Actor, sid: &str) -> HResult<Vec<Delivery>> {
        let s = self.session(actor, sid).await?;
        let rows: Vec<Message> = sqlx::query_as(&format!(
            "select {MESSAGE_COLS} from messages where delivery = 'typing' and delivery_session = $1 and sensitivity = any($2)"
        ))
        .bind(&s.id)
        .bind(actor.readable())
        .fetch_all(&self.pool)
        .await?;
        self.describe_deliveries(&s.instance, rows).await
    }

    async fn describe_deliveries(&self, me: &str, mut rows: Vec<Message>) -> HResult<Vec<Delivery>> {
        rows.sort_by_key(|m| m.id);
        let mut tx = self.pool.begin().await?;
        let tree = self.load_tree(&mut tx).await?;
        tx.commit().await?;
        Ok(rows
            .into_iter()
            .map(|m| {
                let relation = if tree.get(&m.sender).is_none() {
                    m.sender.split_once(':').map(|(k, _)| k).unwrap_or("agent, gone now").to_string()
                } else if tree.parent(me) == Some(m.sender.as_str()) {
                    "your parent".into()
                } else if tree.is_below(me, &m.sender) {
                    "above you".into()
                } else if tree.is_below(&m.sender, me) {
                    "below you".into()
                } else {
                    "another agent".into()
                };
                Delivery {
                    from_name: tree.get(&m.sender).map(|s| s.label().to_string()).unwrap_or_else(|| m.sender.clone()),
                    relation,
                    message: m,
                }
            })
            .collect())
    }

    /// Confirms a taken message (`typed`), or puts it back in the inbox (`release`).
    pub async fn settle_delivery(&self, actor: &Actor, sid: &str, id: i64, typed: bool) -> HResult<Value> {
        let s = self.session_any(actor, sid).await?;
        let sql = if typed {
            "update messages set delivery = 'typed' where id = $1 and delivery_session = $2 and delivery = 'typing'"
        } else {
            "update messages set delivery = null, delivery_session = null, read_at = null, read_by = null
             where id = $1 and delivery_session = $2 and delivery = 'typing'"
        };
        let n = sqlx::query(sql).bind(id).bind(&s.id).execute(&self.pool).await?.rows_affected();
        if n == 0 {
            return Err(HubError::Conflict(format!("message {id} is not being typed for session {sid}")));
        }
        Ok(json!({ "message": id, "typed": typed }))
    }
}

#[derive(sqlx::FromRow)]
struct SessionFacts {
    id: String,
    kind: String,
    terminal: Option<String>,
    os_user: Option<String>,
    task_sensitivity: String,
    has_task: bool,
}

/// Ends a session because its agent was killed. Work a runner held fails, since putting it back would
/// start it again; work an interactive agent held goes back to the queue.
async fn end_killed(tx: &mut Transaction<'_, Postgres>, by: &str, sid: &str) -> HResult<()> {
    let row: Option<(String, String)> =
        sqlx::query_as("update sessions set ended = now(), end_reason = 'killed' where id = $1 and ended is null returning instance, kind")
            .bind(sid)
            .fetch_optional(&mut **tx)
            .await?;
    let Some((instance, kind)) = row else { return Ok(()) };
    let mut data = json!({ "killed": true });
    if kind == "runner" {
        let failed: Vec<(String, Option<String>, String)> = sqlx::query_as(
            "update work set status = 'failed', result = $2, updated = now() where session = $1 and status = 'claimed'
             returning id, task, sensitivity",
        )
        .bind(sid)
        .bind(format!("killed by {by}"))
        .fetch_all(&mut **tx)
        .await?;
        for (w, task, sens) in failed {
            let why = json!({ "result": format!("killed by {by}") });
            event(tx, "work.failed", by, Some(&instance), Some(sid), Some(&w), task.as_deref(), why, &sens).await?;
        }
    } else {
        data["requeued"] = json!(requeue(tx, sid).await?);
    }
    event(tx, "session.ended", by, Some(&instance), Some(sid), None, None, data, DEFAULT_SENSITIVITY).await?;
    let (ephemeral,): (bool,) =
        sqlx::query_as("select ephemeral from instances where id = $1").bind(&instance).fetch_one(&mut **tx).await?;
    if ephemeral {
        retire(tx, by, &instance).await?;
    }
    Ok(())
}

// ---- HTTP ----

pub fn router() -> Router<Store> {
    Router::new()
        .route("/v1/agents", get(list).post(create))
        .route("/v1/agents/host", post(host))
        .route("/v1/agents/{id}", get(show).post(change))
        .route("/v1/agents/{id}/control", post(control))
        .route("/v1/agents/{id}/killed", post(killed))
        .route("/v1/agent-requests/{id}", get(request_get))
        .route("/v1/agent-requests/{id}/claim", post(request_claim))
        .route("/v1/agent-requests/{id}/start", post(request_start))
        .route("/v1/agent-requests/{id}/finish", post(request_finish))
        .route("/v1/sessions/{id}/deliveries", get(deliveries_open).post(deliveries_take))
        .route("/v1/sessions/{id}/deliveries/{message}", post(delivery_settle))
}

async fn list(State(s): State<Store>, h: HeaderMap, Query(q): Query<AgentQuery>) -> R {
    let a = auth(&s, &h).await?;
    ok(s.agents(&a, q).await?)
}

async fn create(State(s): State<Store>, h: HeaderMap, Json(b): Json<NewAgent>) -> R {
    let a = auth(&s, &h).await?;
    ok(s.create_agent(&a, b).await?)
}

async fn host(State(s): State<Store>, h: HeaderMap, Json(b): Json<HostReport>) -> R {
    let a = auth(&s, &h).await?;
    ok(s.host(&a, b).await?)
}

async fn show(State(s): State<Store>, h: HeaderMap, Path(id): Path<String>) -> R {
    let a = auth(&s, &h).await?;
    ok(s.agent(&a, &id).await?)
}

async fn change(State(s): State<Store>, h: HeaderMap, Path(id): Path<String>, Json(b): Json<Change>) -> R {
    let a = auth(&s, &h).await?;
    ok(s.change_agent(&a, &id, b).await?)
}

async fn control(State(s): State<Store>, h: HeaderMap, Path(id): Path<String>, Json(b): Json<Control>) -> R {
    let a = auth(&s, &h).await?;
    ok(s.control(&a, &id, b).await?)
}

#[derive(Default, Deserialize)]
struct AsSession {
    session: Option<String>,
}

async fn killed(State(s): State<Store>, h: HeaderMap, Path(id): Path<String>, Json(b): Json<AsSession>) -> R {
    let a = auth(&s, &h).await?;
    ok(s.killed(&a, &id, b.session.as_deref()).await?)
}

async fn request_get(State(s): State<Store>, h: HeaderMap, Path(id): Path<String>) -> R {
    let a = auth(&s, &h).await?;
    ok(s.request(&a, &id).await?)
}

async fn request_claim(State(s): State<Store>, h: HeaderMap, Path(id): Path<String>) -> R {
    let a = auth(&s, &h).await?;
    ok(s.claim_request(&a, &id).await?)
}

#[derive(Default, Deserialize)]
struct StartBody {
    cwd: Option<String>,
}

async fn request_start(State(s): State<Store>, h: HeaderMap, Path(id): Path<String>, Json(b): Json<StartBody>) -> R {
    let a = auth(&s, &h).await?;
    ok(s.start_request(&a, &id, b.cwd).await?)
}

async fn request_finish(State(s): State<Store>, h: HeaderMap, Path(id): Path<String>, Json(b): Json<Finish>) -> R {
    let a = auth(&s, &h).await?;
    ok(s.finish_request(&a, &id, b).await?)
}

async fn deliveries_open(State(s): State<Store>, h: HeaderMap, Path(id): Path<String>) -> R {
    let a = auth(&s, &h).await?;
    ok(s.open_deliveries(&a, &id).await?)
}

async fn deliveries_take(State(s): State<Store>, h: HeaderMap, Path(id): Path<String>) -> R {
    let a = auth(&s, &h).await?;
    ok(s.take_deliveries(&a, &id).await?)
}

#[derive(Deserialize)]
struct Settle {
    typed: bool,
}

async fn delivery_settle(State(s): State<Store>, h: HeaderMap, Path((id, m)): Path<(String, i64)>, Json(b): Json<Settle>) -> R {
    let a = auth(&s, &h).await?;
    ok(s.settle_delivery(&a, &id, m, b.typed).await?)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn slot(id: &str, name: &str, parent: Option<&str>, by: Option<&str>) -> Slot {
        Slot {
            id: id.into(),
            name: Some(name.into()),
            parent: parent.map(str::to_string),
            role: "r".into(),
            runtime: "x".into(),
            node: "box1".into(),
            ephemeral: true,
            spawned_by: by.map(str::to_string),
        }
    }

    fn tree(root: Option<&str>) -> Tree {
        Tree::new(
            vec![
                slot("a.1", "top", None, None),
                slot("b.1", "lead", Some("a.1"), Some("a.1")),
                slot("c.1", "worker", Some("b.1"), Some("b.1")),
                slot("d.1", "loose", None, Some("node:box1")),
                slot("e.1", "loose-kid", Some("d.1"), Some("d.1")),
            ],
            root,
        )
    }

    #[test]
    fn parents_and_the_root() {
        let t = tree(None);
        assert_eq!(t.parent("d.1"), None);
        assert_eq!(t.ancestors("c.1"), ["b.1", "a.1"]);
        assert_eq!(t.descendants("a.1"), ["c.1", "b.1"], "deepest first");
        let t = tree(Some("top"));
        assert_eq!(t.parent("d.1"), Some("a.1"), "without a parent it goes under the root");
        assert_eq!(t.parent("a.1"), None);
        assert_eq!(t.depth("e.1"), 3);
        assert!(tree(Some("nobody")).parent("d.1").is_none(), "an unknown root is no root");
    }

    #[test]
    fn no_circles() {
        let t = tree(Some("top"));
        assert!(t.check_move("b.1", Some("c.1")).is_err());
        assert!(t.check_move("b.1", Some("b.1")).is_err());
        assert!(t.check_move("a.1", Some("d.1")).is_err(), "the root stays");
        assert!(t.check_move("d.1", Some("c.1")).is_ok());
    }

    #[test]
    fn finding_agents() {
        let t = tree(None);
        assert_eq!(t.resolve("lead").unwrap().id, "b.1");
        assert_eq!(t.resolve("c.1").unwrap().id, "c.1");
        assert_eq!(t.resolve("wor").unwrap().id, "c.1");
        assert_eq!(t.resolve("loose").unwrap().id, "d.1", "an exact name beats a prefix");
        assert!(matches!(t.resolve("loo"), Err(HubError::Conflict(_))));
        assert!(matches!(t.resolve("zzz"), Err(HubError::NotFound(_))));
    }

    #[test]
    fn who_controls_whom() {
        let t = tree(Some("top"));
        let lead = Who::Agent("b.1".into());
        assert!(lead.controls(&t, "c.1"));
        assert!(!lead.controls(&t, "b.1") && !lead.controls(&t, "a.1") && !lead.controls(&t, "d.1"));
        assert!(Who::User("user:alex".into()).controls(&t, "a.1"));
        let node = Who::Node("node:box1".into());
        assert!(node.controls(&t, "d.1") && node.controls(&t, "e.1") && !node.controls(&t, "b.1"));
    }

    #[test]
    fn names_and_accept_lists() {
        assert!(valid_name("lead-1") && !valid_name("Lead") && !valid_name("a.b") && !valid_name(&"x".repeat(33)));
        assert_eq!(name_from("My App (old)"), "my-app-old");
        assert_eq!(name_from("..."), "agent");
        assert!(name_from(&"x".repeat(80)).len() <= MAX_NAME - 4);
        let list = vec!["box2".to_string(), "user:alex".to_string()];
        assert!(accepts(&list, "node", "box2") && accepts(&list, "user", "alex"));
        assert!(!accepts(&list, "user", "box2") && !accepts(&list, "node", "alex") && !accepts(&[], "node", "box2"));
    }
}
