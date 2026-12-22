//! Talking to a running hub: its address, this machine's token, and the current session.

use super::{SESSION_ENV, TOKEN_ENV};
use crate::config::Config;
use anyhow::{anyhow, bail, Context, Result};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::path::{Path, PathBuf};

pub const DEFAULT_TOKEN_FILE: &str = "secrets/hub-token";
/// Where `cb join` keeps the session of a caller inside the base, relative to the base (each worktree has its own).
pub const SESSION_FILE: &str = ".cb/session.json";
/// Where sessions of callers outside the base go, one file per working folder, relative to the base.
pub const SESSIONS_DIR: &str = ".cb/sessions";

pub struct Client {
    pub url: String,
    token: String,
    agent: ureq::Agent,
}

/// The session `cb join` started, as saved for later commands.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SavedSession {
    pub session: String,
    pub instance: String,
    pub role: String,
    pub hub: String,
}

/// A hub error with its HTTP status, so callers can react to e.g. 410 (lease lapsed).
#[derive(Debug)]
pub struct HubReply {
    pub status: u16,
    pub message: String,
}

impl std::fmt::Display for HubReply {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "the hub said ({}): {}", self.status, self.message)
    }
}

impl std::error::Error for HubReply {}

impl Client {
    pub fn from_config(cfg: &Config) -> Result<Client> {
        let url = cfg.get_str("hub.url").unwrap_or_else(|| super::DEFAULT_URL.into()).trim_end_matches('/').to_string();
        let token = find_token(cfg)?;
        Ok(Client::new(url, token))
    }

    /// For callers that must not wait long, such as hooks.
    pub fn with_timeout(cfg: &Config, timeout: std::time::Duration) -> Result<Client> {
        Ok(Client::build(crate::agents::local::hub_url(cfg), find_token(cfg)?, timeout))
    }

    pub fn new(url: String, token: String) -> Client {
        Client::build(url, token, std::time::Duration::from_secs(30))
    }

    fn build(url: String, token: String, timeout: std::time::Duration) -> Client {
        let agent: ureq::Agent = ureq::Agent::config_builder().http_status_as_error(false).timeout_global(Some(timeout)).build().into();
        Client { url, token, agent }
    }

    fn finish(&self, what: &str, r: Result<ureq::http::Response<ureq::Body>, ureq::Error>) -> Result<Value> {
        let mut resp = r.map_err(|e| anyhow!("cannot reach the hub at {} ({what}): {e}", self.url))?;
        let status = resp.status().as_u16();
        let body: Value = resp.body_mut().read_json().unwrap_or(Value::Null);
        if (200..300).contains(&status) {
            return Ok(body);
        }
        let message = body.get("error").and_then(Value::as_str).unwrap_or("no details").to_string();
        Err(HubReply { status, message }.into())
    }

    fn auth(&self) -> String {
        format!("Bearer {}", self.token)
    }

    pub fn get(&self, path: &str, query: &[(&str, String)]) -> Result<Value> {
        let mut req = self.agent.get(format!("{}{path}", self.url)).header("Authorization", self.auth());
        for (k, v) in query {
            req = req.query(*k, v);
        }
        self.finish(path, req.call())
    }

    pub fn post(&self, path: &str, body: &Value) -> Result<Value> {
        let r = self.agent.post(format!("{}{path}", self.url)).header("Authorization", self.auth()).send_json(body);
        self.finish(path, r)
    }

    pub fn delete(&self, path: &str) -> Result<Value> {
        let r = self.agent.delete(format!("{}{path}", self.url)).header("Authorization", self.auth()).call();
        self.finish(path, r)
    }
}

/// `CB_HUB_TOKEN`, else the file named by `hub.token_file` (default secrets/hub-token in the base).
pub fn find_token(cfg: &Config) -> Result<String> {
    if let Ok(t) = std::env::var(TOKEN_ENV) {
        if !t.trim().is_empty() {
            return Ok(t.trim().to_string());
        }
    }
    let file = cfg.get_str("hub.token_file").unwrap_or_else(|| DEFAULT_TOKEN_FILE.into());
    let path = crate::config::resolve_path(&cfg.base, &file);
    let text = std::fs::read_to_string(&path).map_err(|_| {
        anyhow!("no hub token: set {TOKEN_ENV} or put one in {} (an admin issues it with `cb hub token issue`)", path.display())
    })?;
    let t = text.trim().to_string();
    if t.is_empty() {
        bail!("{} is empty", path.display());
    }
    Ok(t)
}

/// The session file for the current folder: `.cb/session.json` for callers inside the base, otherwise
/// `.cb/sessions/<folder>-<hash>.json`, keyed by the git top-level of the current folder (or the folder itself).
pub fn session_path(cfg: &Config) -> PathBuf {
    match std::env::current_dir() {
        Ok(cwd) => session_path_for(&cfg.base, &cwd),
        Err(_) => cfg.base.join(SESSION_FILE),
    }
}

pub fn session_path_for(base: &Path, cwd: &Path) -> PathBuf {
    let canon = |p: &Path| p.canonicalize().unwrap_or_else(|_| p.to_path_buf());
    let (base_c, cwd_c) = (canon(base), canon(cwd));
    if cwd_c.starts_with(&base_c) {
        return base.join(SESSION_FILE);
    }
    let key = crate::util::git_toplevel(&cwd_c).map(|p| canon(&p)).unwrap_or(cwd_c);
    base.join(SESSIONS_DIR).join(format!("{}.json", folder_key(&key)))
}

/// `<folder name>-<first 8 hex digits of the sha256 of the full path>`: readable, and unique per folder.
pub fn folder_key(dir: &Path) -> String {
    use sha2::{Digest, Sha256};
    let name: String = dir
        .file_name()
        .map(|n| n.to_string_lossy().chars().map(|c| if c.is_ascii_alphanumeric() || "-_.".contains(c) { c } else { '_' }).collect())
        .filter(|n: &String| !n.is_empty())
        .unwrap_or_else(|| "root".into());
    let hash = Sha256::digest(dir.to_string_lossy().as_bytes());
    format!("{name}-{}", &hex::encode(hash)[..8])
}

/// The current session: `CB_SESSION` (an id), else that of the agent this command runs inside (see
/// `agents::local`), else the file `cb join` wrote. `CB_SESSION=none` means none: a person acting as
/// themselves in a folder where an agent joined.
pub fn current_session(cfg: &Config) -> Option<String> {
    if let Ok(s) = std::env::var(SESSION_ENV) {
        if s.trim() == "none" {
            return None;
        }
        if !s.trim().is_empty() {
            return Some(s.trim().to_string());
        }
    }
    if let Some(r) = crate::agents::local::here(&crate::agents::local::hub_url(cfg)) {
        // After `cb leave` it has none, whatever an older file in this folder says.
        if r.session.is_some() || r.left {
            return r.session;
        }
    }
    load_session(cfg).map(|s| s.session)
}

pub fn load_session(cfg: &Config) -> Option<SavedSession> {
    let text = std::fs::read_to_string(session_path(cfg)).ok()?;
    serde_json::from_str(&text).ok()
}

pub fn save_session(cfg: &Config, s: &SavedSession) -> Result<PathBuf> {
    if !cfg.has_base() {
        bail!("no base here to keep the session in; use {SESSION_ENV}={} for later commands", s.session);
    }
    let path = session_path(cfg);
    std::fs::create_dir_all(path.parent().expect("has a parent")).with_context(|| format!("cannot create {}", path.display()))?;
    std::fs::write(&path, serde_json::to_string_pretty(s)? + "\n").with_context(|| format!("cannot write {}", path.display()))?;
    Ok(path)
}

pub fn forget_session(cfg: &Config) {
    let _ = std::fs::remove_file(session_path(cfg));
}

pub fn need_session(cfg: &Config) -> Result<String> {
    current_session(cfg).ok_or_else(|| anyhow!("no session: run `cb join --role <role>` first (or set {SESSION_ENV})"))
}

pub fn status_of(e: &anyhow::Error) -> Option<u16> {
    e.downcast_ref::<HubReply>().map(|r| r.status)
}

// ---- live events ----

/// Which events to stream; the same filters as `GET /v1/events`.
#[derive(Debug, Clone, Default)]
pub struct StreamFilter {
    /// A kind (log), a family (work.* or work), or none for all.
    pub kind: Option<String>,
    pub work: Option<String>,
    pub task: Option<String>,
}

impl StreamFilter {
    fn query(&self) -> Vec<(&'static str, String)> {
        let mut q = Vec::new();
        for (k, v) in [("kind", &self.kind), ("work", &self.work), ("task", &self.task)] {
            if let Some(v) = v {
                q.push((k, v.clone()));
            }
        }
        q
    }
}

/// What a stream delivers.
#[derive(Debug, Clone)]
pub enum StreamItem {
    /// One event, as the JSON `GET /v1/events` returns.
    Event(Value),
    /// Every stored event after `after` has been sent; what follows is live.
    CaughtUp,
}

/// Whether to keep reading.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Flow {
    Continue,
    Stop,
}

/// Why a stream ended, and the id of the last event it delivered.
#[derive(Debug, Clone)]
pub struct StreamEnd {
    pub last: Option<i64>,
    /// True when the callback asked to stop; false when the connection ended or went quiet.
    pub stopped: bool,
    pub reason: String,
}

impl Client {
    /// Reads `GET /v1/events/stream` and hands each item to `on_item` until it returns
    /// `Flow::Stop`, the hub closes the stream, no byte (not even a keep-alive) arrives for three
    /// keep-alive intervals, or `deadline` passes. Only failing to open the stream is an error
    /// (including a hub too old to stream, which answers 404); an error from `on_item` is passed on.
    pub fn stream_events(
        &self,
        after: Option<i64>,
        filter: &StreamFilter,
        deadline: Option<std::time::Instant>,
        mut on_item: impl FnMut(StreamItem) -> Result<Flow>,
    ) -> Result<StreamEnd> {
        use std::io::BufRead;
        let idle = super::stream::KEEPALIVE * 3;
        let agent: ureq::Agent = ureq::Agent::config_builder()
            .http_status_as_error(false)
            .timeout_connect(Some(std::time::Duration::from_secs(10)))
            .timeout_per_read(Some(idle))
            .timeout_global(deadline.map(|d| d.saturating_duration_since(std::time::Instant::now())))
            .build()
            .into();
        let mut req =
            agent.get(format!("{}/v1/events/stream", self.url)).header("Authorization", self.auth()).header("Accept", "text/event-stream");
        for (k, v) in filter.query() {
            req = req.query(k, v);
        }
        if let Some(a) = after {
            req = req.query("after", a.to_string());
        }
        let mut resp = req.call().map_err(|e| anyhow!("cannot reach the hub at {} (event stream): {e}", self.url))?;
        let status = resp.status().as_u16();
        if !(200..300).contains(&status) {
            let body: Value = resp.body_mut().read_json().unwrap_or(Value::Null);
            let message = body.get("error").and_then(Value::as_str).unwrap_or("no event stream here").to_string();
            return Err(HubReply { status, message }.into());
        }
        let reader = std::io::BufReader::new(resp.into_body().into_reader());
        let mut last = after;
        let mut data = String::new();
        let mut id: Option<i64> = None;
        for line in reader.lines() {
            let line = match line {
                Ok(l) => l,
                Err(e) => return Ok(StreamEnd { last, stopped: false, reason: e.to_string() }),
            };
            let flow = if line.is_empty() {
                if data.is_empty() {
                    continue;
                }
                let v: Value = serde_json::from_str(&data).unwrap_or(Value::Null);
                data.clear();
                let eid = id.take().or_else(|| v.get("id").and_then(Value::as_i64));
                if eid.is_some() {
                    last = eid;
                }
                on_item(StreamItem::Event(v))?
            } else if let Some(c) = line.strip_prefix(':') {
                if c.trim() == "caught-up" {
                    on_item(StreamItem::CaughtUp)?
                } else {
                    continue;
                }
            } else if let Some(d) = line.strip_prefix("data:") {
                if !data.is_empty() {
                    data.push('\n');
                }
                data.push_str(d.strip_prefix(' ').unwrap_or(d));
                continue;
            } else if let Some(i) = line.strip_prefix("id:") {
                id = i.trim().parse().ok();
                continue;
            } else {
                continue;
            };
            if flow == Flow::Stop {
                return Ok(StreamEnd { last, stopped: true, reason: "stopped".into() });
            }
        }
        Ok(StreamEnd { last, stopped: false, reason: "the hub closed the stream".into() })
    }

    /// The newest event id the caller may see, or 0.
    pub fn newest_event(&self) -> Result<i64> {
        let v = self.get("/v1/events", &[("limit", "1".into())])?;
        Ok(v.as_array().and_then(|a| a.last()).and_then(|e| e.get("id")).and_then(Value::as_i64).unwrap_or(0))
    }
}

/// Follows the hub's events for as long as `on_event` returns `Flow::Continue`: the wake-up loop
/// for runners and `cb events --follow`. Starts after `after` (or from now), streams, reconnects
/// from the last event it saw when a stream drops, and falls back to polling `GET /v1/events`
/// every two seconds while streaming fails, trying the stream again each minute. Returns when
/// `on_event` stops or fails, or when the hub refuses the token.
pub fn follow_events(
    c: &Client,
    after: Option<i64>,
    filter: &StreamFilter,
    mut on_event: impl FnMut(&Value) -> Result<Flow>,
) -> Result<()> {
    let mut last = match after {
        Some(a) => a,
        None => c.newest_event()?,
    };
    let mut quiet_retries = 0u32;
    loop {
        let before = last;
        let r = c.stream_events(Some(last), filter, None, |item| match item {
            StreamItem::Event(e) => {
                if let Some(id) = e.get("id").and_then(Value::as_i64) {
                    last = last.max(id);
                }
                on_event(&e)
            }
            StreamItem::CaughtUp => Ok(Flow::Continue),
        });
        match r {
            Ok(end) if end.stopped => return Ok(()),
            Ok(end) => {
                eprintln!("cb: event stream ended ({}); reconnecting", end.reason);
                // Pick up where it left off after a short pause.
                if last > before {
                    quiet_retries = 0;
                }
                quiet_retries = (quiet_retries + 1).min(5);
                std::thread::sleep(std::time::Duration::from_secs(quiet_retries as u64));
            }
            Err(e) if matches!(status_of(&e), Some(401 | 403)) => return Err(e),
            Err(e) => {
                eprintln!("cb: no event stream ({e:#}); polling instead");
                let until = std::time::Instant::now() + std::time::Duration::from_secs(60);
                while std::time::Instant::now() < until {
                    let mut q = filter.query();
                    q.push(("since", last.to_string()));
                    q.push(("limit", "500".into()));
                    match c.get("/v1/events", &q) {
                        Ok(v) => {
                            for e in v.as_array().cloned().unwrap_or_default() {
                                if let Some(id) = e.get("id").and_then(Value::as_i64) {
                                    last = last.max(id);
                                }
                                if on_event(&e)? == Flow::Stop {
                                    return Ok(());
                                }
                            }
                        }
                        Err(e) if matches!(status_of(&e), Some(401 | 403)) => return Err(e),
                        Err(e) => eprintln!("cb: polling events failed: {e:#}"),
                    }
                    std::thread::sleep(std::time::Duration::from_secs(2));
                }
            }
        }
    }
}
