//! `cb doctor`: checks this machine and its base. Changes nothing.

use crate::base::{FoundBy, LOCAL_CONFIG};
use crate::config::{self, Config};
use crate::lint;
use crate::report::{count, Level};
use crate::setup::PRIVATE_PATHS;
use crate::util::{self, git_ignores, git_tracked, is_git_repo, tilde};
use std::path::Path;

#[derive(PartialEq, Eq, PartialOrd, Ord, Clone, Copy)]
enum Status {
    Ok,
    Warn,
    Fail,
}

struct Doctor {
    worst: Status,
}

impl Doctor {
    fn say(&mut self, st: Status, what: &str) {
        let tag = match st {
            Status::Ok => "ok  ",
            Status::Warn => "warn",
            Status::Fail => "FAIL",
        };
        println!("  {tag} {what}");
        self.worst = self.worst.max(st);
    }
}

/// Returns true when nothing failed.
pub fn run(base: &Path, found_by: FoundBy, sets: &[String]) -> bool {
    let mut d = Doctor { worst: Status::Ok };
    println!("cb {} checking the base at {}", env!("CARGO_PKG_VERSION"), tilde(base));

    println!("\nBase and settings");
    d.say(Status::Ok, &format!("base found by {}", found_by.describe()));
    let cfg = match Config::load(base, sets) {
        Ok(c) => c,
        Err(e) => {
            d.say(Status::Fail, &format!("settings cannot be read: {e:#}"));
            return false;
        }
    };
    let findings = config::check(&cfg);
    let (e, w) = (count(&findings, Level::Error), count(&findings, Level::Warning));
    let range = config::engine_range(&cfg);
    if range.is_empty() {
        d.say(
            Status::Ok,
            &format!("engine {} is inside the base's range {}", env!("CARGO_PKG_VERSION"), cfg.get_str("engine").unwrap_or_default()),
        );
    } else {
        for f in range {
            d.say(if f.level == Level::Error { Status::Fail } else { Status::Warn }, &f.message);
        }
    }
    match (e, w) {
        (0, 0) => d.say(Status::Ok, "cb config check: no problems"),
        (0, w) => d.say(Status::Warn, &format!("cb config check: {w} warnings")),
        (e, w) => d.say(Status::Fail, &format!("cb config check: {e} errors, {w} warnings")),
    }

    println!("\nThis machine");
    if !base.join(LOCAL_CONFIG).exists() {
        d.say(Status::Warn, &format!("no {LOCAL_CONFIG}; run `cb setup`"));
    }
    match cfg.get_str("node") {
        None => d.say(Status::Warn, "no node set for this machine; run `cb setup`"),
        Some(node) => {
            let fleet = cfg.path("paths.fleet").unwrap_or_else(|| base.join("fleet"));
            if fleet.join("nodes").join(format!("{node}.md")).exists() {
                d.say(Status::Ok, &format!("node {node} has an entry in fleet/nodes/"));
            } else {
                d.say(Status::Warn, &format!("node {node} has no entry in fleet/nodes/; run `cb setup`"));
            }
        }
    }
    match util::tool_version("git") {
        Some(v) => d.say(Status::Ok, &v),
        None => d.say(Status::Fail, "git is not installed"),
    }
    pointer_check(&mut d, base);
    workspace_checks(&mut d, &cfg);

    hub_checks(&mut d, &cfg);
    hooks_checks(&mut d, &cfg);
    chat_checks(&mut d, &cfg);
    runner_checks(&mut d, &cfg);

    println!("\nSync (cb help sync)");
    for (good, msg) in crate::sync::schedule::doctor_lines(&cfg) {
        d.say(if good { Status::Ok } else { Status::Warn }, &msg);
    }

    agents_checks(&mut d, &cfg);

    println!("\nSecrets");
    if is_git_repo(base) {
        for (p, _) in PRIVATE_PATHS {
            let tracked = git_tracked(base, p);
            if !tracked.is_empty() {
                d.say(
                    Status::Fail,
                    &format!("{p} is committed to git ({}); remove it from git and rotate its secrets", tracked.join(", ")),
                );
            } else if git_ignores(base, p) {
                d.say(Status::Ok, &format!("{p} is git-ignored"));
            } else {
                d.say(Status::Fail, &format!("{p} is not git-ignored; run `cb setup`"));
            }
        }
    } else {
        d.say(Status::Warn, "the base is not a git repo, so nothing keeps secrets out of commits yet");
    }
    let secrets = base.join("secrets");
    if let Some(m) = util::mode(&secrets) {
        if m & 0o077 != 0 {
            d.say(Status::Warn, &format!("secrets/ can be read by others (mode {m:o}); run `chmod 700 secrets` or `cb setup`"));
        } else {
            d.say(Status::Ok, "secrets/ is private to its owner");
        }
    }

    wiki_checks(&mut d, &cfg);

    println!("\nEntries");
    let scan = lint::scan(&cfg);
    let findings = lint::lint(&scan, &cfg);
    let (e, w) = (count(&findings, Level::Error), count(&findings, Level::Warning));
    let msg = format!("cb lint: {} entries, {} types, {e} errors, {w} warnings", scan.entries.len(), scan.registry.types.len());
    d.say(
        if e > 0 {
            Status::Fail
        } else if w > 0 {
            Status::Warn
        } else {
            Status::Ok
        },
        &msg,
    );

    println!();
    match d.worst {
        Status::Ok => println!("All good."),
        Status::Warn => println!("Working, with warnings above."),
        Status::Fail => println!("Something needs fixing: see FAIL above."),
    }
    d.worst != Status::Fail
}

/// The agent tree on this machine: herdr, the service, the hooks, and whether the hub knows the tree.
fn agents_checks(d: &mut Doctor, cfg: &Config) {
    println!("\nAgents (cb help agents)");
    for (good, msg) in crate::agents::service::doctor_lines(cfg) {
        d.say(if good { Status::Ok } else { Status::Warn }, &msg);
    }
    // Problems with the hub itself are listed above, so only its answer matters here.
    if let Ok(c) = crate::hub::client::Client::with_timeout(cfg, std::time::Duration::from_secs(5)) {
        match c.get("/v1/agents", &[]) {
            Ok(v) => d.say(Status::Ok, &format!("the hub's tree: {} agents (`cb agent tree`)", v.as_array().map(Vec::len).unwrap_or(0))),
            Err(e) if crate::hub::client::status_of(&e) == Some(404) => {
                d.say(Status::Warn, "the hub does not know the agent tree yet; update cb there and run `cb hub migrate`")
            }
            Err(_) => {}
        }
    }
}

/// The wiki: its folders, its index, the inbox and `cb wiki lint`, briefly. Warnings only.
fn wiki_checks(d: &mut Doctor, cfg: &Config) {
    use crate::wiki::{self, IndexState};
    println!("\nWiki (cb help wiki)");
    let rel = wiki::wiki_rel(cfg);
    let missing: Vec<String> = wiki::folders(cfg).into_iter().filter(|f| !cfg.base.join(f).is_dir()).collect();
    if missing.is_empty() {
        d.say(Status::Ok, &format!("{rel}/ has its folders"));
    } else {
        d.say(Status::Warn, &format!("missing {}; `cb setup` creates them", missing.join(", ")));
        if !cfg.base.join(&rel).is_dir() {
            return;
        }
    }
    if cfg.base.join(&rel).join("RULES.md").exists() {
        d.say(Status::Ok, &format!("{rel}/RULES.md holds this base's rules (`cb wiki rules`)"));
    } else {
        d.say(Status::Ok, &format!("no {rel}/RULES.md, so the engine's default rules apply (`cb wiki rules`)"));
    }
    match wiki::index_state(cfg) {
        IndexState::Current => d.say(Status::Ok, &format!("{rel}/index.md is up to date")),
        IndexState::Missing => d.say(Status::Warn, &format!("no {rel}/index.md yet; `cb wiki index` writes it")),
        IndexState::Stale => d.say(Status::Warn, &format!("{rel}/index.md is out of date; `cb wiki index` refreshes it")),
        IndexState::Foreign => d.say(Status::Ok, &format!("{rel}/index.md is hand-written, so cb wiki index leaves it alone")),
    }
    let waiting = wiki::inbox_count(cfg);
    if waiting > 0 {
        d.say(Status::Ok, &format!("{waiting} waiting in {rel}/sources/inbox/; `cb wiki ingest` shows how to file them"));
    }
    let (bad, summary) = wiki::health(cfg);
    d.say(if bad { Status::Warn } else { Status::Ok }, &summary);
}

/// The pointer lets `cb` find the base from any folder.
fn pointer_check(d: &mut Doctor, base: &Path) {
    let Some(file) = crate::base::pointer_path() else {
        d.say(Status::Warn, "no HOME or XDG_CONFIG_HOME, so cb cannot find the base from other folders");
        return;
    };
    let shown = tilde(&file);
    match crate::base::read_pointer() {
        None => d.say(Status::Warn, &format!("no pointer at {shown}, so cb finds the base only from inside it; run `cb setup`")),
        Some(dir) if dir.canonicalize().ok().is_some_and(|d| Some(d) == base.canonicalize().ok()) => {
            d.say(Status::Ok, &format!("{shown} points at this base, so cb works from any folder"))
        }
        Some(dir) => {
            d.say(Status::Warn, &format!("{shown} points at {}, not this base; run `cb setup` here, or fix the file", tilde(&dir)))
        }
    }
}

fn workspace_checks(d: &mut Doctor, cfg: &Config) {
    use crate::workspace::{self, Codex, Plan, State};
    println!("\nWorkspace instructions (cb help workspace)");
    let (root, files) = match workspace::plan(cfg, None) {
        Plan::Skip(why) => {
            d.say(Status::Ok, &format!("not written: {why}"));
            return;
        }
        Plan::Write { root, files } => (root, files),
    };
    for (path, want) in &files {
        let shown = tilde(path);
        match workspace::state(path, want) {
            State::Current => d.say(Status::Ok, &format!("{shown} is up to date")),
            State::Missing => d.say(Status::Warn, &format!("{shown} is missing; `cb setup` writes it")),
            State::Stale => d.say(Status::Warn, &format!("{shown} is out of date with the base; `cb setup` refreshes it")),
            State::Foreign => d.say(
                Status::Warn,
                &format!("{shown} was not written by cb setup, so it is left alone; see `cb help workspace` to adopt it"),
            ),
        }
    }
    match workspace::codex_state(cfg, &root.join("AGENTS.md")) {
        Codex::NotUsed => {}
        Codex::Linked(l) => d.say(Status::Ok, &format!("{} links to the workspace AGENTS.md (Codex)", tilde(&l))),
        Codex::Unlinked(l) => d.say(Status::Warn, &format!("Codex is installed but {} is missing; `cb setup` links it", tilde(&l))),
        Codex::Own(l) => d.say(Status::Ok, &format!("{} is Codex's own file, so Codex does not see the workspace instructions", tilde(&l))),
    }
}

/// Hook entries anywhere; their listener and secrets only where this machine serves them.
fn hooks_checks(d: &mut Doctor, cfg: &Config) {
    use crate::hub::hooks;
    println!("\nHooks (cb help hooks)");
    let settings = match crate::hub::HubSettings::from_config(cfg) {
        Ok(s) => s,
        Err(e) => {
            d.say(Status::Fail, &format!("hub.hooks settings: {e:#}"));
            return;
        }
    };
    let Some(listen) = &settings.hooks_listen else {
        let n = hooks::list(&cfg.base, &settings.hook_limits, &settings.default_sensitivity).len();
        d.say(Status::Ok, &format!("not served on this machine (hub.hooks.listen); {n} hook entries in {}", hooks::HOOKS_DIR));
        return;
    };
    let host = listen.rsplit_once(':').map(|(h, _)| h.trim_matches(['[', ']'])).unwrap_or(listen);
    if ["0.0.0.0", "::", ""].contains(&host) {
        d.say(Status::Warn, &format!("hooks listen on {listen}, every address; bind 127.0.0.1 and let the reverse proxy reach it"));
    } else {
        d.say(Status::Ok, &format!("hooks listener: {listen} (POST /hooks/<name>; expose only this, through the reverse proxy)"));
    }
    let base = settings.hooks_base.clone().unwrap_or_else(|| cfg.base.clone());
    if !base.join(hooks::HOOKS_DIR).is_dir() {
        d.say(Status::Warn, &format!("no {} folder in {}, so every hook answers 404", hooks::HOOKS_DIR, tilde(&base)));
        return;
    }
    let all = hooks::list(&base, &settings.hook_limits, &settings.default_sensitivity);
    if all.is_empty() {
        d.say(Status::Ok, &format!("no hook entries in {} yet", hooks::HOOKS_DIR));
    }
    for (name, h) in all {
        match h {
            Err(e) => d.say(Status::Fail, &format!("hook {name}: {e} (it answers 404 until fixed)")),
            Ok(h) if !h.enabled => d.say(Status::Ok, &format!("hook {name} is disabled")),
            Ok(h) => {
                let path = hooks::secret_path(&base, &name);
                let shown = format!("{}/{name}", hooks::SECRETS_DIR);
                if hooks::secret(&base, &name).is_none() {
                    d.say(Status::Fail, &format!("hook {name} is enabled but {shown} is missing or empty; `cb setup` makes one"));
                } else if util::mode(&path).is_some_and(|m| m & 0o077 != 0) {
                    d.say(Status::Warn, &format!("{shown} can be read by others; run `chmod 600 {shown}`"));
                } else {
                    d.say(Status::Ok, &format!("hook {name} ({}, event {}) has its secret", h.verify.name(), h.event));
                }
            }
        }
    }
}

/// Only when a chat adapter is set (chat.adapter). Problems fail: `cb chat` would not start.
fn chat_checks(d: &mut Doctor, cfg: &Config) {
    println!("\nChat (cb help chat)");
    if cfg.get_str("chat.adapter").is_none_or(|a| a.trim().is_empty()) {
        d.say(Status::Ok, "no chat adapter set (chat.adapter)");
        return;
    }
    for (good, msg) in crate::chat::doctor_lines(cfg) {
        d.say(
            match good {
                Some(true) => Status::Ok,
                Some(false) => Status::Fail,
                None => Status::Warn,
            },
            &msg,
        );
    }
}

/// Only when this machine runs agents: problems here fail, since the runner would not work.
fn runner_checks(d: &mut Doctor, cfg: &Config) {
    println!("\nRunner");
    if cfg.get("runner.enabled").and_then(|v| v.as_bool()) != Some(true) {
        d.say(Status::Ok, "not enabled on this machine (runner.enabled)");
        return;
    }
    for (good, msg) in crate::runner::doctor_lines(cfg) {
        d.say(if good { Status::Ok } else { Status::Fail }, &msg);
    }
}

/// The hub is optional until a base uses one: problems here warn, never fail.
fn hub_checks(d: &mut Doctor, cfg: &Config) {
    use crate::hub::client;
    println!("\nHub");
    let url = cfg.get_str("hub.url").unwrap_or_else(|| crate::hub::DEFAULT_URL.into());
    let token = match client::find_token(cfg) {
        Ok(t) => {
            let file = cfg.get_str("hub.token_file").unwrap_or_else(|| client::DEFAULT_TOKEN_FILE.into());
            let path = config::resolve_path(&cfg.base, &file);
            if std::env::var(crate::hub::TOKEN_ENV).is_ok_and(|v| !v.trim().is_empty()) {
                d.say(Status::Ok, &format!("hub token from {}", crate::hub::TOKEN_ENV));
            } else if util::mode(&path).is_some_and(|m| m & 0o077 != 0) {
                d.say(Status::Warn, &format!("{file} can be read by others; run `chmod 600 {file}` or `cb setup`"));
            } else {
                d.say(Status::Ok, &format!("hub token in {file}"));
            }
            Some(t)
        }
        Err(_) => {
            d.say(Status::Warn, "no hub token yet; an admin issues one with `cb hub token issue` (see `cb help hub`)");
            None
        }
    };
    let Some(token) = token else { return };
    let c = client::Client::new(url.trim_end_matches('/').to_string(), token);
    match c.get("/v1/health", &[]) {
        Ok(v) if v.get("ok").and_then(|o| o.as_bool()) == Some(true) => {
            d.say(Status::Ok, &format!("hub at {url} is up (cb {})", v.get("version").and_then(|x| x.as_str()).unwrap_or("?")))
        }
        Ok(_) => d.say(Status::Warn, &format!("hub at {url} answers but its database is down")),
        Err(e) => {
            d.say(Status::Warn, &format!("{e:#}"));
            return;
        }
    }
    match c.get("/v1/whoami", &[]) {
        Ok(v) => d.say(
            Status::Ok,
            &format!(
                "token belongs to {}:{}",
                v.get("kind").and_then(|x| x.as_str()).unwrap_or("?"),
                v.get("id").and_then(|x| x.as_str()).unwrap_or("?")
            ),
        ),
        Err(e) => d.say(Status::Warn, &format!("{e:#}")),
    }
    if let Some(s) = client::load_session(cfg) {
        let roster = c.get("/v1/roster", &[]).unwrap_or_default();
        let live = roster
            .as_array()
            .is_some_and(|rows| rows.iter().any(|r| r.get("session").and_then(|x| x.as_str()) == Some(s.session.as_str())));
        match live {
            true => d.say(Status::Ok, &format!("session {} as {} is live", s.session, s.instance)),
            false => {
                let file = tilde(&client::session_path(cfg));
                d.say(Status::Warn, &format!("{file} names session {}, which has ended; `cb leave` clears it", s.session))
            }
        }
    }
}
