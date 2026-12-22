//! `cb chat`: the chat adapter. It mirrors the hub into a chat (Discord: a channel per project, a
//! thread per task) and relays people's messages into the hub, addressed to the dispatcher role.
//! Agents never talk to the chat directly: they send hub messages to `task:<id>` or to the
//! `reply_to` a relayed message carries, and the adapter posts them. That keeps the chat
//! replaceable and the dispatcher swappable.
//!
//! - [`Chat`] is what a chat must do (find or make channels and threads, post, react), with
//!   [`discord`] and [`console`] implementations;
//! - [`Hub`] is what the adapter needs from the hub, implemented over HTTP for [`Client`];
//! - [`bridge::Bridge`] holds every rule (where things go, sensitivity, the allowlist) once, and is
//!   tested with fakes of both.

pub mod bridge;
pub mod console;
pub mod discord;

use crate::config::Config;
use crate::hub::client::{self, Client, Flow, StreamFilter};
use crate::hub::store::ChatPlace;
use anyhow::{bail, Context, Result};
use serde_json::{json, Value};
use std::path::PathBuf;
use std::sync::mpsc;

pub const DEFAULT_TOKEN_FILE: &str = "secrets/discord-bot-token";
pub const ADAPTERS: &[&str] = &["discord", "console"];

/// The `chat.*` settings.
#[derive(Debug, Clone)]
pub struct ChatSettings {
    /// discord, or console (for trying and testing: JSON lines on stdin and stdout).
    pub adapter: String,
    /// Discord: the server (guild) id.
    pub server: Option<String>,
    /// Discord: a category to make project channels in.
    pub category: Option<String>,
    pub token_file: PathBuf,
    /// The role people's messages are addressed to.
    pub role: String,
    /// The chat user ids whose messages are relayed; everyone else is ignored.
    pub allow: Vec<String>,
    /// Event kinds (or families, `hook.*`) posted besides messages.
    pub events: Vec<String>,
    /// The highest sensitivity posted in full: open or personal. Above it only a pointer is posted.
    pub post_up_to: String,
    /// The sensitivity of messages relayed from the chat.
    pub sensitivity: String,
    /// The channel for things that belong to no project.
    pub home: String,
}

impl ChatSettings {
    pub fn from_config(cfg: &Config) -> Result<ChatSettings> {
        let adapter = cfg
            .get_str("chat.adapter")
            .filter(|a| !a.trim().is_empty())
            .context("no chat adapter: set chat.adapter (discord) and chat.server in config.yaml; see `cb help chat`")?;
        if !ADAPTERS.contains(&adapter.as_str()) {
            bail!("chat.adapter {adapter:?} is not one this engine has ({})", ADAPTERS.join(", "));
        }
        let post_up_to = cfg.get_str("chat.post_up_to").unwrap_or_else(|| "personal".into());
        if !["open", "personal"].contains(&post_up_to.as_str()) {
            bail!("chat.post_up_to {post_up_to:?} must be open or personal: private content is never posted to a chat");
        }
        let sensitivity = cfg.get_str("chat.sensitivity").unwrap_or_else(|| "personal".into());
        if !crate::hub::store::LEVELS.contains(&sensitivity.as_str()) {
            bail!("chat.sensitivity {sensitivity:?} must be open, personal or private");
        }
        let role = cfg.get_str("chat.role").unwrap_or_else(|| "dispatcher".into());
        if !crate::hub::valid_id(&role) {
            bail!("chat.role {role:?} must be a role id such as dispatcher");
        }
        let home = cfg.get_str("chat.home").unwrap_or_else(|| "hub".into());
        if !crate::hub::valid_id(&home) {
            bail!("chat.home {home:?} must be a channel name in lowercase letters, digits and dashes");
        }
        Ok(ChatSettings {
            adapter,
            server: cfg.get_str("chat.server").filter(|s| !s.trim().is_empty()),
            category: cfg.get_str("chat.category").filter(|s| !s.trim().is_empty()),
            token_file: cfg.path("chat.token_file").unwrap_or_else(|| cfg.base.join(DEFAULT_TOKEN_FILE)),
            role,
            allow: cfg.get_list("chat.allow"),
            events: cfg.get_list("chat.events"),
            post_up_to,
            sensitivity,
            home,
        })
    }
}

/// A message someone wrote in the chat.
#[derive(Debug, Clone, Default, PartialEq, Eq, serde::Deserialize)]
#[serde(default)]
pub struct Incoming {
    /// The channel or thread it was written in.
    pub place: String,
    /// The chat's id of the message.
    pub message: String,
    /// The chat's id of its author.
    pub user: String,
    /// The author's display name.
    pub name: String,
    /// The text, with the mention of the bot taken out.
    pub text: String,
    /// It mentions the bot.
    pub mentioned: bool,
    /// It was sent to the bot directly (a DM).
    pub direct: bool,
    /// Its author is a bot (this adapter included): never relayed.
    pub from_bot: bool,
}

#[derive(Debug)]
pub enum PostError {
    /// The channel or thread no longer exists (deleted): the adapter makes a new one.
    Gone,
    Other(anyhow::Error),
}

impl From<anyhow::Error> for PostError {
    fn from(e: anyhow::Error) -> Self {
        PostError::Other(e)
    }
}

/// What a chat must do. Ids are the chat's own, as text.
pub trait Chat {
    /// The adapter's name, as in `chat:<name>.<place>` addresses.
    fn name(&self) -> &str;
    /// Finds the text channel with this name, or makes it. Returns its id.
    fn channel(&mut self, name: &str, topic: &str) -> Result<String>;
    /// Makes a thread in a channel. Returns its id.
    fn thread(&mut self, channel: &str, name: &str) -> Result<String>;
    /// Posts in a channel or thread, as an answer to one of its messages if given.
    fn post(&mut self, place: &str, text: &str, reply_to: Option<&str>) -> Result<(), PostError>;
    /// Posts to one person directly.
    fn post_user(&mut self, user: &str, text: &str) -> Result<(), PostError>;
    /// Marks a message as passed on to the hub (a reaction).
    fn ack(&mut self, place: &str, message: &str) -> Result<()>;
}

/// What the adapter needs from the hub.
pub trait Hub {
    /// One message by id; None when it is gone or above the adapter's clearance.
    fn message(&self, id: i64) -> Result<Option<Value>>;
    /// One piece of work; None when there is none (or it is above the adapter's clearance).
    fn work(&self, id: &str) -> Result<Option<Value>>;
    fn places(&self, adapter: &str, kind: Option<&str>, key: Option<&str>, place: Option<&str>) -> Result<Vec<ChatPlace>>;
    fn save_place(&self, p: &ChatPlace) -> Result<()>;
    /// Sends a message (the `POST /v1/messages` body).
    fn send(&self, m: &Value) -> Result<Value>;
}

/// The hub over HTTP.
pub struct HttpHub(pub Client);

fn missing_is_none(r: Result<Value>) -> Result<Option<Value>> {
    match r {
        Ok(v) => Ok(Some(v)),
        Err(e) if client::status_of(&e) == Some(404) => Ok(None),
        Err(e) => Err(e),
    }
}

impl Hub for HttpHub {
    fn message(&self, id: i64) -> Result<Option<Value>> {
        missing_is_none(self.0.get(&format!("/v1/messages/{id}"), &[]))
    }
    fn work(&self, id: &str) -> Result<Option<Value>> {
        if !crate::hub::valid_id(id) {
            return Ok(None);
        }
        missing_is_none(self.0.get(&format!("/v1/work/{id}"), &[]))
    }
    fn places(&self, adapter: &str, kind: Option<&str>, key: Option<&str>, place: Option<&str>) -> Result<Vec<ChatPlace>> {
        let mut q = vec![("adapter", adapter.to_string())];
        for (k, v) in [("kind", kind), ("key", key), ("place", place)] {
            if let Some(v) = v {
                q.push((k, v.to_string()));
            }
        }
        Ok(serde_json::from_value(self.0.get("/v1/chat/places", &q)?)?)
    }
    fn save_place(&self, p: &ChatPlace) -> Result<()> {
        self.0.post("/v1/chat/places", &serde_json::to_value(p)?)?;
        Ok(())
    }
    fn send(&self, m: &Value) -> Result<Value> {
        self.0.post("/v1/messages", m)
    }
}

/// What the adapter's main loop reads: hub events, chat messages, or a reason to stop.
pub enum Input {
    Event(Value),
    Incoming(Incoming),
    Fatal(anyhow::Error),
}

/// `cb chat`: runs until stopped, or until the hub refuses its token or the chat refuses its own.
pub fn run(cfg: &Config) -> Result<()> {
    let s = ChatSettings::from_config(cfg)?;
    let c = Client::from_config(cfg)?;
    let me = c.get("/v1/whoami", &[]).context("cannot reach the hub; check hub.url and the token (`cb doctor`)")?;
    let kind = me.get("kind").and_then(Value::as_str).unwrap_or("");
    if kind != "node" && me.get("admin").and_then(Value::as_bool) != Some(true) {
        bail!("cb chat needs a node token (an admin issues one with `cb hub token issue --node <node>`); this token is {kind}");
    }
    let clearance = me.get("clearance").and_then(Value::as_str).unwrap_or("personal").to_string();
    let (tx, rx) = mpsc::channel::<Input>();
    match s.adapter.as_str() {
        "discord" => {
            let token = read_token(&s)?;
            let (chat, _rt) = discord::Discord::start(&s, &token, tx.clone())?;
            eprintln!("cb chat: connected to Discord as the bot; relaying {} allowed user(s) to role:{}", s.allow.len(), s.role);
            serve(cfg, s, clearance, chat, tx, rx)
        }
        _ => {
            let chat = console::Console::start(tx.clone());
            serve(cfg, s, clearance, chat, tx, rx)
        }
    }
}

pub fn read_token(s: &ChatSettings) -> Result<String> {
    let t = std::fs::read_to_string(&s.token_file).with_context(|| {
        format!("no bot token: put the Discord bot's token in {} (mode 600); see `cb help chat`", crate::util::tilde(&s.token_file))
    })?;
    let t = t.trim().to_string();
    if t.is_empty() {
        bail!("{} is empty", crate::util::tilde(&s.token_file));
    }
    Ok(t)
}

fn serve<C: Chat>(
    cfg: &Config,
    s: ChatSettings,
    clearance: String,
    chat: C,
    tx: mpsc::Sender<Input>,
    rx: mpsc::Receiver<Input>,
) -> Result<()> {
    let hub = HttpHub(Client::from_config(cfg)?);
    let cursor_path = format!("/v1/chat/cursors/{}", s.adapter);
    let saved = hub.0.get(&cursor_path, &[])?.get("last_event").and_then(Value::as_i64);
    let after = match saved {
        Some(a) => a,
        None => hub.0.newest_event()?,
    };
    if clearance == "private" {
        eprintln!("cb chat: this node's clearance is private; private messages and events get a pointer only, never their content");
    }
    eprintln!("cb chat: following the hub's events after #{after}");
    let follower = Client::from_config(cfg)?;
    let ftx = tx.clone();
    std::thread::spawn(move || {
        let r = client::follow_events(&follower, Some(after), &StreamFilter::default(), |e| {
            Ok(if ftx.send(Input::Event(e.clone())).is_ok() { Flow::Continue } else { Flow::Stop })
        });
        let _ = ftx.send(Input::Fatal(r.err().unwrap_or_else(|| anyhow::anyhow!("the event stream stopped"))));
    });
    drop(tx);
    let mut bridge = bridge::Bridge::new(hub, chat, s);
    let mut last_saved = (after, std::time::Instant::now());
    for input in rx {
        match input {
            Input::Event(e) => {
                let id = e.get("id").and_then(Value::as_i64).unwrap_or(0);
                let posted = match bridge.on_event(&e) {
                    Ok(p) => p,
                    Err(err) => {
                        eprintln!("cb chat: event #{id}: {err:#}");
                        false
                    }
                };
                // Save the cursor after each post, and every 10 seconds otherwise.
                if id > last_saved.0 && (posted || last_saved.1.elapsed() > std::time::Duration::from_secs(10)) {
                    if let Err(err) = bridge.hub.0.post(&cursor_path, &json!({ "last_event": id })) {
                        eprintln!("cb chat: cannot save the event cursor: {err:#}");
                    }
                    last_saved = (id, std::time::Instant::now());
                }
            }
            Input::Incoming(m) => {
                if let Err(err) = bridge.on_incoming(&m) {
                    eprintln!("cb chat: a message from the chat could not be relayed: {err:#}");
                }
            }
            Input::Fatal(e) => return Err(e),
        }
    }
    Ok(())
}

/// For `cb doctor`: the chat settings and the bot token file, never its contents.
pub fn doctor_lines(cfg: &Config) -> Vec<(Option<bool>, String)> {
    let mut out = Vec::new();
    let s = match ChatSettings::from_config(cfg) {
        Ok(s) => s,
        Err(e) => return vec![(Some(false), format!("{e:#}"))],
    };
    out.push((Some(true), format!("adapter {}, posting to role:{} from {} allowed user(s)", s.adapter, s.role, s.allow.len())));
    if s.allow.is_empty() {
        out.push((None, "chat.allow is empty, so nobody's messages are relayed; add your chat user id".into()));
    }
    if s.adapter == "discord" {
        match &s.server {
            Some(g) if g.chars().all(|c| c.is_ascii_digit()) => out.push((Some(true), format!("Discord server {g}"))),
            Some(g) => out.push((Some(false), format!("chat.server {g:?} is not a Discord server id (digits)"))),
            None => out.push((Some(false), "chat.server is not set: the Discord server (guild) id".into())),
        }
        let shown = crate::util::tilde(&s.token_file);
        match std::fs::metadata(&s.token_file) {
            Err(_) => out.push((Some(false), format!("no bot token at {shown}; see `cb help chat` (Setting up Discord)"))),
            Ok(m) if m.len() == 0 => out.push((Some(false), format!("{shown} is empty"))),
            Ok(_) if crate::util::mode(&s.token_file).is_some_and(|m| m & 0o077 != 0) => {
                out.push((None, format!("{shown} can be read by others; run `chmod 600 {shown}`")))
            }
            Ok(_) => out.push((Some(true), format!("bot token in {shown}"))),
        }
    }
    out
}
