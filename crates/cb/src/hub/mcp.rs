//! `cb mcp`: an MCP server on stdin/stdout for agents. Each tool forwards to the hub's HTTP API.
//! While it holds a session it renews the lease in the background, so an idle agent keeps its slot.
//! The same tools are served over HTTP by the hub itself (`POST /mcp`, see `mcp_http`), through
//! [`handle`].

use super::client::{self, Client, SavedSession};
use crate::config::Config;
use anyhow::Result;
use serde_json::{json, Value};
use std::io::{BufRead, Write};
use std::sync::{Arc, Mutex};

pub const PROTOCOL: &str = "2025-06-18";

fn tools() -> Value {
    let obj = |props: Value, required: &[&str]| json!({ "type": "object", "properties": props, "required": required });
    let none = obj(json!({}), &[]);
    let agent = json!({ "type": "string", "description": "a name, a slot id, or the unambiguous start of one" });
    json!([
        { "name": "whoami", "description": "Who this token belongs to and the current session.", "inputSchema": none },
        { "name": "roster", "description": "List the roster: every slot, its role, node and who holds it.", "inputSchema": none },
        { "name": "join", "description": "Start a session by taking a free slot of a role (or one exact slot). Needed before claiming work or reading the inbox.",
          "inputSchema": obj(json!({
              "role": { "type": "string", "description": "e.g. builder" },
              "instance": { "type": "string", "description": "an exact slot id instead of a role" },
              "runtime": { "type": "string", "description": "default claude-code" },
              "node": { "type": "string", "description": "default: this machine's node" },
              "new": { "type": "boolean", "description": "add a slot when none is free" } }), &[]) },
        { "name": "leave", "description": "End the session; held work goes back to the queue.", "inputSchema": none },
        { "name": "work_list", "description": "List work. status: open (default), all, queued, claimed, done, failed, cancelled.",
          "inputSchema": obj(json!({ "status": { "type": "string" }, "role": { "type": "string" }, "mine": { "type": "boolean" } }), &[]) },
        { "name": "work_add", "description": "Queue work for a role or one slot.",
          "inputSchema": obj(json!({
              "title": { "type": "string" }, "role": { "type": "string" }, "instance": { "type": "string" },
              "id": { "type": "string", "description": "e.g. a ticket id such as base-23" },
              "kind": { "type": "string", "enum": ["ticket", "task", "side-quest", "run"] },
              "project": { "type": "string" }, "task": { "type": "string" }, "priority": { "type": "integer" } }), &["title"]) },
        { "name": "work_next", "description": "Claim the best waiting work for this session's slot and role.", "inputSchema": none },
        { "name": "work_claim", "description": "Claim one piece of work by id.", "inputSchema": obj(json!({ "id": { "type": "string" } }), &["id"]) },
        { "name": "work_finish", "description": "Finish held work: done, failed, or release (back to the queue).",
          "inputSchema": obj(json!({ "id": { "type": "string" }, "outcome": { "type": "string", "enum": ["done", "failed", "release"] }, "result": { "type": "string" } }), &["id", "outcome"]) },
        { "name": "log", "description": "Record what happened as an event (defaults to the work this session holds).",
          "inputSchema": obj(json!({ "text": { "type": "string" }, "kind": { "type": "string", "description": "log (default) or e.g. log.decision" }, "work": { "type": "string" }, "task": { "type": "string" }, "data": { "type": "object" } }), &["text"]) },
        { "name": "msg_send", "description": "Message a slot (instance:<id>), any live instance of a role (role:<role>), a task (task:<id>, posted to its chat thread too) or a chat place (chat:<adapter>.<place>). To answer a message that has reply_to, send to its reply_to.",
          "inputSchema": obj(json!({ "to": { "type": "string" }, "body": { "type": "string" }, "work": { "type": "string" },
                                     "task": { "type": "string", "description": "The task the message is about." },
                                     "reply_to": { "type": "string", "description": "Where answers should go." } }), &["to", "body"]) },
        { "name": "msg_get", "description": "One message by id (e.g. from a message.sent event), without marking it read.",
          "inputSchema": obj(json!({ "id": { "type": "integer" } }), &["id"]) },
        { "name": "inbox", "description": "Read waiting messages for this session's slot, role and held work. A message from a person in chat has author and reply_to: answer by sending to its reply_to.",
          "inputSchema": obj(json!({ "peek": { "type": "boolean", "description": "look without marking read" } }), &[]) },
        { "name": "events", "description": "Recent events. kind: e.g. log or work.* for a family.",
          "inputSchema": obj(json!({ "kind": { "type": "string" }, "work": { "type": "string" }, "task": { "type": "string" }, "since": { "type": "integer" }, "limit": { "type": "integer" } }), &[]) },
        { "name": "events_wait", "description": "Wait for events instead of polling: returns at once with any stored events after `after`, otherwise as soon as a new matching event arrives, or empty after `timeout` seconds (default 60, at most 300). Pass the returned `last` as `after` next time.",
          "inputSchema": obj(json!({ "after": { "type": "integer" }, "kind": { "type": "string" }, "work": { "type": "string" }, "task": { "type": "string" }, "timeout": { "type": "integer" } }), &[]) },
        { "name": "task_log", "description": "Render a task's log.md from its events (markdown). The hub never writes into a base; `cb task log <task> --write` does.",
          "inputSchema": obj(json!({ "task": { "type": "string" }, "sensitivity": { "type": "string", "description": "the task's sensitivity (default personal)" } }), &["task"]) },
        { "name": "agent_tree", "description": "Every live agent on every machine: who it reports to (parent), role, node, status and task.",
          "inputSchema": obj(json!({ "all": { "type": "boolean", "description": "free slots too" } }), &[]) },
        { "name": "agent_spawn", "description": "Start an agent in a terminal and give it a task. It reports to you (or to `parent`) with a message.",
          "inputSchema": obj(json!({
              "role": { "type": "string", "description": "e.g. builder" }, "task": { "type": "string" },
              "name": { "type": "string", "description": "default: the role and a number" },
              "cwd": { "type": "string", "description": "the folder it works in" },
              "runtime": { "type": "string", "description": "claude-code, codex, ..." },
              "parent": { "type": "string", "description": "an agent below you, instead of you" },
              "on": { "type": "string", "description": "another machine: <node> or <node>/<account>, if it allows that" },
              "sensitivity": { "type": "string", "enum": ["open", "personal", "private"] } }), &["role", "task"]) },
        { "name": "agent_send", "description": "Write to an agent by name; typed into its terminal when it runs in one, marked as coming from you.",
          "inputSchema": obj(json!({ "agent": agent, "text": { "type": "string" }, "sensitivity": { "type": "string" } }), &["agent", "text"]) },
        { "name": "agent_read", "description": "What is on the screen of an agent below you.",
          "inputSchema": obj(json!({ "agent": agent, "lines": { "type": "integer", "description": "lines of history above the screen, too (default 0)" } }), &["agent"]) },
        { "name": "agent_wait", "description": "Wait until an agent stops working (idle, blocked, error) or is gone. `waited` says how it ended: stopped, gone or timeout.",
          "inputSchema": obj(json!({ "agent": agent, "gone": { "type": "boolean", "description": "wait until it is gone" }, "timeout": { "type": "integer", "description": "seconds, default 60, at most 300" } }), &["agent"]) },
        { "name": "agent_interrupt", "description": "Interrupt the current turn of an agent below you.", "inputSchema": obj(json!({ "agent": agent }), &["agent"]) },
        { "name": "agent_show", "description": "One agent: its place in the tree, session, terminal, folder, status and task.", "inputSchema": obj(json!({ "agent": agent }), &["agent"]) },
        { "name": "agent_kill", "description": "Stop an agent below you; with tree, everything below it too.",
          "inputSchema": obj(json!({ "agent": agent, "tree": { "type": "boolean" } }), &["agent"]) },
        { "name": "agent_mv", "description": "Put an agent below you under another parent: you, or an agent below you.",
          "inputSchema": obj(json!({ "agent": agent, "parent": { "type": "string" } }), &["agent", "parent"]) },
        { "name": "agent_rename", "description": "Give yourself or an agent below you another name.",
          "inputSchema": obj(json!({ "agent": agent, "name": { "type": "string" } }), &["agent", "name"]) },
        { "name": "agent_task", "description": "Say what you are working on, for the tree.",
          "inputSchema": obj(json!({ "text": { "type": "string" }, "sensitivity": { "type": "string" } }), &["text"]) }
    ])
}

pub struct State {
    pub cfg: Config,
    pub client: Client,
    /// The hub session this server started (join), if any.
    pub session: Arc<Mutex<Option<String>>>,
    /// Whether to use the folder's saved session (`cb join`'s file, CB_SESSION) and save one on join:
    /// true for `cb mcp` on a machine; false for the hub's own HTTP endpoint.
    pub files: bool,
    /// The node `join` uses when none is given.
    pub default_node: Option<String>,
}

impl State {
    fn sid(&self) -> Result<String> {
        if let Some(s) = self.session.lock().unwrap().clone() {
            return Ok(s);
        }
        if !self.files {
            anyhow::bail!("no session: call join first");
        }
        client::need_session(&self.cfg)
    }

    fn saved(&self) -> Option<String> {
        if self.files {
            client::current_session(&self.cfg)
        } else {
            None
        }
    }

    /// The agent_* tools: the same operations as `cb agent`.
    fn agent_call(&self, name: &str, a: &Value) -> Result<Value> {
        use crate::agents::ops::{Ctx, Spawn};
        let ctx = Ctx::new(&self.cfg, &self.client, self.sid().ok(), self.files);
        let opt = |k: &str| a.get(k).and_then(Value::as_str).map(str::to_string);
        let need = |k: &str| opt(k).ok_or_else(|| anyhow::anyhow!("{name} needs `{k}`"));
        let yes = |k: &str| a.get(k).and_then(Value::as_bool).unwrap_or(false);
        let control = |action: &str, tree: bool| -> Result<Value> {
            let lines = a.get("lines").and_then(Value::as_u64).unwrap_or(0).min(5000) as u32;
            let out = ctx.control(&need("agent")?, action, tree, lines)?;
            match out.as_slice() {
                [one] if one.get("error").is_some() => anyhow::bail!("{}", one["error"].as_str().unwrap_or_default()),
                _ => Ok(json!(out)),
            }
        };
        match name {
            "agent_tree" => ctx.list(yes("all")),
            "agent_spawn" => ctx.spawn(Spawn {
                role: need("role")?,
                task: need("task")?,
                name: opt("name"),
                cwd: opt("cwd"),
                runtime: opt("runtime"),
                parent: opt("parent"),
                on: opt("on"),
                sensitivity: opt("sensitivity"),
            }),
            "agent_send" => ctx.send(&need("agent")?, &need("text")?, opt("sensitivity").as_deref()),
            "agent_read" => control("read", false),
            "agent_interrupt" => control("interrupt", false),
            "agent_kill" => control("kill", yes("tree")),
            "agent_wait" => {
                let secs = a.get("timeout").and_then(Value::as_u64).unwrap_or(60).clamp(1, 300);
                ctx.wait(&need("agent")?, yes("gone"), std::time::Duration::from_secs(secs))
            }
            "agent_show" => ctx.show(&need("agent")?),
            "agent_mv" => ctx.change(&need("agent")?, json!({ "parent": need("parent")? })),
            "agent_rename" => ctx.change(&need("agent")?, json!({ "name": need("name")? })),
            "agent_task" => {
                let me = ctx.me()?;
                ctx.change(me["id"].as_str().unwrap_or_default(), json!({ "task": need("text")?, "sensitivity": opt("sensitivity") }))
            }
            other => anyhow::bail!("unknown tool {other}"),
        }
    }

    fn call(&self, name: &str, a: &Value) -> Result<Value> {
        if name.starts_with("agent_") {
            return self.agent_call(name, a);
        }
        let c = &self.client;
        let str_arg = |k: &str| a.get(k).and_then(Value::as_str).map(str::to_string);
        Ok(match name {
            "whoami" => {
                json!({ "actor": c.get("/v1/whoami", &[])?, "session": self.session.lock().unwrap().clone().or_else(|| self.saved()) })
            }
            "roster" => c.get("/v1/roster", &[])?,
            "join" => {
                let node = str_arg("node").or_else(|| self.default_node.clone());
                let v = c.post(
                    "/v1/sessions",
                    &json!({
                        "role": str_arg("role"), "instance": str_arg("instance"),
                        "runtime": str_arg("runtime").unwrap_or_else(|| "claude-code".into()), "node": node,
                        "client": format!("cb {} mcp", env!("CARGO_PKG_VERSION")),
                        "create": a.get("new").and_then(Value::as_bool).unwrap_or(false),
                    }),
                )?;
                let sid = v["session"].as_str().unwrap_or_default().to_string();
                *self.session.lock().unwrap() = Some(sid.clone());
                let mine = if self.files { crate::agents::local::here(&c.url) } else { None };
                if mine.as_ref().is_some_and(|r| r.kind == "hook") {
                    let saved = SavedSession {
                        session: sid,
                        instance: v["instance"].as_str().unwrap_or_default().into(),
                        role: v["role"].as_str().unwrap_or_default().into(),
                        hub: c.url.clone(),
                    };
                    crate::agents::local::joined(c, mine, &saved, "");
                } else if self.files && self.cfg.has_base() && client::load_session(&self.cfg).is_none() {
                    let saved = SavedSession {
                        session: sid,
                        instance: v["instance"].as_str().unwrap_or_default().into(),
                        role: v["role"].as_str().unwrap_or_default().into(),
                        hub: c.url.clone(),
                    };
                    let _ = client::save_session(&self.cfg, &saved);
                }
                v
            }
            "leave" => {
                let sid = self.sid()?;
                let v = c.delete(&format!("/v1/sessions/{sid}"))?;
                *self.session.lock().unwrap() = None;
                if self.files && client::load_session(&self.cfg).is_some_and(|s| s.session == sid) {
                    client::forget_session(&self.cfg);
                }
                if self.files {
                    crate::agents::local::left(&c.url, &sid);
                }
                v
            }
            "work_list" => {
                let mut q = Vec::new();
                for k in ["status", "role"] {
                    if let Some(v) = str_arg(k) {
                        q.push((k, v));
                    }
                }
                if a.get("mine").and_then(Value::as_bool) == Some(true) {
                    q.push(("session", self.sid()?));
                }
                c.get("/v1/work", &q)?
            }
            "work_add" => {
                let mut body = a.clone();
                // Whoever queues it is the parent of the agent a runner starts for it.
                body["session"] = json!(self.sid().ok());
                c.post("/v1/work", &body)?
            }
            "work_next" => c.post("/v1/work/next", &json!({ "session": self.sid()? }))?,
            "work_claim" => c.post(&format!("/v1/work/{}/claim", str_arg("id").unwrap_or_default()), &json!({ "session": self.sid()? }))?,
            "work_finish" => c.post(
                &format!("/v1/work/{}/finish", str_arg("id").unwrap_or_default()),
                &json!({ "session": self.sid()?, "outcome": str_arg("outcome"), "result": str_arg("result") }),
            )?,
            "log" => c.post(
                "/v1/events",
                &json!({ "kind": str_arg("kind"), "text": str_arg("text"), "work": str_arg("work"), "task": str_arg("task"),
                         "data": a.get("data"), "session": self.sid().ok() }),
            )?,
            "msg_send" => c.post(
                "/v1/messages",
                &json!({ "to": str_arg("to"), "body": str_arg("body"), "work": str_arg("work"), "task": str_arg("task"),
                         "reply_to": str_arg("reply_to"), "session": self.sid().ok() }),
            )?,
            "msg_get" => c.get(&format!("/v1/messages/{}", a.get("id").and_then(Value::as_i64).unwrap_or(0)), &[])?,
            "inbox" => {
                let mut q = vec![("session", self.sid()?)];
                if a.get("peek").and_then(Value::as_bool) == Some(true) {
                    q.push(("peek", "true".into()));
                }
                c.get("/v1/inbox", &q)?
            }
            "events" => {
                let mut q = Vec::new();
                for k in ["kind", "work", "task"] {
                    if let Some(v) = str_arg(k) {
                        q.push((k, v));
                    }
                }
                for k in ["since", "limit"] {
                    if let Some(v) = a.get(k).and_then(Value::as_i64) {
                        q.push((k, v.to_string()));
                    }
                }
                c.get("/v1/events", &q)?
            }
            "events_wait" => {
                let filter = client::StreamFilter { kind: str_arg("kind"), work: str_arg("work"), task: str_arg("task") };
                let after = a.get("after").and_then(Value::as_i64);
                let secs = a.get("timeout").and_then(Value::as_u64).unwrap_or(60).clamp(1, 300);
                wait_events(c, after, &filter, std::time::Duration::from_secs(secs))?
            }
            "task_log" => {
                let mut q = vec![("format", "json".to_string())];
                if let Some(sn) = str_arg("sensitivity") {
                    q.push(("sensitivity", sn));
                }
                c.get(&format!("/v1/tasks/{}/log", str_arg("task").unwrap_or_default()), &q)?
            }
            other => anyhow::bail!("unknown tool {other}"),
        })
    }
}

/// Stored events after `after` if there are any, else the first new one, else nothing by the timeout.
fn wait_events(c: &Client, after: Option<i64>, filter: &client::StreamFilter, timeout: std::time::Duration) -> Result<Value> {
    const MAX: usize = 200;
    // Without `after`, wait from now; returning `last` lets the next call miss nothing.
    let after = match after {
        Some(a) => a,
        None => c.newest_event()?,
    };
    let deadline = std::time::Instant::now() + timeout;
    let mut got: Vec<Value> = Vec::new();
    let mut caught_up = false;
    let r = c.stream_events(Some(after), filter, Some(deadline), |item| {
        Ok(match item {
            client::StreamItem::Event(e) => {
                got.push(e);
                if caught_up || got.len() >= MAX {
                    client::Flow::Stop
                } else {
                    client::Flow::Continue
                }
            }
            client::StreamItem::CaughtUp => {
                caught_up = true;
                if got.is_empty() {
                    client::Flow::Continue
                } else {
                    client::Flow::Stop
                }
            }
        })
    });
    let last = match r {
        Ok(end) => end.last.unwrap_or(after),
        // A hub that cannot stream: one poll instead.
        Err(e) if client::status_of(&e) == Some(404) => {
            let mut q: Vec<(&str, String)> = vec![("limit", MAX.to_string())];
            for (k, v) in [("kind", &filter.kind), ("work", &filter.work), ("task", &filter.task)] {
                if let Some(v) = v {
                    q.push((k, v.clone()));
                }
            }
            q.push(("since", after.to_string()));
            got = c.get("/v1/events", &q)?.as_array().cloned().unwrap_or_default();
            after
        }
        Err(e) => return Err(e),
    };
    let last = got.last().and_then(|e| e.get("id")).and_then(Value::as_i64).unwrap_or(last);
    Ok(json!({ "events": got, "last": last, "timed_out": got.is_empty() }))
}

fn ok_reply(id: &Value, result: Value) -> Value {
    json!({ "jsonrpc": "2.0", "id": id, "result": result })
}

pub fn error_reply(id: &Value, code: i64, message: &str) -> Value {
    json!({ "jsonrpc": "2.0", "id": id, "error": { "code": code, "message": message } })
}

/// Answers one JSON-RPC message; None for a notification, which gets no answer.
pub fn handle(state: &State, msg: &Value) -> Option<Value> {
    let id = msg.get("id").cloned()?; // a notification, e.g. notifications/initialized
    let method = msg.get("method").and_then(Value::as_str).unwrap_or("");
    Some(match method {
        "initialize" => {
            let asked = msg.pointer("/params/protocolVersion").and_then(Value::as_str).unwrap_or(PROTOCOL).to_string();
            ok_reply(
                &id,
                json!({
                    "protocolVersion": asked,
                    "capabilities": { "tools": {} },
                    "serverInfo": { "name": "cloudbase", "version": env!("CARGO_PKG_VERSION") },
                    "instructions": "Cloudbase hub: join a slot for your role, claim work with work_next, log progress, finish it, and check your inbox.",
                }),
            )
        }
        "ping" => ok_reply(&id, json!({})),
        "tools/list" => ok_reply(&id, json!({ "tools": tools() })),
        "tools/call" => {
            let name = msg.pointer("/params/name").and_then(Value::as_str).unwrap_or("");
            let args = msg.pointer("/params/arguments").cloned().unwrap_or_else(|| json!({}));
            let (text, is_error) = match state.call(name, &args) {
                Ok(v) => (serde_json::to_string_pretty(&v).unwrap_or_default(), false),
                Err(e) => (format!("{e:#}"), true),
            };
            ok_reply(&id, json!({ "content": [{ "type": "text", "text": text }], "isError": is_error }))
        }
        other => error_reply(&id, -32601, &format!("method not found: {other}")),
    })
}

fn write_line(out: &mut impl Write, v: &Value) -> Result<()> {
    writeln!(out, "{v}")?;
    out.flush()?;
    Ok(())
}

pub fn run(cfg: Config) -> Result<()> {
    let client = Client::from_config(&cfg)?;
    let heartbeat = super::parse_duration(&cfg.get_str("work.heartbeat").unwrap_or_else(|| "2m".into()))?;
    let default_node = cfg.get_str("node");
    let state = State { client, cfg, session: Arc::new(Mutex::new(None)), files: true, default_node };

    // Keep the lease of a session this server started alive.
    {
        let session = state.session.clone();
        let hb = Client::from_config(&state.cfg)?;
        let every = std::time::Duration::from_secs(heartbeat.num_seconds().max(5) as u64);
        std::thread::spawn(move || loop {
            std::thread::sleep(every);
            let sid = session.lock().unwrap().clone();
            if let Some(sid) = sid {
                if let Err(e) = hb.post(&format!("/v1/sessions/{sid}/heartbeat"), &json!({})) {
                    eprintln!("cb mcp: heartbeat failed: {e:#}");
                    if client::status_of(&e) == Some(410) {
                        *session.lock().unwrap() = None;
                    }
                }
            }
        });
    }

    let stdin = std::io::stdin();
    let mut out = std::io::stdout().lock();
    for line in stdin.lock().lines() {
        let line = line?;
        if line.trim().is_empty() {
            continue;
        }
        let msg: Value = match serde_json::from_str(&line) {
            Ok(v) => v,
            Err(e) => {
                write_line(&mut out, &error_reply(&Value::Null, -32700, &format!("parse error: {e}")))?;
                continue;
            }
        };
        if let Some(answer) = handle(&state, &msg) {
            write_line(&mut out, &answer)?;
        }
    }
    // stdin closed: end a session this server started, so its slot frees at once.
    if let Some(sid) = state.session.lock().unwrap().clone() {
        let _ = state.client.delete(&format!("/v1/sessions/{sid}"));
        if client::load_session(&state.cfg).is_some_and(|s| s.session == sid) {
            client::forget_session(&state.cfg);
        }
    }
    Ok(())
}
