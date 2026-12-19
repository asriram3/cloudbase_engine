//! End-to-end tests: run the real `cb` binary against throwaway bases.

use std::fs;
use std::path::Path;
use std::process::{Command, Output};

fn cb(dir: &Path, args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_cb"))
        .args(args)
        .current_dir(dir)
        .env_remove("CLOUDBASE_DIR")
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
    write(d.path(), "config.yaml", "version: 1\nengine: \">=0.3, <0.4\"\n");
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
    write(b.path(), "config.yaml", "version: 1\nengine: \">=0.3, <0.4\"\nwork:\n  lease: 5m\n");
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
        "version: 1\nengine: \">=0.3, <0.4\"\nnode: box\nwork:\n  lease: soon\n  colour: blue\nhub:\n  url: http://hub:7400\n",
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
fn help_lists_and_shows_topics() {
    let d = tempfile::tempdir().unwrap();
    let t = text(&cb(d.path(), &["help"]));
    for topic in ["base", "config", "entries", "init", "setup", "doctor"] {
        assert!(t.contains(topic), "{topic} missing from: {t}");
    }
    assert!(text(&cb(d.path(), &["help", "config"])).contains("# Settings"));
    assert!(!cb(d.path(), &["help", "nope"]).status.success());
}
