//! Installing `cb agent serve` for this account (a systemd user service, or a launchd agent) and the
//! Claude Code hooks; and what `cb doctor` says about both. The same rules as the sync timer: only
//! files that say they were written by `cb setup` are changed or removed.

use super::herdr::{Hc, MISSING};
use super::hook::{self, Change};
use super::Settings;
use crate::config::Config;
use crate::sync::schedule::{
    exe, file_state, kind, no_scheduler, run_cmd, sd_quote, uid, unit_dir, user, xml, FileState, Kind, Line, MARKER, NO_SCHEDULER_ENV,
};
use crate::util::tilde;
use anyhow::{Context, Result};
use std::path::{Path, PathBuf};

pub const UNIT: &str = "cb-agents.service";
pub const LABEL: &str = "cloudbase.agents";

pub fn file(kind: Kind, dir: &Path, exe: &Path, base: &Path) -> (PathBuf, String) {
    let shown = base.display().to_string();
    match kind {
        Kind::Systemd => (
            dir.join(UNIT),
            format!(
                "# {MARKER} for the base at {shown}. Do not edit by hand: cb setup rewrites it\n\
                 # (set agents.serve instead). See `cb help agents`.\n\
                 [Unit]\n\
                 Description=Cloudbase: link this account's agents to the hub (cb agent serve)\n\n\
                 [Service]\n\
                 ExecStart={} --base {} agent serve\n\
                 Restart=always\n\
                 RestartSec=5\n\
                 # Stopping the service must not stop agents.\n\
                 KillMode=process\n\n\
                 [Install]\n\
                 WantedBy=default.target\n",
                sd_quote(exe),
                sd_quote(base)
            ),
        ),
        Kind::Launchd => {
            let log = xml(&base.join(".cb").join("agents.log").display().to_string());
            (
                dir.join(format!("{LABEL}.plist")),
                format!(
                    "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n\
                     <!DOCTYPE plist PUBLIC \"-//Apple//DTD PLIST 1.0//EN\" \"http://www.apple.com/DTDs/PropertyList-1.0.dtd\">\n\
                     <!-- {MARKER} for the base at {}. Do not edit by hand: cb setup rewrites it\n     \
                     (set agents.serve instead). See `cb help agents`. -->\n\
                     <plist version=\"1.0\">\n<dict>\n\
                     \t<key>Label</key>\n\t<string>{LABEL}</string>\n\
                     \t<key>ProgramArguments</key>\n\t<array>\n\
                     \t\t<string>{}</string>\n\t\t<string>--base</string>\n\t\t<string>{}</string>\n\
                     \t\t<string>agent</string>\n\t\t<string>serve</string>\n\
                     \t</array>\n\
                     \t<key>RunAtLoad</key>\n\t<true/>\n\
                     \t<key>KeepAlive</key>\n\t<true/>\n\
                     \t<key>AbandonProcessGroup</key>\n\t<true/>\n\
                     \t<key>EnvironmentVariables</key>\n\t<dict>\n\
                     \t\t<key>PATH</key>\n\t\t<string>/opt/homebrew/bin:/usr/local/bin:/usr/bin:/bin:/usr/sbin:/sbin</string>\n\
                     \t</dict>\n\
                     \t<key>StandardOutPath</key>\n\t<string>{log}</string>\n\
                     \t<key>StandardErrorPath</key>\n\t<string>{log}</string>\n\
                     </dict>\n</plist>\n",
                    xml(&shown).replace("--", "- -"),
                    xml(&exe.display().to_string()),
                    xml(&shown),
                ),
            )
        }
    }
}

fn active(kind: Kind) -> Option<bool> {
    if no_scheduler() {
        return None;
    }
    Some(match kind {
        Kind::Systemd => run_cmd("systemctl", &["--user", "is-active", "--quiet", UNIT]).is_ok(),
        Kind::Launchd => run_cmd("launchctl", &["print", &format!("gui/{}/{LABEL}", uid())]).is_ok(),
    })
}

fn manual(kind: Kind, path: &Path) -> String {
    match kind {
        Kind::Systemd => format!("systemctl --user daemon-reload && systemctl --user enable --now {UNIT}"),
        Kind::Launchd => format!("launchctl bootstrap gui/{} {}", uid(), path.display()),
    }
}

fn start(kind: Kind, path: &Path) -> std::result::Result<String, String> {
    match kind {
        Kind::Systemd => {
            run_cmd("systemctl", &["--user", "daemon-reload"])?;
            run_cmd("systemctl", &["--user", "enable", "--quiet", UNIT])?;
            run_cmd("systemctl", &["--user", "restart", UNIT])
        }
        Kind::Launchd => {
            let target = format!("gui/{}", uid());
            let _ = run_cmd("launchctl", &["bootout", &format!("{target}/{LABEL}")]);
            run_cmd("launchctl", &["bootstrap", &target, &path.to_string_lossy()])
        }
    }
}

/// `cb setup`'s steps for agents: the hooks when agents.auto_join, the service when agents.serve.
pub fn setup(cfg: &Config, dry_run: bool) -> Result<Vec<Line>> {
    let s = Settings::from_config(cfg)?;
    let mut out = Vec::new();
    hooks_step(cfg, &s, dry_run, &mut out)?;
    service_step(cfg, &s, dry_run, &mut out)?;
    if s.auto_join && !s.serve {
        out.push(Line::Note(
            "agents.serve is off: a session idle for longer than the lease leaves the roster until it works again; set agents.serve: true"
                .into(),
        ));
    }
    if s.serve && Hc::new(cfg).is_err() {
        out.push(Line::Note(MISSING.into()));
    }
    Ok(out)
}

fn hooks_step(cfg: &Config, s: &Settings, dry_run: bool, out: &mut Vec<Line>) -> Result<()> {
    let Some(path) = hook::settings_path() else { return Ok(()) };
    let shown = tilde(&path);
    let command = if s.auto_join { Some(hook::command(&exe()?, &cfg.base)) } else { None };
    if s.auto_join && !path.parent().is_some_and(Path::is_dir) && crate::util::tool_version("claude").is_none() {
        out.push(Line::Note(format!("Claude Code is not used here (no {shown}), so there are no hooks to add")));
        return Ok(());
    }
    match hook::plan(&path, command.as_deref()) {
        // Off, and the file does not even read: nothing of ours to worry about.
        Err(_) if !s.auto_join => {}
        Err(e) => out.push(Line::Note(format!("{shown} is left alone, so sessions do not join by themselves: {e:#}"))),
        Ok(Change::None) if s.auto_join => out.push(Line::Kept(format!("{shown} has cb's hooks"))),
        Ok(Change::None) => out.push(Line::Kept("sessions do not join the roster by themselves (agents.auto_join: false)".into())),
        Ok(Change::Write(text)) => {
            out.push(Line::Doing(if s.auto_join {
                format!("add cb's hooks to {shown} (agents.auto_join); nothing else in it changes, and no backup is made")
            } else {
                format!("remove cb's hooks from {shown}, since agents.auto_join is false")
            }));
            if !dry_run {
                hook::write(&path, &text).with_context(|| format!("cannot write {}", path.display()))?;
            }
        }
    }
    if s.auto_join && hook::all_disabled(&path) {
        out.push(Line::Note(format!("{shown} sets disableAllHooks, so Claude Code runs none of them")));
    }
    Ok(())
}

fn service_step(cfg: &Config, s: &Settings, dry_run: bool, out: &mut Vec<Line>) -> Result<()> {
    let Some(kind) = kind() else {
        if s.serve {
            out.push(Line::Note("no systemd or launchd here: keep `cb agent serve` running yourself".into()));
        }
        return Ok(());
    };
    let Some(dir) = unit_dir(kind) else { return Ok(()) };
    let (path, want) = file(kind, &dir, &exe()?, &cfg.base);
    let shown = tilde(&path);
    let activate = !no_scheduler();
    let state = file_state(&path, &want);

    if !s.serve {
        if !matches!(state, FileState::Current | FileState::Stale) {
            out.push(Line::Kept("cb agent serve is off on this machine (agents.serve: false)".into()));
            return Ok(());
        }
        out.push(Line::Doing(format!("stop and remove {shown}, since agents.serve is false (running agents go on)")));
        if !dry_run {
            if activate {
                let _ = match kind {
                    Kind::Systemd => run_cmd("systemctl", &["--user", "disable", "--now", UNIT]),
                    Kind::Launchd => run_cmd("launchctl", &["bootout", &format!("gui/{}/{LABEL}", uid())]),
                };
            }
            std::fs::remove_file(&path).with_context(|| format!("cannot remove {}", path.display()))?;
            if activate && kind == Kind::Systemd {
                let _ = run_cmd("systemctl", &["--user", "daemon-reload"]);
            }
        }
        return Ok(());
    }

    let changed = match state {
        FileState::Current => {
            out.push(Line::Kept(format!("{shown} is up to date")));
            false
        }
        FileState::Foreign => {
            out.push(Line::Note(format!("{shown} was not written by cb setup; left alone. Remove it to let cb setup manage the service")));
            return Ok(());
        }
        FileState::Missing | FileState::Stale => {
            out.push(Line::Doing(format!("{} {shown} (cb agent serve)", if state == FileState::Missing { "write" } else { "update" })));
            if !dry_run {
                std::fs::create_dir_all(&dir).with_context(|| format!("cannot create {}", dir.display()))?;
                std::fs::write(&path, &want).with_context(|| format!("cannot write {}", path.display()))?;
            }
            true
        }
    };
    if !activate {
        out.push(Line::Note(format!("not starting it ({NO_SCHEDULER_ENV} is set); to start it: {}", manual(kind, &path))));
        return Ok(());
    }
    if active(kind) == Some(true) && !changed {
        out.push(Line::Kept("the service is running (after updating cb, restart it so it runs the new version)".into()));
    } else {
        out.push(Line::Doing("start the service".into()));
        if !dry_run {
            if let Err(e) = start(kind, &path) {
                out.push(Line::Note(format!("that failed ({e}); start it by hand: {}", manual(kind, &path))));
            }
        }
    }
    if kind == Kind::Systemd {
        let u = user();
        if run_cmd("loginctl", &["show-user", &u, "--property=Linger", "--value"]).is_ok_and(|v| v == "no") {
            out.push(Line::Note(format!(
                "lingering is off for {u}, so the service runs only while {u} is logged in; an admin turns it on with `loginctl enable-linger {u}`"
            )));
        }
    }
    Ok(())
}

/// `cb doctor`'s lines: (good, text). Bad lines are warnings.
pub fn doctor_lines(cfg: &Config) -> Vec<(bool, String)> {
    let mut out = Vec::new();
    let s = match Settings::from_config(cfg) {
        Ok(s) => s,
        Err(e) => return vec![(false, format!("the agents settings do not read: {e:#}"))],
    };
    match Hc::new(cfg) {
        // Without the service a machine may simply not use herdr.
        Err(e) => out.push((!s.serve, format!("{e:#}"))),
        Ok(hc) => match hc.reachable() {
            Ok(_) => {
                let via = hc.socket().map(|p| format!(", socket {}", tilde(&p))).unwrap_or_default();
                out.push((true, format!("herdr: {} answers{via}", tilde(hc.program()))));
            }
            Err(e) => out.push((
                !s.serve,
                format!(
                    "herdr: {} is installed but its core does not answer: {e:#}. Open herdr, or set agents.herdr.socket",
                    tilde(hc.program())
                ),
            )),
        },
    }

    if let Some(path) = hook::settings_path() {
        let shown = tilde(&path);
        let command = exe().ok().filter(|_| s.auto_join).map(|e| hook::command(&e, &cfg.base));
        match (hook::plan(&path, command.as_deref()), s.auto_join) {
            (Ok(Change::None), true) if hook::all_disabled(&path) => {
                out.push((false, format!("{shown} sets disableAllHooks, so sessions do not join by themselves")))
            }
            (Ok(Change::None), true) => out.push((true, format!("{shown} has cb's hooks, so sessions join by themselves"))),
            (Ok(Change::Write(_)), true) => out.push((false, format!("cb's hooks in {shown} are missing or out of date; run `cb setup`"))),
            (Ok(Change::Write(_)), false) => {
                out.push((false, format!("agents.auto_join is off but {shown} still has cb's hooks; run `cb setup`")))
            }
            (Err(e), true) => out.push((false, format!("{shown} has no hooks of cb's: {e:#}"))),
            (_, false) => out.push((true, "sessions join only with `cb join` (agents.auto_join: false)".into())),
        }
    }

    if !s.serve {
        out.push((
            !s.auto_join,
            "cb agent serve is off (agents.serve: false): no messages typed in and no requests from other machines".into(),
        ));
    } else if let (Some(kind), Ok(exe)) = (kind(), exe()) {
        if let Some(dir) = unit_dir(kind) {
            let (path, want) = file(kind, &dir, &exe, &cfg.base);
            let shown = tilde(&path);
            out.push(match file_state(&path, &want) {
                FileState::Current => (true, format!("{shown} is installed and up to date")),
                FileState::Missing => (false, format!("{shown} is missing, so nothing keeps cb agent serve running; run `cb setup`")),
                FileState::Stale => (false, format!("{shown} is out of date; run `cb setup`")),
                FileState::Foreign => (false, format!("{shown} was not written by cb setup")),
            });
            if active(kind) == Some(false) {
                out.push((false, format!("the service is not running; `cb setup` starts it, or: {}", manual(kind, &path))));
            } else if active(kind) == Some(true) {
                out.push((true, "the service is running".into()));
            }
        }
    }
    if s.accept.is_empty() {
        out.push((true, "no requests from other machines are accepted (agents.accept is empty)".into()));
    } else {
        let folders: Vec<String> = s.accept_folders.iter().map(|p| tilde(p)).collect();
        out.push((true, format!("accepts requests from {}, starting agents in: {}", s.accept.join(", "), folders.join(", "))));
        if folders.is_empty() {
            out.push((false, "agents.accept_folders is empty, so none of them can start an agent here".into()));
        }
    }
    // The shared file cannot open a machine; say so to whoever tried.
    for key in ["agents.accept", "agents.accept_folders", "agents.accept_runtimes"] {
        if cfg.source_of(key).is_some_and(|w| w.ends_with("config.yaml") && !w.contains("default")) {
            out.push((
                false,
                format!("{key} is set in the shared config.yaml, which is ignored; each machine sets it in config.local.yaml"),
            ));
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn service_texts() {
        let (p, t) = file(Kind::Systemd, Path::new("/u"), Path::new("/bin/cb"), Path::new("/home/u/my base"));
        assert_eq!(p, Path::new("/u/cb-agents.service"));
        assert!(t.contains("ExecStart=\"/bin/cb\" --base \"/home/u/my base\" agent serve") && t.contains("KillMode=process"), "{t}");
        let (p, t) = file(Kind::Launchd, Path::new("/u"), Path::new("/bin/cb"), Path::new("/b&c"));
        assert_eq!(p, Path::new("/u/cloudbase.agents.plist"));
        assert!(t.contains("<string>/b&amp;c</string>") && t.contains("KeepAlive") && t.contains(MARKER), "{t}");
    }
}
