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
    #[arg(long)]
    pub json: bool,
}

#[derive(Subcommand)]
pub enum MsgCmd {
    /// Send to a slot, a role (any live instance) or a task: instance:<id>, role:<role>, task:<id>, or a bare name.
    Send {
        to: String,
        body: Vec<String>,
        #[arg(long)]
        work: Option<String>,
    },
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
    match c.post(&format!("/v1/sessions/{sid}/heartbeat"), &json!({})) {
        Ok(v) => {
            let n = v.get("unread").and_then(Value::as_i64).unwrap_or(0);
            if n > 0 {
                eprintln!("{n} message(s) waiting: cb msg inbox");
            }
            Ok(())
        }
        Err(e) => {
            if client::status_of(&e) == Some(410) {
                client::forget_session(cfg);
            }
            Err(e)
        }
    }
}

pub fn join(cfg: &Config, a: JoinArgs) -> Result<()> {
    let c = Client::from_config(cfg)?;
    if let Some(old) = client::load_session(cfg) {
        bail!("this base already has session {} on {}; `cb leave` first", old.session, old.instance);
    }
    let node = a.node.or_else(|| cfg.get_str("node"));
    let body = json!({
        "instance": a.instance, "role": a.role, "runtime": a.runtime, "node": node,
        "client": format!("cb {} join", env!("CARGO_PKG_VERSION")), "create": a.new,
    });
    let v = c.post("/v1/sessions", &body)?;
    let saved = SavedSession {
        session: s(&v, "session").into(),
        instance: s(&v, "instance").into(),
        role: s(&v, "role").into(),
        hub: c.url.clone(),
    };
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
    client::forget_session(cfg);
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
            if client::status_of(&e) == Some(410) {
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
    let session = client::load_session(cfg);
    if json_out {
        return print_json(&json!({ "actor": v, "session": session }));
    }
    let admin = if v.get("admin").and_then(Value::as_bool) == Some(true) { ", admin" } else { "" };
    println!("{}:{} (clearance {}{admin}) at {}", s(&v, "kind"), s(&v, "id"), s(&v, "clearance"), c.url);
    match (session, std::env::var(super::SESSION_ENV).ok()) {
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
    for k in ["kind", "status", "role", "instance", "project", "task", "session", "result", "created_by"] {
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
        WorkCmd::List { status, role, mine } => {
            let mut q = Vec::new();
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
        WorkCmd::Add { title, role, instance, id, kind, project, task, priority } => c.post(
            "/v1/work",
            &json!({ "title": title, "role": role, "instance": instance, "id": id, "kind": kind, "project": project, "task": task, "priority": priority }),
        )?,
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
        &json!({ "kind": a.kind, "session": session, "work": a.work, "task": a.task, "text": if text.is_empty() { None } else { Some(text) }, "data": data }),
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
        MsgCmd::Send { to, body, work } => {
            let session = client::current_session(cfg);
            if let Some(sid) = &session {
                renew(&c, cfg, sid)?;
            }
            let v = c.post("/v1/messages", &json!({ "to": to, "body": body.join(" "), "session": session, "work": work }))?;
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
                println!("[{}] {} -> {}:{}: {}", short_time(&m, "at"), s(&m, "sender"), s(&m, "to_kind"), s(&m, "to_id"), s(&m, "body"));
            }
        }
    }
    Ok(())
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
    let mut since = a.since;
    let mut first = true;
    loop {
        let mut q = vec![("limit", a.limit.to_string())];
        for (k, v) in [("kind", &a.kind), ("work", &a.work), ("task", &a.task)] {
            if let Some(v) = v {
                q.push((k, v.clone()));
            }
        }
        if let Some(sn) = since {
            q.push(("since", sn.to_string()));
        }
        let v = c.get("/v1/events", &q)?;
        let rows = v.as_array().cloned().unwrap_or_default();
        if a.json && !a.follow {
            return print_json(&v);
        }
        for e in &rows {
            if a.json {
                println!("{e}");
            } else {
                print_event(e);
            }
        }
        if let Some(last) = rows.last().and_then(|e| e.get("id")).and_then(Value::as_i64) {
            since = Some(last);
        }
        if !a.follow {
            if rows.is_empty() && first && !a.json {
                println!("No events.");
            }
            return Ok(());
        }
        if since.is_none() {
            // Nothing yet: start from the newest so only new events print.
            since = Some(0);
        }
        first = false;
        std::thread::sleep(std::time::Duration::from_secs(2));
    }
}
