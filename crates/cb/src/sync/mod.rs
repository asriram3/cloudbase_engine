//! `cb sync`: keeps this machine's clone of the base in step with the others, through its git remote.
//!
//! One run: refuse when git is mid-operation or off the branch; optionally commit a person's quiet,
//! lint-clean edits; fetch; bring in new commits (local commits are rebased in a scratch worktree, so the
//! checkout is never left mid-rebase); push, retrying on rejection. A conflict changes nothing: it is
//! reported once, to an alert command and the hub. See `cb help sync`.

pub mod git;
pub mod schedule;

use crate::config::Config;
use crate::lint;
use crate::report::Level;
use crate::util::tilde;
use anyhow::{Context, Result};
use git::{Fetch, Git};
use serde::{Deserialize, Serialize};
use serde_json::json;
use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::time::Duration;

/// Where `cb sync` keeps its state, lock and scratch worktree, relative to the base (git-ignored).
pub const DIR: &str = ".cb/sync";
/// A lock older than this is from a run that died; it is taken over.
const STALE_LOCK: Duration = Duration::from_secs(3600);
/// The alert command gets this long before it is stopped.
const ALERT_TIMEOUT: Duration = Duration::from_secs(60);

#[derive(Debug, Clone)]
pub struct Settings {
    pub enabled: bool,
    pub every: Duration,
    pub remote: String,
    pub branch: String,
    pub autocommit: bool,
    pub quiet: Duration,
    /// Pathspecs relative to the base; empty means the whole base.
    pub paths: Vec<String>,
    pub on_conflict: Option<String>,
    pub retries: u32,
}

fn duration(cfg: &Config, key: &str, default: &str) -> Result<Duration> {
    let text = cfg.get_str(key).unwrap_or_else(|| default.into());
    let d = crate::hub::parse_duration(&text).with_context(|| format!("`{key}`"))?;
    d.to_std().with_context(|| format!("`{key}` must not be negative"))
}

fn flag(cfg: &Config, key: &str) -> bool {
    cfg.get(key).and_then(|v| v.as_bool()).unwrap_or(false)
}

impl Settings {
    pub fn from_config(cfg: &Config) -> Result<Settings> {
        Ok(Settings {
            enabled: flag(cfg, "sync.enabled"),
            every: duration(cfg, "sync.every", "15m")?,
            remote: cfg.get_str("sync.remote").filter(|s| !s.is_empty()).unwrap_or_else(|| "origin".into()),
            branch: cfg.get_str("sync.branch").filter(|s| !s.is_empty()).unwrap_or_else(|| "main".into()),
            autocommit: flag(cfg, "sync.autocommit"),
            quiet: duration(cfg, "sync.quiet", "5m")?,
            paths: cfg.get_list("sync.paths"),
            on_conflict: cfg.get_str("sync.on_conflict").filter(|s| !s.trim().is_empty()),
            retries: cfg.get("sync.retries").and_then(|v| v.as_u64()).unwrap_or(3) as u32,
        })
    }

    fn remote_ref(&self) -> String {
        format!("refs/remotes/{}/{}", self.remote, self.branch)
    }

    fn upstream(&self) -> String {
        format!("{}/{}", self.remote, self.branch)
    }

    /// The pathspecs auto-commit covers, never `.cb/`.
    fn pathspecs(&self) -> Vec<String> {
        let mut v = if self.paths.is_empty() { vec![".".to_string()] } else { self.paths.clone() };
        v.push(":(exclude).cb".into());
        v
    }
}

// ---------------------------------------------------------------- state

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct State {
    pub last_run: Option<String>,
    pub result: Option<String>,
    pub message: Option<String>,
    pub last_success: Option<String>,
    pub head: Option<String>,
    pub conflict: Option<Conflict>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Conflict {
    /// The merge base and the files: the same conflict is alerted once.
    pub key: String,
    pub files: Vec<String>,
    pub local: String,
    pub remote: String,
    pub since: String,
    pub summary: String,
}

pub fn state_path(base: &Path) -> PathBuf {
    base.join(DIR).join("state.json")
}

impl State {
    pub fn load(base: &Path) -> State {
        std::fs::read_to_string(state_path(base)).ok().and_then(|t| serde_json::from_str(&t).ok()).unwrap_or_default()
    }

    fn save(&self, base: &Path) -> Result<()> {
        let p = state_path(base);
        std::fs::create_dir_all(p.parent().expect("has a parent"))?;
        let tmp = p.with_extension("json.tmp");
        std::fs::write(&tmp, serde_json::to_string_pretty(self)?)?;
        std::fs::rename(&tmp, &p).with_context(|| format!("cannot write {}", p.display()))
    }
}

/// Seconds since an RFC 3339 time.
pub fn age_of(t: &str) -> Option<Duration> {
    let then = chrono::DateTime::parse_from_rfc3339(t).ok()?;
    (chrono::Utc::now() - then.with_timezone(&chrono::Utc)).to_std().ok()
}

/// 42s, 5m, 3h, 2d.
pub fn human(d: Duration) -> String {
    let s = d.as_secs();
    match s {
        0..=89 => format!("{s}s"),
        90..=5399 => format!("{}m", (s + 30) / 60),
        5400..=172_799 => format!("{}h", (s + 1800) / 3600),
        _ => format!("{}d", (s + 43_200) / 86_400),
    }
}

fn now() -> String {
    chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Secs, true)
}

struct Lock(PathBuf);

impl Lock {
    /// None when another run holds the lock.
    fn take(base: &Path) -> Result<Option<Lock>> {
        let p = base.join(DIR).join("lock");
        std::fs::create_dir_all(p.parent().expect("has a parent")).with_context(|| format!("cannot create {DIR} in the base"))?;
        for _ in 0..2 {
            match std::fs::OpenOptions::new().write(true).create_new(true).open(&p) {
                Ok(mut f) => {
                    use std::io::Write;
                    let _ = writeln!(f, "{} {}", std::process::id(), now());
                    return Ok(Some(Lock(p)));
                }
                Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {
                    let old = std::fs::metadata(&p).and_then(|m| m.modified()).ok().and_then(|t| t.elapsed().ok());
                    if old.is_some_and(|a| a > STALE_LOCK) {
                        let _ = std::fs::remove_file(&p);
                        continue;
                    }
                    return Ok(None);
                }
                Err(e) => return Err(e).with_context(|| format!("cannot create {}", p.display())),
            }
        }
        Ok(None)
    }
}

impl Drop for Lock {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.0);
    }
}

// ---------------------------------------------------------------- one run

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Verdict {
    /// In step with the remote, or as close as allowed (edits may wait for quiet or lint).
    Ok,
    /// Not safe to touch: mid-rebase, wrong branch, detached, no remote.
    Refused,
    /// Uncommitted changes would be overwritten by incoming commits.
    Blocked,
    /// Local commits conflict with the remote's.
    Conflict,
    /// The remote could not be reached, or a push kept failing.
    Error,
}

impl Verdict {
    fn word(self) -> &'static str {
        match self {
            Verdict::Ok => "ok",
            Verdict::Refused => "refused",
            Verdict::Blocked => "blocked",
            Verdict::Conflict => "conflict",
            Verdict::Error => "error",
        }
    }
}

struct Run<'a> {
    cfg: &'a Config,
    sets: &'a [String],
    s: Settings,
    git: Git,
    dry_run: bool,
    state: State,
    node: String,
    pulled: u32,
    pushed: u32,
    committed: usize,
    /// Edits held back from auto-commit, and why: mentioned if they block a pull.
    held_back: Option<String>,
}

fn doing(dry_run: bool, what: &str) {
    println!("  + {}{what}", if dry_run { "would " } else { "" });
}
fn kept(what: &str) {
    println!("  = {what}");
}
fn note(what: &str) {
    println!("  ! {what}");
}

/// Runs one sync. Returns true when the base is in step (or as close as it may be).
pub fn run(cfg: &Config, sets: &[String], dry_run: bool) -> Result<bool> {
    let s = Settings::from_config(cfg)?;
    let base = cfg.base.clone();
    println!(
        "Syncing the base at {} with {}{}",
        tilde(&base),
        s.upstream(),
        if dry_run { " (dry run: the remote is fetched, nothing else changes)" } else { "" }
    );
    let git = Git::new(&base);
    if !git.is_repo() {
        note("the base is not a git repo, so there is nothing to sync; see `cb help sync`");
        return Ok(false);
    }
    let Some(_lock) = Lock::take(&base)? else {
        kept("another cb sync is running for this base; leaving it to that one");
        return Ok(true);
    };
    let node = cfg.get_str("node").or_else(crate::util::hostname).unwrap_or_else(|| "this machine".into());
    let mut r = Run { cfg, sets, s, git, dry_run, state: State::load(&base), node, pulled: 0, pushed: 0, committed: 0, held_back: None };
    let (verdict, message) = match r.sync() {
        Ok(v) => v,
        Err(e) => (Verdict::Error, format!("{e:#}")),
    };
    match verdict {
        Verdict::Ok => println!("\n{message}"),
        _ => println!("\nNot synced ({}): {message}", verdict.word()),
    }
    if !dry_run {
        r.state.last_run = Some(now());
        r.state.result = Some(verdict.word().into());
        r.state.message = Some(message);
        r.state.head = r.git.rev("HEAD");
        if verdict == Verdict::Ok {
            r.state.last_success = r.state.last_run.clone();
            r.state.conflict = None;
        }
        if let Err(e) = r.state.save(&base) {
            note(&format!("could not save the sync state: {e:#}"));
        }
    }
    Ok(verdict == Verdict::Ok)
}

type Done = (Verdict, String);

impl Run<'_> {
    fn base(&self) -> &Path {
        &self.cfg.base
    }

    fn sync(&mut self) -> Result<Done> {
        if let Some(refused) = self.safety() {
            return Ok((Verdict::Refused, refused));
        }
        self.autocommit()?;

        let mut remote_missing = match self.git.fetch(&self.s.remote, &self.s.branch) {
            Ok(Fetch::Done) => false,
            Ok(Fetch::NoBranch) => {
                note(&format!("{} has no branch {} yet; pushing creates it", self.s.remote, self.s.branch));
                true
            }
            Err(e) => return Ok((Verdict::Error, format!("{e:#}"))),
        };
        let remote_ref = self.s.remote_ref();
        for attempt in 0..=self.s.retries {
            if !remote_missing {
                if let Some(stop) = self.integrate(&remote_ref)? {
                    return Ok(stop);
                }
            }
            let ahead = if remote_missing {
                self.git.run(&["rev-list", "--count", "HEAD"])?.parse().unwrap_or(0)
            } else {
                self.git.ahead_behind(&remote_ref)?.0
            };
            if ahead == 0 {
                break;
            }
            if self.dry_run {
                doing(self.dry_run, &format!("push {} to {}", commits(ahead), self.s.upstream()));
                break;
            }
            match self.git.push(&self.s.remote, &self.s.branch) {
                Ok(()) => {
                    self.pushed += ahead;
                    doing(false, &format!("pushed {} to {}", commits(ahead), self.s.upstream()));
                    break;
                }
                Err(e) => {
                    let first = e.lines().next().unwrap_or("").to_string();
                    if attempt == self.s.retries {
                        return Ok((Verdict::Error, format!("the push was refused {} times; last: {e}", attempt + 1)));
                    }
                    note(&format!("the push was refused ({first}); fetching and trying again"));
                    remote_missing = match self.git.fetch(&self.s.remote, &self.s.branch) {
                        Ok(Fetch::Done) => false,
                        Ok(Fetch::NoBranch) => true,
                        Err(e) => return Ok((Verdict::Error, format!("{e:#}"))),
                    };
                    if !remote_missing && self.git.ahead_behind(&remote_ref)?.1 == 0 {
                        return Ok((Verdict::Error, format!("the push failed, and not because the remote moved on: {e}")));
                    }
                }
            }
        }

        if !self.dry_run {
            self.after_pull();
            if self.pulled + self.pushed > 0 || self.committed > 0 {
                let head = self.git.rev("HEAD").unwrap_or_default();
                let text = format!("{} synced the base: pulled {}, pushed {}", self.node, self.pulled, self.pushed);
                let data = json!({ "commit": head, "node": self.node, "pulled": self.pulled, "pushed": self.pushed,
                                   "committed_files": self.committed });
                if let Some(line) = post_hub(self.cfg, "base.synced", &text, data) {
                    kept(&line);
                }
            }
        }
        let msg = if self.dry_run {
            "Dry run: nothing was changed.".to_string()
        } else if self.pulled + self.pushed == 0 && self.committed == 0 {
            format!("Up to date with {}.", self.s.upstream())
        } else {
            format!("Synced with {}: pulled {}, pushed {}.", self.s.upstream(), commits(self.pulled), commits(self.pushed))
        };
        Ok((Verdict::Ok, msg))
    }

    /// Why the repo must not be touched now, if it must not.
    fn safety(&self) -> Option<String> {
        let b = &self.s.branch;
        if let Some(op) = self.git.in_progress() {
            return Some(format!("the repo is in the middle of {op}; finish or abort it by hand, then rerun"));
        }
        match self.git.branch() {
            None => return Some(format!("HEAD is detached; check out {b} to sync")),
            Some(cur) if &cur != b => {
                return Some(format!("the checkout is on branch {cur}, not {b} (sync.branch); cb sync leaves it alone"))
            }
            Some(_) => {}
        }
        let unmerged = self.git.unmerged();
        if !unmerged.is_empty() {
            return Some(format!("unresolved conflicts in {}; resolve them by hand first", unmerged.join(", ")));
        }
        if !self.git.ok(&["remote", "get-url", &self.s.remote]) {
            return Some(format!("the repo has no remote named {} (sync.remote)", self.s.remote));
        }
        if self.git.rev("HEAD").is_none() {
            return Some("the repo has no commits yet".into());
        }
        None
    }

    fn autocommit(&mut self) -> Result<()> {
        if !self.s.autocommit {
            return Ok(());
        }
        let leaks: Vec<&str> = crate::setup::PRIVATE_PATHS.iter().filter(|(p, _)| !self.git.ignores(p)).map(|(p, _)| *p).collect();
        if !leaks.is_empty() {
            let why = format!("{} not git-ignored, so nothing is auto-committed; run `cb setup`", leaks.join(", "));
            note(&format!("auto-commit skipped: {why}"));
            self.held_back = Some(why);
            return Ok(());
        }
        let prefix = self.git.prefix();
        let changes = self.git.changes(&self.s.pathspecs())?;
        let rels: Vec<String> = changes.iter().map(|c| c.path.strip_prefix(&prefix).unwrap_or(&c.path).to_string()).collect();
        if rels.is_empty() {
            kept("no edits to auto-commit");
            return Ok(());
        }
        let newest = rels
            .iter()
            .filter_map(|r| std::fs::symlink_metadata(self.base().join(r)).ok()?.modified().ok())
            .filter_map(|t| t.elapsed().ok())
            .min();
        if let Some(age) = newest.filter(|a| *a < self.s.quiet) {
            let why = format!(
                "{} edited, the last {} ago; waiting until nothing has changed for {} (sync.quiet)",
                files(rels.len()),
                human(age),
                human(self.s.quiet)
            );
            kept(&format!("auto-commit later: {why}"));
            self.held_back = Some(why);
            return Ok(());
        }
        let scan = lint::scan(self.cfg);
        let findings = lint::lint(&scan, self.cfg);
        let edited: BTreeSet<&str> = rels.iter().map(String::as_str).collect();
        let bad: Vec<_> =
            findings.iter().filter(|f| f.level == Level::Error && f.path.as_deref().is_some_and(|p| edited.contains(p))).collect();
        if !bad.is_empty() {
            let mut paths: Vec<&str> = bad.iter().filter_map(|f| f.path.as_deref()).collect();
            paths.dedup();
            note(&format!("auto-commit skipped: `cb lint` finds errors in the edited entries ({}):", paths.join(", ")));
            for f in &bad {
                println!("      {}: {} [{}]", f.path.as_deref().unwrap_or(""), f.message, f.rule);
            }
            self.held_back = Some(format!("cb lint finds errors in {}", paths.join(", ")));
            return Ok(());
        }
        let list = rels.iter().take(8).cloned().collect::<Vec<_>>().join(", ");
        let more = if rels.len() > 8 { format!(" and {} more", rels.len() - 8) } else { String::new() };
        let subject = format!("sync: edits on {}", self.node);
        if self.dry_run {
            doing(true, &format!("commit {} as \"{subject}\": {list}{more}", files(rels.len())));
            return Ok(());
        }
        // Exactly the files listed above (both sides of a rename), as literal paths from the repo's top.
        let mut specs = Vec::new();
        for c in &changes {
            for p in std::iter::once(&c.path).chain(c.orig.as_ref()) {
                specs.extend_from_slice(format!(":(top,literal){p}").as_bytes());
                specs.push(0);
            }
        }
        self.git.run_with_input(&["add", "--all", "--pathspec-from-file=-", "--pathspec-file-nul"], &specs)?;
        let mut body = String::from("Committed by `cb sync` (sync.autocommit) after the edits had been quiet.\n\n");
        for r in rels.iter().take(50) {
            body.push_str(&format!("- {r}\n"));
        }
        if rels.len() > 50 {
            body.push_str(&format!("- and {} more\n", rels.len() - 50));
        }
        let msg = format!("{subject}\n\n{body}");
        self.git.run_with_input(&["commit", "--quiet", "-m", &msg, "--pathspec-from-file=-", "--pathspec-file-nul"], &specs)?;
        self.committed = rels.len();
        doing(false, &format!("committed {} as \"{subject}\": {list}{more}", files(rels.len())));
        Ok(())
    }

    /// Brings in the remote's new commits. Some(..) ends the run (a conflict, or changes in the way).
    fn integrate(&mut self, remote_ref: &str) -> Result<Option<Done>> {
        let (ahead, behind) = self.git.ahead_behind(remote_ref)?;
        if behind == 0 {
            return Ok(None);
        }
        let head = self.git.rev("HEAD").context("no HEAD")?;
        let tip = self.git.rev(remote_ref).context("no remote branch")?;
        let up = self.s.upstream();
        let target = if ahead == 0 {
            tip.clone()
        } else {
            match self.rebase_in_scratch(&tip)? {
                Rebase::Done(new) => new,
                Rebase::Conflict(files) => return Ok(Some(self.conflict(files, &head, &tip, ahead, behind))),
            }
        };

        // Uncommitted changes stay; if incoming commits touch them, nothing moves.
        let dirty: BTreeSet<String> = self.git.changes(&[":/".to_string()])?.into_iter().map(|c| c.path).collect();
        let incoming: BTreeSet<String> = self.git.diff_names(&head, &target).into_iter().collect();
        let clash: Vec<&String> = dirty.intersection(&incoming).collect();
        if !clash.is_empty() {
            let shown = clash.iter().map(|s| s.as_str()).collect::<Vec<_>>().join(", ");
            let held = self.held_back.as_ref().map(|w| format!(" (they were not auto-committed: {w})")).unwrap_or_default();
            return Ok(Some((
                Verdict::Blocked,
                format!(
                    "{} from {up} change files with uncommitted edits here: {shown}{held}. Nothing was changed; \
                     commit those edits (or let sync.autocommit do it), then rerun",
                    commits(behind)
                ),
            )));
        }
        let what = if ahead == 0 {
            format!("pull {} from {up}", commits(behind))
        } else {
            format!("pull {} from {up} and rebase {} on them", commits(behind), local_commits(ahead))
        };
        if self.dry_run {
            doing(true, &what);
            if ahead > 0 {
                doing(true, &format!("push {} to {up}", local_commits(ahead)));
            }
            return Ok(Some((Verdict::Ok, "Dry run: nothing was changed.".into())));
        }
        if self.git.rev("HEAD").as_deref() != Some(head.as_str()) {
            return Ok(Some((Verdict::Error, "the branch moved while cb sync ran; rerun".into())));
        }
        let o = self.git.output(&["reset", "--quiet", "--keep", &target])?;
        if !o.status.success() {
            return Ok(Some((
                Verdict::Blocked,
                format!("git refused to bring in the new commits, so nothing was changed: {}", git::stderr_of(&o)),
            )));
        }
        self.pulled += behind;
        let done = if ahead == 0 {
            format!("pulled {} from {up}", commits(behind))
        } else {
            format!("pulled {} from {up} and rebased {} on them", commits(behind), local_commits(ahead))
        };
        doing(false, &done);
        Ok(None)
    }

    /// Rebases the local commits onto `onto` in a scratch worktree under .cb/sync, so the checkout people
    /// and editors use is never left mid-rebase.
    fn rebase_in_scratch(&self, onto: &str) -> Result<Rebase> {
        let wt = self.base().join(DIR).join("rebase");
        clear_scratch(&self.git, &wt);
        std::fs::create_dir_all(wt.parent().expect("has a parent"))?;
        self.git.run(&["worktree", "add", "--quiet", "--detach", &wt.to_string_lossy(), "HEAD"])?;
        let w = Git::new(&wt);
        let o = w.output(&["rebase", "--quiet", onto])?;
        let result = if o.status.success() {
            w.run(&["rev-parse", "HEAD"]).map(Rebase::Done)
        } else {
            let files = w.unmerged();
            let _ = w.output(&["rebase", "--abort"]);
            if files.is_empty() {
                Err(anyhow::anyhow!("rebasing the local commits failed: {}", git::stderr_of(&o)))
            } else {
                Ok(Rebase::Conflict(files))
            }
        };
        clear_scratch(&self.git, &wt);
        result
    }

    fn conflict(&mut self, files: Vec<String>, head: &str, tip: &str, ahead: u32, behind: u32) -> Done {
        let up = self.s.upstream();
        let mb = self.git.run(&["merge-base", head, tip]).unwrap_or_default();
        let key = format!("{mb} {}", files.join(","));
        let summary = format!(
            "cb sync on {}: {} in the base at {} conflict with {} from {up} in {}. Nothing was changed. \
             Resolve by hand: cd {} && git pull --rebase",
            self.node,
            local_commits(ahead),
            tilde(self.base()),
            commits(behind),
            files.join(", "),
            tilde(self.base())
        );
        note(&format!("conflict in {}: both sides are kept as they were", files.join(", ")));
        if self.dry_run {
            return (Verdict::Conflict, summary);
        }
        if let Some(c) = self.state.conflict.as_ref().filter(|c| c.key == key) {
            kept(&format!("this conflict was reported at {}; not alerting again", c.since));
            return (Verdict::Conflict, summary);
        }
        if let Some(cmd) = &self.s.on_conflict {
            match alert(cmd, &summary) {
                Ok(()) => kept("ran the alert command (sync.on_conflict)"),
                Err(e) => note(&format!("the alert command (sync.on_conflict) failed: {e}")),
            }
        }
        let data = json!({ "node": self.node, "files": files, "local": head, "remote": tip, "branch": self.s.branch });
        if let Some(line) = post_hub(self.cfg, "base.sync_conflict", &summary, data) {
            kept(&line);
        }
        self.state.conflict =
            Some(Conflict { key, files, local: head.to_string(), remote: tip.to_string(), since: now(), summary: summary.clone() });
        (Verdict::Conflict, summary)
    }

    /// After new commits came in: the workspace instructions follow the base's projects.
    fn after_pull(&self) {
        if self.pulled == 0 {
            return;
        }
        let cfg = match Config::load(self.base(), self.sets) {
            Ok(c) => c,
            Err(e) => {
                note(&format!("the base's settings no longer read after the pull: {e:#}"));
                return;
            }
        };
        match crate::workspace::refresh(&cfg) {
            Ok(paths) => {
                for p in paths {
                    doing(false, &format!("refreshed {} (workspace instructions)", tilde(&p)));
                }
            }
            Err(e) => note(&format!("could not refresh the workspace instructions: {e:#}")),
        }
    }
}

enum Rebase {
    Done(String),
    Conflict(Vec<String>),
}

fn clear_scratch(git: &Git, wt: &Path) {
    if wt.exists() {
        let _ = git.output(&["worktree", "remove", "--force", &wt.to_string_lossy()]);
        if wt.exists() {
            let _ = std::fs::remove_dir_all(wt);
        }
    }
    let _ = git.output(&["worktree", "prune"]);
}

fn commits(n: u32) -> String {
    format!("{n} commit{}", if n == 1 { "" } else { "s" })
}

fn local_commits(n: u32) -> String {
    format!("{n} local commit{}", if n == 1 { "" } else { "s" })
}

fn files(n: usize) -> String {
    format!("{n} file{}", if n == 1 { "" } else { "s" })
}

/// Runs `sync.on_conflict` through the shell with the summary as its argument (and in CB_SYNC_SUMMARY).
fn alert(cmd: &str, summary: &str) -> std::result::Result<(), String> {
    let mut child = std::process::Command::new("sh")
        .arg("-c")
        .arg(format!("{cmd} \"$1\""))
        .arg("cb-sync")
        .arg(summary)
        .env("CB_SYNC_SUMMARY", summary)
        .stdin(std::process::Stdio::null())
        .spawn()
        .map_err(|e| e.to_string())?;
    let start = std::time::Instant::now();
    loop {
        match child.try_wait().map_err(|e| e.to_string())? {
            Some(st) if st.success() => return Ok(()),
            Some(st) => return Err(format!("it exited with {st}")),
            None if start.elapsed() > ALERT_TIMEOUT => {
                let _ = child.kill();
                let _ = child.wait();
                return Err(format!("it ran longer than {} and was stopped", human(ALERT_TIMEOUT)));
            }
            None => std::thread::sleep(Duration::from_millis(100)),
        }
    }
}

/// Posts an event when this machine has a hub token. Never fails the sync: returns a line to show, or
/// None when no hub is configured.
fn post_hub(cfg: &Config, kind: &str, text: &str, data: serde_json::Value) -> Option<String> {
    crate::hub::client::find_token(cfg).ok()?;
    let c = crate::hub::client::Client::from_config(cfg).ok()?;
    match c.post("/v1/events", &json!({ "kind": kind, "text": text, "data": data })) {
        Ok(_) => Some(format!("posted {kind} to the hub")),
        Err(e) => Some(format!("could not post {kind} to the hub ({e:#}); carrying on")),
    }
}

// ---------------------------------------------------------------- status

#[derive(Debug, Serialize)]
pub struct Status {
    pub base: String,
    pub repo: bool,
    pub branch: Option<String>,
    pub upstream: String,
    pub ahead: Option<u32>,
    pub behind: Option<u32>,
    pub uncommitted: Vec<String>,
    pub in_progress: Option<String>,
    pub enabled: bool,
    pub every: String,
    pub autocommit: bool,
    pub state: State,
}

pub fn status(cfg: &Config) -> Result<Status> {
    let s = Settings::from_config(cfg)?;
    let git = Git::new(&cfg.base);
    let repo = git.is_repo();
    let (ahead, behind) = match repo.then(|| git.ahead_behind(&s.remote_ref()).ok()).flatten() {
        Some((a, b)) => (Some(a), Some(b)),
        None => (None, None),
    };
    let prefix = git.prefix();
    let uncommitted = if repo {
        git.changes(&[".".into(), ":(exclude).cb".into()])?
            .into_iter()
            .map(|c| c.path.strip_prefix(&prefix).map(str::to_string).unwrap_or(c.path))
            .collect()
    } else {
        Vec::new()
    };
    Ok(Status {
        base: tilde(&cfg.base),
        repo,
        branch: if repo { git.branch() } else { None },
        upstream: s.upstream(),
        ahead,
        behind,
        uncommitted,
        in_progress: if repo { git.in_progress().map(str::to_string) } else { None },
        enabled: s.enabled,
        every: human(s.every),
        autocommit: s.autocommit,
        state: State::load(&cfg.base),
    })
}

pub fn print_status(cfg: &Config, json_out: bool) -> Result<()> {
    let st = status(cfg)?;
    if json_out {
        println!("{}", serde_json::to_string_pretty(&st)?);
        return Ok(());
    }
    println!("Base:        {}", st.base);
    if !st.repo {
        println!("Git:         the base is not a git repo, so there is nothing to sync");
        return Ok(());
    }
    println!("Branch:      {} (syncs with {})", st.branch.as_deref().unwrap_or("detached HEAD"), st.upstream);
    if let Some(op) = &st.in_progress {
        println!("Git:         in the middle of {op}; cb sync waits until it is finished");
    }
    match (st.ahead, st.behind) {
        (Some(a), Some(b)) => println!("Ahead:       {a}, behind {b} (as of the last fetch)"),
        _ => println!("Ahead:       unknown: {} has not been fetched yet", st.upstream),
    }
    if st.uncommitted.is_empty() {
        println!("Uncommitted: nothing");
    } else {
        let shown: Vec<&str> = st.uncommitted.iter().take(10).map(String::as_str).collect();
        let more = if st.uncommitted.len() > 10 { format!(", and {} more", st.uncommitted.len() - 10) } else { String::new() };
        println!("Uncommitted: {} ({}{more})", files(st.uncommitted.len()), shown.join(", "));
    }
    println!(
        "Schedule:    {}; auto-commit {}",
        if st.enabled { format!("every {} (sync.enabled)", st.every) } else { "off (sync.enabled: false)".into() },
        if st.autocommit { "on" } else { "off" }
    );
    match &st.state.last_run {
        None => println!("Last run:    never"),
        Some(t) => {
            let ago = age_of(t).map(|a| format!(", {} ago", human(a))).unwrap_or_default();
            println!(
                "Last run:    {t}{ago}: {} - {}",
                st.state.result.as_deref().unwrap_or("?"),
                st.state.message.as_deref().unwrap_or("")
            );
        }
    }
    if let Some(t) = &st.state.last_success {
        let ago = age_of(t).map(|a| format!(" ({} ago)", human(a))).unwrap_or_default();
        println!("Last synced: {t}{ago}");
    }
    if let Some(c) = &st.state.conflict {
        println!("Conflict:    since {} in {}: {}", c.since, c.files.join(", "), c.summary);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn human_durations() {
        assert_eq!(human(Duration::from_secs(5)), "5s");
        assert_eq!(human(Duration::from_secs(300)), "5m");
        assert_eq!(human(Duration::from_secs(3 * 3600)), "3h");
        assert_eq!(human(Duration::from_secs(3 * 86_400)), "3d");
    }
}
