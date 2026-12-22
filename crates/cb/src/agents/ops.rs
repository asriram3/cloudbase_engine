//! Every `cb agent` operation once, for the commands and the MCP tools. The hub decides who may do
//! what; what runs in this account is then done here, and the rest is asked of the account it runs in.

use super::herdr::Hc;
use super::local::{self, Record};
use super::{deliver, spawn, Settings};
use crate::config::Config;
use crate::hub::client::{status_of, Client};
use anyhow::{anyhow, bail, Context, Result};
use serde_json::{json, Value};
use std::path::PathBuf;
use std::time::{Duration, Instant};

/// Which machine and account a call runs in.
#[derive(Debug, Clone)]
pub struct Here {
    pub node: String,
    pub os_user: String,
}

pub struct Ctx<'a> {
    pub cfg: &'a Config,
    pub c: &'a Client,
    /// The caller's session, when an agent calls: the hub then holds it to an agent's limits.
    pub session: Option<String>,
    /// None for the hub's own MCP endpoint, which runs nothing itself.
    pub here: Option<Here>,
}

#[derive(Debug, Default)]
pub struct Spawn {
    pub role: String,
    pub task: String,
    pub name: Option<String>,
    pub cwd: Option<String>,
    pub runtime: Option<String>,
    pub parent: Option<String>,
    /// `<node>` or `<node>/<account>`.
    pub on: Option<String>,
    pub sensitivity: Option<String>,
}

fn s<'v>(v: &'v Value, k: &str) -> &'v str {
    v.get(k).and_then(Value::as_str).unwrap_or("")
}

impl<'a> Ctx<'a> {
    pub fn new(cfg: &'a Config, c: &'a Client, session: Option<String>, on_machine: bool) -> Ctx<'a> {
        let here = cfg.get_str("node").filter(|_| on_machine).map(|node| Here { node, os_user: local::os_user() });
        Ctx { cfg, c, session, here }
    }

    pub fn hub(&self) -> &str {
        &self.c.url
    }

    pub fn list(&self, all: bool) -> Result<Value> {
        self.c.get("/v1/agents", &[("all", all.to_string())]).map_err(older_hub)
    }

    pub fn show(&self, name: &str) -> Result<Value> {
        self.c.get(&format!("/v1/agents/{}", segment(name)?), &[]).map_err(older_hub)
    }

    pub fn change(&self, name: &str, mut change: Value) -> Result<Value> {
        change["session"] = json!(self.session);
        self.c.post(&format!("/v1/agents/{}", segment(name)?), &change).map_err(older_hub)
    }

    // ---- spawn ----

    pub fn spawn(&self, a: Spawn) -> Result<Value> {
        if a.task.trim().is_empty() {
            bail!("say what the agent should do: cb agent spawn <role> \"<task>\"");
        }
        let settings = Settings::from_config(self.cfg)?;
        let runtime = a.runtime.clone().or_else(|| spawn::role_runtime(self.cfg, &a.role)).unwrap_or(settings.runtime);
        let (node, user) = match a.on.as_deref().map(|o| o.split_once('/').map(|(n, u)| (n, Some(u))).unwrap_or((o, None))) {
            Some((n, u)) => (Some(n.to_string()), u.map(str::to_string)),
            None => (None, None),
        };
        let mine =
            self.here.as_ref().filter(|h| node.as_ref().is_none_or(|n| *n == h.node) && user.as_ref().is_none_or(|u| *u == h.os_user));
        let mut body = json!({
            "role": a.role, "runtime": runtime, "name": a.name, "parent": a.parent, "session": self.session,
            "client": format!("cb {} agent", env!("CARGO_PKG_VERSION")),
            "kind": "herdr", "status": "working", "task": a.task, "task_sensitivity": a.sensitivity,
        });
        let Some(here) = mine else {
            let Some(node) = node else { bail!("say where to start it: --on <node> (this machine has no `node` setting)") };
            body["node"] = json!(node);
            body["os_user"] = json!(user);
            body["remote"] = json!(true);
            if let Some(c) = &a.cwd {
                if !c.starts_with('/') && !c.starts_with("~/") {
                    bail!("a folder on another machine is given in full, e.g. ~/dev/app");
                }
                body["cwd"] = json!(c);
            }
            let v = self.c.post("/v1/agents", &body).map_err(older_hub)?;
            let r = self.wait_request(s(&v, "request"), Duration::from_secs(90))?;
            return Ok(json!({ "agent": v["agent"], "terminal": r.get("terminal"), "node": node }));
        };

        // Everything that can fail here fails before the hub hears of it.
        super::runtime_command(self.cfg, &runtime)?;
        let hc = Hc::new(self.cfg)?;
        let cwd = match &a.cwd {
            Some(c) => match std::env::current_dir() {
                Ok(d) => crate::config::resolve_path(&d, c),
                Err(_) => PathBuf::from(c),
            },
            None => std::env::current_dir()?,
        };
        let cwd = cwd.canonicalize().ok().filter(|c| c.is_dir()).with_context(|| format!("no folder {}", cwd.display()))?;
        body["node"] = json!(here.node);
        body["os_user"] = json!(here.os_user);
        body["cwd"] = json!(cwd);
        let v = self.c.post("/v1/agents", &body).map_err(older_hub)?;
        let (agent, session) = (&v["agent"], s(&v["session"], "session"));
        let me = self.session.as_ref().and_then(|_| self.my_name().ok());
        let from = match &me {
            Some(n) => n.clone(),
            None => s(agent, "spawned_by").to_string(),
        };
        let l = spawn::Launch {
            name: s(agent, "name"),
            instance: s(agent, "id"),
            role: &a.role,
            runtime: &runtime,
            session,
            cwd: &cwd,
            task: &a.task,
            parent: agent.get("parent_name").and_then(Value::as_str),
            from: &from,
            from_agent: me.is_some(),
        };
        match spawn::launch(self.cfg, self.hub(), &here.node, &hc, &l) {
            Ok(r) => {
                let _ = self.c.post(&format!("/v1/sessions/{session}/heartbeat"), &json!({ "terminal": r.terminal }));
                Ok(json!({ "agent": agent, "session": session, "terminal": r.terminal, "node": here.node }))
            }
            Err(e) => {
                let _ = self.c.delete(&format!("/v1/sessions/{session}"));
                Err(e.context(format!("could not start {}", s(agent, "name"))))
            }
        }
    }

    /// The caller's own row, by its session.
    pub fn me(&self) -> Result<Value> {
        let sid = self.session.as_deref().context("no session here, so there is no agent to name")?;
        let rows = self.list(false)?;
        let row = rows.as_array().into_iter().flatten().find(|r| s(r, "session") == sid).cloned();
        row.with_context(|| format!("session {sid} is not live"))
    }

    fn my_name(&self) -> Result<String> {
        let me = self.me()?;
        Ok(if s(&me, "name").is_empty() { s(&me, "id") } else { s(&me, "name") }.to_string())
    }

    // ---- messages ----

    /// Sends through the hub, then types it in at once when the agent runs in this account.
    pub fn send(&self, name: &str, text: &str, sensitivity: Option<&str>) -> Result<Value> {
        let to = self.show(name)?;
        let id = s(&to, "id").to_string();
        let m = self.c.post(
            "/v1/messages",
            &json!({ "to": format!("instance:{id}"), "body": text, "session": self.session, "sensitivity": sensitivity }),
        )?;
        let label = if s(&to, "name").is_empty() { id.clone() } else { s(&to, "name").to_string() };
        let mut typed = false;
        let mut note = String::new();
        let sid = s(&to, "session");
        let rec = if self.here.is_some() && !sid.is_empty() { local::by_session(self.hub(), sid) } else { None };
        if let Some(r) = rec.filter(|r| r.terminal.is_some()) {
            match Hc::new(self.cfg).and_then(|hc| {
                let why = deliver::ready(&hc, &r)?;
                deliver::pump(self.c, &hc, &r).map(|n| (n, why))
            }) {
                Ok((n, _)) if n > 0 => typed = true,
                Ok((_, deliver::Ready::NotNow(why))) => note = why,
                Ok(_) => note = "its service is typing messages in now".into(),
                Err(e) => note = format!("{e:#}"),
            }
        } else if s(&to, "status") == "offline" {
            note = "it is not live; the message waits for its next session".into();
        } else if s(&to, "terminal").is_empty() {
            note = "it is not in a herdr terminal, so it reads the message with `cb msg inbox`".into();
        } else {
            note = format!("cb agent serve on {} types it in", s(&to, "node"));
        }
        Ok(json!({ "message": m["id"], "to": id, "name": label, "typed": typed, "note": note }))
    }

    // ---- control ----

    /// kill, read or interrupt. One result per agent, in the order they were handled.
    pub fn control(&self, name: &str, action: &str, tree: bool, lines: u32) -> Result<Vec<Value>> {
        let v = self
            .c
            .post(
                &format!("/v1/agents/{}/control", segment(name)?),
                &json!({ "action": action, "tree": tree, "lines": lines, "session": self.session,
                         "node": self.here.as_ref().map(|h| &h.node), "os_user": self.here.as_ref().map(|h| &h.os_user) }),
            )
            .map_err(older_hub)?;
        let mut out = Vec::new();
        for t in v["targets"].as_array().cloned().unwrap_or_default() {
            let mut t = t;
            let done: Result<Value> = match s(&t, "action") {
                "offline" => Ok(json!({ "note": "it was not live" })),
                "ended" if s(&t, "kind") == "runner" => Ok(json!({ "note": "its runner stops it at the next heartbeat" })),
                "ended" => Ok(json!({ "note": "its session ended; cb does not know its process, so stop that yourself if it still runs" })),
                "refused" => Err(anyhow!("{}", s(&t, "error"))),
                "request" => self.wait_request(s(&t, "request"), Duration::from_secs(90)),
                "local" => self.local_control(action, &t, lines),
                other => Err(anyhow!("the hub answered {other:?}, which this cb does not know; update cb")),
            };
            match done {
                Ok(r) => t["result"] = r,
                Err(e) => t["error"] = json!(format!("{e:#}")),
            }
            out.push(t);
        }
        Ok(out)
    }

    fn local_control(&self, action: &str, t: &Value, lines: u32) -> Result<Value> {
        let r = local::by_session(self.hub(), s(t, "session"))
            .context("the hub says it runs in this account, but this account has no record of it")?;
        let v = act(self.cfg, &r, action, lines)?;
        if action == "kill" {
            self.c.post(&format!("/v1/agents/{}/killed", s(t, "id")), &json!({ "session": self.session }))?;
            local::remove(&r.key);
        }
        Ok(v)
    }

    /// Waits for another account's answer.
    fn wait_request(&self, id: &str, timeout: Duration) -> Result<Value> {
        let until = Instant::now() + timeout;
        loop {
            let v = self.c.get(&format!("/v1/agent-requests/{}", segment(id)?), &[])?;
            match s(&v, "status") {
                "done" => return Ok(v["result"].clone()),
                "pending" | "running" if Instant::now() < until => std::thread::sleep(Duration::from_millis(300)),
                "pending" | "running" => bail!("{} on {} has not answered yet (request {id})", s(&v, "os_user"), s(&v, "node")),
                st => bail!("{} on {}: {st}: {}", s(&v, "os_user"), s(&v, "node"), s(&v, "error")),
            }
        }
    }

    /// Waits until the agent stops working (idle, blocked, error) or is gone; `gone_only` waits for
    /// the latter. The agent's row, with `waited` saying how it ended: stopped, gone or timeout.
    pub fn wait(&self, name: &str, gone_only: bool, timeout: Duration) -> Result<Value> {
        let until = Instant::now() + timeout;
        let mut row = self.show(name)?;
        // By id from here on: a name is free again once its agent is gone.
        let id = s(&row, "id").to_string();
        loop {
            let busy = matches!(s(&row, "status"), "working" | "unknown")
                || (!s(&row, "terminal").is_empty() && row["unread"].as_i64().unwrap_or(0) > 0 && s(&row, "status") == "idle");
            let how = match s(&row, "status") {
                "offline" => Some("gone"),
                _ if !gone_only && !busy => Some("stopped"),
                _ if Instant::now() >= until => Some("timeout"),
                _ => None,
            };
            if let Some(how) = how {
                row["waited"] = json!(how);
                return Ok(row);
            }
            std::thread::sleep(Duration::from_secs(1).min(until.saturating_duration_since(Instant::now())));
            match self.show(&id) {
                Ok(v) => row = v,
                Err(e) if status_of(&e) == Some(404) => {
                    row["status"] = json!("offline");
                    row["waited"] = json!("gone");
                    return Ok(row);
                }
                // A hub away for a moment is no answer; keep waiting until the time is up.
                Err(e) if status_of(&e).is_none() && Instant::now() < until => {}
                Err(e) => return Err(e),
            }
        }
    }
}

/// Kills, reads or interrupts an agent of this account, found by its record.
pub fn act(cfg: &Config, r: &Record, action: &str, lines: u32) -> Result<Value> {
    let terminal = || r.terminal.as_deref().context("it is not in a herdr terminal");
    match action {
        "read" => Ok(json!({ "text": Hc::new(cfg)?.screen(terminal()?, lines)? })),
        "interrupt" => Ok(json!({ "outcome": Hc::new(cfg)?.interrupt(terminal()?)? })),
        "kill" => {
            if r.running() == Some(false) {
                return Ok(json!({ "note": "it had already ended" }));
            }
            match (r.kind.as_str(), r.pid) {
                // A person's session may sit in a shell's terminal: end the session, not the terminal.
                ("hook", Some(pid)) => stop_process(r, pid)?,
                _ => Hc::new(cfg)?.kill(terminal()?)?,
            }
            Ok(json!({ "note": "stopped" }))
        }
        other => bail!("unknown action {other}"),
    }
}

/// SIGTERM, then SIGKILL after five seconds, always checking it is still the same process.
fn stop_process(r: &Record, pid: i32) -> Result<()> {
    for (signal, secs) in [(libc::SIGTERM, 5), (libc::SIGKILL, 2)] {
        if r.running() != Some(true) {
            return Ok(());
        }
        unsafe { libc::kill(pid, signal) };
        let until = Instant::now() + Duration::from_secs(secs);
        while Instant::now() < until {
            if r.running() != Some(true) {
                return Ok(());
            }
            std::thread::sleep(Duration::from_millis(100));
        }
    }
    bail!("process {pid} does not stop")
}

/// A name in a URL's path: only what ids and names are made of.
fn segment(name: &str) -> Result<&str> {
    let n = name.trim();
    let n = n.strip_prefix("instance:").unwrap_or(n);
    if n.is_empty() || !n.chars().all(|c| c.is_ascii_alphanumeric() || "._-".contains(c)) || n.starts_with('.') {
        bail!("{name:?} is not an agent's name or slot id");
    }
    Ok(n)
}

/// A 404 without words is a hub from before the agent tree.
fn older_hub(e: anyhow::Error) -> anyhow::Error {
    match e.downcast_ref::<crate::hub::client::HubReply>() {
        Some(r) if matches!(r.status, 404 | 405) && r.message == "no details" => {
            anyhow!("this hub does not know the agent tree yet; update cb on the hub and run `cb hub migrate` there")
        }
        _ => e,
    }
}
