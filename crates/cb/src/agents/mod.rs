//! The agent tree on a machine: `cb agent ...`, the service that links this account's herdr to the
//! hub, and the Claude Code hooks that put a person's own sessions on the roster.
//!
//! - `herdr` runs the `hc` program; `local` keeps what this account runs, in its state folder.
//! - `ops` holds every operation once, for the commands (`commands`) and the MCP tools.
//! - `spawn` starts an agent in a terminal; `deliver` types messages into one.
//! - `hook` is `cb agent hook` and the merge into Claude Code's settings.
//! - `serve` is `cb agent serve`, and `service` installs it.

pub mod commands;
pub mod deliver;
pub mod herdr;
pub mod hook;
pub mod local;
pub mod ops;
pub mod serve;
pub mod service;
pub mod spawn;

use crate::config::{get_path, value_to_plain, Config, Place};
use crate::hub::parse_duration;
use anyhow::{Context, Result};
use std::path::{Path, PathBuf};
use std::time::Duration;

pub const DEFAULT_RUNTIME: &str = "claude-code";

/// `agents.*` settings a machine uses.
#[derive(Debug, Clone)]
pub struct Settings {
    pub auto_join: bool,
    pub auto_role: String,
    pub serve: bool,
    pub runtime: String,
    pub poll: Duration,
    pub accept: Vec<String>,
    pub accept_folders: Vec<PathBuf>,
    pub accept_runtimes: Vec<String>,
    pub max_live: usize,
}

fn flag(cfg: &Config, key: &str) -> bool {
    cfg.get(key).and_then(|v| v.as_bool()).unwrap_or(false)
}

/// A list only this machine may set: config.local.yaml, a variable or a flag. The same key in the
/// shared config.yaml is ignored, so nobody who can push to the base can open every machine.
pub fn local_list(cfg: &Config, key: &str) -> Vec<String> {
    cfg.layers
        .iter()
        .rev()
        .filter(|l| l.place != Place::Shared)
        .find_map(|l| get_path(&l.value, key))
        .and_then(|v| v.as_sequence())
        .map(|s| s.iter().filter_map(value_to_plain).collect())
        .unwrap_or_default()
}

impl Settings {
    pub fn from_config(cfg: &Config) -> Result<Settings> {
        let poll = parse_duration(&cfg.get_str("agents.poll").unwrap_or_else(|| "5s".into())).context("setting agents.poll")?;
        Ok(Settings {
            auto_join: flag(cfg, "agents.auto_join"),
            auto_role: cfg.get_str("agents.auto_role").unwrap_or_else(|| "session".into()),
            serve: flag(cfg, "agents.serve"),
            runtime: cfg.get_str("agents.runtime").unwrap_or_else(|| DEFAULT_RUNTIME.into()),
            poll: poll.to_std().unwrap_or(Duration::from_secs(5)).max(Duration::from_secs(1)),
            accept: local_list(cfg, "agents.accept"),
            accept_folders: local_list(cfg, "agents.accept_folders").iter().map(|p| crate::config::resolve_path(&cfg.base, p)).collect(),
            accept_runtimes: local_list(cfg, "agents.accept_runtimes"),
            max_live: crate::hub::agents::AgentSettings::from_config(cfg)?.max_live,
        })
    }
}

/// The command that starts a runtime, from this machine's own settings: `agents.runtimes.<name>.command`.
pub fn runtime_command(cfg: &Config, runtime: &str) -> Result<Vec<String>> {
    // Looked up as a map key, not a dotted path: a runtime's name may hold dots.
    let command = cfg
        .get("agents.runtimes")
        .and_then(|v| v.as_mapping())
        .and_then(|m| m.get(runtime))
        .and_then(|r| r.as_mapping())
        .and_then(|m| m.get("command"))
        .and_then(|c| c.as_sequence())
        .map(|s| s.iter().filter_map(value_to_plain).collect::<Vec<_>>())
        .filter(|c| !c.is_empty());
    command.with_context(|| {
        format!("this machine has no command for the runtime {runtime}; set agents.runtimes.{runtime}.command (see `cb help agents`)")
    })
}

/// The first allowed folder holding `cwd`, both with links resolved, so a link cannot lead out.
pub fn allowed_folder(folders: &[PathBuf], cwd: &Path) -> Option<PathBuf> {
    let real = cwd.canonicalize().ok().filter(|p| p.is_dir())?;
    folders.iter().any(|f| f.canonicalize().is_ok_and(|f| real.starts_with(f))).then_some(real)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn folders_and_links() {
        let d = tempfile::tempdir().unwrap();
        let (ok, out) = (d.path().join("ok"), d.path().join("out"));
        std::fs::create_dir_all(ok.join("app")).unwrap();
        std::fs::create_dir_all(&out).unwrap();
        std::os::unix::fs::symlink(&out, ok.join("link")).unwrap();
        let list = vec![ok.clone()];
        assert!(allowed_folder(&list, &ok.join("app")).is_some());
        assert!(allowed_folder(&list, &ok.join("app/../../out")).is_none(), "no way out with ..");
        assert!(allowed_folder(&list, &ok.join("link")).is_none(), "no way out through a link");
        assert!(allowed_folder(&list, &ok.join("missing")).is_none());
        assert!(allowed_folder(&[], &ok).is_none(), "nothing is allowed by default");
    }

    #[test]
    fn the_shared_config_cannot_open_a_machine() {
        let d = tempfile::tempdir().unwrap();
        std::fs::write(d.path().join("config.yaml"), "version: 1\nagents:\n  accept: [box2]\n  accept_folders: [/]\n").unwrap();
        let cfg = Config::load_with_env(d.path(), &[], vec![]).unwrap();
        let s = Settings::from_config(&cfg).unwrap();
        assert!(s.accept.is_empty() && s.accept_folders.is_empty());
        std::fs::write(d.path().join("config.local.yaml"), "agents:\n  accept: [box3]\n").unwrap();
        let cfg = Config::load_with_env(d.path(), &[], vec![]).unwrap();
        assert_eq!(Settings::from_config(&cfg).unwrap().accept, ["box3"]);
        assert_eq!(runtime_command(&cfg, "claude-code").unwrap(), ["claude"]);
        assert!(runtime_command(&cfg, "nope").is_err());
    }
}
