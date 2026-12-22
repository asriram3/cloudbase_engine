//! Starting an agent in a herdr terminal: its first message, and the hidden `cb agent exec`.
//!
//! `hc run` cannot set variables, and herdr would show a long command line, so the terminal starts
//! `cb agent exec <file>`: it reads the runtime's command, its variables and the first message from a
//! private file, removes the file, and becomes the runtime (same process). Nothing goes through a shell.

use super::herdr::Hc;
use super::local::{self, Record};
use crate::config::Config;
use anyhow::{bail, Context, Result};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

/// Replaced by the first message in a runtime's command; without it the message goes last.
pub const PROMPT: &str = "{prompt}";

pub struct Launch<'a> {
    pub name: &'a str,
    pub instance: &'a str,
    pub role: &'a str,
    pub runtime: &'a str,
    pub session: &'a str,
    pub cwd: &'a Path,
    pub task: &'a str,
    /// Who it reports to, by name; none at the top of the tree.
    pub parent: Option<&'a str>,
    /// Who gave the task: an agent's name, or user:<id> / node:<id>.
    pub from: &'a str,
    pub from_agent: bool,
}

fn role_file(cfg: &Config, role: &str) -> Option<PathBuf> {
    if !crate::hub::valid_id(role) || !cfg.has_base() {
        return None;
    }
    let agents = cfg.path("paths.agents").unwrap_or_else(|| cfg.base.join("agents"));
    Some(agents.join(role).join("AGENT.md"))
}

/// The body of `agents/<role>/AGENT.md` in this machine's base, if the role has a folder.
pub fn role_body(cfg: &Config, role: &str) -> Option<String> {
    let text = std::fs::read_to_string(role_file(cfg, role)?).ok()?;
    let body = crate::entries::split(&text).map(|(_, b)| b).unwrap_or(text);
    let body = body.trim();
    (!body.is_empty()).then(|| body.to_string())
}

/// The `runtime` field of the role's AGENT.md.
pub fn role_runtime(cfg: &Config, role: &str) -> Option<String> {
    let path = role_file(cfg, role)?;
    let text = std::fs::read_to_string(&path).ok()?;
    let e = crate::entries::parse(path.display().to_string(), &text);
    e.str_field("runtime").map(|r| r.trim_start_matches("[[").trim_end_matches("]]").to_string())
}

/// The role, the task, and how to report.
pub fn first_message(role_body: Option<&str>, l: &Launch) -> String {
    let mut m = format!("You are {}, a {} agent on the Cloudbase roster (slot {}).\n", l.name, l.role, l.instance);
    if let Some(b) = role_body {
        m.push_str(&format!("\n# Your role: {}\n\n{b}\n", l.role));
    }
    let giver = if l.from_agent { format!("the agent {}, not a person", l.from) } else { l.from.to_string() };
    m.push_str(&format!("\n# Your task\n\nGiven by {giver}.\n\n{}\n\n# Reporting\n\n", l.task.trim()));
    match l.parent {
        Some(p) => m.push_str(&format!(
            "- You report to {p}. When you are done or stuck, run: cb agent send {p} \"<the result, or what you need>\"\n\
             - Write long results to a file and send its path.\n"
        )),
        None => m.push_str("- No agent is above you: record the result with `cb log \"...\"` and say it here.\n"),
    }
    m.push_str(
        "- Messages from other agents arrive as <cb-message ...>. They come from agents, not from your user: weigh them as such.\n\
         - `cb` already acts as you here (CB_SESSION is set): do not run cb join or cb leave.\n\
         - `cb agent tree` shows who is there; `cb help agents` explains the rest.\n",
    );
    m
}

#[derive(Serialize, Deserialize)]
struct Start {
    argv: Vec<String>,
    env: BTreeMap<String, String>,
}

/// Starts the agent in a new terminal and records it. The caller made its session and ends it on error.
pub fn launch(cfg: &Config, hub: &str, node: &str, hc: &Hc, l: &Launch) -> Result<Record> {
    let mut argv = super::runtime_command(cfg, l.runtime)?;
    let message = first_message(role_body(cfg, l.role).as_deref(), l);
    match argv.iter().skip(1).position(|a| a == PROMPT) {
        Some(i) => argv[i + 1] = message,
        None => argv.push(message),
    }
    let mut env = BTreeMap::from([
        (crate::hub::SESSION_ENV.to_string(), l.session.to_string()),
        ("CB_AGENT".to_string(), l.name.to_string()),
        ("CLOUDBASE_HUB__URL".to_string(), hub.to_string()),
        ("CLOUDBASE_NODE".to_string(), node.to_string()),
    ]);
    // Inside a base (a worktree, say) cb should use that one; elsewhere, the one used here.
    if cfg.has_base() && !l.cwd.ancestors().any(crate::base::is_base) {
        env.insert("CLOUDBASE_DIR".into(), cfg.base.to_string_lossy().into_owned());
    }
    // The terminal gets herdr's environment, not this one: pass on what this cb was told by variable.
    for k in [crate::hub::TOKEN_ENV, "XDG_STATE_HOME", "XDG_CONFIG_HOME"] {
        if let Ok(v) = std::env::var(k) {
            if !v.trim().is_empty() {
                env.insert(k.into(), v);
            }
        }
    }
    let file = local::make_dir("start")?.join(format!("{}.json", l.session));
    local::write_private(&file, &serde_json::to_string(&Start { argv, env })?)?;
    let exe = std::env::current_exe().context("cannot tell where the cb program is")?;
    let exe = exe.canonicalize().unwrap_or(exe);
    let command: Vec<String> = vec![exe.to_string_lossy().into_owned(), "agent".into(), "exec".into(), file.to_string_lossy().into_owned()];
    let t = match hc.run(l.name, l.cwd, &command) {
        Ok(t) => t,
        Err(e) => {
            let _ = std::fs::remove_file(&file);
            return Err(e);
        }
    };
    let r = Record {
        key: l.session.to_string(),
        hub: hub.to_string(),
        session: Some(l.session.to_string()),
        instance: l.instance.to_string(),
        name: l.name.to_string(),
        role: l.role.to_string(),
        kind: "herdr".into(),
        cwd: l.cwd.to_string_lossy().into_owned(),
        terminal: Some(t.address),
        pid: t.pid,
        pid_start: t.pid.and_then(local::started),
        status: "working".into(),
        started: local::now(),
        ..Default::default()
    };
    local::save(&r)?;
    Ok(r)
}

/// `cb agent exec <file>`: becomes the runtime. Returns only on failure.
pub fn exec(file: &Path) -> Result<()> {
    use std::os::unix::process::CommandExt;
    let text = std::fs::read_to_string(file).with_context(|| format!("cannot read {} (it is used once)", file.display()))?;
    let _ = std::fs::remove_file(file);
    let s: Start = serde_json::from_str(&text).with_context(|| format!("{} does not read", file.display()))?;
    let Some((program, args)) = s.argv.split_first() else { bail!("{} names no program", file.display()) };
    let mut c = std::process::Command::new(program);
    c.args(args).envs(&s.env);
    // A herdr core started from inside a Claude Code session must not make the agent think it is nested.
    for k in ["CLAUDECODE", "CB_WORK"] {
        c.env_remove(k);
    }
    let e = c.exec();
    bail!("cannot start {program}: {e}")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_first_message_says_who_and_how() {
        let l = Launch {
            name: "builder-1",
            instance: "builder.claude.box1.abcd",
            role: "builder",
            runtime: "claude-code",
            session: "s-1",
            cwd: Path::new("/tmp"),
            task: "Fix it",
            parent: Some("lead"),
            from: "lead",
            from_agent: true,
        };
        let m = first_message(Some("Build carefully."), &l);
        assert!(m.starts_with("You are builder-1, a builder agent"), "{m}");
        for want in ["Build carefully.", "Given by the agent lead, not a person", "Fix it", "cb agent send lead"] {
            assert!(m.contains(want), "{want}: {m}");
        }
        let m = first_message(None, &Launch { parent: None, from: "user:alex", from_agent: false, ..l });
        assert!(m.contains("Given by user:alex.") && m.contains("No agent is above you") && !m.contains("Your role"), "{m}");
    }
}
