//! The chat adapter's rules, written once over the [`Hub`] and [`Chat`] traits:
//!
//! - **out:** a `message.sent` event to `task:<id>` is posted in the task's thread, one to
//!   `chat:<adapter>.<place>` in that place; events whose kind is in `chat.events` go to their task's
//!   thread, else their project's channel, else the home channel. A task's thread is made on demand
//!   in its project's channel, a project's channel by its code; the map lives in the hub.
//! - **sensitivity:** anything above `chat.post_up_to` (at most personal) is posted as a pointer
//!   only, and its content is never even fetched.
//! - **in:** a message in a task's thread, one that mentions the bot, or a direct message, from a
//!   user in `chat.allow`, becomes a hub message to `role:<chat.role>`, with the thread's task and a
//!   `reply_to` back to it. Anything else is ignored.

use super::{Chat, ChatSettings, Hub, Incoming, PostError};
use crate::hub::store::{kind_matches, level, ChatPlace};
use anyhow::Result;
use serde_json::{json, Value};
use std::collections::HashMap;

/// Discord's limit is 2000 characters; stay under it.
const MAX_POST: usize = 1900;

/// Where a post goes.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Target {
    Task(String),
    Project(String),
    Home,
    /// A place named by a `chat:` address: `<channel>`, `<channel>.<message>` or `user.<id>`.
    Direct(String),
}

pub struct Bridge<H: Hub, C: Chat> {
    pub hub: H,
    pub chat: C,
    s: ChatSettings,
    /// (kind, key) -> place, as saved in the hub.
    by_key: HashMap<(String, String), ChatPlace>,
    /// place -> what it is (None: a place the hub knows nothing about).
    by_place: HashMap<String, Option<ChatPlace>>,
}

fn get<'a>(v: &'a Value, k: &str) -> &'a str {
    v.get(k).and_then(Value::as_str).unwrap_or("")
}

/// Cuts text to `max` characters, marking the cut.
pub fn cut(text: &str, max: usize) -> String {
    if text.chars().count() <= max {
        return text.to_string();
    }
    let mut t: String = text.chars().take(max.saturating_sub(1)).collect();
    t.push('…');
    t
}

/// The project a task belongs to by its id: `base-12` is in `base`.
pub fn project_of(task: &str) -> Option<String> {
    let (code, n) = task.rsplit_once('-')?;
    (!code.is_empty() && !n.is_empty() && n.chars().all(|c| c.is_ascii_digit() || c == '.')).then(|| code.to_string())
}

/// A channel name a chat accepts: lowercase letters, digits and dashes.
fn channel_name(code: &str) -> String {
    let n: String = code.to_lowercase().chars().map(|c| if c.is_ascii_alphanumeric() { c } else { '-' }).collect();
    cut(n.trim_matches('-'), 90)
}

impl<H: Hub, C: Chat> Bridge<H, C> {
    pub fn new(hub: H, chat: C, s: ChatSettings) -> Self {
        Bridge { hub, chat, s, by_key: HashMap::new(), by_place: HashMap::new() }
    }

    fn may_post(&self, sensitivity: &str) -> bool {
        level(sensitivity) <= level(&self.s.post_up_to)
    }

    fn wants(&self, kind: &str) -> bool {
        self.s.events.iter().any(|f| kind_matches(Some(f), kind))
    }

    /// Handles one hub event. Returns whether it posted anything.
    pub fn on_event(&mut self, e: &Value) -> Result<bool> {
        let kind = get(e, "kind");
        let sensitivity = e.get("sensitivity").and_then(Value::as_str).unwrap_or("private");
        let id = e.get("id").and_then(Value::as_i64).unwrap_or(0);
        let data = e.get("data").cloned().unwrap_or(Value::Null);
        if kind == "message.sent" {
            let to = get(&data, "to");
            let target = if let Some(t) = to.strip_prefix("task:") {
                Target::Task(t.to_string())
            } else if let Some((adapter, rest)) = to.strip_prefix("chat:").and_then(|c| c.split_once('.')) {
                if adapter != self.chat.name() {
                    return Ok(false);
                }
                Target::Direct(rest.to_string())
            } else {
                return Ok(false);
            };
            let mid = data.get("message").and_then(Value::as_i64).unwrap_or(0);
            let text = if self.may_post(sensitivity) {
                match self.hub.message(mid)? {
                    Some(m) => format_message(&m),
                    None => return Ok(false),
                }
            } else {
                format!("🔒 A {sensitivity} message to {to} (#{mid}) is not posted here. Read it with `cb msg show {mid}`.")
            };
            return self.deliver(&target, &text);
        }
        if !self.wants(kind) {
            return Ok(false);
        }
        let target = self.target_of_event(e)?;
        let text = if self.may_post(sensitivity) {
            format_event(e)
        } else {
            format!("🔒 A {sensitivity} `{kind}` event (#{id}) is not posted here. See it with `cb events --since {} --limit 1`.", id - 1)
        };
        self.deliver(&target, &text)
    }

    fn target_of_event(&self, e: &Value) -> Result<Target> {
        if let Some(t) = e.get("task").and_then(Value::as_str) {
            return Ok(Target::Task(t.to_string()));
        }
        if let Some(w) = e.get("work").and_then(Value::as_str) {
            if let Some(work) = self.hub.work(w)? {
                if let Some(t) = work.get("task").and_then(Value::as_str) {
                    return Ok(Target::Task(t.to_string()));
                }
                if get(&work, "kind") == "task" {
                    return Ok(Target::Task(w.to_string()));
                }
                if let Some(p) = work.get("project").and_then(Value::as_str) {
                    return Ok(Target::Project(p.to_string()));
                }
            }
        }
        if let Some(p) = e.get("data").and_then(|d| d.get("project")).and_then(Value::as_str) {
            return Ok(Target::Project(p.to_string()));
        }
        Ok(Target::Home)
    }

    /// Posts, making the place if needed. A place that turns out to be gone is made again once.
    fn deliver(&mut self, target: &Target, text: &str) -> Result<bool> {
        let text = cut(text, MAX_POST);
        if let Target::Direct(rest) = target {
            let r = if let Some(user) = rest.strip_prefix("user.") {
                if !self.s.allow.iter().any(|a| a == user) {
                    eprintln!("cb chat: not posting to user {user}: only users in chat.allow get direct messages");
                    return Ok(false);
                }
                self.chat.post_user(user, &text)
            } else {
                let (place, reply) = match rest.split_once('.') {
                    Some((p, m)) => (p, Some(m)),
                    None => (rest.as_str(), None),
                };
                self.chat.post(place, &text, reply)
            };
            return match r {
                Ok(()) => Ok(true),
                Err(PostError::Gone) => {
                    eprintln!("cb chat: chat:{}.{rest} no longer exists; message dropped", self.chat.name());
                    Ok(false)
                }
                Err(PostError::Other(e)) => Err(e),
            };
        }
        for fresh in [false, true] {
            let place = self.place_for(target, fresh)?;
            match self.chat.post(&place, &text, None) {
                Ok(()) => return Ok(true),
                Err(PostError::Gone) if !fresh => {
                    eprintln!("cb chat: the place for {target:?} is gone; making a new one");
                }
                Err(PostError::Gone) => anyhow::bail!("the new place for {target:?} is gone too"),
                Err(PostError::Other(e)) => return Err(e),
            }
        }
        unreachable!("the loop returns")
    }

    fn known(&mut self, kind: &str, key: &str) -> Result<Option<ChatPlace>> {
        let k = (kind.to_string(), key.to_string());
        if let Some(p) = self.by_key.get(&k) {
            return Ok(Some(p.clone()));
        }
        let found = self.hub.places(self.chat.name(), Some(kind), Some(key), None)?.into_iter().next();
        if let Some(p) = &found {
            self.remember(p.clone());
        }
        Ok(found)
    }

    fn remember(&mut self, p: ChatPlace) {
        self.by_place.insert(p.place.clone(), Some(p.clone()));
        self.by_key.insert((p.kind.clone(), p.key.clone()), p);
    }

    fn save(&mut self, kind: &str, key: &str, place: String, parent: Option<String>) -> Result<String> {
        let p = ChatPlace { adapter: self.chat.name().to_string(), kind: kind.into(), key: key.into(), place: place.clone(), parent };
        self.hub.save_place(&p)?;
        self.remember(p);
        Ok(place)
    }

    /// The chat place for a target: a known one, or a new one (always new when `fresh`).
    fn place_for(&mut self, target: &Target, fresh: bool) -> Result<String> {
        match target {
            Target::Home => {
                if !fresh {
                    if let Some(p) = self.known("home", "home")? {
                        return Ok(p.place);
                    }
                }
                let home = self.s.home.clone();
                let id = self.chat.channel(&home, "Posts from the Cloudbase hub that belong to no project.")?;
                self.save("home", "home", id, None)
            }
            Target::Project(code) => {
                if !fresh {
                    if let Some(p) = self.known("project", code)? {
                        return Ok(p.place);
                    }
                }
                let id = self
                    .chat
                    .channel(&channel_name(code), &format!("Project {code}: one thread per task. Posts from the Cloudbase hub."))?;
                self.save("project", code, id, None)
            }
            Target::Task(task) => {
                if !fresh {
                    if let Some(p) = self.known("task", task)? {
                        return Ok(p.place);
                    }
                }
                let work = self.hub.work(task)?;
                let project =
                    work.as_ref().and_then(|w| w.get("project")).and_then(Value::as_str).map(str::to_string).or_else(|| project_of(task));
                let channel = match project {
                    Some(p) => self.place_for(&Target::Project(p), false)?,
                    None => self.place_for(&Target::Home, false)?,
                };
                let title = work.as_ref().map(|w| get(w, "title").to_string()).filter(|t| !t.is_empty());
                let name = match title {
                    Some(t) => cut(&format!("{task}: {t}"), 90),
                    None => task.clone(),
                };
                let id = self.chat.thread(&channel, &name)?;
                self.save("task", task, id, Some(channel))
            }
            Target::Direct(_) => unreachable!("direct places are posted to as they are"),
        }
    }

    /// What the hub knows about a chat place, if anything.
    fn what_is(&mut self, place: &str) -> Result<Option<ChatPlace>> {
        if let Some(p) = self.by_place.get(place) {
            return Ok(p.clone());
        }
        let found = self.hub.places(self.chat.name(), None, None, Some(place))?.into_iter().next();
        self.by_place.insert(place.to_string(), found.clone());
        Ok(found)
    }

    /// Handles one message from the chat. Returns whether it was relayed to the hub.
    pub fn on_incoming(&mut self, m: &Incoming) -> Result<bool> {
        if m.from_bot || m.text.trim().is_empty() {
            return Ok(false);
        }
        let place = if m.direct { None } else { self.what_is(&m.place)? };
        let task = place.as_ref().filter(|p| p.kind == "task").map(|p| p.key.clone());
        if task.is_none() && !m.mentioned && !m.direct {
            return Ok(false);
        }
        if !self.s.allow.iter().any(|a| a == &m.user) {
            eprintln!("cb chat: ignored a message from user {}, who is not in chat.allow", m.user);
            return Ok(false);
        }
        let body = match place.as_ref().filter(|p| p.kind == "project") {
            Some(p) => format!("[#{}] {}", p.key, m.text.trim()),
            None => m.text.trim().to_string(),
        };
        let name: String = m.name.chars().filter(|c| !c.is_control()).take(80).collect();
        let author = format!("{}:{} ({name})", self.chat.name(), m.user);
        let reply_to = format!("chat:{}.{}.{}", self.chat.name(), m.place, m.message);
        self.hub.send(&json!({
            "to": format!("role:{}", self.s.role),
            "body": body,
            "task": task,
            "reply_to": reply_to,
            "author": author,
            "sensitivity": self.s.sensitivity,
        }))?;
        if let Err(e) = self.chat.ack(&m.place, &m.message) {
            eprintln!("cb chat: could not mark the message as passed on: {e:#}");
        }
        Ok(true)
    }
}

/// A hub message as a post: who sent it, then its text.
fn format_message(m: &Value) -> String {
    let who = match m.get("author").and_then(Value::as_str) {
        Some(a) => a.to_string(),
        None => get(m, "sender").to_string(),
    };
    format!("**{who}**: {}", get(m, "body"))
}

/// An event as a post.
fn format_event(e: &Value) -> String {
    let kind = get(e, "kind");
    let data = e.get("data").cloned().unwrap_or(Value::Null);
    let work = e.get("work").and_then(Value::as_str).map(|w| format!("**{w}** ")).unwrap_or_default();
    let result = data.get("result").and_then(Value::as_str).map(|r| format!(": {r}")).unwrap_or_default();
    match kind {
        "work.done" => format!("✅ {work}done{result}"),
        "work.failed" => format!("❌ {work}failed{result}"),
        _ => {
            let mut parts = Vec::new();
            if let Some(t) = data.get("text").and_then(Value::as_str) {
                parts.push(t.to_string());
            }
            if let Value::Object(m) = &data {
                for (k, v) in m {
                    if k == "text" || k == "project" || v.is_null() {
                        continue;
                    }
                    let v = match v {
                        Value::String(s) => s.clone(),
                        other => other.to_string(),
                    };
                    parts.push(format!("{k}: {}", cut(&v, 200)));
                }
            }
            let icon = if kind.starts_with("hook.") { "🔔 " } else { "" };
            let rest = if parts.is_empty() { String::new() } else { format!(" — {}", parts.join(", ")) };
            format!("{icon}`{kind}` {work}by {}{rest}", get(e, "actor"))
        }
    }
}

#[cfg(test)]
pub mod tests {
    use super::*;
    use std::cell::RefCell;

    /// A hub in memory: messages and work by id, the place map, and what was sent.
    #[derive(Default)]
    pub struct FakeHub {
        pub messages: HashMap<i64, Value>,
        pub work: HashMap<String, Value>,
        pub places: RefCell<Vec<ChatPlace>>,
        pub sent: RefCell<Vec<Value>>,
        pub fetched: RefCell<Vec<i64>>,
    }

    impl Hub for FakeHub {
        fn message(&self, id: i64) -> Result<Option<Value>> {
            self.fetched.borrow_mut().push(id);
            Ok(self.messages.get(&id).cloned())
        }
        fn work(&self, id: &str) -> Result<Option<Value>> {
            Ok(self.work.get(id).cloned())
        }
        fn places(&self, adapter: &str, kind: Option<&str>, key: Option<&str>, place: Option<&str>) -> Result<Vec<ChatPlace>> {
            Ok(self
                .places
                .borrow()
                .iter()
                .filter(|p| {
                    p.adapter == adapter
                        && kind.is_none_or(|k| p.kind == k)
                        && key.is_none_or(|k| p.key == k)
                        && place.is_none_or(|x| p.place == x)
                })
                .cloned()
                .collect())
        }
        fn save_place(&self, p: &ChatPlace) -> Result<()> {
            let mut all = self.places.borrow_mut();
            all.retain(|x| !(x.adapter == p.adapter && x.kind == p.kind && x.key == p.key));
            all.push(p.clone());
            Ok(())
        }
        fn send(&self, m: &Value) -> Result<Value> {
            self.sent.borrow_mut().push(m.clone());
            Ok(json!({ "id": 1 }))
        }
    }

    /// A chat in memory: channels by name, threads, posts, and places that have been deleted.
    #[derive(Default)]
    pub struct FakeChat {
        pub channels: Vec<(String, String)>,
        pub threads: Vec<(String, String, String)>,
        pub posts: Vec<(String, String, Option<String>)>,
        pub dms: Vec<(String, String)>,
        pub acks: Vec<String>,
        pub gone: Vec<String>,
        next: u32,
    }

    impl FakeChat {
        fn id(&mut self, prefix: &str) -> String {
            self.next += 1;
            format!("{prefix}{}", self.next)
        }
        pub fn texts(&self) -> Vec<String> {
            self.posts.iter().map(|p| p.1.clone()).collect()
        }
    }

    impl Chat for FakeChat {
        fn name(&self) -> &str {
            "fake"
        }
        fn channel(&mut self, name: &str, _topic: &str) -> Result<String> {
            if let Some((_, id)) = self.channels.iter().find(|(n, id)| n == name && !self.gone.contains(id)) {
                return Ok(id.clone());
            }
            let id = self.id("c");
            self.channels.push((name.into(), id.clone()));
            Ok(id)
        }
        fn thread(&mut self, channel: &str, name: &str) -> Result<String> {
            let id = self.id("t");
            self.threads.push((channel.into(), name.into(), id.clone()));
            Ok(id)
        }
        fn post(&mut self, place: &str, text: &str, reply_to: Option<&str>) -> Result<(), PostError> {
            if self.gone.iter().any(|g| g == place) {
                return Err(PostError::Gone);
            }
            self.posts.push((place.into(), text.into(), reply_to.map(str::to_string)));
            Ok(())
        }
        fn post_user(&mut self, user: &str, text: &str) -> Result<(), PostError> {
            self.dms.push((user.into(), text.into()));
            Ok(())
        }
        fn ack(&mut self, _place: &str, message: &str) -> Result<()> {
            self.acks.push(message.into());
            Ok(())
        }
    }

    pub fn settings() -> ChatSettings {
        ChatSettings {
            adapter: "fake".into(),
            server: Some("1".into()),
            category: None,
            token_file: "secrets/discord-bot-token".into(),
            role: "dispatcher".into(),
            allow: vec!["42".into()],
            events: vec!["work.done".into(), "work.failed".into(), "sync.conflict".into(), "hook.*".into()],
            post_up_to: "personal".into(),
            sensitivity: "personal".into(),
            home: "hub".into(),
        }
    }

    fn bridge() -> Bridge<FakeHub, FakeChat> {
        let mut hub = FakeHub::default();
        hub.work.insert("base-7".into(), json!({ "id": "base-7", "kind": "task", "title": "Ship the adapter", "project": "base" }));
        hub.work.insert("w-1".into(), json!({ "id": "w-1", "kind": "ticket", "title": "Fix it", "task": "base-7" }));
        hub.work.insert("w-2".into(), json!({ "id": "w-2", "kind": "ticket", "title": "Loose", "project": "life" }));
        hub.messages.insert(5, json!({ "id": 5, "sender": "builder.claude.box1.ab12", "body": "PR is up", "sensitivity": "personal" }));
        hub.messages.insert(6, json!({ "id": 6, "sender": "dispatcher.hermes.vps.x", "body": "On it", "sensitivity": "open" }));
        Bridge::new(hub, FakeChat::default(), settings())
    }

    fn msg_event(id: i64, to: &str, message: i64, sensitivity: &str) -> Value {
        json!({ "id": id, "kind": "message.sent", "actor": "x", "sensitivity": sensitivity, "data": { "message": message, "to": to } })
    }

    #[test]
    fn task_messages_go_to_a_thread_made_once_in_the_project_channel() {
        let mut b = bridge();
        assert!(b.on_event(&msg_event(1, "task:base-7", 5, "personal")).unwrap());
        assert!(b.on_event(&msg_event(2, "task:base-7", 6, "open")).unwrap());
        assert_eq!(b.chat.channels, vec![("base".to_string(), "c1".to_string())]);
        assert_eq!(b.chat.threads, vec![("c1".to_string(), "base-7: Ship the adapter".to_string(), "t2".to_string())]);
        assert_eq!(b.chat.posts[0], ("t2".into(), "**builder.claude.box1.ab12**: PR is up".into(), None));
        assert_eq!(b.chat.posts.len(), 2);
        let saved = b.hub.places.borrow().clone();
        assert!(saved.contains(&ChatPlace {
            adapter: "fake".into(),
            kind: "task".into(),
            key: "base-7".into(),
            place: "t2".into(),
            parent: Some("c1".into())
        }));

        // A restarted adapter finds the map in the hub instead of making new places.
        let mut again = Bridge::new(std::mem::take(&mut b.hub), FakeChat::default(), settings());
        again.on_event(&msg_event(3, "task:base-7", 5, "personal")).unwrap();
        assert!(again.chat.threads.is_empty() && again.chat.posts[0].0 == "t2");
    }

    #[test]
    fn private_content_is_never_fetched_or_posted() {
        let mut b = bridge();
        b.hub.messages.insert(9, json!({ "id": 9, "sender": "x", "body": "the secret", "sensitivity": "private" }));
        assert!(b.on_event(&msg_event(1, "task:base-7", 9, "private")).unwrap());
        let posted = b.chat.texts().join("\n");
        assert!(!posted.contains("the secret") && posted.contains("cb msg show 9"), "{posted}");
        assert!(b.hub.fetched.borrow().is_empty(), "the body is not even read");
        let ev = json!({ "id": 30, "kind": "hook.health", "actor": "hook:h", "sensitivity": "private", "data": { "pulse": 50 } });
        b.on_event(&ev).unwrap();
        let posted = b.chat.texts().join("\n");
        assert!(!posted.contains("pulse") && posted.contains("cb events --since 29 --limit 1"), "{posted}");

        // With post_up_to: open, personal content is a pointer too.
        let mut b = bridge();
        b.s.post_up_to = "open".into();
        b.on_event(&msg_event(1, "task:base-7", 5, "personal")).unwrap();
        b.on_event(&msg_event(2, "task:base-7", 6, "open")).unwrap();
        let posted = b.chat.texts();
        assert!(posted[0].starts_with("🔒") && posted[1].contains("On it"), "{posted:?}");
    }

    #[test]
    fn events_go_to_their_task_project_or_home() {
        let mut b = bridge();
        let done = json!({ "id": 1, "kind": "work.done", "actor": "builder", "work": "w-1", "task": "base-7", "sensitivity": "personal", "data": { "result": "merged" } });
        let failed = json!({ "id": 2, "kind": "work.failed", "actor": "builder", "work": "w-2", "sensitivity": "personal", "data": {} });
        let hook = json!({ "id": 3, "kind": "hook.github-push", "actor": "hook:gh", "sensitivity": "open", "data": { "repository": "someone/project", "project": "base" } });
        let loose =
            json!({ "id": 4, "kind": "sync.conflict", "actor": "node:box1", "sensitivity": "personal", "data": { "text": "notes/x.md" } });
        let ignored = json!({ "id": 5, "kind": "session.started", "actor": "x", "sensitivity": "personal", "data": {} });
        let internal = msg_event(6, "role:builder", 5, "personal");
        for e in [&done, &failed, &hook, &loose] {
            assert!(b.on_event(e).unwrap(), "{e}");
        }
        assert!(!b.on_event(&ignored).unwrap() && !b.on_event(&internal).unwrap(), "only chosen events and chat-bound messages");
        let names: Vec<&str> = b.chat.channels.iter().map(|c| c.0.as_str()).collect();
        assert_eq!(names, vec!["base", "life", "hub"]);
        let p = &b.chat.posts;
        assert_eq!(p[0].1, "✅ **w-1** done: merged");
        assert_eq!(p[0].0, b.chat.threads[0].2, "in the task's thread");
        assert_eq!(p[1], ("c3".into(), "❌ **w-2** failed".into(), None), "the work's project channel");
        assert_eq!(p[2].0, "c1", "the hook's project channel");
        assert!(p[2].1.starts_with("🔔 `hook.github-push`") && p[2].1.contains("repository: someone/project"), "{}", p[2].1);
        assert_eq!(p[3].0, "c4", "home");
        assert!(p[3].1.contains("notes/x.md"));
    }

    #[test]
    fn replies_go_back_where_people_wrote() {
        let mut b = bridge();
        b.on_event(&msg_event(1, "chat:fake.c9.m77", 6, "open")).unwrap();
        b.on_event(&msg_event(2, "chat:fake.c9", 6, "open")).unwrap();
        b.on_event(&msg_event(3, "chat:fake.user.42", 6, "open")).unwrap();
        b.on_event(&msg_event(4, "chat:fake.user.666", 6, "open")).unwrap();
        b.on_event(&msg_event(5, "chat:other.c9", 6, "open")).unwrap();
        assert_eq!(b.chat.posts[0], ("c9".into(), "**dispatcher.hermes.vps.x**: On it".into(), Some("m77".into())));
        assert_eq!(b.chat.posts[1].2, None);
        assert_eq!(b.chat.posts.len(), 2, "another adapter's places are left alone");
        assert_eq!(b.chat.dms, vec![("42".to_string(), "**dispatcher.hermes.vps.x**: On it".to_string())], "DMs only to allowed users");
    }

    #[test]
    fn gone_places_are_made_again() {
        let mut b = bridge();
        b.on_event(&msg_event(1, "task:base-7", 5, "personal")).unwrap();
        let first = b.chat.threads[0].2.clone();
        b.chat.gone.push(first.clone());
        b.on_event(&msg_event(2, "task:base-7", 5, "personal")).unwrap();
        assert_eq!(b.chat.threads.len(), 2);
        let second = b.chat.threads[1].2.clone();
        assert_ne!(first, second);
        assert_eq!(b.chat.posts.last().unwrap().0, second);
        assert!(b.hub.places.borrow().iter().any(|p| p.key == "base-7" && p.place == second), "the map is updated");
    }

    #[test]
    fn people_reach_the_dispatcher_only_when_they_should() {
        let mut b = bridge();
        b.on_event(&msg_event(1, "task:base-7", 5, "personal")).unwrap();
        let thread = b.chat.threads[0].2.clone();
        let channel = b.chat.channels[0].1.clone();
        let m = |place: &str, user: &str, mentioned: bool, direct: bool| Incoming {
            place: place.into(),
            message: "m1".into(),
            user: user.into(),
            name: "Alex\nAdmin".into(),
            text: "please look at this".into(),
            mentioned,
            direct,
            from_bot: false,
        };
        assert!(b.on_incoming(&m(&thread, "42", false, false)).unwrap(), "in a task thread");
        assert!(!b.on_incoming(&m(&thread, "7", false, false)).unwrap(), "not allowed");
        assert!(!b.on_incoming(&m("c-random", "42", false, false)).unwrap(), "not addressed to the bot");
        assert!(b.on_incoming(&m(&channel, "42", true, false)).unwrap(), "a mention in a project channel");
        assert!(b.on_incoming(&m("dm1", "42", false, true)).unwrap(), "a direct message");
        assert!(!b.on_incoming(&Incoming { from_bot: true, ..m(&thread, "42", true, false) }).unwrap(), "never another bot");
        let sent = b.hub.sent.borrow().clone();
        assert_eq!(sent.len(), 3);
        assert_eq!(sent[0]["to"], "role:dispatcher");
        assert_eq!(sent[0]["task"], "base-7");
        assert_eq!(sent[0]["reply_to"], format!("chat:fake.{thread}.m1"));
        assert_eq!(sent[0]["author"], "fake:42 (AlexAdmin)");
        assert_eq!(sent[0]["sensitivity"], "personal");
        assert_eq!(sent[1]["body"], "[#base] please look at this");
        assert!(sent[1]["task"].is_null() && sent[2]["task"].is_null());
        assert_eq!(b.chat.acks.len(), 3);
    }

    #[test]
    fn helpers() {
        assert_eq!(project_of("base-12").as_deref(), Some("base"));
        assert_eq!(project_of("life-admin-3").as_deref(), Some("life-admin"));
        assert_eq!(project_of("w-abc"), None);
        assert_eq!(project_of("plain"), None);
        assert_eq!(cut("abcdef", 4), "abc…");
        assert_eq!(channel_name("Base_Ops"), "base-ops");
    }
}
