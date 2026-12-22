//! End-to-end tests: run the real `cb` binary against throwaway bases.

use std::fs;
use std::path::Path;
use std::process::{Command, Output};

/// Runs cb with a throwaway home folder, so the machine's own pointer file and ~/.codex never come in.
fn cb(dir: &Path, args: &[&str]) -> Output {
    let home = tempfile::tempdir().unwrap();
    cb_home(dir, home.path(), args)
}

fn cb_home(dir: &Path, home: &Path, args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_cb"))
        .args(args)
        .current_dir(dir)
        .env_remove("CLOUDBASE_DIR")
        .env_remove("XDG_CONFIG_HOME")
        .env_remove("CODEX_HOME")
        .env_remove("CB_SESSION")
        .env_remove("XDG_STATE_HOME")
        .env_remove("CLAUDE_CONFIG_DIR")
        .env_remove("HC_SOCKET")
        .env_remove("HC_TERMINAL_SOCKET")
        .env_remove("HC_TERMINAL_ID")
        .env("HOME", home)
        .env("NO_COLOR", "1")
        .output()
        .expect("cb runs")
}

fn text(o: &Output) -> String {
    format!("{}{}", String::from_utf8_lossy(&o.stdout), String::from_utf8_lossy(&o.stderr))
}

fn write(base: &Path, rel: &str, body: &str) {
    let p = base.join(rel);
    fs::create_dir_all(p.parent().unwrap()).unwrap();
    fs::write(p, body).unwrap();
}

fn entry(id: &str, ty: &str, extra: &str) -> String {
    format!("---\nid: {id}\ntype: {ty}\ntitle: {id}\ncreated: 2026-01-01\nupdated: 2026-01-02\n{extra}---\n\nBody.\n")
}

fn base() -> tempfile::TempDir {
    let d = tempfile::tempdir().unwrap();
    write(d.path(), "config.yaml", "version: 1\nengine: \">=0.6, <0.7\"\n");
    d
}

#[test]
fn init_makes_a_clean_base_and_never_overwrites() {
    let d = tempfile::tempdir().unwrap();
    let target = d.path().join("mybase");
    let o = cb(d.path(), &["init", target.to_str().unwrap()]);
    assert!(o.status.success(), "{}", text(&o));
    assert!(target.join(".gitignore").exists(), "gitignore is renamed to .gitignore");
    assert!(target.join("data/projects/life/life.md").exists());
    let life = fs::read_to_string(target.join("data/projects/life/life.md")).unwrap();
    assert!(!life.contains("{{today}}"), "dates are filled in");

    let o = cb(&target, &["lint", "--strict"]);
    assert!(o.status.success(), "a new base lints clean: {}", text(&o));
    let o = cb(&target, &["config", "check"]);
    assert!(o.status.success() && text(&o).contains("0 errors, 0 warnings"), "{}", text(&o));

    fs::write(target.join("config.yaml"), "version: 1\n# mine\n").unwrap();
    let o = cb(d.path(), &["init", target.to_str().unwrap()]);
    assert!(text(&o).contains("= kept     config.yaml"), "{}", text(&o));
    assert!(fs::read_to_string(target.join("config.yaml")).unwrap().contains("# mine"));
}

#[test]
fn finds_the_base_upward_by_env_and_by_flag() {
    let b = base();
    write(b.path(), "notes/deep/x.md", &entry("x", "note", ""));
    let o = cb(&b.path().join("notes/deep"), &["config", "get", "version"]);
    assert_eq!(String::from_utf8_lossy(&o.stdout).trim(), "1", "{}", text(&o));

    let elsewhere = tempfile::tempdir().unwrap();
    let o = cb(elsewhere.path(), &["config", "get", "version"]);
    assert!(!o.status.success() && text(&o).contains("no base found"), "{}", text(&o));

    let o = Command::new(env!("CARGO_BIN_EXE_cb"))
        .args(["config", "get", "version"])
        .current_dir(elsewhere.path())
        .env("CLOUDBASE_DIR", b.path())
        .output()
        .unwrap();
    assert!(o.status.success(), "{}", text(&o));

    let o = cb(elsewhere.path(), &["--base", elsewhere.path().to_str().unwrap(), "doctor"]);
    assert!(text(&o).contains("is not a base"), "{}", text(&o));
}

#[test]
fn settings_merge_in_order() {
    let b = base();
    write(b.path(), "config.yaml", "version: 1\nengine: \">=0.6, <0.7\"\nwork:\n  lease: 5m\n");
    write(b.path(), "config.local.yaml", "node: box\nwork:\n  heartbeat: 1m\n");
    let get = |args: &[&str], env: Option<(&str, &str)>| {
        let mut c = Command::new(env!("CARGO_BIN_EXE_cb"));
        c.args(args).current_dir(b.path()).env_remove("CLOUDBASE_DIR");
        if let Some((k, v)) = env {
            c.env(k, v);
        }
        String::from_utf8_lossy(&c.output().unwrap().stdout).trim().to_string()
    };
    assert_eq!(get(&["config", "get", "work.lease"], None), "5m", "config.yaml beats defaults");
    assert_eq!(get(&["config", "get", "work.heartbeat"], None), "1m", "local beats defaults, maps merge");
    assert_eq!(get(&["config", "get", "budgets.reserve"], None), "20%", "defaults fill the rest");
    assert_eq!(get(&["config", "get", "work.lease"], Some(("CLOUDBASE_WORK__LEASE", "7m"))), "7m", "env beats files");
    assert_eq!(
        get(&["--set", "work.lease=9m", "config", "get", "work.lease"], Some(("CLOUDBASE_WORK__LEASE", "7m"))),
        "9m",
        "flags beat env"
    );
}

#[test]
fn config_check_reports_unknown_bad_and_misplaced_keys() {
    let b = base();
    write(
        b.path(),
        "config.yaml",
        "version: 1\nengine: \">=0.6, <0.7\"\nnode: box\nwork:\n  lease: soon\n  colour: blue\nhub:\n  url: http://hub:7400\n",
    );
    let o = cb(b.path(), &["config", "check"]);
    let t = text(&o);
    assert!(!o.status.success());
    assert!(t.contains("`work.lease`: \"soon\" is not a duration"), "{t}");
    assert!(t.contains("unknown key `work.colour`"), "{t}");
    assert!(t.contains("`node` is a per-machine setting"), "{t}");
    assert!(!t.contains("hub.url"), "a valid url passes: {t}");

    write(b.path(), "config.yaml", "version: 1\nengine: \">=5.0\"\n");
    let t = text(&cb(b.path(), &["config", "check"]));
    assert!(t.contains("outside the base's range") && t.contains("warning"), "0.x only warns: {t}");
}

#[test]
fn lint_checks_entries_against_types() {
    let b = base();
    write(b.path(), "data/projects/demo/demo.md", &entry("demo", "project", "code: DEMO\nstatus: active\n"));
    write(b.path(), "good-ticket.md", &entry("good-ticket", "ticket", "kind: chore\nstatus: open\ntask: \"[[demo]]\"\n"));
    write(b.path(), "bad-ticket.md", &entry("bad-ticket", "ticket", "kind: dance\nstatus: done\n"));
    write(b.path(), "weird.md", &entry("weird", "recipe", ""));
    write(b.path(), "mismatch.md", &entry("other-name", "note", ""));
    write(b.path(), "a/dup.md", &entry("dup", "note", ""));
    write(b.path(), "b/dup.md", &entry("dup", "note", ""));
    write(
        b.path(),
        "links.md",
        &entry("links", "note", "related: [\"[[demo]]\"]\n").replace("Body.", "See [[demo]], [[nowhere]] and `[[in-code]]`."),
    );
    write(b.path(), "nofront.md", "# Just text\n");
    write(b.path(), "README.md", "# not an entry\n");
    write(b.path(), ".scratch/plan.md", "# not an entry either\n");
    write(b.path(), "badproj.md", &entry("badproj", "project", "code: toolong\nstatus: active\n"));
    write(b.path(), "dates.md", &entry("dates", "note", "").replace("updated: 2026-01-02", "updated: 2025-01-01"));

    let o = cb(b.path(), &["lint"]);
    let t = text(&o);
    assert!(!o.status.success(), "errors exit 1");
    assert!(!t.contains("good-ticket.md"), "a good ticket passes: {t}");
    assert!(!t.contains("data/projects/demo/demo.md"), "a good project passes: {t}");
    assert!(t.contains("bad-ticket.md: kind `dance` is not a kind of `ticket`"), "{t}");
    assert!(t.contains("bad-ticket.md: `status`: \"done\" is not one of open, claimed, resolved, out-of-scope"), "{t}");
    assert!(t.contains("bad-ticket.md: required field `task` is missing"), "{t}");
    assert!(t.contains("weird.md: type `recipe` is not registered"), "{t}");
    assert!(t.contains("mismatch.md: id `other-name` does not match the file name"), "{t}");
    assert!(t.contains("a/dup.md: id `dup` is also used by b/dup.md"), "{t}");
    assert!(t.contains("links.md: [[nowhere]] points at no entry"), "{t}");
    assert!(!t.contains("[[demo]] points"), "{t}");
    assert!(!t.contains("in-code"), "links in code are examples: {t}");
    assert!(t.contains("nofront.md: has no front matter"), "{t}");
    assert!(!t.contains("README.md") && !t.contains("plan.md"), "{t}");
    assert!(t.contains("badproj.md: `code`: \"toolong\" does not match the pattern"), "{t}");
    assert!(t.contains("dates.md: updated 2025-01-01 is before created 2026-01-01"), "{t}");
}

#[test]
fn base_types_extend_and_override_engine_types() {
    let b = base();
    write(
        b.path(),
        "data/types/recipe.md",
        &entry("recipe", "type", "extends: note\nrequired: [serves]\nfields:\n  serves: { format: number }\nkinds: [cake, soup]\n"),
    );
    write(b.path(), "cake.md", &entry("cake", "recipe", "serves: 8\nkind: cake\n"));
    write(b.path(), "stew.md", &entry("stew", "recipe", "serves: lots\n"));
    let t = text(&cb(b.path(), &["lint"]));
    assert!(!t.contains("cake.md"), "{t}");
    assert!(t.contains("stew.md: `serves`: \"lots\" is not a number"), "{t}");

    let t = text(&cb(b.path(), &["types", "recipe"]));
    assert!(t.contains("chain:      recipe < note < entry"), "{t}");

    // Replacing the engine's ticket type: the base's definition wins entirely.
    write(b.path(), "data/types/ticket.md", &entry("ticket", "type", "required: [owner]\n"));
    write(b.path(), "t1.md", &entry("t1", "ticket", ""));
    let t = text(&cb(b.path(), &["lint"]));
    assert!(t.contains("t1.md: required field `owner` is missing") && !t.contains("`kind` is missing"), "{t}");
    assert!(text(&cb(b.path(), &["types"])).contains("data/types/ticket.md (replaces the engine's)"));

    write(b.path(), "data/types/loop-a.md", &entry("loop-a", "type", "extends: loop-b\n"));
    write(b.path(), "data/types/loop-b.md", &entry("loop-b", "type", "extends: loop-a\n"));
    let t = text(&cb(b.path(), &["lint"]));
    assert!(t.contains("extends itself"), "{t}");
}

#[test]
fn fixed_file_names_and_case_insensitive_ids() {
    let b = base();
    write(b.path(), "tasks/demo-1/decisions.md", &entry("demo-1-decisions", "decisions", "task: \"[[demo-1]]\"\n"));
    write(b.path(), "tasks/demo-1/demo-1.md", &entry("demo-1", "task", "project: \"[[demo-1]]\"\nstatus: active\n"));
    write(b.path(), "TENETS.md", &entry("tenets", "doc", ""));
    let o = cb(b.path(), &["lint", "--strict"]);
    assert!(o.status.success(), "{}", text(&o));
}

#[test]
fn setup_and_doctor_on_a_new_base() {
    let d = tempfile::tempdir().unwrap();
    let target = d.path().join("b");
    assert!(cb(d.path(), &["init", target.to_str().unwrap()]).status.success());
    assert!(Command::new("git").args(["init", "-q"]).current_dir(&target).status().unwrap().success());

    let o = cb(&target, &["setup", "--node", "box", "--dry-run"]);
    assert!(o.status.success() && !target.join("config.local.yaml").exists(), "dry run writes nothing: {}", text(&o));

    let o = cb(&target, &["setup", "--node", "box"]);
    assert!(o.status.success(), "{}", text(&o));
    assert!(fs::read_to_string(target.join("config.local.yaml")).unwrap().contains("node: box"));
    assert!(target.join("fleet/nodes/box.md").exists());
    assert!(target.join(".env").exists() && target.join("secrets").is_dir());

    let o = cb(&target, &["setup", "--node", "other"]);
    assert!(text(&o).contains("differs from the file's node box"), "rerun keeps choices: {}", text(&o));

    let o = cb(&target, &["doctor"]);
    assert!(o.status.success(), "{}", text(&o));
    assert!(text(&o).contains("node box has an entry"), "{}", text(&o));
    assert!(text(&o).contains("secrets/ is git-ignored"), "{}", text(&o));

    // A committed secret is a failure.
    fs::write(target.join(".gitignore"), "").unwrap();
    fs::write(target.join("secrets/token"), "x").unwrap();
    Command::new("git").args(["add", "secrets/token"]).current_dir(&target).status().unwrap();
    let o = cb(&target, &["doctor"]);
    assert!(!o.status.success() && text(&o).contains("secrets/ is committed to git"), "{}", text(&o));
}

#[test]
fn setup_points_at_the_base_and_writes_workspace_files() {
    let d = tempfile::tempdir().unwrap();
    let home = d.path().join("home");
    let dev = home.join("dev");
    let base = dev.join("mybase");
    fs::create_dir_all(home.join(".codex")).unwrap();
    fs::create_dir_all(dev.join("someapp")).unwrap();
    let run = |dir: &Path, args: &[&str]| cb_home(dir, &home, args);
    assert!(run(&dev, &["init", base.to_str().unwrap()]).status.success());
    git_init(&base);
    let life = base.join("data/projects/life/life.md");
    let text_of = |p: &Path| fs::read_to_string(p).unwrap_or_default();
    fs::write(&life, text_of(&life).replace("status: active\n", "status: active\nrepos: [git@example.com:me/someapp.git]\n")).unwrap();
    write(&base, "agents/_common/workspace.md", &entry("workspace", "note", "").replace("Body.", "Prefer small pull requests."));

    // Outside the base, nothing finds it yet.
    let app = dev.join("someapp");
    assert!(text(&run(&app, &["config", "get", "version"])).contains("no base found"));

    let o = run(&base, &["setup", "--node", "box1", "--dry-run"]);
    assert!(o.status.success() && text(&o).contains("would write ~/dev/AGENTS.md"), "{}", text(&o));
    assert!(!dev.join("AGENTS.md").exists() && !home.join(".config/cloudbase/base").exists(), "dry run writes nothing");

    let o = run(&base, &["setup", "--node", "box1"]);
    assert!(o.status.success(), "{}", text(&o));
    let pointer = text_of(&home.join(".config/cloudbase/base"));
    assert_eq!(pointer.trim(), base.canonicalize().unwrap().to_str().unwrap());
    let agents = text_of(&dev.join("AGENTS.md"));
    assert!(agents.starts_with("<!-- Generated by `cb setup`"), "{agents}");
    assert!(agents.contains("Base: `~/dev/mybase`") && agents.contains("This machine (node): `box1`"), "{agents}");
    assert!(agents.contains("| life | LIFE | Life | active | `git@example.com:me/someapp.git` |"), "{agents}");
    assert!(agents.contains("## From this base (agents/_common/workspace.md)\n\nPrefer small pull requests."), "{agents}");
    assert!(!agents.contains("{{"), "every placeholder is filled: {agents}");
    assert!(text_of(&dev.join("CLAUDE.md")).contains("Read and follow [AGENTS.md](AGENTS.md) (@AGENTS.md)."));
    let codex = home.join(".codex/AGENTS.md");
    assert_eq!(fs::read_link(&codex).unwrap(), dev.canonicalize().unwrap().join("AGENTS.md"));

    // From any folder: the pointer finds the base, and doctor says so.
    let o = run(&app, &["config", "get", "version"]);
    assert_eq!(String::from_utf8_lossy(&o.stdout).trim(), "1", "{}", text(&o));
    let o = run(&app, &["doctor"]);
    let t = text(&o);
    assert!(t.contains("base found by this machine's pointer file") && t.contains("points at this base"), "{t}");
    assert!(t.contains("~/dev/AGENTS.md is up to date") && t.contains("~/dev/CLAUDE.md is up to date"), "{t}");

    // A rerun with nothing new changes nothing; a changed project makes the file stale.
    let o = run(&base, &["setup"]);
    assert!(text(&o).contains("= ~/dev/AGENTS.md is up to date") && text(&o).contains("= ~/.config/cloudbase/base points at this base"));
    fs::write(&life, text_of(&life).replace("status: active", "status: paused")).unwrap();
    assert!(text(&run(&app, &["doctor"])).contains("~/dev/AGENTS.md is out of date with the base; `cb setup` refreshes it"));
    assert!(text(&run(&base, &["setup"])).contains("+ update ~/dev/AGENTS.md"));
    assert!(text_of(&dev.join("AGENTS.md")).contains("| Life | paused |"));

    // A file without the marker is never overwritten; nor is Codex's own file.
    fs::write(dev.join("CLAUDE.md"), "my own notes\n").unwrap();
    fs::remove_file(&codex).unwrap();
    fs::write(&codex, "codex notes\n").unwrap();
    let o = run(&base, &["setup"]);
    assert!(text(&o).contains("~/dev/CLAUDE.md exists and was not written by cb setup; left alone"), "{}", text(&o));
    assert!(text(&o).contains("~/.codex/AGENTS.md is Codex's own file; left alone"), "{}", text(&o));
    assert_eq!(text_of(&dev.join("CLAUDE.md")), "my own notes\n");
    assert_eq!(text_of(&codex), "codex notes\n");
    assert!(text(&run(&app, &["doctor"])).contains("~/dev/CLAUDE.md was not written by cb setup"));

    // The base's own folder as the root is skipped; so is turning it off.
    let root = format!("workspace.root={}", base.display());
    assert!(text(&run(&base, &["setup", "--set", &root])).contains("skipped: the repos root ~/dev/mybase is the base's own folder"));
    assert!(text(&run(&base, &["setup", "--set", "workspace.enabled=false"])).contains("skipped: turned off"));

    // A stale pointer is reported, and setup replaces it.
    fs::write(home.join(".config/cloudbase/base"), format!("{}\n", d.path().join("gone").display())).unwrap();
    let o = run(&app, &["config", "get", "version"]);
    assert!(!o.status.success() && text(&o).contains("is stale"), "{}", text(&o));
    assert!(text(&run(&base, &["doctor"])).contains("not this base"));
    assert!(text(&run(&base, &["setup"])).contains("replace the stale pointer"));
    assert!(run(&app, &["config", "get", "version"]).status.success());
}

fn git_init(dir: &Path) {
    assert!(Command::new("git").args(["init", "-q"]).current_dir(dir).status().unwrap().success());
}

#[test]
fn help_lists_and_shows_topics() {
    let d = tempfile::tempdir().unwrap();
    let t = text(&cb(d.path(), &["help"]));
    for topic in ["base", "config", "entries", "init", "setup", "doctor", "workspace", "sync"] {
        assert!(t.contains(topic), "{topic} missing from: {t}");
    }
    assert!(text(&cb(d.path(), &["help", "config"])).contains("# Settings"));
    assert!(!cb(d.path(), &["help", "nope"]).status.success());
}

#[test]
fn setup_makes_hook_secrets_and_doctor_checks_hooks() {
    let d = tempfile::tempdir().unwrap();
    let target = d.path().join("b");
    assert!(cb(d.path(), &["init", target.to_str().unwrap()]).status.success());
    git_init(&target);
    write(&target, "workflows/hooks/gh.md", &entry("gh", "hook", "verify: github\nenabled: true\nevent: hook.github-push\n"));
    write(&target, "workflows/hooks/later.md", &entry("later", "hook", "verify: bearer\n"));

    // Not a hooks machine: setup makes no secrets, doctor only counts entries.
    assert!(cb(&target, &["setup", "--node", "box"]).status.success());
    assert!(!target.join("secrets/hooks/gh").exists());
    let o = cb(&target, &["doctor"]);
    assert!(text(&o).contains("not served on this machine (hub.hooks.listen); 2 hook entries"), "{}", text(&o));

    // A hooks machine with an enabled hook and no secret fails doctor until setup makes one.
    fs::write(target.join("config.local.yaml"), "node: box\nhub:\n  hooks:\n    listen: 127.0.0.1:7401\n").unwrap();
    let o = cb(&target, &["doctor"]);
    assert!(!o.status.success() && text(&o).contains("hook gh is enabled but secrets/hooks/gh is missing"), "{}", text(&o));
    let o = cb(&target, &["setup"]);
    assert!(text(&o).contains("make a random secret for hook gh"), "{}", text(&o));
    let secret = fs::read_to_string(target.join("secrets/hooks/gh")).unwrap();
    assert_eq!(secret.trim().len(), 64);
    assert!(!text(&o).contains(secret.trim()), "setup never prints a secret");
    assert!(!target.join("secrets/hooks/later").exists(), "disabled hooks get no secret");
    let o = cb(&target, &["doctor"]);
    let t = text(&o);
    assert!(t.contains("hooks listener: 127.0.0.1:7401") && t.contains("hook gh (github, event hook.github-push) has its secret"), "{t}");
    assert!(t.contains("hook later is disabled") && !t.contains(secret.trim()), "{t}");
    let o = cb(&target, &["setup"]);
    assert!(!text(&o).contains("make a random secret"), "a rerun keeps the secret: {}", text(&o));
    assert_eq!(fs::read_to_string(target.join("secrets/hooks/gh")).unwrap(), secret);
    assert!(cb(&target, &["lint"]).status.success(), "hook entries pass lint: {}", text(&cb(&target, &["lint"])));
}

#[test]
fn setup_and_doctor_explain_the_chat() {
    let d = tempfile::tempdir().unwrap();
    let target = d.path().join("b");
    assert!(cb(d.path(), &["init", target.to_str().unwrap()]).status.success());
    git_init(&target);
    let o = cb(&target, &["doctor"]);
    assert!(text(&o).contains("no chat adapter set (chat.adapter)"), "{}", text(&o));

    let cfg = fs::read_to_string(target.join("config.yaml")).unwrap();
    fs::write(target.join("config.yaml"), format!("{cfg}\nchat:\n  adapter: discord\n  server: \"123456789012345678\"\n")).unwrap();
    let o = cb(&target, &["setup", "--node", "box"]);
    let t = text(&o);
    assert!(t.contains("Message Content intent") && t.contains("permissions=309237714000"), "{t}");
    let o = cb(&target, &["doctor"]);
    let t = text(&o);
    assert!(!o.status.success() && t.contains("no bot token at"), "{t}");
    assert!(t.contains("chat.allow is empty"), "{t}");

    fs::write(target.join("secrets/discord-bot-token"), "not-a-real-token\n").unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(target.join("secrets/discord-bot-token"), fs::Permissions::from_mode(0o600)).unwrap();
    }
    let o = cb(&target, &["doctor"]);
    let t = text(&o);
    assert!(o.status.success() && t.contains("bot token in") && !t.contains("not-a-real-token"), "never printed: {t}");
    assert!(cb(&target, &["config", "check"]).status.success(), "{}", text(&cb(&target, &["config", "check"])));

    let o = cb(&target, &["--set", "chat.post_up_to=private", "doctor"]);
    assert!(text(&o).contains("private content is never posted"), "{}", text(&o));
    assert!(cb(&target, &["help", "chat"]).status.success() && cb(&target, &["help", "hooks"]).status.success());
}
