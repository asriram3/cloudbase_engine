//! `cb agent serve`: one small service per account of the operating system. It links the agents this
//! account runs to the hub: whether they live and what they do, their leases, messages typed into
//! their terminals, and requests from other machines, which it checks again against this account's
//! own settings before doing anything.

use super::herdr::{status_word, Hc, Terminal};
use super::local::{self, Record};
use super::{allowed_folder, deliver, hook, ops, spawn, Settings};
use crate::config::Config;
use crate::hub::agents::{accepts, valid_name, Request};
use crate::hub::client::{self, status_of, Client, Flow, StreamFilter};
use crate::hub::{parse_duration, valid_id};
use anyhow::{bail, Context, Result};
use serde_json::{json, Value};
use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

/// The hook itself puts a session on the roster; the service steps in after this long.
const HOOK_GRACE: i64 = 15;

/// An agent started after this round's list of terminals was made is not in it, and is not gone.
const START_GRACE: i64 = 30;

static STOP: AtomicBool = AtomicBool::new(false);

extern "C" fn on_signal(_: libc::c_int) {
    STOP.store(true, Ordering::SeqCst);
}

fn say(m: impl AsRef<str>) {
    eprintln!("cb agent serve: {}", m.as_ref());
}

struct Service {
    base: Option<PathBuf>,
    sets: Vec<String>,
    c: Arc<Client>,
    node: String,
    user: String,
    beat: i64,
    /// Sessions being typed into and requests being carried out, so a slow one holds up nothing else.
    busy: Arc<Mutex<HashSet<String>>>,
    /// What was last said about each subject, so a lasting problem is printed once.
    said: Mutex<BTreeMap<String, String>>,
}

pub fn run(base: Option<PathBuf>, sets: Vec<String>, once: bool) -> Result<()> {
    let cfg = Config::load_or_defaults(base.as_deref(), &sets)?;
    let node = cfg.get_str("node").context("this machine has no `node` setting; run `cb setup`")?;
    let c = Arc::new(Client::from_config(&cfg)?);
    let Some(_only) = local::lock("serve.lock", false)? else { bail!("cb agent serve already runs for this account") };
    unsafe {
        libc::signal(libc::SIGTERM, on_signal as *const () as libc::sighandler_t);
        libc::signal(libc::SIGINT, on_signal as *const () as libc::sighandler_t);
    }
    let beat = parse_duration(&cfg.get_str("work.heartbeat").unwrap_or_else(|| "2m".into()))?.num_seconds().max(1);
    let poll = Settings::from_config(&cfg)?.poll;
    let s = Arc::new(Service {
        // Keep to the base found now, whatever happens to the current folder.
        base: if cfg.has_base() { Some(cfg.base.clone()) } else { base },
        sets,
        c: c.clone(),
        node,
        user: local::os_user(),
        beat,
        busy: Default::default(),
        said: Default::default(),
    });
    say(format!("{} on {} at {}, every {}s", s.user, s.node, c.url, poll.as_secs()));

    let (tx, rx) = mpsc::channel();
    if !once {
        std::thread::spawn(move || {
            // Messages and requests need no wait for the next round. Without events, rounds do.
            let r = client::follow_events(&c, None, &StreamFilter::default(), |e| {
                if matches!(e["kind"].as_str(), Some("message.sent" | "agent.requested")) {
                    let _ = tx.send(());
                }
                Ok(Flow::Continue)
            });
            if let Err(e) = r {
                say(format!("no events ({e:#}); looking every {}s only", poll.as_secs()));
            }
            // Keep the channel open, or the loop below would not wait.
            loop {
                std::thread::sleep(Duration::from_secs(3600));
                let _ = tx.send(());
            }
        });
    }
    loop {
        let r = s.round();
        s.once_said("round", r.err().map(|e| format!("{e:#}")));
        if once || STOP.load(Ordering::SeqCst) {
            break;
        }
        let until = Instant::now() + poll;
        while !STOP.load(Ordering::SeqCst) && Instant::now() < until {
            if rx.recv_timeout(Duration::from_millis(500).min(until.saturating_duration_since(Instant::now()))).is_ok() {
                while rx.try_recv().is_ok() {}
                break;
            }
        }
    }
    // Let what is under way finish; the agents themselves go on without the service.
    let until = Instant::now() + Duration::from_secs(if once { 180 } else { 8 });
    while !s.busy.lock().unwrap().is_empty() && Instant::now() < until {
        std::thread::sleep(Duration::from_millis(100));
    }
    say("stopped");
    Ok(())
}

impl Service {
    /// Prints a problem when it appears or changes, and once when it is over.
    fn once_said(&self, what: &str, problem: Option<String>) {
        let mut said = self.said.lock().unwrap();
        match problem {
            Some(p) if said.get(what) != Some(&p) => {
                say(format!("{what}: {p}"));
                said.insert(what.into(), p);
            }
            None if said.remove(what).is_some() => say(format!("{what}: fine again")),
            _ => {}
        }
    }

    /// Runs something in the background unless it already runs.
    fn background(self: &Arc<Self>, key: String, f: impl FnOnce(&Service) -> Result<()> + Send + 'static) {
        if !self.busy.lock().unwrap().insert(key.clone()) {
            return;
        }
        let me = self.clone();
        std::thread::spawn(move || {
            let r = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| f(&me)));
            match r {
                Ok(r) => me.once_said(&key, r.err().map(|e| format!("{e:#}"))),
                Err(_) => say(format!("{key}: panicked")),
            }
            me.busy.lock().unwrap().remove(&key);
        });
    }

    fn round(self: &Arc<Self>) -> Result<()> {
        // Read again each time, so taking a machine off agents.accept works at once. Settings that do
        // not read accept nothing.
        let cfg = Config::load_or_defaults(self.base.as_deref(), &self.sets).context("the settings do not read")?;
        let settings = Settings::from_config(&cfg)?;

        // None: herdr cannot be asked now, so nothing is concluded about terminals.
        let (hc, terminals) = match Hc::new(&cfg).and_then(|hc| {
            hc.reachable()?;
            let t = hc.list()?;
            Ok((hc, t))
        }) {
            Ok((hc, t)) => {
                self.once_said("herdr", None);
                let t: HashMap<String, Terminal> = t.into_iter().map(|t| (t.address.clone(), t)).collect();
                (Some(Arc::new(hc)), Some(t))
            }
            Err(e) => {
                self.once_said("herdr", Some(format!("{e:#}")));
                (None, None)
            }
        };
        for r in local::records(&self.c.url) {
            if let Err(e) = self.look_after(&cfg, &r, terminals.as_ref()) {
                self.once_said(&format!("agent {}", if r.name.is_empty() { &r.key } else { &r.name }), Some(format!("{e:#}")));
            }
        }

        let host = json!({ "node": self.node, "os_user": self.user, "accept": settings.accept,
                           "runtimes": settings.accept_runtimes, "herdr": hc.is_some() });
        let v = self.c.post("/v1/agents/host", &host)?;
        for id in v["requests"].as_array().into_iter().flatten().filter_map(Value::as_str) {
            let id = id.to_string();
            self.background(format!("request {id}"), move |s| s.request(&id));
        }
        let Some(hc) = hc else { return Ok(()) };
        let waiting = v["messages"].as_object().cloned().unwrap_or_default();
        for r in local::records(&self.c.url) {
            if r.terminal.is_some() && r.session.as_ref().is_some_and(|s| waiting.contains_key(s)) {
                let hc = hc.clone();
                self.background(format!("messages for {}", r.name), move |s| deliver::pump(&s.c, &hc, &r).map(|_| ()));
            }
        }
        Ok(())
    }

    /// One agent of this account: gone, not on the roster yet, or due for a sign of life.
    fn look_after(&self, cfg: &Config, r: &Record, terminals: Option<&HashMap<String, Terminal>>) -> Result<()> {
        let terminal = r.terminal.as_ref().and_then(|t| terminals?.get(t));
        let alive = match r.running() {
            Some(a) => a,
            // Known only by its terminal; while herdr cannot be asked, it counts as alive.
            None => terminals.is_none() || terminal.is_some() || local::now() - r.started < START_GRACE,
        };
        if !alive {
            if let Some(sid) = &r.session {
                match self.c.delete(&format!("/v1/sessions/{sid}")) {
                    Err(e) if status_of(&e).is_none_or(|s| s >= 500) => return Err(e), // next round
                    _ => {}
                }
            }
            local::remove(&r.key);
            return Ok(());
        }
        if r.left {
            return Ok(());
        }
        if r.session.is_none() {
            if r.kind == "hook" && local::now() - r.started >= HOOK_GRACE {
                hook::join(cfg, &self.c, r)?;
            }
            return Ok(());
        }
        let status = match terminal.and_then(|t| t.status.as_deref()) {
            Some(s) => status_word(Some(s)),
            None => super::herdr::status_word(Some(r.status.as_str())),
        };
        if status != r.reported_status || local::now() - r.reported >= self.beat {
            hook::report(&self.c, r, status)?;
        }
        Ok(())
    }

    /// Carries out one request from elsewhere, once, and tells the hub how it went.
    fn request(&self, id: &str) -> Result<()> {
        let v = match self.c.post(&format!("/v1/agent-requests/{id}/claim"), &json!({})) {
            Err(e) if status_of(&e) == Some(409) => return Ok(()), // taken, or too late
            r => r?,
        };
        let r: Request = serde_json::from_value(v).context("a request this cb cannot read; update cb")?;
        let cfg = Config::load_or_defaults(self.base.as_deref(), &self.sets);
        let (status, result, error) = match cfg.and_then(|cfg| Ok((Settings::from_config(&cfg)?, cfg))) {
            Err(_) => ("refused", None, Some("the settings of that account do not read".to_string())),
            Ok((s, cfg)) => match self.check(&s, &r) {
                Err(e) => ("refused", None, Some(format!("{e:#}"))),
                Ok(cwd) => match self.carry_out(&cfg, &r, cwd.as_deref()) {
                    Ok(v) => ("done", Some(v), None),
                    Err(e) => ("failed", None, Some(format!("{e:#}"))),
                },
            },
        };
        say(format!(
            "{} of {} for {}:{}: {status}{}",
            r.kind,
            r.instance,
            r.from_kind,
            r.from_id,
            error.as_ref().map(|e| format!(" ({e})")).unwrap_or_default()
        ));
        self.c.post(&format!("/v1/agent-requests/{id}/finish"), &json!({ "status": status, "result": result, "error": error }))?;
        Ok(())
    }

    /// This account's own say, whatever the hub thinks. For a spawn, the folder to start in.
    fn check(&self, s: &Settings, r: &Request) -> Result<Option<PathBuf>> {
        if r.node != self.node || r.os_user != self.user {
            bail!("it is for {} on {}", r.os_user, r.node);
        }
        if !accepts(&s.accept, &r.from_kind, &r.from_id) {
            bail!("requests from {}:{} are not accepted here (agents.accept)", r.from_kind, r.from_id);
        }
        if r.kind != "spawn" {
            return Ok(None);
        }
        let text = |k: &str| r.payload[k].as_str();
        let runtime = text("runtime").unwrap_or_default();
        if !s.accept_runtimes.iter().any(|x| x == runtime) {
            bail!("the runtime {runtime} is not accepted here (agents.accept_runtimes)");
        }
        if !text("role").is_some_and(valid_id) || !text("name").is_some_and(valid_name) {
            bail!("the role or the name is not a plain word");
        }
        let cwd = match text("cwd") {
            Some(c) => crate::config::resolve_path(Path::new("/"), c),
            None => s.accept_folders.first().cloned().context("no folder is accepted here (agents.accept_folders)")?,
        };
        let Some(cwd) = allowed_folder(&s.accept_folders, &cwd) else {
            bail!("{} is not a folder accepted here (agents.accept_folders)", text("cwd").unwrap_or("the default folder"));
        };
        let live = local::records(&self.c.url).iter().filter(|r| r.kind == "herdr" && r.running() != Some(false)).count();
        if live >= s.max_live {
            bail!("this account already runs {live} started agents (agents.max_live)");
        }
        Ok(Some(cwd))
    }

    fn carry_out(&self, cfg: &Config, r: &Request, cwd: Option<&Path>) -> Result<Value> {
        let text = |k: &str| r.payload[k].as_str().unwrap_or_default();
        if r.kind != "spawn" {
            // By this account's own record, never by a terminal the request names.
            let rec = r.session.as_deref().and_then(|s| local::by_session(&self.c.url, s)).context("that agent does not run here")?;
            let lines = r.payload["lines"].as_u64().unwrap_or(0).min(5000) as u32;
            let v = ops::act(cfg, &rec, &r.kind, lines)?;
            if r.kind == "kill" {
                local::change(&rec.key, |r| r.left = true)?;
            }
            return Ok(v);
        }
        super::runtime_command(cfg, text("runtime"))?;
        let hc = Hc::new(cfg)?;
        let cwd = cwd.context("no folder")?;
        let v = self.c.post(&format!("/v1/agent-requests/{}/start", r.id), &json!({ "cwd": cwd }))?;
        let session = v["session"]["session"].as_str().context("the hub gave no session")?;
        let rec = spawn::launch(
            cfg,
            &self.c.url,
            &self.node,
            &hc,
            &spawn::Launch {
                name: text("name"),
                instance: &r.instance,
                role: text("role"),
                runtime: text("runtime"),
                session,
                cwd,
                task: text("task"),
                parent: v["parent_name"].as_str(),
                from: v["from"].as_str().unwrap_or("someone"),
                from_agent: v["from_agent"] == true,
            },
        )?;
        let _ = hook::report(&self.c, &rec, "working");
        Ok(json!({ "terminal": rec.terminal, "session": session }))
    }
}
