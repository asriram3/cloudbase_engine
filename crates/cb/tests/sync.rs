//! `cb sync` end to end: a bare "remote" and two clones of a base, A and B, synced with the real binary.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

struct World {
    dir: tempfile::TempDir,
    remote: PathBuf,
    a: PathBuf,
    b: PathBuf,
}

fn text(o: &Output) -> String {
    format!("{}{}", String::from_utf8_lossy(&o.stdout), String::from_utf8_lossy(&o.stderr))
}

impl World {
    fn home(&self) -> PathBuf {
        self.dir.path().join("home")
    }

    /// Runs cb in `dir` with a throwaway home, never touching this machine's timers.
    fn cb(&self, dir: &Path, args: &[&str]) -> Output {
        Command::new(env!("CARGO_BIN_EXE_cb"))
            .args(args)
            .current_dir(dir)
            .env_remove("CLOUDBASE_DIR")
            .env_remove("CB_SESSION")
            .env_remove("XDG_STATE_HOME")
            .env_remove("CLAUDE_CONFIG_DIR")
            .env_remove("HC_SOCKET")
            .env_remove("HC_TERMINAL_SOCKET")
            .env_remove("HC_TERMINAL_ID")
            .env_remove("CB_HUB_TOKEN")
            .env_remove("CODEX_HOME")
            .env("HOME", self.home())
            .env("XDG_CONFIG_HOME", self.home().join(".config"))
            .env("CB_SYNC_NO_SCHEDULER", "1")
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .output()
            .expect("cb runs")
    }

    fn sync(&self, dir: &Path, extra: &[&str]) -> Output {
        let mut args = vec!["sync"];
        args.extend(extra);
        self.cb(dir, &args)
    }

    fn git(&self, dir: &Path, args: &[&str]) -> String {
        let o = Command::new("git")
            .args(args)
            .current_dir(dir)
            .env("HOME", self.home())
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .output()
            .expect("git runs");
        assert!(o.status.success(), "git {args:?} in {}: {}", dir.display(), text(&o));
        String::from_utf8_lossy(&o.stdout).trim().to_string()
    }

    fn commit(&self, dir: &Path, rel: &str, body: &str, msg: &str) {
        write(dir, rel, body);
        self.git(dir, &["add", rel]);
        self.git(dir, &["commit", "-q", "-m", msg]);
    }

    fn head(&self, dir: &Path) -> String {
        self.git(dir, &["rev-parse", "HEAD"])
    }

    fn remote_head(&self) -> String {
        self.git(&self.remote, &["rev-parse", "main"])
    }
}

fn write(dir: &Path, rel: &str, body: &str) {
    let p = dir.join(rel);
    fs::create_dir_all(p.parent().unwrap()).unwrap();
    fs::write(p, body).unwrap();
}

fn read(dir: &Path, rel: &str) -> String {
    fs::read_to_string(dir.join(rel)).unwrap_or_default()
}

fn note(id: &str, body: &str) -> String {
    format!("---\nid: {id}\ntype: note\ntitle: {id}\ncreated: 2026-01-01\nupdated: 2026-01-02\n---\n\n{body}\n")
}

/// Makes a file look untouched for two hours, so auto-commit's quiet period has passed.
fn age(dir: &Path, rel: &str) {
    let ok = Command::new("touch").args(["-d", "2 hours ago"]).arg(dir.join(rel)).status().unwrap().success();
    assert!(ok, "touch -d works");
}

/// A base made by `cb init`, pushed to a bare remote, and cloned twice.
fn world() -> World {
    let dir = tempfile::tempdir().unwrap();
    let home = dir.path().join("home");
    fs::create_dir_all(&home).unwrap();
    let w = World { remote: dir.path().join("remote.git"), a: dir.path().join("a"), b: dir.path().join("b"), dir };
    w.git(w.dir.path(), &["init", "-q", "--bare", "-b", "main", w.remote.to_str().unwrap()]);
    let o = w.cb(w.dir.path(), &["init", w.a.to_str().unwrap()]);
    assert!(o.status.success(), "{}", text(&o));
    w.git(&w.a, &["init", "-q", "-b", "main"]);
    w.git(&w.a, &["config", "user.name", "Test A"]);
    w.git(&w.a, &["config", "user.email", "a@example.com"]);
    w.git(&w.a, &["add", "-A"]);
    w.git(&w.a, &["commit", "-q", "-m", "a new base"]);
    w.git(&w.a, &["remote", "add", "origin", w.remote.to_str().unwrap()]);
    w.git(&w.a, &["push", "-q", "-u", "origin", "main"]);
    w.git(w.dir.path(), &["clone", "-q", w.remote.to_str().unwrap(), w.b.to_str().unwrap()]);
    w.git(&w.b, &["config", "user.name", "Test B"]);
    w.git(&w.b, &["config", "user.email", "b@example.com"]);
    w
}

#[test]
fn clean_pull_and_push_between_two_clones() {
    let w = world();
    let o = w.sync(&w.a, &[]);
    assert!(o.status.success() && text(&o).contains("Up to date with origin/main"), "{}", text(&o));

    // A commits and syncs: pushed. B syncs: pulled.
    w.commit(&w.a, "notes/one.md", &note("one", "From A."), "one");
    let o = w.sync(&w.a, &[]);
    assert!(o.status.success() && text(&o).contains("pushed 1 commit to origin/main"), "{}", text(&o));
    assert_eq!(w.remote_head(), w.head(&w.a));
    let o = w.sync(&w.b, &[]);
    assert!(o.status.success() && text(&o).contains("pulled 1 commit from origin/main"), "{}", text(&o));
    assert!(read(&w.b, "notes/one.md").contains("From A."));

    // Both commit different files: B rebases its commit onto A's and pushes; A then pulls it.
    w.commit(&w.a, "notes/two.md", &note("two", "A again."), "two");
    w.commit(&w.b, "notes/three.md", &note("three", "From B."), "three");
    assert!(w.sync(&w.a, &[]).status.success());
    let o = w.sync(&w.b, &[]);
    assert!(o.status.success(), "{}", text(&o));
    assert!(text(&o).contains("rebased 1 local commit on them") && text(&o).contains("pushed 1 commit"), "{}", text(&o));
    assert!(!w.b.join(".cb/sync/rebase").exists(), "the scratch worktree is cleaned up");
    assert!(w.git(&w.b, &["worktree", "list"]).lines().count() == 1, "no worktree left registered");
    let o = w.sync(&w.a, &[]);
    assert!(o.status.success() && read(&w.a, "notes/three.md").contains("From B."), "{}", text(&o));
    assert_eq!(w.head(&w.a), w.head(&w.b));
    let log = w.git(&w.a, &["log", "--format=%s"]);
    assert_eq!(log.lines().take(3).collect::<Vec<_>>(), ["three", "two", "one"], "history stays linear: {log}");

    // Status and doctor report the last run; state lives in the git-ignored .cb/.
    let o = w.cb(&w.a, &["sync", "status"]);
    let t = text(&o);
    assert!(t.contains("Ahead:       0, behind 0") && t.contains("Uncommitted: nothing") && t.contains(": ok - "), "{t}");
    let o = w.cb(&w.a, &["sync", "--status", "--json"]);
    let v: serde_json::Value = serde_json::from_slice(&o.stdout).expect("status --json is JSON");
    assert_eq!(v["state"]["result"], "ok");
    assert_eq!(w.git(&w.a, &["status", "--porcelain"]), "", "sync leaves nothing to commit");
    let t = text(&w.cb(&w.a, &["doctor"]));
    assert!(t.contains("not scheduled on this machine") && t.contains("last synced"), "{t}");
}

#[test]
fn dry_run_changes_nothing() {
    let w = world();
    w.commit(&w.a, "notes/one.md", &note("one", "x"), "one");
    assert!(w.sync(&w.a, &[]).status.success());
    w.commit(&w.b, "notes/two.md", &note("two", "y"), "two");
    let before = w.head(&w.b);
    let o = w.sync(&w.b, &["--dry-run"]);
    let t = text(&o);
    assert!(o.status.success() && t.contains("would pull 1 commit") && t.contains("would push 1 local commit"), "{t}");
    assert_eq!(w.head(&w.b), before);
    assert!(!w.b.join("notes/one.md").exists());
    assert!(!w.b.join(".cb/sync/state.json").exists(), "a dry run records nothing");
}

#[test]
fn auto_commit_waits_for_quiet_then_commits() {
    let w = world();
    let on = ["--set", "sync.autocommit=true", "--set", "node=laptop"];
    write(&w.b, "notes/edit.md", &note("edit", "Typed in an editor."));

    // Just written: not yet quiet, so it waits; nothing is committed and nothing breaks.
    let o = w.sync(&w.b, &on);
    assert!(o.status.success() && text(&o).contains("auto-commit later"), "{}", text(&o));
    assert_eq!(w.git(&w.b, &["status", "--porcelain"]), "?? notes/edit.md");

    // Off by default: the edit stays uncommitted.
    age(&w.b, "notes/edit.md");
    let o = w.sync(&w.b, &[]);
    assert!(o.status.success() && !text(&o).contains("committed"), "{}", text(&o));

    // Quiet and lint-clean: committed and pushed, under the node's name.
    let o = w.sync(&w.b, &on);
    assert!(o.status.success(), "{}", text(&o));
    assert!(text(&o).contains("committed 1 file as \"sync: edits on laptop\"") && text(&o).contains("pushed 1 commit"), "{}", text(&o));
    assert_eq!(w.git(&w.remote, &["log", "-1", "--format=%s", "main"]), "sync: edits on laptop");
    assert_eq!(w.git(&w.b, &["status", "--porcelain"]), "");

    // Git-ignored files are never committed, nor is .cb/.
    write(&w.b, "secrets/token", "s3cret");
    write(&w.b, "config.local.yaml", "node: laptop\n");
    let o = w.sync(&w.b, &on);
    assert!(text(&o).contains("no edits to auto-commit"), "{}", text(&o));
    assert!(!w.git(&w.remote, &["ls-tree", "-r", "--name-only", "main"]).contains("secrets/"));
}

#[test]
fn lint_errors_block_auto_commit() {
    let w = world();
    let on = ["--set", "sync.autocommit=true"];
    // No title, and a date that is not one: errors.
    write(&w.b, "notes/bad.md", "---\nid: bad\ntype: note\ncreated: soon\nupdated: 2026-01-02\n---\n\nHalf done.\n");
    write(&w.b, "notes/good.md", &note("good", "Fine."));
    age(&w.b, "notes/bad.md");
    age(&w.b, "notes/good.md");
    w.commit(&w.a, "notes/other.md", &note("other", "From A."), "other");
    assert!(w.sync(&w.a, &[]).status.success());

    let before = w.head(&w.b);
    let o = w.sync(&w.b, &on);
    let t = text(&o);
    assert!(t.contains("auto-commit skipped: `cb lint` finds errors in the edited entries (notes/bad.md"), "{t}");
    assert!(t.contains("required field `title` is missing"), "{t}");
    // The pull still happens; the edits stay as they were, uncommitted.
    assert!(o.status.success() && t.contains("pulled 1 commit"), "{t}");
    assert_eq!(w.git(&w.b, &["rev-list", "--count", &format!("{before}..HEAD")]), "1");
    assert!(read(&w.b, "notes/bad.md").contains("Half done.") && read(&w.b, "notes/good.md").contains("Fine."));
    assert_eq!(w.git(&w.remote, &["log", "-1", "--format=%s", "main"]), "other");

    // Once fixed, the edits go in.
    write(&w.b, "notes/bad.md", &note("bad", "Done."));
    age(&w.b, "notes/bad.md");
    let o = w.sync(&w.b, &on);
    assert!(o.status.success() && text(&o).contains("committed 2 files"), "{}", text(&o));
}

#[test]
fn a_conflict_aborts_keeps_both_sides_and_alerts_once() {
    let w = world();
    w.commit(&w.a, "notes/shared.md", &note("shared", "Line one."), "shared");
    assert!(w.sync(&w.a, &[]).status.success());
    assert!(w.sync(&w.b, &[]).status.success());

    w.commit(&w.a, "notes/shared.md", &note("shared", "A's version."), "a edits");
    assert!(w.sync(&w.a, &[]).status.success());
    w.commit(&w.b, "notes/shared.md", &note("shared", "B's version."), "b edits");
    write(&w.b, "notes/wip.md", "uncommitted work\n");

    let alerts = w.dir.path().join("alerts.txt");
    let script = w.dir.path().join("alert.sh");
    fs::write(&script, format!("#!/bin/sh\necho \"$1\" >> {}\n", alerts.display())).unwrap();
    Command::new("chmod").arg("+x").arg(&script).status().unwrap();
    let set = format!("sync.on_conflict={}", script.display());

    let b_before = w.head(&w.b);
    let remote_before = w.remote_head();
    let o = w.sync(&w.b, &["--set", &set]);
    let t = text(&o);
    assert!(!o.status.success(), "a conflict fails the run: {t}");
    assert!(t.contains("conflict in notes/shared.md") && t.contains("ran the alert command"), "{t}");
    // Both sides are intact: B's commit, B's file, B's uncommitted work, the remote; no rebase left behind.
    assert_eq!(w.head(&w.b), b_before);
    assert!(read(&w.b, "notes/shared.md").contains("B's version."));
    assert_eq!(read(&w.b, "notes/wip.md"), "uncommitted work\n");
    assert_eq!(w.remote_head(), remote_before);
    assert!(w.git(&w.remote, &["show", "main:notes/shared.md"]).contains("A's version."));
    assert_eq!(w.git(&w.b, &["status", "--porcelain"]), "?? notes/wip.md");
    assert!(!w.b.join(".git/rebase-merge").exists() && !w.b.join(".git/rebase-apply").exists());
    assert_eq!(w.git(&w.b, &["branch", "--show-current"]), "main");
    let summary = fs::read_to_string(&alerts).unwrap();
    assert!(summary.contains("conflict with 1 commit from origin/main in notes/shared.md"), "{summary}");

    // The same conflict again: no second alert.
    let o = w.sync(&w.b, &["--set", &set]);
    assert!(!o.status.success() && text(&o).contains("not alerting again"), "{}", text(&o));
    assert_eq!(fs::read_to_string(&alerts).unwrap().lines().count(), 1);
    let t = text(&w.cb(&w.b, &["sync", "status"]));
    assert!(t.contains("Conflict:    since") && t.contains("notes/shared.md"), "{t}");
    assert!(text(&w.cb(&w.b, &["doctor"])).contains("a sync conflict is waiting"));

    // Resolved by hand: the next sync succeeds and clears it.
    w.git(&w.b, &["reset", "-q", "--hard", "origin/main"]);
    let o = w.sync(&w.b, &[]);
    assert!(o.status.success(), "{}", text(&o));
    assert!(!text(&w.cb(&w.b, &["sync", "status"])).contains("Conflict:"));
}

#[test]
fn uncommitted_edits_survive_a_pull() {
    let w = world();
    w.commit(&w.a, "notes/x.md", &note("x", "x1"), "x");
    w.commit(&w.a, "notes/y.md", &note("y", "y1"), "y");
    assert!(w.sync(&w.a, &[]).status.success());
    assert!(w.sync(&w.b, &[]).status.success());

    // B edits x without committing, and starts a new file; A changes y. B's pull keeps both edits.
    write(&w.b, "notes/x.md", &note("x", "x edited on B"));
    write(&w.b, "notes/new.md", "draft\n");
    w.commit(&w.a, "notes/y.md", &note("y", "y2"), "y2");
    assert!(w.sync(&w.a, &[]).status.success());
    let o = w.sync(&w.b, &[]);
    assert!(o.status.success() && text(&o).contains("pulled 1 commit"), "{}", text(&o));
    assert!(read(&w.b, "notes/x.md").contains("x edited on B") && read(&w.b, "notes/y.md").contains("y2"));
    assert_eq!(read(&w.b, "notes/new.md"), "draft\n");

    // With a local commit too: rebased, pushed, and the edits still there.
    w.commit(&w.b, "notes/z.md", &note("z", "z1"), "z");
    w.commit(&w.a, "notes/y.md", &note("y", "y3"), "y3");
    assert!(w.sync(&w.a, &[]).status.success());
    let o = w.sync(&w.b, &[]);
    assert!(o.status.success() && text(&o).contains("rebased 1 local commit"), "{}", text(&o));
    assert!(read(&w.b, "notes/x.md").contains("x edited on B") && read(&w.b, "notes/y.md").contains("y3"));
    assert_eq!(w.git(&w.b, &["status", "--porcelain"]), "M notes/x.md\n?? notes/new.md");

    // Now A changes x itself: pulling would overwrite B's edit, so nothing moves.
    w.commit(&w.a, "notes/x.md", &note("x", "x from A"), "x2");
    assert!(w.sync(&w.a, &[]).status.success());
    let before = w.head(&w.b);
    let o = w.sync(&w.b, &[]);
    let t = text(&o);
    assert!(!o.status.success() && t.contains("Not synced (blocked)") && t.contains("notes/x.md"), "{t}");
    assert_eq!(w.head(&w.b), before);
    assert!(read(&w.b, "notes/x.md").contains("x edited on B"));
}

#[test]
fn refuses_mid_rebase_off_branch_and_detached() {
    let w = world();
    w.git(&w.b, &["checkout", "-q", "-b", "side"]);
    let o = w.sync(&w.b, &[]);
    assert!(!o.status.success() && text(&o).contains("on branch side, not main"), "{}", text(&o));
    w.git(&w.b, &["checkout", "-q", "--detach"]);
    let o = w.sync(&w.b, &[]);
    assert!(!o.status.success() && text(&o).contains("HEAD is detached"), "{}", text(&o));
    w.git(&w.b, &["checkout", "-q", "main"]);
    fs::create_dir_all(w.b.join(".git/rebase-merge")).unwrap();
    let o = w.sync(&w.b, &[]);
    assert!(!o.status.success() && text(&o).contains("in the middle of a rebase"), "{}", text(&o));
    fs::remove_dir_all(w.b.join(".git/rebase-merge")).unwrap();
    let o = w.sync(&w.b, &["--set", "sync.branch=trunk"]);
    assert!(!o.status.success() && text(&o).contains("not trunk"), "{}", text(&o));
    assert!(w.sync(&w.b, &[]).status.success());
}

#[test]
fn an_unreachable_hub_never_fails_the_sync() {
    let w = world();
    write(&w.a, "secrets/hub-token", "cb_test_token\n");
    w.commit(&w.a, "notes/one.md", &note("one", "x"), "one");
    let o = w.sync(&w.a, &["--set", "hub.url=http://127.0.0.1:9"]);
    assert!(o.status.success(), "{}", text(&o));
    assert!(text(&o).contains("could not post base.synced to the hub"), "{}", text(&o));
}

#[test]
fn a_pull_refreshes_the_workspace_instructions() {
    let w = world();
    let dev = w.dir.path().to_path_buf();
    let o = w.cb(&w.b, &["setup", "--node", "nodeb", "--repos-root", dev.to_str().unwrap()]);
    assert!(o.status.success(), "{}", text(&o));
    assert!(!read(&dev, "AGENTS.md").contains("| garden |"));

    w.commit(
        &w.a,
        "data/projects/garden/garden.md",
        "---\nid: garden\ntype: project\ntitle: Garden\ncode: GARDEN\nstatus: active\ncreated: 2026-01-01\nupdated: 2026-01-01\n---\n\nVeg.\n",
        "garden",
    );
    assert!(w.sync(&w.a, &[]).status.success());
    let o = w.sync(&w.b, &[]);
    assert!(o.status.success() && text(&o).contains("refreshed") && text(&o).contains("AGENTS.md"), "{}", text(&o));
    assert!(read(&dev, "AGENTS.md").contains("| garden | GARDEN | Garden | active |"), "{}", read(&dev, "AGENTS.md"));
}

#[cfg(target_os = "linux")]
#[test]
fn setup_installs_updates_and_removes_the_timer() {
    let w = world();
    let units = w.home().join(".config/systemd/user");
    let on = ["setup", "--node", "nodeb", "--set", "sync.enabled=true"];
    let o = w.cb(&w.b, &[&on[..], &["--dry-run"]].concat());
    assert!(o.status.success() && text(&o).contains("would write ~/.config/systemd/user/cb-sync.service"), "{}", text(&o));
    assert!(!units.exists(), "a dry run installs nothing");

    let o = w.cb(&w.b, &on);
    assert!(o.status.success(), "{}", text(&o));
    assert!(text(&o).contains("not starting it (CB_SYNC_NO_SCHEDULER is set)"), "{}", text(&o));
    let service = read(&units, "cb-sync.service");
    let base = w.b.canonicalize().unwrap();
    assert!(service.contains(&format!("--base \"{}\" sync", base.display())) && service.contains("Type=oneshot"), "{service}");
    assert!(read(&units, "cb-sync.timer").contains("OnUnitActiveSec=900s"));

    let o = w.cb(&w.b, &on);
    assert!(text(&o).contains("= ~/.config/systemd/user/cb-sync.timer is up to date"), "rerun changes nothing: {}", text(&o));
    let t = text(&w.cb(&w.b, &["doctor", "--set", "sync.enabled=true"]));
    assert!(t.contains("cb-sync.timer is installed and up to date") && t.contains("never synced"), "{t}");

    let o = w.cb(&w.b, &[&on[..], &["--set", "sync.every=1h"]].concat());
    assert!(text(&o).contains("+ update ~/.config/systemd/user/cb-sync.timer"), "{}", text(&o));
    assert!(read(&units, "cb-sync.timer").contains("OnUnitActiveSec=3600s"));

    // Someone's own file is never overwritten.
    fs::write(units.join("cb-sync.service"), "[Service]\nExecStart=/bin/true\n").unwrap();
    let o = w.cb(&w.b, &on);
    assert!(text(&o).contains("was not written by cb setup; left alone"), "{}", text(&o));
    assert_eq!(read(&units, "cb-sync.service"), "[Service]\nExecStart=/bin/true\n");

    // Turned off: setup removes the files it wrote, and only those.
    let o = w.cb(&w.b, &["setup"]);
    assert!(text(&o).contains("remove the sync timer, since sync.enabled is false"), "{}", text(&o));
    assert!(!units.join("cb-sync.timer").exists() && units.join("cb-sync.service").exists());
}

/// agents.auto_join and agents.serve: setup adds the hooks and the service, and takes back only its own.
#[cfg(target_os = "linux")]
#[test]
fn setup_adds_and_removes_the_agent_hooks_and_service() {
    let w = world();
    let settings = w.home().join(".claude/settings.json");
    fs::create_dir_all(settings.parent().unwrap()).unwrap();
    let mine = "{\n  \"theme\": \"dark\",\n  \"hooks\": {\n    \"Stop\": [\n      {\n        \"hooks\": [\n          {\n            \"type\": \"command\",\n            \"command\": \"say done\"\n          }\n        ]\n      }\n    ]\n  },\n  \"apple\": 1\n}\n";
    fs::write(&settings, mine).unwrap();
    let unit = w.home().join(".config/systemd/user/cb-agents.service");
    let off = ["setup", "--node", "nodeb", "--set", "agents.herdr.bin=/nowhere/hc"];
    let on = [&off[..], &["--set", "agents.auto_join=true", "--set", "agents.serve=true"]].concat();

    let o = w.cb(&w.b, &off);
    assert!(o.status.success() && text(&o).contains("sessions do not join the roster by themselves"), "{}", text(&o));
    let o = w.cb(&w.b, &[&on[..], &["--dry-run"]].concat());
    assert!(text(&o).contains("would add cb's hooks to ~/.claude/settings.json"), "{}", text(&o));
    assert!(fs::read_to_string(&settings).unwrap() == mine && !unit.exists(), "nothing by default or in a dry run");

    let o = w.cb(&w.b, &on);
    assert!(o.status.success() && text(&o).contains("herdr's `hc` was not found"), "{}", text(&o));
    let with = fs::read_to_string(&settings).unwrap();
    let base = w.b.canonicalize().unwrap();
    assert!(with.contains("say done") && with.contains(&format!("--base '{}' agent hook --managed", base.display())), "{with}");
    assert!(fs::read_to_string(&unit).unwrap().contains(&format!("--base \"{}\" agent serve", base.display())));
    let names: Vec<_> = fs::read_dir(settings.parent().unwrap()).unwrap().map(|f| f.unwrap().file_name()).collect();
    assert_eq!(names, ["settings.json"], "no copies are left behind");
    let o = w.cb(&w.b, &on);
    assert!(text(&o).contains("settings.json has cb's hooks") && fs::read_to_string(&settings).unwrap() == with, "{}", text(&o));

    let doctor = |sets: &[&str]| text(&w.cb(&w.b, &[&["doctor", "--set", "agents.herdr.bin=/nowhere/hc"], sets].concat()));
    let t = doctor(&["--set", "agents.auto_join=true", "--set", "agents.serve=true"]);
    for want in ["has cb's hooks, so sessions join", "cb-agents.service is installed and up to date", "warn herdr's `hc` was not found"] {
        assert!(t.contains(want), "{want}: {t}");
    }
    let t = doctor(&[]);
    assert!(t.contains("still has cb's hooks; run `cb setup`") && t.contains("ok   herdr's `hc` was not found"), "{t}");

    let o = w.cb(&w.b, &off);
    assert!(text(&o).contains("remove cb's hooks") && text(&o).contains("stop and remove"), "{}", text(&o));
    assert_eq!(fs::read_to_string(&settings).unwrap(), mine, "exactly as it was");
    assert!(!unit.exists());

    // A file cb cannot read, and a service someone else wrote, stay as they are.
    fs::write(&settings, "{ // mine\n}").unwrap();
    fs::write(&unit, "[Service]\n").unwrap();
    let o = w.cb(&w.b, &on);
    assert!(o.status.success() && text(&o).contains("is left alone") && text(&o).contains("was not written by cb setup"), "{}", text(&o));
    assert_eq!(
        (fs::read_to_string(&settings).unwrap().as_str(), fs::read_to_string(&unit).unwrap().as_str()),
        ("{ // mine\n}", "[Service]\n")
    );
}
