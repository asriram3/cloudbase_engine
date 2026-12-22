//! `cb agent hook`: what Claude Code runs when a session starts, works, waits or ends; and the merge
//! of those hooks into Claude Code's own settings file.
//!
//! The hook must never disturb a session. It always succeeds, gives up after a few seconds, prints
//! nothing but one short line at the start, and never reads or sends what the person typed. When the
//! hub is away it leaves a record, and `cb agent serve` puts the session on the roster later.

use super::local::{self, Record};
use super::Settings;
use crate::config::Config;
use crate::hub::client::{status_of, Client};
use anyhow::{bail, Context, Result};
use serde_json::{json, Value};
use std::io::Read;
use std::path::{Path, PathBuf};
use std::time::Duration;

/// In every hook command cb installs, so cb changes and removes only its own.
pub const MARK: &str = "agent hook --managed";
const HUB_TIMEOUT: Duration = Duration::from_secs(2);
const GIVE_UP: Duration = Duration::from_secs(4);

/// (event, seconds Claude Code allows, runs beside the session)
const EVENTS: &[(&str, u64, bool)] = &[
    ("SessionStart", 5, false),
    ("SessionEnd", 5, false),
    ("UserPromptSubmit", 10, true),
    ("PostToolUse", 10, true),
    ("Notification", 10, true),
    ("Stop", 10, true),
    ("StopFailure", 10, true),
];

// ---- the hook ----

/// Reads one event from stdin. Never fails and never takes long.
pub fn run(base: Option<&Path>, sets: &[String]) {
    std::thread::spawn(|| {
        std::thread::sleep(GIVE_UP);
        std::process::exit(0);
    });
    let mut text = String::new();
    let _ = std::io::stdin().take(8 * 1024 * 1024).read_to_string(&mut text);
    let Ok(event) = serde_json::from_str::<Value>(&text) else { return };
    if let Err(e) = handle(base, sets, &event) {
        // Only for someone looking into it; Claude Code shows nothing for a hook that succeeds.
        if std::env::var_os("CB_HOOK_DEBUG").is_some() {
            eprintln!("cb agent hook: {e:#}");
        }
    }
}

/// What an event says about the session: working, idle, blocked, error; None when nothing.
fn status_for(event: &str, v: &Value, now: &str) -> Option<&'static str> {
    match event {
        "SessionStart" if v["source"] == "compact" => None,
        "SessionStart" | "Stop" => Some("idle"),
        "UserPromptSubmit" => Some("working"),
        "StopFailure" => Some("error"),
        // It runs after every tool, so it only says that a question was answered.
        "PostToolUse" if now == "blocked" => Some("working"),
        "Notification" => match v["notification_type"].as_str().unwrap_or("") {
            "permission_prompt" | "elicitation_dialog" | "elicitation_url_dialog" | "agent_needs_input" => Some("blocked"),
            "idle_prompt" => Some("idle"),
            _ => None,
        },
        _ => None,
    }
}

/// The agent program this runs under: the one CLAUDE_PID names, else the nearest parent called
/// claude or codex, else (for a hook) the nearest that is not a shell.
pub fn agent_process(any: bool) -> Option<local::Process> {
    let up = local::ancestors();
    let told: Option<i32> = std::env::var("CLAUDE_PID").ok().and_then(|p| p.parse().ok());
    let shell = |n: &str| ["sh", "bash", "dash", "zsh", "fish", "ksh", "timeout", "env"].contains(&n.trim_start_matches('-'));
    up.iter()
        .find(|p| Some(p.pid) == told)
        .or_else(|| up.iter().find(|p| p.name.contains("claude") || p.name.contains("codex")))
        .or_else(|| up.iter().find(|p| any && !shell(&p.name)))
        .cloned()
}

fn handle(base: Option<&Path>, sets: &[String], v: &Value) -> Result<()> {
    let event = v["hook_event_name"].as_str().context("no event name")?;
    // Subagents belong to their session; a runner's agent has the runner.
    if v.get("agent_id").is_some_and(|a| !a.is_null()) || std::env::var_os("CB_WORK").is_some() {
        return Ok(());
    }
    let cfg = Config::load_or_defaults(base, sets)?;
    let hub = local::hub_url(&cfg);
    let me = agent_process(true).context("cannot tell which process this session is")?;
    let mut rec = local::records(&hub).into_iter().find(|r| r.pid == Some(me.pid) && r.running() == Some(true));
    if rec.is_none() {
        // An agent cb started has its session already; what runs under another agent is that agent's.
        if std::env::var(crate::hub::SESSION_ENV).is_ok_and(|s| !matches!(s.trim(), "" | "none")) || local::here(&hub).is_some() {
            return Ok(());
        }
        if event == "SessionEnd" || !wanted(&cfg, v, me.pid)? {
            return Ok(());
        }
        rec = Some(new_record(&cfg, &hub, v, &me)?);
    }
    let Some(rec) = rec else { return Ok(()) };

    if event == "SessionEnd" {
        // After /clear and /resume the same program goes on, and so does its place in the tree.
        if matches!(v["reason"].as_str(), Some("clear" | "resume")) {
            return Ok(());
        }
        // A started agent's end is seen by the service, which also knows about its terminal.
        if rec.kind == "hook" {
            if let Some(sid) = &rec.session {
                let c = Client::with_timeout(&cfg, HUB_TIMEOUT)?;
                match c.delete(&format!("/v1/sessions/{sid}")) {
                    Err(e) if status_of(&e).is_none() => return Err(e), // the service tries again
                    _ => {}
                }
            }
            local::remove(&rec.key);
        }
        return Ok(());
    }

    let Some(status) = status_for(event, v, &rec.status) else { return Ok(()) };
    let rec = local::change(&rec.key, |r| r.status = status.into())?.context("the record is gone")?;
    if rec.left {
        return Ok(());
    }
    let c = Client::with_timeout(&cfg, HUB_TIMEOUT)?;
    let rec = match rec.session {
        None => join(&cfg, &c, &rec)?,
        Some(_) => {
            // Often enough to keep the lease when no service runs, not at every event.
            if rec.reported_status != status || local::now() - rec.reported > 60 {
                report(&c, &rec, status)?;
            }
            rec
        }
    };
    if event == "SessionStart" && v["source"] != "clear" && rec.kind == "hook" {
        println!(
            "This session is on the Cloudbase roster as {} (role {}). `cb agent tree` shows the other agents, \
             `cb agent send <name> \"...\"` writes to one, `cb msg inbox` reads what they sent; `cb help agents` has more.",
            rec.name, rec.role
        );
    }
    Ok(())
}

/// Whether a new session belongs on the roster: switched on, interactive, and in a folder that counts.
fn wanted(cfg: &Config, v: &Value, pid: i32) -> Result<bool> {
    if !Settings::from_config(cfg)?.auto_join || cfg.get_str("node").is_none() {
        return Ok(false);
    }
    if local::arguments(pid).iter().skip(1).any(|a| a == "-p" || a == "--print") {
        return Ok(false);
    }
    let Some(root) = cfg.path("repos.root") else { return Ok(true) };
    let real = |p: &Path| p.canonicalize().unwrap_or_else(|_| p.to_path_buf());
    let cwd = real(Path::new(v["cwd"].as_str().unwrap_or("/")));
    Ok(cwd.starts_with(real(&root)) || (cfg.has_base() && cwd.starts_with(real(&cfg.base))))
}

fn new_record(cfg: &Config, hub: &str, v: &Value, p: &local::Process) -> Result<Record> {
    let start = local::started(p.pid).context("the session's process is gone")?;
    let r = Record {
        key: format!("p{}-{}", p.pid, &crate::hub::hash_token(&start)[..8]),
        hub: hub.to_string(),
        role: Settings::from_config(cfg)?.auto_role,
        kind: "hook".into(),
        cwd: v["cwd"].as_str().unwrap_or("").to_string(),
        terminal: std::env::var("HC_TERMINAL_ID").ok().filter(|t| !t.trim().is_empty()),
        pid: Some(p.pid),
        pid_start: Some(start),
        status: "idle".into(),
        started: local::now(),
        ..Default::default()
    };
    local::save(&r)?;
    Ok(r)
}

/// Puts a recorded session on the roster. Asking twice gives the same slot.
pub fn join(cfg: &Config, c: &Client, r: &Record) -> Result<Record> {
    let node = cfg.get_str("node").context("this machine has no `node` setting")?;
    let folder = Path::new(&r.cwd).file_name().map(|n| n.to_string_lossy().into_owned());
    let v = c.post(
        "/v1/agents",
        &json!({
            "role": r.role, "runtime": super::DEFAULT_RUNTIME, "node": node, "name_hint": folder, "key": format!("{node}-{}", r.key),
            "client": format!("cb {} agent hook", env!("CARGO_PKG_VERSION")), "kind": "hook",
            "terminal": r.terminal, "os_user": local::os_user(), "cwd": r.cwd, "status": r.status,
        }),
    )?;
    let text = |p: &str| v.pointer(p).and_then(Value::as_str).unwrap_or_default().to_string();
    let sid = text("/session/session");
    let updated = local::change(&r.key, |r| {
        r.session = Some(sid.clone());
        r.instance = text("/agent/id");
        r.name = text("/agent/name");
        r.reported = local::now();
        r.reported_status = r.status.clone();
    })?;
    match updated {
        Some(r) => Ok(r),
        None => {
            // It ended meanwhile.
            let _ = c.delete(&format!("/v1/sessions/{sid}"));
            bail!("the session ended while joining")
        }
    }
}

/// Tells the hub a session's status, renewing its lease and bringing a lapsed one back.
pub fn report(c: &Client, r: &Record, status: &str) -> Result<()> {
    let sid = r.session.as_deref().context("not on the roster")?;
    let kind = if r.kind == "joined" { None } else { Some(&r.kind) };
    let body = json!({ "status": status, "resume": true, "kind": kind, "terminal": r.terminal, "os_user": local::os_user(), "cwd": r.cwd });
    match c.post(&format!("/v1/sessions/{sid}/heartbeat"), &body) {
        Ok(_) => {
            local::change(&r.key, |r| {
                r.reported = local::now();
                r.reported_status = status.to_string();
            })?;
            Ok(())
        }
        Err(e) => {
            match status_of(&e) {
                // Ended on purpose (leave, kill, an admin): it stays off.
                Some(410) => drop(local::change(&r.key, |r| r.left = true)?),
                // A hub that never heard of it, e.g. a new database: a person's session joins afresh.
                Some(404) if r.kind == "hook" => drop(local::change(&r.key, |r| r.session = None)?),
                _ => {}
            }
            Err(e)
        }
    }
}

// ---- Claude Code's settings ----

/// JSON that keeps its keys in order, so merging into a person's file moves nothing.
#[derive(Debug, Clone, PartialEq)]
pub enum J {
    Leaf(Value),
    List(Vec<J>),
    Map(Vec<(String, J)>),
}

impl<'de> serde::Deserialize<'de> for J {
    fn deserialize<D: serde::Deserializer<'de>>(d: D) -> std::result::Result<J, D::Error> {
        struct V;
        impl<'de> serde::de::Visitor<'de> for V {
            type Value = J;
            fn expecting(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
                f.write_str("JSON")
            }
            fn visit_unit<E>(self) -> std::result::Result<J, E> {
                Ok(J::Leaf(Value::Null))
            }
            fn visit_bool<E>(self, b: bool) -> std::result::Result<J, E> {
                Ok(J::Leaf(b.into()))
            }
            fn visit_i64<E>(self, n: i64) -> std::result::Result<J, E> {
                Ok(J::Leaf(n.into()))
            }
            fn visit_u64<E>(self, n: u64) -> std::result::Result<J, E> {
                Ok(J::Leaf(n.into()))
            }
            fn visit_f64<E>(self, n: f64) -> std::result::Result<J, E> {
                Ok(J::Leaf(n.into()))
            }
            fn visit_str<E>(self, s: &str) -> std::result::Result<J, E> {
                Ok(J::Leaf(s.into()))
            }
            fn visit_seq<A: serde::de::SeqAccess<'de>>(self, mut a: A) -> std::result::Result<J, A::Error> {
                let mut out = Vec::new();
                while let Some(x) = a.next_element()? {
                    out.push(x);
                }
                Ok(J::List(out))
            }
            fn visit_map<A: serde::de::MapAccess<'de>>(self, mut a: A) -> std::result::Result<J, A::Error> {
                let mut out = Vec::new();
                while let Some(x) = a.next_entry()? {
                    out.push(x);
                }
                Ok(J::Map(out))
            }
        }
        d.deserialize_any(V)
    }
}

impl serde::Serialize for J {
    fn serialize<S: serde::Serializer>(&self, s: S) -> std::result::Result<S::Ok, S::Error> {
        match self {
            J::Leaf(v) => v.serialize(s),
            J::List(l) => s.collect_seq(l),
            J::Map(m) => s.collect_map(m.iter().map(|(k, v)| (k, v))),
        }
    }
}

impl J {
    fn get(&self, key: &str) -> Option<&J> {
        match self {
            J::Map(m) => m.iter().find(|(k, _)| k == key).map(|(_, v)| v),
            _ => None,
        }
    }

    fn is_ours(&self) -> bool {
        matches!(self.get("command"), Some(J::Leaf(Value::String(c))) if c.contains(MARK))
    }
}

fn leaf(v: impl Into<Value>) -> J {
    J::Leaf(v.into())
}

fn quote(p: &Path) -> String {
    format!("'{}'", p.display().to_string().replace('\'', "'\\''"))
}

/// The command in every hook. It names the base, so a config.yaml in some folder cannot take its place.
pub fn command(exe: &Path, base: &Path) -> String {
    format!("{} --base {} {MARK}", quote(exe), quote(base))
}

fn group(command: &str, secs: u64, beside: bool) -> J {
    let mut h = vec![("type".into(), leaf("command")), ("command".into(), leaf(command)), ("timeout".into(), leaf(secs))];
    if beside {
        h.push(("async".into(), leaf(true)));
    }
    J::Map(vec![("hooks".into(), J::List(vec![J::Map(h)]))])
}

/// The settings with cb's hooks as they should be (`command`: installed, None: removed).
/// None when they already are. Everything else stays exactly as it was.
pub fn merge(settings: &J, command: Option<&str>) -> Result<Option<J>> {
    let J::Map(top) = settings else { bail!("it does not hold a JSON object") };
    let old = match settings.get("hooks") {
        None => Vec::new(),
        Some(J::Map(m)) => m.clone(),
        Some(_) => bail!("its \"hooks\" is not an object"),
    };
    if old.iter().any(|(_, v)| !matches!(v, J::List(_))) {
        bail!("an event in its \"hooks\" is not a list");
    }
    let groups = |v: &J| if let J::List(l) = v { l.clone() } else { Vec::new() };
    let has_ours = |g: &J| matches!(g.get("hooks"), Some(J::List(l)) if l.iter().any(J::is_ours));
    let want = |event: &str| {
        let (_, secs, beside) = EVENTS.iter().find(|(e, _, _)| *e == event)?;
        command.map(|c| group(c, *secs, *beside))
    };
    // Already right: exactly one group of ours where wanted, and none elsewhere.
    let there = EVENTS.iter().all(|(e, _, _)| want(e).is_none() || old.iter().any(|(k, _)| k == e));
    if there
        && old.iter().all(|(e, v)| groups(v).into_iter().filter(has_ours).collect::<Vec<_>>() == want(e).into_iter().collect::<Vec<_>>())
    {
        return Ok(None);
    }
    let mut hooks: Vec<(String, J)> = Vec::new();
    for (event, v) in old {
        let before = groups(&v);
        let mut after: Vec<J> = Vec::new();
        for g in &before {
            if !has_ours(g) {
                after.push(g.clone());
                continue;
            }
            // A hook of the person's own may share the group.
            let J::Map(mut m) = g.clone() else { continue };
            let mut left = false;
            for (k, v) in &mut m {
                if let (true, J::List(l)) = (k == "hooks", v) {
                    l.retain(|h| !h.is_ours());
                    left = !l.is_empty();
                }
            }
            if left {
                after.push(J::Map(m));
            }
        }
        // An event that held only ours goes; one the person left empty stays.
        if !after.is_empty() || before.is_empty() {
            hooks.push((event, J::List(after)));
        }
    }
    for (event, _, _) in EVENTS {
        let Some(g) = want(event) else { continue };
        match hooks.iter_mut().find(|(k, _)| k == event) {
            Some((_, J::List(l))) => l.push(g),
            _ => hooks.push((event.to_string(), J::List(vec![g]))),
        }
    }
    let mut out = top.clone();
    match (out.iter().position(|(k, _)| k == "hooks"), hooks.is_empty()) {
        (Some(i), true) => drop(out.remove(i)),
        (Some(i), false) => out[i].1 = J::Map(hooks),
        (None, _) => out.push(("hooks".into(), J::Map(hooks))),
    }
    Ok(Some(J::Map(out)))
}

/// `$CLAUDE_CONFIG_DIR/settings.json`, default ~/.claude/settings.json.
pub fn settings_path() -> Option<PathBuf> {
    let dir = match std::env::var_os("CLAUDE_CONFIG_DIR").filter(|v| !v.is_empty()) {
        Some(d) => PathBuf::from(d),
        None => PathBuf::from(std::env::var_os("HOME").filter(|v| !v.is_empty())?).join(".claude"),
    };
    Some(dir.join("settings.json"))
}

pub enum Change {
    None,
    /// The new text.
    Write(String),
}

/// What installing (or removing) would change in the file. An error means: leave it alone.
pub fn plan(path: &Path, command: Option<&str>) -> Result<Change> {
    let text = match std::fs::read_to_string(path) {
        Ok(t) => t,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => String::new(),
        Err(e) => return Err(e).context("it cannot be read"),
    };
    let settings: J =
        if text.trim().is_empty() { J::Map(Vec::new()) } else { serde_json::from_str(&text).context("it is not valid JSON")? };
    let Some(new) = merge(&settings, command)? else { return Ok(Change::None) };
    // Keep the file's own indentation.
    let indent = text
        .lines()
        .find_map(|l| {
            let n = l.len() - l.trim_start_matches([' ', '\t']).len();
            (n > 0).then(|| l[..n].to_string())
        })
        .unwrap_or_else(|| "  ".into());
    let mut out = Vec::new();
    let mut ser = serde_json::Serializer::with_formatter(&mut out, serde_json::ser::PrettyFormatter::with_indent(indent.as_bytes()));
    serde::Serialize::serialize(&new, &mut ser)?;
    let mut out = String::from_utf8(out)?;
    if text.is_empty() || text.ends_with('\n') {
        out.push('\n');
    }
    Ok(Change::Write(out))
}

/// Replaces the file whole, through a link if it is one, keeping its mode.
pub fn write(path: &Path, text: &str) -> Result<()> {
    let real = path.canonicalize().unwrap_or_else(|_| path.to_path_buf());
    let dir = real.parent().context("no folder")?;
    std::fs::create_dir_all(dir)?;
    let tmp = dir.join(format!(".settings.json.cb{}", std::process::id()));
    std::fs::write(&tmp, text)?;
    if let Some(m) = crate::util::mode(&real) {
        crate::util::set_mode(&tmp, m)?;
    }
    std::fs::rename(&tmp, &real).map_err(|e| {
        let _ = std::fs::remove_file(&tmp);
        e.into()
    })
}

/// Whether Claude Code is told to run no hooks at all.
pub fn all_disabled(path: &Path) -> bool {
    let v: Option<Value> = std::fs::read_to_string(path).ok().and_then(|t| serde_json::from_str(&t).ok());
    v.is_some_and(|v| v["disableAllHooks"] == true)
}

#[cfg(test)]
mod tests {
    use super::*;

    const MINE: &str = r#"{
    "theme": "dark",
    "hooks": {
        "Stop": [{ "hooks": [{ "type": "command", "command": "say done" }] }],
        "PreToolUse": []
    },
    "a": 1.5
}
"#;

    fn apply(text: &str, command: Option<&str>) -> String {
        let d = tempfile::tempdir().unwrap();
        let p = d.path().join("settings.json");
        std::fs::write(&p, text).unwrap();
        match plan(&p, command).unwrap() {
            Change::None => text.to_string(),
            Change::Write(t) => t,
        }
    }

    #[test]
    fn installs_once_and_removes_only_its_own() {
        let cmd = command(Path::new("/opt/it's/cb"), Path::new("/b"));
        assert_eq!(cmd, "'/opt/it'\\''s/cb' --base '/b' agent hook --managed");
        let on = apply(MINE, Some(&cmd));
        assert!(on.contains("say done") && on.contains("SessionStart") && on.starts_with("{\n    \"theme\""), "{on}");
        assert_eq!(on.matches(MARK).count(), EVENTS.len());
        assert_eq!(apply(&on, Some(&cmd)), on, "a second run changes nothing");
        let moved = apply(&on, Some(&command(Path::new("/new/cb"), Path::new("/b"))));
        assert_eq!(moved.matches(MARK).count(), EVENTS.len(), "an old command is replaced, not added to");
        let off: Value = serde_json::from_str(&apply(&on, None)).unwrap();
        assert_eq!(off, serde_json::from_str::<Value>(MINE).unwrap(), "back to how it was");
        assert_eq!(apply(MINE, None), MINE);
        assert_eq!(apply("", None), "");
        assert_eq!(apply(&apply("{}", Some(&cmd)), None).trim(), "{}");
    }

    #[test]
    fn a_hook_sharing_our_group_survives() {
        let t = format!(r#"{{"hooks":{{"Stop":[{{"hooks":[{{"command":"x {MARK}"}},{{"command":"mine"}}]}}]}}}}"#);
        let v: Value = serde_json::from_str(&apply(&t, None)).unwrap();
        assert_eq!(v, json!({ "hooks": { "Stop": [{ "hooks": [{ "command": "mine" }] }] } }));
    }

    #[test]
    fn a_file_it_cannot_read_is_left_alone() {
        let d = tempfile::tempdir().unwrap();
        let p = d.path().join("settings.json");
        for t in ["{ // comment\n}", "[]", r#"{"hooks": []}"#, r#"{"hooks": {"Stop": {}}}"#] {
            std::fs::write(&p, t).unwrap();
            assert!(plan(&p, Some("x")).is_err(), "{t}");
        }
    }

    #[test]
    fn events_and_statuses() {
        let n = |t: &str| json!({ "notification_type": t });
        assert_eq!(status_for("UserPromptSubmit", &json!({}), "idle"), Some("working"));
        assert_eq!(status_for("Stop", &json!({}), "working"), Some("idle"));
        assert_eq!(status_for("Notification", &n("permission_prompt"), "working"), Some("blocked"));
        assert_eq!(status_for("Notification", &n("auth_success"), "working"), None);
        assert_eq!(status_for("PostToolUse", &json!({}), "blocked"), Some("working"));
        assert_eq!(status_for("PostToolUse", &json!({}), "working"), None);
        assert_eq!(status_for("SessionStart", &json!({ "source": "compact" }), "working"), None);
    }
}
