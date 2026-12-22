//! The hub's client commands: join, leave, heartbeat, whoami, roster, work, log, msg, events.

use super::client::{self, Client, SavedSession};
use crate::config::Config;
use anyhow::{bail, Result};
use clap::{Args, Subcommand};
use serde_json::{json, Value};

#[derive(Args)]
pub struct JoinArgs {
    /// Take a free slot of this role, e.g. builder.
    #[arg(long, required_unless_present = "instance")]
    pub role: Option<String>,
    /// Take this exact slot instead.
    #[arg(long, conflicts_with = "role")]
    pub instance: Option<String>,
    /// The runtime playing the role.
    #[arg(long, default_value = "claude-code")]
    pub runtime: String,
    /// The slot's node; defaults to this machine's `node` setting.
    #[arg(long)]
    pub node: Option<String>,
    /// Add a slot when none is free.
    #[arg(long)]
    pub new: bool,
    /// The agent this one reports to, in `cb agent tree`; default: the root.
    #[arg(long)]
    pub parent: Option<String>,
    /// A name for the tree, e.g. lead.
    #[arg(long)]
    pub name: Option<String>,
    /// Print the hub's reply as JSON.
    #[arg(long)]
    pub json: bool,
}

#[derive(Subcommand)]
pub enum RosterCmd {
    /// Add a slot for a role on a node.
    Add {
        role: String,
        #[arg(long, default_value = "claude-code")]
        runtime: String,
        /// Defaults to this machine's `node` setting.
        #[arg(long)]
        node: Option<String>,
        /// A fixed id; otherwise <role>.<runtime>.<node>.<4 letters>.
        #[arg(long)]
        id: Option<String>,
    },
}

#[derive(Subcommand)]
pub enum WorkCmd {
    /// List work: open (default), all, or a status such as queued or done.
    List {
        #[arg(long)]
        status: Option<String>,
        #[arg(long)]
        role: Option<String>,
        /// Only work this session holds.
        #[arg(long)]
        mine: bool,
        /// Only work that belongs to this task.
        #[arg(long)]
        task: Option<String>,
    },
    /// Queue work for a role, or for one slot.
    Add {
        title: String,
        #[arg(long, required_unless_present = "instance")]
        role: Option<String>,
        #[arg(long)]
        instance: Option<String>,
        /// An id such as base-23 (a ticket's id); otherwise one is made up.
        #[arg(long)]
        id: Option<String>,
        /// ticket, task, side-quest or run.
        #[arg(long)]
        kind: Option<String>,
        #[arg(long)]
        project: Option<String>,
        #[arg(long)]
        task: Option<String>,
        /// Higher goes first.
        #[arg(long)]
        priority: Option<i32>,
        /// open, personal (default) or private: only callers cleared for it see the work.
        #[arg(long)]
        sensitivity: Option<String>,
    },
    /// Show one piece of work.
    Show { id: String },
    /// Claim the best waiting work for this session's slot.
    Next,
    /// Claim this piece of work.
    Claim { id: String },
    /// Mark held work done.
    Done {
        id: String,
        #[arg(long)]
        result: Option<String>,
    },
    /// Mark held work failed.
    Fail {
        id: String,
        #[arg(long)]
        result: Option<String>,
    },
    /// Put held work back in the queue.
    Release { id: String },
    /// Cancel work you queued (admins: any).
    Cancel { id: String },
}

#[derive(Args)]
pub struct LogArgs {
    /// What happened.
    pub text: Vec<String>,
    /// Event kind: log (default) or e.g. log.decision.
    #[arg(long)]
    pub kind: Option<String>,
    /// The work it is about; defaults to the one this session holds.
    #[arg(long)]
    pub work: Option<String>,
    #[arg(long)]
    pub task: Option<String>,
    /// Extra fields as a JSON object.
    #[arg(long)]
    pub data: Option<String>,
    /// Raise the event above its work's sensitivity: open, personal or private.
    #[arg(long)]
    pub sensitivity: Option<String>,
    #[arg(long)]
    pub json: bool,
}

#[derive(Subcommand)]
pub enum MsgCmd {
    /// Send to a slot, a role (any live instance), a task or a chat place: instance:<id>, role:<role>,
    /// task:<id>, chat:<adapter>.<place> (posted by the chat adapter), or a bare name.
    Send {
        to: String,
        body: Vec<String>,
        #[arg(long)]
        work: Option<String>,
        /// The task the message is about (a message to task:<id> is about that task).
        #[arg(long)]
        task: Option<String>,
        /// Where answers should go, e.g. role:dispatcher or chat:discord.<channel id>.
        #[arg(long)]
        reply_to: Option<String>,
        /// open, personal (default) or private; a message about work is at least as sensitive as the work.
        #[arg(long)]
        sensitivity: Option<String>,
    },
    /// Show one message by id, without marking it read.
    Show { id: i64 },
    /// Read waiting messages for this session's slot, role and held work.
    Inbox {
        /// Look without marking them read.
        #[arg(long)]
        peek: bool,
    },
}

#[derive(Args)]
pub struct EventsArgs {
    /// A kind (log), a family (work.*), or omit for all.
    #[arg(long)]
    pub kind: Option<String>,
    #[arg(long)]
    pub work: Option<String>,
    #[arg(long)]
    pub task: Option<String>,
    /// Only events after this id.
    #[arg(long)]
    pub since: Option<i64>,
    #[arg(long, default_value_t = 20)]
    pub limit: i64,
    /// Keep printing new events as they arrive.
    #[arg(long, short)]
    pub follow: bool,
    #[arg(long)]
    pub json: bool,
}

fn print_json(v: &Value) -> Result<()> {
    println!("{}", serde_json::to_string_pretty(v)?);
    Ok(())
}

fn s<'a>(v: &'a Value, k: &str) -> &'a str {
    v.get(k).and_then(Value::as_str).unwrap_or("")
}

fn short_time(v: &Value, k: &str) -> String {
    let t = s(v, k);
    match chrono::DateTime::parse_from_rfc3339(t) {
        Ok(d) => d.with_timezone(&chrono::Local).format("%m-%d %H:%M:%S").to_string(),
        Err(_) => "-".into(),
    }
}

/// Renews the lease before acting, so a lapsed session is caught early and waiting mail is noticed.
fn renew(c: &Client, cfg: &Config, sid: &str) -> Result<()> {
    // A session this account keeps a record of comes back after a pause longer than its lease.
    let resume = crate::agents::local::by_session(&c.url, sid).is_some_and(|r| !r.left);
    match c.post(&format!("/v1/sessions/{sid}/heartbeat"), &json!({ "resume": resume })) {
        Ok(v) => {
            let n = v.get("unread").and_then(Value::as_i64).unwrap_or(0);
            if n > 0 {
                eprintln!("{n} message(s) waiting: cb msg inbox");
            }
            Ok(())
        }
        Err(e) => {
            if client::status_of(&e) == Some(410) && client::load_session(cfg).is_some_and(|f| f.session == sid) {
                client::forget_session(cfg);
            }
            Err(e)
        }
    }
}

pub fn join(cfg: &Config, a: JoinArgs) -> Result<()> {
    let c = Client::from_config(cfg)?;
    // A session that joined by itself takes the slot asked for instead of its own.
    let mine = crate::agents::local::here(&c.url);
    let auto = mine.as_ref().is_some_and(|r| r.kind == "hook");
    if let Some(old) = client::load_session(cfg).filter(|_| !auto) {
        bail!(
            "this folder already has session {} on {} (saved in {}); `cb leave` first",
            old.session,
            old.instance,
            crate::util::tilde(&client::session_path(cfg))
        );
    }
    let node = a.node.or_else(|| cfg.get_str("node"));
    let body = json!({
        "instance": a.instance, "role": a.role, "runtime": a.runtime, "node": node,
        "client": format!("cb {} join", env!("CARGO_PKG_VERSION")), "create": a.new,
        "parent": a.parent, "name": a.name,
    });
    let v = c.post("/v1/sessions", &body)?;
    let saved = SavedSession {
        session: s(&v, "session").into(),
        instance: s(&v, "instance").into(),
        role: s(&v, "role").into(),
        hub: c.url.clone(),
    };
    let replaced = crate::agents::local::joined(&c, mine, &saved, a.name.as_deref().unwrap_or_default());
    if auto {
        if a.json {
            return print_json(&v);
        }
        println!("Joined as {} (session {}).", saved.instance, saved.session);
        if let Some(old) = replaced {
            println!("It replaces {old}, which this session had joined as by itself. `cb leave` ends it.");
        }
        return Ok(());
    }
    let path = client::save_session(cfg, &saved);
    if a.json {
        return print_json(&v);
    }
    println!("Joined as {} (session {}).", saved.instance, saved.session);
    let secs = v.get("heartbeat_secs").and_then(Value::as_i64).unwrap_or(120);
    println!(
        "The lease lasts until {}; any cb work/log/msg command renews it, or run `cb heartbeat` every {}s.",
        short_time(&v, "lease_until"),
        secs
    );
    match path {
        Ok(p) => println!("Saved to {}. `cb leave` ends it.", crate::util::tilde(&p)),
        Err(e) => eprintln!("{e:#}"),
    }
    Ok(())
}

pub fn leave(cfg: &Config) -> Result<()> {
    let c = Client::from_config(cfg)?;
    let sid = client::need_session(cfg)?;
    let r = c.delete(&format!("/v1/sessions/{sid}"));
    if client::load_session(cfg).is_some_and(|f| f.session == sid) {
        client::forget_session(cfg);
    }
    crate::agents::local::left(&c.url, &sid);
    let v = match r {
        Ok(v) => v,
        Err(e) if client::status_of(&e) == Some(410) => {
            println!("Session {sid} had already ended.");
            return Ok(());
        }
        Err(e) => return Err(e),
    };
    let requeued = v.get("requeued").and_then(Value::as_array).map(|a| a.len()).unwrap_or(0);
    println!(
        "Left {} (session {sid}).{}",
        s(&v, "instance"),
        if requeued > 0 { format!(" {requeued} piece(s) of work went back to the queue.") } else { String::new() }
    );
    Ok(())
}

pub fn heartbeat(cfg: &Config) -> Result<()> {
    let c = Client::from_config(cfg)?;
    let sid = client::need_session(cfg)?;
    let v = match c.post(&format!("/v1/sessions/{sid}/heartbeat"), &json!({})) {
        Ok(v) => v,
        Err(e) => {
            if client::status_of(&e) == Some(410) && client::load_session(cfg).is_some_and(|f| f.session == sid) {
                client::forget_session(cfg);
            }
            return Err(e);
        }
    };
    println!(
        "{} lease until {}; {} message(s) waiting.",
        s(&v, "instance"),
        short_time(&v, "lease_until"),
        v.get("unread").and_then(Value::as_i64).unwrap_or(0)
    );
    Ok(())
}

pub fn whoami(cfg: &Config, json_out: bool) -> Result<()> {
    let c = Client::from_config(cfg)?;
    let v = c.get("/v1/whoami", &[])?;
    let here = crate::agents::local::here(&c.url)
        .and_then(|r| Some(SavedSession { session: r.session?, instance: r.instance, role: r.role, hub: r.hub }));
    let session = here.or_else(|| client::load_session(cfg));
    if json_out {
        return print_json(&json!({ "actor": v, "session": session }));
    }
    let admin = if v.get("admin").and_then(Value::as_bool) == Some(true) { ", admin" } else { "" };
    println!("{}:{} (clearance {}{admin}) at {}", s(&v, "kind"), s(&v, "id"), s(&v, "clearance"), c.url);
    match (session, std::env::var(super::SESSION_ENV).ok()) {
        (_, Some(id)) if id.trim() == "none" => println!("no session ({}=none)", super::SESSION_ENV),
        (_, Some(id)) if !id.is_empty() => println!("session {id} (from {})", super::SESSION_ENV),
        (Some(ss), _) => println!("session {} as {}", ss.session, ss.instance),
        _ => println!("no session; `cb join --role <role>` starts one"),
    }
    Ok(())
}

pub fn roster(cfg: &Config, action: Option<RosterCmd>, json_out: bool) -> Result<()> {
    let c = Client::from_config(cfg)?;
    match action {
        Some(RosterCmd::Add { role, runtime, node, id }) => {
            let node = node.or_else(|| cfg.get_str("node"));
            let Some(node) = node else { bail!("give --node (this machine has no `node` setting)") };
            let v = c.post("/v1/roster", &json!({ "role": role, "runtime": runtime, "node": node, "id": id }))?;
            if json_out {
                return print_json(&v);
            }
            println!("Added slot {}.", s(&v, "id"));
        }
        None => {
            let v = c.get("/v1/roster", &[])?;
            if json_out {
                return print_json(&v);
            }
            let rows = v.as_array().cloned().unwrap_or_default();
            if rows.is_empty() {
                println!("The roster is empty; `cb roster add <role>` adds a slot.");
                return Ok(());
            }
            println!("{:<34} {:<11} {:<13} {:<8} {:<15} {:<6} HELD BY", "SLOT", "ROLE", "RUNTIME", "NODE", "LEASE UNTIL", "UNREAD");
            for r in rows {
                let live = !s(&r, "session").is_empty();
                println!(
                    "{:<34} {:<11} {:<13} {:<8} {:<15} {:<6} {}",
                    s(&r, "id"),
                    s(&r, "role"),
                    s(&r, "runtime"),
                    s(&r, "node"),
                    if live { short_time(&r, "lease_until") } else { "free".into() },
                    r.get("unread").and_then(Value::as_i64).unwrap_or(0),
                    if live { format!("{} ({})", s(&r, "owner"), s(&r, "session")) } else { String::new() }
                );
            }
        }
    }
    Ok(())
}

fn print_work_row(w: &Value) {
    let holder = if s(w, "session").is_empty() { String::new() } else { format!(" [{}]", s(w, "session")) };
    let target = if s(w, "instance").is_empty() { s(w, "role").to_string() } else { s(w, "instance").to_string() };
    println!(
        "{:<16} {:<9} {:<4} {:<24} {}{holder}",
        s(w, "id"),
        s(w, "status"),
        w.get("priority").and_then(Value::as_i64).unwrap_or(0),
        target,
        s(w, "title")
    );
}

fn print_work(w: &Value) {
    println!("{}: {}", s(w, "id"), s(w, "title"));
    for k in ["kind", "status", "role", "instance", "project", "task", "sensitivity", "session", "result", "created_by"] {
        if !s(w, k).is_empty() {
            println!("  {k:<11} {}", s(w, k));
        }
    }
    println!("  {:<11} {}", "priority", w.get("priority").and_then(Value::as_i64).unwrap_or(0));
    println!("  {:<11} {}", "updated", short_time(w, "updated"));
}

pub fn work(cfg: &Config, cmd: WorkCmd, json_out: bool) -> Result<()> {
    let c = Client::from_config(cfg)?;
    let held = |id: &str, outcome: &str, result: Option<String>| -> Result<Value> {
        let sid = client::need_session(cfg)?;
        renew(&c, cfg, &sid)?;
        c.post(&format!("/v1/work/{id}/finish"), &json!({ "session": sid, "outcome": outcome, "result": result }))
    };
    let v = match cmd {
        WorkCmd::List { status, role, mine, task } => {
            let mut q = Vec::new();
            if let Some(t) = task {
                q.push(("task", t));
            }
            if let Some(st) = status {
                q.push(("status", st));
            }
            if let Some(r) = role {
                q.push(("role", r));
            }
            if mine {
                q.push(("session", client::need_session(cfg)?));
            }
            let v = c.get("/v1/work", &q)?;
            if json_out {
                return print_json(&v);
            }
            let rows = v.as_array().cloned().unwrap_or_default();
            if rows.is_empty() {
                println!("No work.");
            } else {
                println!("{:<16} {:<9} {:<4} {:<24} TITLE", "ID", "STATUS", "PRI", "FOR");
                rows.iter().for_each(print_work_row);
            }
            return Ok(());
        }
        WorkCmd::Add { title, role, instance, id, kind, project, task, priority, sensitivity } => {
            // Whoever queues it is the parent of the agent a runner starts for it.
            let session = client::current_session(cfg).filter(|sid| renew(&c, cfg, sid).is_ok());
            c.post(
                "/v1/work",
                &json!({ "title": title, "role": role, "instance": instance, "id": id, "kind": kind, "project": project, "task": task,
                         "priority": priority, "sensitivity": sensitivity, "session": session }),
            )?
        }
        WorkCmd::Show { id } => c.get(&format!("/v1/work/{id}"), &[])?,
        WorkCmd::Next => {
            let sid = client::need_session(cfg)?;
            renew(&c, cfg, &sid)?;
            let v = c.post("/v1/work/next", &json!({ "session": sid }))?;
            if json_out {
                return print_json(&v);
            }
            match v.get("work") {
                Some(w) if w.is_object() => {
                    println!("Claimed:");
                    print_work(w);
                }
                _ => println!("Nothing waiting for this slot or its role."),
            }
            return Ok(());
        }
        WorkCmd::Claim { id } => {
            let sid = client::need_session(cfg)?;
            renew(&c, cfg, &sid)?;
            c.post(&format!("/v1/work/{id}/claim"), &json!({ "session": sid }))?
        }
        WorkCmd::Done { id, result } => held(&id, "done", result)?,
        WorkCmd::Fail { id, result } => held(&id, "failed", result)?,
        WorkCmd::Release { id } => held(&id, "release", None)?,
        WorkCmd::Cancel { id } => c.post(&format!("/v1/work/{id}/cancel"), &json!({}))?,
    };
    if json_out {
        return print_json(&v);
    }
    print_work(&v);
    Ok(())
}

pub fn log(cfg: &Config, a: LogArgs) -> Result<()> {
    let text = a.text.join(" ");
    if text.trim().is_empty() && a.data.is_none() {
        bail!("say what happened: cb log <text>");
    }
    let data: Option<Value> = match &a.data {
        Some(d) => Some(serde_json::from_str(d).map_err(|e| anyhow::anyhow!("--data is not JSON: {e}"))?),
        None => None,
    };
    let c = Client::from_config(cfg)?;
    let session = client::current_session(cfg);
    if let Some(sid) = &session {
        renew(&c, cfg, sid)?;
    }
    let v = c.post(
        "/v1/events",
        &json!({ "kind": a.kind, "session": session, "work": a.work, "task": a.task, "text": if text.is_empty() { None } else { Some(text) },
                 "data": data, "sensitivity": a.sensitivity }),
    )?;
    if a.json {
        return print_json(&v);
    }
    let about = [s(&v, "work"), s(&v, "task")].iter().filter(|x| !x.is_empty()).cloned().collect::<Vec<_>>().join(", ");
    println!(
        "Logged event {} ({}){}.",
        v.get("id").and_then(Value::as_i64).unwrap_or(0),
        s(&v, "kind"),
        if about.is_empty() { String::new() } else { format!(" on {about}") }
    );
    Ok(())
}

pub fn msg(cfg: &Config, cmd: MsgCmd, json_out: bool) -> Result<()> {
    let c = Client::from_config(cfg)?;
    match cmd {
        MsgCmd::Send { to, body, work, task, reply_to, sensitivity } => {
            let session = client::current_session(cfg);
            if let Some(sid) = &session {
                renew(&c, cfg, sid)?;
            }
            let v = c.post(
                "/v1/messages",
                &json!({ "to": to, "body": body.join(" "), "session": session, "work": work, "task": task,
                         "reply_to": reply_to, "sensitivity": sensitivity }),
            )?;
            if json_out {
                return print_json(&v);
            }
            println!("Sent message {} to {}:{}.", v.get("id").and_then(Value::as_i64).unwrap_or(0), s(&v, "to_kind"), s(&v, "to_id"));
        }
        MsgCmd::Inbox { peek } => {
            let sid = client::need_session(cfg)?;
            renew(&c, cfg, &sid)?;
            let mut q = vec![("session", sid)];
            if peek {
                q.push(("peek", "true".into()));
            }
            let v = c.get("/v1/inbox", &q)?;
            if json_out {
                return print_json(&v);
            }
            let rows = v.as_array().cloned().unwrap_or_default();
            if rows.is_empty() {
                println!("No messages.");
            }
            for m in rows {
                print_message(&m);
            }
        }
        MsgCmd::Show { id } => {
            let v = c.get(&format!("/v1/messages/{id}"), &[])?;
            if json_out {
                return print_json(&v);
            }
            print_message(&v);
        }
    }
    Ok(())
}

/// One message: `[time] sender (author) -> to [task]: body`, then where to answer when it says.
fn print_message(m: &Value) {
    let author = m.get("author").and_then(Value::as_str).map(|a| format!(" ({a})")).unwrap_or_default();
    let task = m.get("task").and_then(Value::as_str).filter(|t| *t != s(m, "to_id")).map(|t| format!(" [{t}]")).unwrap_or_default();
    println!(
        "[{}] #{} {}{author} -> {}:{}{task}: {}",
        short_time(m, "at"),
        m.get("id").and_then(Value::as_i64).unwrap_or(0),
        s(m, "sender"),
        s(m, "to_kind"),
        s(m, "to_id"),
        s(m, "body")
    );
    if let Some(r) = m.get("reply_to").and_then(Value::as_str) {
        println!("    answer with: cb msg send {r} \"...\"");
    }
}

fn print_event(e: &Value) {
    let mut about: Vec<String> = Vec::new();
    for k in ["work", "task"] {
        if !s(e, k).is_empty() {
            about.push(format!("{k}={}", s(e, k)));
        }
    }
    let data = e.get("data").cloned().unwrap_or(Value::Null);
    let text = data.get("text").and_then(Value::as_str).map(str::to_string);
    let rest = match data {
        Value::Object(mut m) => {
            m.remove("text");
            m.retain(|_, v| !v.is_null());
            if m.is_empty() {
                String::new()
            } else {
                Value::Object(m).to_string()
            }
        }
        _ => String::new(),
    };
    let line = [text.unwrap_or_default(), rest].into_iter().filter(|x| !x.is_empty()).collect::<Vec<_>>().join(" ");
    println!(
        "{:>6} {} {:<15} {:<28} {} {}",
        e.get("id").and_then(Value::as_i64).unwrap_or(0),
        short_time(e, "at"),
        s(e, "kind"),
        s(e, "actor"),
        about.join(" "),
        line
    );
}

pub fn events(cfg: &Config, a: EventsArgs) -> Result<()> {
    let c = Client::from_config(cfg)?;
    let mut q = vec![("limit", a.limit.to_string())];
    for (k, v) in [("kind", &a.kind), ("work", &a.work), ("task", &a.task)] {
        if let Some(v) = v {
            q.push((k, v.clone()));
        }
    }
    if let Some(sn) = a.since {
        q.push(("since", sn.to_string()));
    }
    let v = c.get("/v1/events", &q)?;
    let rows = v.as_array().cloned().unwrap_or_default();
    if a.json && !a.follow {
        return print_json(&v);
    }
    let show = |e: &Value| {
        if a.json {
            println!("{e}");
        } else {
            print_event(e);
        }
    };
    rows.iter().for_each(show);
    if !a.follow {
        if rows.is_empty() && !a.json {
            println!("No events.");
        }
        return Ok(());
    }
    // Then follow live: streamed by the hub, or polled if it cannot stream.
    let after = match rows.last().and_then(|e| e.get("id")).and_then(Value::as_i64) {
        Some(id) => Some(id),
        None => a.since,
    };
    let filter = client::StreamFilter { kind: a.kind.clone(), work: a.work.clone(), task: a.task.clone() };
    client::follow_events(&c, after, &filter, |e| {
        show(e);
        Ok(client::Flow::Continue)
    })
}

#[derive(Subcommand)]
pub enum TaskCmd {
    /// Render a task's log.md from the hub's events: print it, or --write it into the task's folder.
    Log {
        /// A task id such as base-1, or the id of a work item that belongs to a task.
        task: String,
        /// Write <task folder>/log.md, only if it changed.
        #[arg(long)]
        write: bool,
    },
}

pub fn task(cfg: &Config, cmd: TaskCmd, json_out: bool) -> Result<()> {
    match cmd {
        TaskCmd::Log { task, write } => task_log(cfg, &task, write, json_out),
    }
}

/// Where a task lives in the base: its folder and its sensitivity.
fn find_task(cfg: &Config, id: &str) -> Option<(std::path::PathBuf, String)> {
    let scan = crate::lint::scan(cfg);
    let e = scan.entries.iter().find(|e| e.id() == Some(id) && e.type_name() == Some("task"))?;
    let rel = std::path::Path::new(&e.rel);
    // A task's main entry is tasks/<id>/<id>.md; a side quest is one file with no folder.
    let folder = rel.parent()?;
    if folder.file_name()?.to_str()? != id {
        return None;
    }
    let default = cfg.get_str("sensitivity.default").unwrap_or_else(|| "personal".into());
    let sens = e.str_field("sensitivity").map(str::to_string).unwrap_or(default);
    Some((cfg.base.join(folder), sens))
}

fn task_log(cfg: &Config, arg: &str, write: bool, json_out: bool) -> Result<()> {
    let c = Client::from_config(cfg)?;
    let mut task = arg.to_string();
    let mut found = if cfg.has_base() { find_task(cfg, &task) } else { None };
    if found.is_none() {
        // Perhaps a work item: use its task.
        if let Ok(w) = c.get(&format!("/v1/work/{arg}"), &[]) {
            let t = s(&w, "task");
            let t = if t.is_empty() && s(&w, "kind") == "task" { arg } else { t };
            if !t.is_empty() {
                task = t.trim_start_matches("[[").trim_end_matches("]]").to_string();
                found = if cfg.has_base() { find_task(cfg, &task) } else { None };
            }
        }
    }
    if write && found.is_none() {
        if !cfg.has_base() {
            bail!("no base here to write into; run inside the base, or without --write to print the log");
        }
        bail!("no task folder for {task} in this base (a task is tasks/<id>/<id>.md with type: task)");
    }
    let sensitivity = found.as_ref().map(|(_, s)| s.clone());
    let mut q = vec![("format", "json".to_string())];
    if let Some(sn) = &sensitivity {
        q.push(("sensitivity", sn.clone()));
    }
    let v = c.get(&format!("/v1/tasks/{task}/log"), &q)?;
    if v.get("capped").and_then(Value::as_bool) == Some(true) {
        eprintln!(
            "warning: the task is {} but your clearance is lower, so this log may be missing events; refresh it as someone cleared for {}",
            s(&v, "sensitivity"),
            s(&v, "sensitivity")
        );
    }
    let md = s(&v, "markdown").to_string();
    if !write {
        if json_out {
            return print_json(&v);
        }
        print!("{md}");
        return Ok(());
    }
    let (folder, _) = found.expect("checked above");
    let path = folder.join("log.md");
    let old = std::fs::read_to_string(&path).ok();
    let changed = old.as_deref() != Some(md.as_str());
    if changed {
        std::fs::write(&path, &md).map_err(|e| anyhow::anyhow!("cannot write {}: {e}", path.display()))?;
    }
    let shown = path.strip_prefix(&cfg.base).unwrap_or(&path).display().to_string();
    if json_out {
        return print_json(&json!({ "path": shown, "changed": changed, "events": v.get("events"), "last_event": v.get("last_event") }));
    }
    if changed {
        println!("Wrote {shown} ({} events).", v.get("events").and_then(Value::as_i64).unwrap_or(0));
    } else {
        println!("{shown} is up to date.");
    }
    Ok(())
}
