//! Talking to a running hub: its address, this machine's token, and the current session.

use super::{SESSION_ENV, TOKEN_ENV};
use crate::config::Config;
use anyhow::{anyhow, bail, Context, Result};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::path::PathBuf;

pub const DEFAULT_TOKEN_FILE: &str = "secrets/hub-token";
/// Where `cb join` keeps the session, relative to the base (each worktree has its own).
pub const SESSION_FILE: &str = ".cb/session.json";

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

    pub fn new(url: String, token: String) -> Client {
        let agent: ureq::Agent = ureq::Agent::config_builder()
            .http_status_as_error(false)
            .timeout_global(Some(std::time::Duration::from_secs(30)))
            .build()
            .into();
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

pub fn session_path(cfg: &Config) -> PathBuf {
    cfg.base.join(SESSION_FILE)
}

/// The current session: `CB_SESSION` (an id), else the file `cb join` wrote.
pub fn current_session(cfg: &Config) -> Option<String> {
    if let Ok(s) = std::env::var(SESSION_ENV) {
        if !s.trim().is_empty() {
            return Some(s.trim().to_string());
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
