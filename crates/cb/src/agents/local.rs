//! What this account runs: one small file per agent in the account's state folder, and the process
//! facts behind them. The commands, the hooks and the service all read and write these files, so
//! every change goes through [`change`], under one lock.
//!
//! The service acts only on agents it finds here. What the hub says about a terminal is never used
//! to choose one, so another account cannot point this one at a terminal of its choice.

use crate::config::Config;
use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::path::PathBuf;

/// `$XDG_STATE_HOME/cloudbase/agents`, default `~/.local/state/cloudbase/agents`.
pub fn state_dir() -> Option<PathBuf> {
    let dir = match std::env::var_os("XDG_STATE_HOME").filter(|v| !v.is_empty()) {
        Some(d) => PathBuf::from(d),
        None => PathBuf::from(std::env::var_os("HOME").filter(|v| !v.is_empty())?).join(".local/state"),
    };
    Some(dir.join("cloudbase").join("agents"))
}

/// The state folder (or one inside it), made if missing, for this account's eyes only.
pub fn make_dir(sub: &str) -> Result<PathBuf> {
    let top = state_dir().context("neither XDG_STATE_HOME nor HOME is set, so there is nowhere to keep this account's agents")?;
    let dir = if sub.is_empty() { top.clone() } else { top.join(sub) };
    std::fs::create_dir_all(&dir).with_context(|| format!("cannot create {}", dir.display()))?;
    crate::util::set_mode(&top, 0o700)?;
    Ok(dir)
}

/// Writes a file only this account can read, whole or not at all.
pub fn write_private(path: &std::path::Path, text: &str) -> Result<()> {
    use std::io::Write;
    use std::os::unix::fs::OpenOptionsExt;
    let tmp = path.with_extension(format!("tmp{}", std::process::id()));
    let _ = std::fs::remove_file(&tmp);
    let mut f = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(&tmp)
        .with_context(|| format!("cannot write {}", tmp.display()))?;
    f.write_all(text.as_bytes())?;
    drop(f);
    std::fs::rename(&tmp, path).with_context(|| format!("cannot write {}", path.display()))
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
#[serde(default)]
pub struct Record {
    /// The file's name: the session for a started agent, the process for a hook-joined one.
    pub key: String,
    /// The hub it is on; a record for another hub is never used.
    pub hub: String,
    /// None while the hub could not be reached yet, or after `cb leave`.
    pub session: Option<String>,
    pub instance: String,
    pub name: String,
    pub role: String,
    /// herdr (started by cb) or hook (a person's own session).
    pub kind: String,
    pub cwd: String,
    pub terminal: Option<String>,
    pub pid: Option<i32>,
    /// When that process started, so a reused number is not mistaken for it.
    pub pid_start: Option<String>,
    /// The hooks' last word; herdr's own status wins when there is one.
    pub status: String,
    /// The person ran `cb leave`: do not put it back.
    pub left: bool,
    /// Seconds since 1970.
    pub started: i64,
    /// When the hub last heard of it, and with which status.
    pub reported: i64,
    pub reported_status: String,
}

pub fn now() -> i64 {
    chrono::Utc::now().timestamp()
}

/// An exclusive lock on a file in the state folder, held until dropped.
pub struct Lock(#[allow(dead_code)] std::fs::File);

/// Waits for the lock, or with `wait: false` gives None when someone holds it.
pub fn lock(name: &str, wait: bool) -> Result<Option<Lock>> {
    use std::os::fd::AsRawFd;
    let path = make_dir("")?.join(name);
    let f = std::fs::OpenOptions::new().create(true).truncate(false).write(true).open(&path)?;
    let r = unsafe { libc::flock(f.as_raw_fd(), if wait { libc::LOCK_EX } else { libc::LOCK_EX | libc::LOCK_NB }) };
    Ok((r == 0).then_some(Lock(f)))
}

fn valid_key(k: &str) -> bool {
    !k.is_empty() && k.chars().all(|c| c.is_ascii_alphanumeric() || c == '-')
}

fn record_path(key: &str) -> Option<PathBuf> {
    valid_key(key).then(|| state_dir().map(|d| d.join("live").join(format!("{key}.json")))).flatten()
}

/// Every agent this account runs on this hub.
pub fn records(hub: &str) -> Vec<Record> {
    let Some(dir) = state_dir().map(|d| d.join("live")) else { return Vec::new() };
    let Ok(items) = std::fs::read_dir(dir) else { return Vec::new() };
    let mut out: Vec<Record> = items
        .flatten()
        .filter(|e| e.path().extension().is_some_and(|x| x == "json"))
        .filter_map(|e| serde_json::from_str(&std::fs::read_to_string(e.path()).ok()?).ok())
        .filter(|r: &Record| r.hub == hub)
        .collect();
    out.sort_by(|a, b| a.key.cmp(&b.key));
    out
}

pub fn by_session(hub: &str, session: &str) -> Option<Record> {
    records(hub).into_iter().find(|r| r.session.as_deref() == Some(session))
}

pub fn save(r: &Record) -> Result<()> {
    let _l = lock("records.lock", true)?;
    make_dir("live")?;
    let path = record_path(&r.key).context("bad record key")?;
    write_private(&path, &serde_json::to_string_pretty(r)?)
}

/// Reads, changes and writes a record under the lock. None when it is gone.
pub fn change(key: &str, f: impl FnOnce(&mut Record)) -> Result<Option<Record>> {
    let _l = lock("records.lock", true)?;
    let path = record_path(key).context("bad record key")?;
    let Ok(text) = std::fs::read_to_string(&path) else { return Ok(None) };
    let mut r: Record = serde_json::from_str(&text).with_context(|| format!("cannot read {}", path.display()))?;
    let before = r.clone();
    f(&mut r);
    if r != before {
        write_private(&path, &serde_json::to_string_pretty(&r)?)?;
    }
    Ok(Some(r))
}

pub fn remove(key: &str) {
    if let (Ok(_l), Some(path)) = (lock("records.lock", true), record_path(key)) {
        let _ = std::fs::remove_file(path);
    }
}

// ---- processes ----

#[derive(Debug, Clone)]
pub struct Process {
    pub pid: i32,
    pub parent: i32,
    pub name: String,
}

#[cfg(target_os = "linux")]
fn stat(pid: i32) -> Option<(Process, Vec<String>)> {
    let t = std::fs::read_to_string(format!("/proc/{pid}/stat")).ok()?;
    // pid (name, which may hold spaces and brackets) state ppid ...
    let (open, close) = (t.find('(')?, t.rfind(')')?);
    let rest: Vec<String> = t[close + 1..].split_whitespace().map(str::to_string).collect();
    Some((Process { pid, parent: rest.get(1)?.parse().ok()?, name: t[open + 1..close].to_string() }, rest))
}

/// This process's parents, nearest first.
#[cfg(target_os = "linux")]
pub fn ancestors() -> Vec<Process> {
    let mut out = Vec::new();
    let mut pid = unsafe { libc::getppid() };
    while pid > 1 && out.len() < 64 {
        let Some((p, _)) = stat(pid) else { break };
        pid = p.parent;
        out.push(p);
    }
    out
}

#[cfg(not(target_os = "linux"))]
pub fn ancestors() -> Vec<Process> {
    let Ok(o) = std::process::Command::new("ps").args(["-axo", "pid=,ppid=,comm="]).output() else { return Vec::new() };
    let all: HashMap<i32, Process> = String::from_utf8_lossy(&o.stdout)
        .lines()
        .filter_map(|l| {
            let mut w = l.split_whitespace();
            let (pid, parent) = (w.next()?.parse().ok()?, w.next()?.parse().ok()?);
            let path = w.collect::<Vec<_>>().join(" ");
            Some((pid, Process { pid, parent, name: path.rsplit('/').next().unwrap_or_default().to_string() }))
        })
        .collect();
    let mut out = Vec::new();
    let mut pid = unsafe { libc::getppid() };
    while pid > 1 && out.len() < 64 {
        let Some(p) = all.get(&pid) else { break };
        pid = p.parent;
        out.push(p.clone());
    }
    out
}

/// When a process started, in a form that differs after a restart of the machine. None: not running.
#[cfg(target_os = "linux")]
pub fn started(pid: i32) -> Option<String> {
    let (_, rest) = stat(pid)?;
    if rest.first().map(String::as_str) == Some("Z") {
        return None;
    }
    let boot = std::fs::read_to_string("/proc/sys/kernel/random/boot_id").unwrap_or_default();
    Some(format!("{}@{}", rest.get(19)?, boot.trim()))
}

#[cfg(not(target_os = "linux"))]
pub fn started(pid: i32) -> Option<String> {
    let o = std::process::Command::new("ps").args(["-o", "lstart=", "-p", &pid.to_string()]).output().ok()?;
    let t = String::from_utf8_lossy(&o.stdout).trim().to_string();
    (o.status.success() && !t.is_empty()).then_some(t)
}

/// The arguments a process was started with, where the system tells.
pub fn arguments(pid: i32) -> Vec<String> {
    #[cfg(target_os = "linux")]
    {
        let b = std::fs::read(format!("/proc/{pid}/cmdline")).unwrap_or_default();
        b.split(|c| *c == 0).filter(|a| !a.is_empty()).map(|a| String::from_utf8_lossy(a).into_owned()).collect()
    }
    #[cfg(not(target_os = "linux"))]
    {
        let o = std::process::Command::new("ps").args(["-ww", "-o", "args=", "-p", &pid.to_string()]).output();
        o.map(|o| String::from_utf8_lossy(&o.stdout).split_whitespace().map(str::to_string).collect()).unwrap_or_default()
    }
}

impl Record {
    /// Whether its process still runs. None when there is no process on record.
    pub fn running(&self) -> Option<bool> {
        let pid = self.pid?;
        Some(started(pid).is_some_and(|s| self.pid_start.as_ref().is_none_or(|w| *w == s)))
    }
}

/// The agent this command runs inside: the nearest parent process on record.
pub fn here(hub: &str) -> Option<Record> {
    let recs: HashMap<i32, Record> = records(hub).into_iter().filter_map(|r| Some((r.pid?, r))).collect();
    if recs.is_empty() {
        return None;
    }
    let r = ancestors().iter().find_map(|p| recs.get(&p.pid))?;
    (r.running() == Some(true)).then(|| r.clone())
}

/// After `cb join`: the agent this runs inside now has that session. One it had joined with by itself
/// ends (its slot's name is returned). An agent in a herdr terminal gets a record, so the service
/// keeps its lease and types its messages in.
pub fn joined(c: &crate::hub::client::Client, mine: Option<Record>, s: &crate::hub::client::SavedSession, name: &str) -> Option<String> {
    let mut replaced = None;
    let mut r = match mine {
        Some(r) => {
            // Only the hook's own session is replaced; a started agent keeps the one it was given.
            if r.kind != "hook" && !r.left {
                return None;
            }
            if let Some(old) = r.session.as_ref().filter(|o| **o != s.session) {
                let _ = c.delete(&format!("/v1/sessions/{old}"));
                replaced = Some(r.name.clone());
            }
            r
        }
        None => {
            let terminal = std::env::var("HC_TERMINAL_ID").ok().filter(|t| !t.trim().is_empty())?;
            let p = super::hook::agent_process(false)?;
            let start = started(p.pid)?;
            Record {
                key: format!("p{}-{}", p.pid, &crate::hub::hash_token(&start)[..8]),
                hub: c.url.clone(),
                kind: "joined".into(),
                terminal: Some(terminal),
                pid: Some(p.pid),
                pid_start: Some(start),
                cwd: std::env::current_dir().map(|d| d.to_string_lossy().into_owned()).unwrap_or_default(),
                status: "unknown".into(),
                started: now(),
                ..Default::default()
            }
        }
    };
    r.session = Some(s.session.clone());
    r.instance = s.instance.clone();
    r.role = s.role.clone();
    r.name = if name.is_empty() { s.instance.clone() } else { name.to_string() };
    r.left = false;
    r.reported_status = String::new();
    let _ = save(&r);
    replaced
}

/// After `cb leave`: stays off the roster until it ends or joins again.
pub fn left(hub: &str, session: &str) {
    if let Some(r) = by_session(hub, session) {
        let _ = change(&r.key, |r| {
            r.session = None;
            r.left = true;
        });
    }
}

pub fn hub_url(cfg: &Config) -> String {
    cfg.get_str("hub.url").unwrap_or_else(|| crate::hub::DEFAULT_URL.into()).trim_end_matches('/').to_string()
}

/// This account's name in the operating system.
pub fn os_user() -> String {
    unsafe {
        let p = libc::getpwuid(libc::getuid());
        if !p.is_null() && !(*p).pw_name.is_null() {
            return std::ffi::CStr::from_ptr((*p).pw_name).to_string_lossy().into_owned();
        }
        format!("uid-{}", libc::getuid())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn processes() {
        let me = std::process::id() as i32;
        let start = started(me).unwrap();
        let mut r = Record { pid: Some(me), pid_start: Some(start), ..Default::default() };
        assert_eq!(r.running(), Some(true));
        r.pid_start = Some("another time".into());
        assert_eq!(r.running(), Some(false), "a reused number is not the same process");
        assert_eq!(Record::default().running(), None);
        assert!(!ancestors().is_empty());
        assert!(!arguments(me).is_empty());
        assert!(!valid_key("../x") && valid_key("s-abc"));
    }
}
