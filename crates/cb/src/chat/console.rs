//! The console adapter (`chat.adapter: console`): a chat on stdin and stdout, for trying `cb chat`
//! without Discord and for tests. Every action is one JSON line on stdout; every line on stdin is
//! one message from a person, e.g.
//! `{"place": "t3", "message": "m1", "user": "42", "name": "Alex", "text": "hi", "mentioned": true}`.

use super::{Chat, Incoming, Input, PostError};
use anyhow::Result;
use serde_json::json;
use std::io::{BufRead, Write};
use std::sync::mpsc::Sender;

pub struct Console {
    channels: Vec<(String, String)>,
    next: u32,
}

impl Console {
    /// Starts reading stdin; each line that parses goes to the adapter's loop.
    pub fn start(tx: Sender<Input>) -> Console {
        std::thread::spawn(move || {
            for line in std::io::stdin().lock().lines().map_while(Result::ok) {
                if line.trim().is_empty() {
                    continue;
                }
                match serde_json::from_str::<Incoming>(&line) {
                    Ok(m) => {
                        if tx.send(Input::Incoming(m)).is_err() {
                            break;
                        }
                    }
                    Err(e) => eprintln!("cb chat: console: not a message ({e}): {line}"),
                }
            }
        });
        Console { channels: Vec::new(), next: 0 }
    }

    fn say(&self, v: serde_json::Value) {
        let mut out = std::io::stdout().lock();
        let _ = writeln!(out, "{v}");
        let _ = out.flush();
    }
}

impl Chat for Console {
    fn name(&self) -> &str {
        "console"
    }
    fn channel(&mut self, name: &str, topic: &str) -> Result<String> {
        if let Some((_, id)) = self.channels.iter().find(|(n, _)| n == name) {
            return Ok(id.clone());
        }
        self.next += 1;
        let id = format!("c{}", self.next);
        self.channels.push((name.into(), id.clone()));
        self.say(json!({ "channel": id, "name": name, "topic": topic }));
        Ok(id)
    }
    fn thread(&mut self, channel: &str, name: &str) -> Result<String> {
        self.next += 1;
        let id = format!("t{}", self.next);
        self.say(json!({ "thread": id, "channel": channel, "name": name }));
        Ok(id)
    }
    fn post(&mut self, place: &str, text: &str, reply_to: Option<&str>) -> Result<(), PostError> {
        self.say(json!({ "post": place, "text": text, "reply_to": reply_to }));
        Ok(())
    }
    fn post_user(&mut self, user: &str, text: &str) -> Result<(), PostError> {
        self.say(json!({ "dm": user, "text": text }));
        Ok(())
    }
    fn ack(&mut self, place: &str, message: &str) -> Result<()> {
        self.say(json!({ "ack": message, "place": place }));
        Ok(())
    }
}
