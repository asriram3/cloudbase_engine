//! End-to-end hub test: a throwaway Postgres cluster, `cb hub` admin, `cb serve`, the client
//! commands and `cb mcp`, all through the real binary.
//!
//! Needs Postgres's server programs (initdb, pg_ctl). They are found through CB_TEST_PG_BIN,
//! `pg_config --bindir` or /usr/lib/postgresql/<version>/bin; without them the test is skipped.

use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Output, Stdio};
use std::time::{Duration, Instant};

fn pg_bin() -> Option<PathBuf> {
    if let Ok(p) = std::env::var("CB_TEST_PG_BIN") {
        return Some(PathBuf::from(p));
    }
    let has_initdb = |d: &Path| d.join("initdb").exists();
    if let Ok(o) = Command::new("pg_config").arg("--bindir").output() {
        let d = PathBuf::from(String::from_utf8_lossy(&o.stdout).trim());
        if has_initdb(&d) {
            return Some(d);
        }
    }
    let mut found: Vec<PathBuf> =
        fs::read_dir("/usr/lib/postgresql").ok()?.flatten().map(|e| e.path().join("bin")).filter(|d| has_initdb(d)).collect();
    found.sort();
    found.pop()
}

struct Pg {
    bin: PathBuf,
    data: PathBuf,
    url: String,
    _dir: tempfile::TempDir,
}

impl Pg {
    fn start() -> Option<Pg> {
        let bin = pg_bin()?;
        let dir = tempfile::tempdir().unwrap();
        let data = dir.path().join("data");
        let sock = dir.path().to_path_buf();
        let run = |cmd: &mut Command| {
            let o = cmd.output().expect("postgres tool runs");
            assert!(o.status.success(), "{:?}: {}{}", cmd, String::from_utf8_lossy(&o.stdout), String::from_utf8_lossy(&o.stderr));
        };
        run(Command::new(bin.join("initdb")).args(["-U", "cbtest", "--auth=trust", "-E", "UTF8", "--no-sync", "-D"]).arg(&data));
        let opts = format!("-k {} -c listen_addresses='' -p 54329 -c fsync=off", sock.display());
        run(Command::new(bin.join("pg_ctl"))
            .args(["-w", "-l"])
            .arg(dir.path().join("log"))
            .arg("-D")
            .arg(&data)
            .args(["-o", &opts, "start"]));
        run(Command::new(bin.join("createdb")).args(["-h"]).arg(&sock).args(["-p", "54329", "-U", "cbtest", "cloudbase"]));
        let url = format!("postgres://cbtest@localhost/cloudbase?host={}&port=54329", sock.display());
        Some(Pg { bin, data, url, _dir: dir })
    }
}

impl Drop for Pg {
    fn drop(&mut self) {
        let _ = Command::new(self.bin.join("pg_ctl")).arg("-D").arg(&self.data).args(["-m", "immediate", "stop"]).output();
    }
}

struct Server(Child);

impl Drop for Server {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

fn text(o: &Output) -> String {
    format!("{}{}", String::from_utf8_lossy(&o.stdout), String::from_utf8_lossy(&o.stderr))
}

struct Env {
    db: String,
    url: String,
    /// An empty XDG_CONFIG_HOME, so a pointer file on the test machine never leaks in.
    cfg_home: PathBuf,
}

impl Env {
    fn cmd(&self, dir: &Path, token: &str, args: &[&str]) -> Command {
        let mut c = Command::new(env!("CARGO_BIN_EXE_cb"));
        c.args(args)
            .args(["--set", &format!("hub.database={}", self.db), "--set", &format!("hub.url={}", self.url), "--set", "work.lease=3s"])
            .current_dir(dir)
            .env_remove("CLOUDBASE_DIR")
            .env_remove("CB_SESSION")
            .env("XDG_CONFIG_HOME", &self.cfg_home)
            .env("CB_HUB_TOKEN", token);
        c
    }

    fn ok(&self, dir: &Path, token: &str, args: &[&str]) -> String {
        let o = self.cmd(dir, token, args).output().unwrap();
        assert!(o.status.success(), "cb {args:?} failed: {}", text(&o));
        text(&o)
    }

    fn fails(&self, dir: &Path, token: &str, args: &[&str]) -> String {
        let o = self.cmd(dir, token, args).output().unwrap();
        assert!(!o.status.success(), "cb {args:?} should fail: {}", text(&o));
        text(&o)
    }
}

fn free_port() -> u16 {
    std::net::TcpListener::bind("127.0.0.1:0").unwrap().local_addr().unwrap().port()
}

#[test]
fn hub_end_to_end() {
    let Some(pg) = Pg::start() else {
        eprintln!("skipped: no Postgres server programs found (set CB_TEST_PG_BIN)");
        return;
    };
    let port = free_port();
    let nowhere = tempfile::tempdir().unwrap();
    let n = nowhere.path();
    let env = Env { db: pg.url.clone(), url: format!("http://127.0.0.1:{port}"), cfg_home: n.join("xdg") };

    // Admin, straight on the database. Serving refuses an unmigrated database.
    let o = env.cmd(n, "", &["serve", "--listen", &format!("127.0.0.1:{port}")]).output().unwrap();
    assert!(!o.status.success() && text(&o).contains("cb hub migrate"), "{}", text(&o));
    assert!(env.ok(n, "", &["hub", "migrate"]).contains("Applied"));
    assert!(env.ok(n, "", &["hub", "migrate"]).contains("up to date"));
    env.ok(n, "", &["hub", "user", "add", "alex", "--admin", "--clearance", "private"]);
    env.ok(n, "", &["hub", "node", "add", "box1"]);
    env.ok(n, "", &["hub", "user", "add", "sam", "--clearance", "personal"]);
    assert!(env.ok(n, "", &["hub", "node", "add", "box2", "--clearance", "open"]).contains("clearance open"));
    assert!(env.ok(n, "", &["hub", "node", "add", "box2"]).contains("clearance open"), "rerunning keeps the clearance");
    let user_token = String::from_utf8(env.cmd(n, "", &["hub", "token", "issue", "--user", "alex"]).output().unwrap().stdout)
        .unwrap()
        .trim()
        .to_string();
    let node_token = String::from_utf8(env.cmd(n, "", &["hub", "token", "issue", "--node", "box1"]).output().unwrap().stdout)
        .unwrap()
        .trim()
        .to_string();
    let issue = |args: &[&str]| String::from_utf8(env.cmd(n, "", args).output().unwrap().stdout).unwrap().trim().to_string();
    let sam_token = issue(&["hub", "token", "issue", "--user", "sam"]);
    let open_token = issue(&["hub", "token", "issue", "--node", "box2"]);
    assert!(user_token.starts_with("cbt_") && node_token.starts_with("cbt_"));
    assert!(env.fails(n, "", &["hub", "token", "issue", "--node", "ghost"]).contains("no node ghost"));
    assert!(env.ok(n, "", &["hub", "token", "list"]).contains("user:alex"));

    // The server.
    let server = Server(env.cmd(n, "", &["serve", "--listen", &format!("127.0.0.1:{port}")]).stderr(Stdio::null()).spawn().unwrap());
    let start = Instant::now();
    while std::net::TcpStream::connect(("127.0.0.1", port)).is_err() {
        assert!(start.elapsed() < Duration::from_secs(10), "cb serve did not start");
        std::thread::sleep(Duration::from_millis(100));
    }

    // A base for the user's session; its node is box1.
    let base = tempfile::tempdir().unwrap();
    let b = base.path();
    fs::write(b.join("config.yaml"), "version: 1\n").unwrap();
    fs::write(b.join("config.local.yaml"), "node: box1\n").unwrap();
    let u = user_token.as_str();

    assert!(env.fails(b, "cbt_nope", &["whoami"]).contains("unknown or revoked token"));
    assert!(env.ok(b, u, &["whoami"]).contains("user:alex (clearance private, admin)"));
    assert!(env.ok(b, u, &["roster"]).contains("roster is empty"));
    assert!(env.fails(b, u, &["join", "--role", "builder"]).contains("no free builder slot"));
    let added = env.ok(b, u, &["roster", "add", "builder"]);
    assert!(added.contains("Added slot builder.claude.box1."), "{added}");

    env.ok(b, u, &["work", "add", "Fix the parser", "--role", "builder", "--id", "base-99", "--task", "base-1"]);
    env.ok(b, u, &["work", "add", "Urgent fix", "--role", "builder", "--priority", "5"]);
    assert!(env.fails(b, u, &["work", "add", "Again", "--role", "builder", "--id", "base-99"]).contains("already exists"));
    let listed = env.ok(b, u, &["work", "list"]);
    assert!(listed.find("Urgent fix").unwrap() < listed.find("Fix the parser").unwrap(), "priority first: {listed}");

    // Join, claim, log, message, finish.
    assert!(env.ok(b, u, &["join", "--role", "builder"]).contains("Joined as builder.claude.box1."));
    assert!(b.join(".cb/session.json").exists());
    assert!(env.fails(b, u, &["join", "--role", "builder"]).contains("this folder already has session"));
    let claimed = env.ok(b, u, &["work", "next"]);
    assert!(claimed.contains("Urgent fix") && claimed.contains("claimed"), "{claimed}");
    let urgent_id = claimed.lines().nth(1).unwrap().split(':').next().unwrap().trim().to_string();
    assert!(env.ok(b, u, &["log", "found", "the", "cause"]).contains(&format!("on {urgent_id}")), "log attaches the held work");

    let other = tempfile::tempdir().unwrap();
    fs::write(other.path().join("config.yaml"), "version: 1\n").unwrap();
    assert!(env.ok(other.path(), &node_token, &["msg", "send", "role:builder", "please", "hurry"]).contains("to role:builder"));
    assert!(env.ok(b, u, &["heartbeat"]).contains("1 message(s) waiting"));
    let inbox = env.ok(b, u, &["msg", "inbox"]);
    assert!(inbox.contains("node:box1 -> role:builder: please hurry"), "{inbox}");
    assert!(env.ok(b, u, &["msg", "inbox"]).contains("No messages"), "reading marks read");

    assert!(env.ok(b, u, &["work", "done", &urgent_id, "--result", "patched"]).contains("status      done"));
    assert!(env.fails(b, u, &["work", "done", &urgent_id]).contains("not held by"));
    assert!(env.ok(b, u, &["work", "next"]).contains("base-99"));

    // A node may add slots on itself.
    let o = env.ok(other.path(), &node_token, &["roster", "add", "general", "--node", "box1"]);
    assert!(o.contains("Added slot general.claude.box1."));

    // Let the 3s lease lapse: the work goes back to the queue and the session is gone.
    std::thread::sleep(Duration::from_millis(3500));
    let listed = env.ok(b, u, &["work", "list", "--status", "queued"]);
    assert!(listed.contains("base-99"), "lapsed work is queued again: {listed}");
    assert!(env.fails(b, u, &["heartbeat"]).contains("lease lapsed"));
    assert!(!b.join(".cb/session.json").exists(), "a lapsed session is forgotten");

    let ev = env.ok(b, u, &["events", "--limit", "100"]);
    for kind in ["roster.added", "work.queued", "session.started", "work.claimed", "log", "message.sent", "work.done", "session.lapsed"] {
        assert!(ev.contains(kind), "events have {kind}: {ev}");
    }
    let fam = env.ok(b, u, &["events", "--kind", "work.*", "--limit", "100"]);
    assert!(fam.contains("work.done") && !fam.contains("session.started"), "{fam}");
    assert!(env.fails(b, u, &["log", "--kind", "work.done", "fake"]).contains("recorded by the hub itself"));

    // MCP: join, claim, release, leave, over stdin.
    let mut mcp = env.cmd(b, u, &["mcp"]).stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped()).spawn().unwrap();
    {
        let stdin = mcp.stdin.as_mut().unwrap();
        let calls = [
            r#"{"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2025-06-18","capabilities":{},"clientInfo":{"name":"t","version":"0"}}}"#,
            r#"{"jsonrpc":"2.0","method":"notifications/initialized"}"#,
            r#"{"jsonrpc":"2.0","id":2,"method":"tools/list"}"#,
            r#"{"jsonrpc":"2.0","id":3,"method":"tools/call","params":{"name":"join","arguments":{"role":"builder"}}}"#,
            r#"{"jsonrpc":"2.0","id":4,"method":"tools/call","params":{"name":"work_next","arguments":{}}}"#,
            r#"{"jsonrpc":"2.0","id":5,"method":"tools/call","params":{"name":"work_finish","arguments":{"id":"base-99","outcome":"release"}}}"#,
            r#"{"jsonrpc":"2.0","id":6,"method":"tools/call","params":{"name":"nope","arguments":{}}}"#,
            r#"{"jsonrpc":"2.0","id":7,"method":"tools/call","params":{"name":"leave","arguments":{}}}"#,
            r#"{"jsonrpc":"2.0","id":8,"method":"tools/call","params":{"name":"events_wait","arguments":{"after":0,"kind":"log","timeout":5}}}"#,
        ];
        for c in calls {
            writeln!(stdin, "{c}").unwrap();
        }
    }
    drop(mcp.stdin.take());
    let out = mcp.wait_with_output().unwrap();
    let lines: Vec<serde_json::Value> = String::from_utf8_lossy(&out.stdout).lines().map(|l| serde_json::from_str(l).unwrap()).collect();
    assert_eq!(lines.len(), 8, "one reply per request, none for the notification: {}", text(&out));
    assert_eq!(lines[0]["result"]["serverInfo"]["name"], "cloudbase");
    assert!(lines[1]["result"]["tools"].as_array().unwrap().iter().any(|t| t["name"] == "work_next"));
    let tool_text = |i: usize| lines[i]["result"]["content"][0]["text"].as_str().unwrap().to_string();
    assert!(tool_text(2).contains("builder.claude.box1"), "{}", tool_text(2));
    assert!(tool_text(3).contains("base-99"), "{}", tool_text(3));
    assert!(tool_text(4).contains("\"status\": \"queued\""), "{}", tool_text(4));
    assert_eq!(lines[5]["result"]["isError"], true);
    assert!(tool_text(6).contains("requeued"), "{}", tool_text(6));
    let waited: serde_json::Value = serde_json::from_str(&tool_text(7)).unwrap();
    assert!(waited["events"].as_array().unwrap().iter().any(|e| e["data"]["text"] == "found the cause"), "{waited}");
    assert!(env.ok(b, u, &["roster"]).contains("free"));

    per_folder_sessions(&env, b, u);
    clearance(&env, b, u, &sam_token, &open_token);
    task_log(&env, b, u, &sam_token);
    let followers = streaming(&env, b, u, &sam_token);
    hooks(&env, b, u, &sam_token);
    chat_adapter(&env, u, &node_token, &sam_token);
    mcp_over_http(&env, b, u, &node_token, &sam_token);
    runner_runs(&env, u, &node_token);
    sync_posts_events(&env, u, &node_token);

    // Open streams do not hold up a graceful stop.
    let mut server = server;
    Command::new("kill").args(["-TERM", &server.0.id().to_string()]).status().unwrap();
    let start = Instant::now();
    while server.0.try_wait().unwrap().is_none() {
        assert!(start.elapsed() < Duration::from_secs(10), "cb serve did not stop with streams open");
        std::thread::sleep(Duration::from_millis(100));
    }
    drop(followers);

    drop(server);
}

/// `cb sync` tells the hub when it moved the base (base.synced, with the node and commit).
fn sync_posts_events(env: &Env, u: &str, node: &str) {
    let d = tempfile::tempdir().unwrap();
    let (remote, b) = (d.path().join("remote.git"), d.path().join("b"));
    git(d.path(), &["init", "-q", "--bare", "-b", "main", remote.to_str().unwrap()]);
    git(d.path(), &["clone", "-q", remote.to_str().unwrap(), b.to_str().unwrap()]);
    fs::write(b.join("config.yaml"), "version: 1\n").unwrap();
    fs::write(b.join("config.local.yaml"), "node: box1\n").unwrap();
    fs::write(b.join(".gitignore"), "/config.local.yaml\n/.env\n/secrets/\n/.cb/\n").unwrap();
    git(&b, &["add", "-A"]);
    git(&b, &["commit", "-q", "-m", "start"]);
    let o = env.cmd(&b, node, &["sync"]).env("CB_SYNC_NO_SCHEDULER", "1").output().unwrap();
    assert!(o.status.success() && text(&o).contains("posted base.synced to the hub"), "{}", text(&o));
    let events = env.ok(&b, u, &["events", "--kind", "base.synced", "--json"]);
    let v: serde_json::Value = serde_json::from_str(&events).unwrap();
    let e = &v.as_array().unwrap()[0];
    assert_eq!(e["data"]["node"], "box1", "{e}");
    assert_eq!(e["data"]["pushed"], 1, "{e}");
}

/// The fake runtime: records its prompt, flags two runs at once, then acts on a word in the title.
const FAKE_RUNTIME: &str = r#"#!/bin/sh
prompt="$2"
printf '%s' "$prompt" > "$FAKE_OUT/$CB_WORK.prompt"
pwd > "$FAKE_OUT/$CB_WORK.pwd"
mkdir "$FAKE_OUT/busy" 2>/dev/null || echo "two runs at once" > "$FAKE_OUT/overlap"
trap 'rmdir "$FAKE_OUT/busy" 2>/dev/null' EXIT
trap 'exit 143' TERM
case "$prompt" in
  *"say done"*) "$FAKE_CB" log "writing notes" && "$FAKE_CB" work done "$CB_WORK" --result "three notes" ;;
  *"say crash"*) exit 3 ;;
  *"say later"*) exit 75 ;;
  *"say sleep"*) sleep 30 & wait ;;
esac
"#;

fn git(dir: &Path, args: &[&str]) {
    let o =
        Command::new("git").arg("-C").arg(dir).args(["-c", "user.name=t", "-c", "user.email=t@example.com"]).args(args).output().unwrap();
    assert!(o.status.success(), "git {args:?}: {}", text(&o));
}

fn wait_for(what: &str, secs: u64, mut f: impl FnMut() -> bool) {
    let start = Instant::now();
    while !f() {
        assert!(start.elapsed() < Duration::from_secs(secs), "timed out waiting for {what}");
        std::thread::sleep(Duration::from_millis(200));
    }
}

/// Callers outside the base get a session per working folder (its git top-level, or the folder itself).
fn per_folder_sessions(env: &Env, b: &Path, u: &str) {
    let ws = tempfile::tempdir().unwrap();
    let (app1, app2) = (ws.path().join("app1"), ws.path().join("app2"));
    fs::create_dir_all(app1.join("src/deep")).unwrap();
    fs::create_dir_all(&app2).unwrap();
    git(&app1, &["init", "-q"]);
    let run = |dir: &Path, args: &[&str], ok: bool| {
        let o = env.cmd(dir, u, args).env("CLOUDBASE_DIR", b).output().unwrap();
        assert_eq!(o.status.success(), ok, "cb {args:?} in {}: {}", dir.display(), text(&o));
        text(&o)
    };
    let sessions = || -> Vec<String> {
        let mut v: Vec<String> = fs::read_dir(b.join(".cb/sessions"))
            .map(|r| r.flatten().map(|e| e.file_name().to_string_lossy().into_owned()).collect())
            .unwrap_or_default();
        v.sort();
        v
    };

    let one = run(&app1.join("src/deep"), &["join", "--role", "scout", "--new"], true);
    assert!(one.contains("Joined as scout."), "{one}");
    let two = run(&app2, &["join", "--role", "scout", "--new"], true);
    let files = sessions();
    assert_eq!(files.len(), 2, "one session file per folder: {files:?}");
    assert!(files[0].starts_with("app1-") && files[1].starts_with("app2-"), "{files:?}");
    assert!(!b.join(".cb/session.json").exists(), "the base's own session file is untouched");

    let id_of = |s: &str| s.split("(session ").nth(1).unwrap().split(')').next().unwrap().to_string();
    let (s1, s2) = (id_of(&one), id_of(&two));
    assert_ne!(s1, s2);
    assert!(run(&app1, &["whoami"], true).contains(&s1), "the repo's top-level and a subfolder share a session");
    assert!(run(&app2, &["whoami"], true).contains(&s2));
    assert!(run(b, &["whoami"], true).contains("no session"), "the base itself has none");
    assert!(run(&app1, &["join", "--role", "scout"], false).contains("this folder already has session"));

    run(&app1, &["leave"], true);
    assert_eq!(sessions().len(), 1, "leaving clears only that folder's session");
    assert!(run(&app2, &["whoami"], true).contains(&s2));
    run(&app2, &["leave"], true);
    assert!(sessions().is_empty());
}

/// `cb runner` on node box1, with a fake runtime in place of claude.
fn runner_runs(env: &Env, u: &str, node: &str) {
    use std::os::unix::fs::PermissionsExt;
    let rb = tempfile::tempdir().unwrap();
    let r = rb.path();
    fs::write(r.join("config.yaml"), "version: 1\n").unwrap();
    fs::write(r.join(".gitignore"), "/.cb/\n/config.local.yaml\n").unwrap();
    fs::write(r.join("config.local.yaml"), "node: box1\n").unwrap();
    fs::create_dir_all(r.join("data/tickets")).unwrap();
    fs::write(r.join("data/tickets/run-1.md"), "---\nid: run-1\ntype: ticket\n---\nWrite three notes about the parser.\n").unwrap();
    git(r, &["init", "-q", "-b", "main"]);
    git(r, &["add", "-A"]);
    git(r, &["commit", "-q", "-m", "start"]);
    let outd = tempfile::tempdir().unwrap();
    let out = outd.path();
    let fake = out.join("fake-claude");
    fs::write(&fake, FAKE_RUNTIME).unwrap();
    fs::set_permissions(&fake, fs::Permissions::from_mode(0o755)).unwrap();
    let bin = format!("runner.claude.bin={}", fake.display());
    let runner = |extra: &[&str]| {
        let mut args =
            vec!["runner", "--set", "runner.enabled=true", "--set", "runner.poll=1s", "--set", &bin, "--set", "runner.claude.args=[]"];
        args.extend_from_slice(extra);
        let mut c = env.cmd(r, node, &args);
        c.env("FAKE_OUT", out).env("FAKE_CB", env!("CARGO_BIN_EXE_cb"));
        c
    };
    let status = |id: &str| -> serde_json::Value { serde_json::from_str(&env.ok(r, u, &["work", "show", id, "--json"])).unwrap() };

    // Off until enabled; doctor checks the runtime's program.
    let o = env.cmd(r, node, &["runner", "--once"]).output().unwrap();
    assert!(!o.status.success() && text(&o).contains("not enabled"), "{}", text(&o));
    let o = env.cmd(r, node, &["doctor", "--set", "runner.enabled=true", "--set", "runner.claude.bin=/nowhere/claude"]).output().unwrap();
    assert!(text(&o).contains("FAIL runtime claude-code: /nowhere/claude not found"), "{}", text(&o));
    let o = env.cmd(r, node, &["doctor", "--set", "runner.enabled=true", "--set", &bin]).output().unwrap();
    assert!(text(&o).contains("worktrees go in .cb/worktrees/, which is git-ignored"), "{}", text(&o));

    env.ok(r, u, &["work", "cancel", "base-99"]);
    env.ok(r, node, &["roster", "add", "scribe", "--id", "scribe.claude.box1.a"]);
    env.ok(r, node, &["roster", "add", "scribe", "--id", "scribe.claude.box1.b"]);
    env.ok(r, u, &["work", "add", "Notes, say done", "--role", "scribe", "--id", "run-1"]);
    env.ok(r, u, &["work", "add", "Crash, say crash", "--instance", "scribe.claude.box1.b", "--id", "run-2"]);
    env.ok(r, u, &["work", "add", "Quiet", "--role", "scribe", "--id", "run-3"]);
    env.ok(r, u, &["work", "add", "Later, say later", "--instance", "scribe.claude.box1.a", "--id", "run-4"]);

    // One pass, one run at a time, until nothing more can start.
    let o = runner(&["--once"]).output().unwrap();
    assert!(o.status.success(), "{}", text(&o));
    assert!(!out.join("overlap").exists(), "max_concurrent 1 means one at a time: {}", text(&o));
    let w1 = status("run-1");
    assert_eq!((w1["status"].as_str(), w1["result"].as_str()), (Some("done"), Some("three notes")), "{}", text(&o));
    let prompt = fs::read_to_string(out.join("run-1.prompt")).unwrap();
    assert!(prompt.contains("Write three notes about the parser.") && prompt.contains("cb work done run-1"), "{prompt}");
    let wt1 = PathBuf::from(fs::read_to_string(out.join("run-1.pwd")).unwrap().trim());
    assert!(wt1.starts_with(r.canonicalize().unwrap().join(".cb/worktrees")), "{}", wt1.display());
    assert!(!wt1.exists(), "a done run's worktree is removed");
    let w2 = status("run-2");
    assert_eq!(w2["status"], "failed");
    assert!(w2["result"].as_str().unwrap().contains("exited with code 3"), "{w2}");
    let wt2 = PathBuf::from(fs::read_to_string(out.join("run-2.pwd")).unwrap().trim());
    assert!(wt2.join("config.yaml").exists(), "a failed run's worktree is kept");
    let w3 = status("run-3");
    assert_eq!(w3["status"], "failed");
    assert!(w3["result"].as_str().unwrap().contains("without marking the work done"), "{w3}");
    assert_eq!(status("run-4")["status"], "queued", "exit 75 hands the work back");
    let wt4 = PathBuf::from(fs::read_to_string(out.join("run-4.pwd")).unwrap().trim());
    assert!(!wt4.exists(), "a handed-back run's worktree is removed");
    let branches =
        String::from_utf8(Command::new("git").arg("-C").arg(r).args(["branch", "--list", "cb/*"]).output().unwrap().stdout).unwrap();
    assert!(branches.contains("cb/run-2-") && !branches.contains("cb/run-1-") && !branches.contains("cb/run-4-"), "{branches}");
    let roster = env.ok(r, u, &["roster", "--json"]);
    let rows: serde_json::Value = serde_json::from_str(&roster).unwrap();
    assert!(rows.as_array().unwrap().iter().filter(|x| x["role"] == "scribe").all(|x| x["session"].is_null()), "{roster}");
    let ev = env.ok(r, u, &["events", "--work", "run-1", "--limit", "100"]);
    for kind in ["work.claimed", "runner.started", "log", "work.done", "runner.finished"] {
        assert!(ev.contains(kind), "run-1 events have {kind}: {ev}");
    }
    env.ok(r, u, &["work", "cancel", "run-4"]);

    // A run past runner.timeout is stopped and failed.
    env.ok(r, u, &["work", "add", "Slow, say sleep", "--instance", "scribe.claude.box1.b", "--id", "run-5"]);
    let o = runner(&["--once", "--set", "runner.timeout=2s"]).output().unwrap();
    assert!(o.status.success(), "{}", text(&o));
    let w5 = status("run-5");
    assert_eq!(w5["status"], "failed");
    assert!(w5["result"].as_str().unwrap().contains("timed out after 2s"), "{w5}");

    // SIGTERM stops the runtime and hands its work back.
    env.ok(r, u, &["work", "add", "Slow again, say sleep", "--role", "scribe", "--id", "run-6"]);
    let mut child = runner(&[]).stderr(Stdio::piped()).spawn().unwrap();
    wait_for("run-6 to be claimed", 15, || status("run-6")["status"] == "claimed" && out.join("run-6.pwd").exists());
    std::thread::sleep(Duration::from_millis(500));
    let o = Command::new("kill").args(["-TERM", &child.id().to_string()]).output().unwrap();
    assert!(o.status.success());
    let start = Instant::now();
    let st = loop {
        if let Some(st) = child.try_wait().unwrap() {
            break st;
        }
        assert!(start.elapsed() < Duration::from_secs(20), "the runner did not stop");
        std::thread::sleep(Duration::from_millis(100));
    };
    let mut err = String::new();
    std::io::Read::read_to_string(child.stderr.as_mut().unwrap(), &mut err).unwrap();
    assert!(st.success(), "{err}");
    let w6 = status("run-6");
    assert_eq!(w6["status"], "queued", "{err}");
    assert!(w6["session"].is_null());
    env.ok(r, u, &["work", "cancel", "run-6"]);
}

/// Nothing above the caller's clearance is listed, shown, handed out, delivered or streamed.
fn clearance(env: &Env, b: &Path, alex: &str, sam: &str, open: &str) {
    let sam_base = tempfile::tempdir().unwrap();
    let sb = sam_base.path();
    fs::write(sb.join("config.yaml"), "version: 1\n").unwrap();
    fs::write(sb.join("config.local.yaml"), "node: box1\n").unwrap();
    assert!(env.ok(sb, sam, &["whoami"]).contains("user:sam (clearance personal)"));
    assert!(env.ok(sb, open, &["whoami"]).contains("node:box2 (clearance open)"));

    env.ok(b, alex, &["work", "add", "Private matter", "--role", "vault", "--id", "secret-1", "--sensitivity", "private"]);
    env.ok(b, alex, &["work", "add", "Everyday chore", "--role", "vault", "--id", "chore-1"]);
    assert!(env
        .fails(b, alex, &["work", "add", "x", "--role", "vault", "--sensitivity", "secret"])
        .contains("must be open, personal or private"));

    // list and show
    let mine = env.ok(b, alex, &["work", "list", "--role", "vault"]);
    assert!(mine.contains("secret-1") && mine.contains("chore-1"), "{mine}");
    let theirs = env.ok(sb, sam, &["work", "list", "--role", "vault"]);
    assert!(!theirs.contains("secret-1") && theirs.contains("chore-1"), "{theirs}");
    assert!(env.ok(b, alex, &["work", "show", "secret-1"]).contains("sensitivity private"));
    assert!(env.fails(sb, sam, &["work", "show", "secret-1"]).contains("no work secret-1"));
    assert!(!env.ok(sb, open, &["work", "list", "--role", "vault"]).contains("chore-1"), "open clearance sees no personal work");
    assert!(env.fails(sb, sam, &["work", "cancel", "secret-1"]).contains("no work secret-1"));

    // next and claim
    env.ok(b, alex, &["roster", "add", "vault"]);
    assert!(env.ok(sb, sam, &["join", "--role", "vault"]).contains("Joined as vault."));
    assert!(env.fails(sb, sam, &["work", "claim", "secret-1"]).contains("no work secret-1"));
    assert!(env.ok(sb, sam, &["work", "next"]).contains("chore-1"));
    assert!(env.ok(sb, sam, &["work", "next"]).contains("Nothing waiting"), "private work is never handed out");

    // inbox: the private message stays waiting for someone cleared for it.
    env.ok(b, alex, &["msg", "send", "role:vault", "the", "combination", "--sensitivity", "private"]);
    env.ok(b, alex, &["msg", "send", "role:vault", "the", "chore", "list"]);
    env.ok(b, alex, &["msg", "send", "role:vault", "about", "it", "--work", "secret-1"]);
    assert!(env.ok(sb, sam, &["heartbeat"]).contains("1 message(s) waiting"));
    let inbox = env.ok(sb, sam, &["msg", "inbox"]);
    assert!(inbox.contains("the chore list") && !inbox.contains("combination") && !inbox.contains("about it"), "{inbox}");
    assert!(env.ok(sb, sam, &["msg", "inbox"]).contains("No messages"));
    env.ok(sb, sam, &["leave"]);

    // events: a private log, and the private work's own events, are hidden.
    env.ok(b, alex, &["log", "--task", "base-1", "--sensitivity", "private", "the", "secret", "note"]);
    env.ok(b, alex, &["log", "--work", "secret-1", "worked", "on", "it"]);
    let all = env.ok(b, alex, &["events", "--limit", "200"]);
    assert!(all.contains("secret note") && all.contains("worked on it") && all.contains("work=secret-1"), "{all}");
    let some = env.ok(sb, sam, &["events", "--limit", "200"]);
    assert!(!some.contains("secret note") && !some.contains("worked on it") && !some.contains("secret-1"), "{some}");
    assert!(some.contains("chore-1"), "{some}");
}

/// The hub renders a task's log; `cb task log --write` puts it in the task folder, idempotently.
fn task_log(env: &Env, b: &Path, alex: &str, sam: &str) {
    let folder = b.join("data/projects/base/tasks/base-1");
    fs::create_dir_all(&folder).unwrap();
    fs::write(
        folder.join("base-1.md"),
        "---\nid: base-1\ntype: task\ntitle: A task\nproject: \"[[base]]\"\nstatus: active\ncreated: 2026-01-01\nupdated: 2026-01-01\n---\n\nBody.\n",
    )
    .unwrap();
    let printed = env.ok(b, alex, &["task", "log", "base-1"]);
    assert!(printed.starts_with("---\nid: base-1-log\ntype: log\n"), "{printed}");
    assert!(printed.contains("task: \"[[base-1]]\"") && printed.contains("sensitivity: personal"), "{printed}");
    assert!(printed.contains("| base-99 | queued | Fix the parser |"), "{printed}");
    assert!(
        printed.contains("`work.claimed` **base-99**")
            && printed.contains("`work.queued` **base-99** user:alex: queued \"Fix the parser\" for builder")
    );
    assert!(!printed.contains("secret note"), "a personal task's log leaves out private events, even for alex: {printed}");
    assert!(!printed.contains("found the cause"), "events of other work stay out: {printed}");

    assert!(env.ok(b, alex, &["task", "log", "base-1", "--write"]).contains("Wrote data/projects/base/tasks/base-1/log.md"));
    let written = fs::read_to_string(folder.join("log.md")).unwrap();
    assert_eq!(written.trim_end(), printed.trim_end());
    assert!(env.ok(b, alex, &["task", "log", "base-1", "--write"]).contains("is up to date"), "rewriting changes nothing");
    assert!(env.ok(b, alex, &["task", "log", "base-99", "--write"]).contains("is up to date"), "a work id finds its task");
    let lint = env.ok(b, alex, &["lint"]);
    assert!(!lint.contains("log.md"), "the log is a clean entry: {lint}");

    // A private task: alex's log includes the private note; sam's is capped and says so.
    fs::write(
        folder.join("base-1.md"),
        "---\nid: base-1\ntype: task\ntitle: A task\nproject: \"[[base]]\"\nstatus: active\ncreated: 2026-01-01\nupdated: 2026-01-01\nsensitivity: private\n---\n",
    )
    .unwrap();
    assert!(env.ok(b, alex, &["task", "log", "base-1"]).contains("the secret note"));
    let capped = env.ok(b, sam, &["task", "log", "base-1"]);
    assert!(!capped.contains("secret note") && capped.contains("may be missing events"), "{capped}");
    assert!(env.fails(b, alex, &["task", "log", "nope-1", "--write"]).contains("no task folder for nope-1"));
}

/// `cb events --follow` streams: catch-up, then live events, filtered by clearance.
fn streaming(env: &Env, b: &Path, alex: &str, sam: &str) -> (Server, Server) {
    use std::io::BufRead;
    use std::sync::mpsc;
    let follow = |token: &str| {
        let mut child = env
            .cmd(b, token, &["events", "--follow", "--kind", "log.stream", "--limit", "5"])
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        let (tx, rx) = mpsc::channel::<String>();
        let out = child.stdout.take().unwrap();
        std::thread::spawn(move || {
            for line in std::io::BufReader::new(out).lines().map_while(Result::ok) {
                if tx.send(line).is_err() {
                    break;
                }
            }
        });
        (Server(child), rx)
    };
    let wait_for = |rx: &mpsc::Receiver<String>, want: &str| -> Vec<String> {
        let mut seen = Vec::new();
        let until = Instant::now() + Duration::from_secs(10);
        while Instant::now() < until {
            if let Ok(l) = rx.recv_timeout(Duration::from_millis(200)) {
                let done = l.contains(want);
                seen.push(l);
                if done {
                    return seen;
                }
            }
        }
        panic!("never saw {want:?}; saw {seen:?}");
    };
    env.ok(b, alex, &["log", "--kind", "log.stream", "before", "following"]);
    let (alex_follow, alex_rx) = follow(alex);
    let (sam_follow, sam_rx) = follow(sam);
    assert!(wait_for(&alex_rx, "before following").len() == 1, "catch-up prints the recent events first");
    wait_for(&sam_rx, "before following");
    std::thread::sleep(Duration::from_millis(500));
    env.ok(b, alex, &["log", "--kind", "log.stream", "--sensitivity", "private", "live", "secret"]);
    env.ok(b, alex, &["log", "--kind", "log.stream", "live", "news"]);
    env.ok(b, alex, &["log", "--kind", "log.other", "not", "this", "kind"]);
    env.ok(b, alex, &["log", "--kind", "log.stream", "last", "one"]);
    let a = wait_for(&alex_rx, "last one").join("\n");
    assert!(a.contains("live secret") && a.contains("live news") && !a.contains("not this kind"), "{a}");
    let s = wait_for(&sam_rx, "last one").join("\n");
    assert!(s.contains("live news") && !s.contains("live secret"), "streams respect clearance: {s}");
    (alex_follow, sam_follow)
}

fn hook_entry(name: &str, extra: &str) -> String {
    format!("---\nid: {name}\ntype: hook\ntitle: {name}\ncreated: 2026-01-01\nupdated: 2026-01-01\n{extra}---\n\nA test hook.\n")
}

/// The hooks listener: a second `cb serve` on the same database, with hooks read from their own base.
fn hooks(env: &Env, b: &Path, alex: &str, sam: &str) {
    use hmac::{KeyInit, Mac};
    let hb = tempfile::tempdir().unwrap();
    let h = hb.path();
    fs::write(h.join("config.yaml"), "version: 1\n").unwrap();
    fs::create_dir_all(h.join("workflows/hooks")).unwrap();
    fs::create_dir_all(h.join("secrets/hooks")).unwrap();
    let entries = [
        ("gh", "verify: github\nenabled: true\nevent: hook.github-push\nsensitivity: open\nproject: base\nevents: [push]\nrate: 2/m\n"),
        ("tok", "verify: bearer\nenabled: true\nsensitivity: private\nmax_body: 64\n"),
        ("off", "verify: bearer\nenabled: false\n"),
        ("nosecret", "verify: bearer\nenabled: true\n"),
        ("broken", "verify: md5\nenabled: true\n"),
    ];
    for (name, extra) in entries {
        fs::write(h.join(format!("workflows/hooks/{name}.md")), hook_entry(name, extra)).unwrap();
    }
    for name in ["gh", "tok", "off", "broken"] {
        fs::write(h.join(format!("secrets/hooks/{name}")), format!("secret-{name}\n")).unwrap();
    }
    let api = free_port();
    let hooks_port = free_port();
    let _server = Server(
        env.cmd(h, "", &["serve", "--listen", &format!("127.0.0.1:{api}"), "--set", &format!("hub.hooks.listen=127.0.0.1:{hooks_port}")])
            .stderr(Stdio::null())
            .spawn()
            .unwrap(),
    );
    wait_for("the hooks listener", 10, || std::net::TcpStream::connect(("127.0.0.1", hooks_port)).is_ok());
    let agent: ureq::Agent = ureq::Agent::config_builder().http_status_as_error(false).build().into();
    let url = |name: &str| format!("http://127.0.0.1:{hooks_port}/hooks/{name}");
    let sign = |secret: &str, body: &str| {
        let mut m = hmac::Hmac::<sha2::Sha256>::new_from_slice(secret.as_bytes()).unwrap();
        m.update(body.as_bytes());
        format!("sha256={}", hex::encode(m.finalize().into_bytes()))
    };
    let github = |event: &str, body: &str, sig: &str| {
        let r = agent
            .post(url("gh"))
            .header("X-GitHub-Event", event)
            .header("X-Hub-Signature-256", sig)
            .header("Content-Type", "application/json")
            .send(body)
            .unwrap();
        r.status().as_u16()
    };
    let bearer = |name: &str, token: &str, body: &str| {
        agent.post(url(name)).header("Authorization", format!("Bearer {token}")).send(body).unwrap().status().as_u16()
    };

    // Nothing but POST /hooks/<name> is served, and a missing, disabled, broken or secretless hook looks the same.
    assert_eq!(agent.get(format!("http://127.0.0.1:{hooks_port}/v1/health")).call().unwrap().status().as_u16(), 404);
    assert_eq!(agent.get(url("gh")).call().unwrap().status().as_u16(), 405);
    for name in ["missing", "off", "nosecret", "broken", "..%2Fsecrets"] {
        assert_eq!(bearer(name, &format!("secret-{name}"), "{}"), 404, "{name}");
    }

    let push = r#"{"ref":"refs/heads/main","repository":{"full_name":"someone/project"},"sender":{"login":"someone"},"head_commit":{"id":"abc","message":"Fix the parser\n\nmore"},"commits":[{}]}"#;
    assert_eq!(github("push", push, "sha256=00"), 401, "a bad signature");
    assert_eq!(github("push", push, &sign("secret-other", push)), 401, "the wrong secret");
    assert_eq!(github("push", push, &sign("secret-gh", push)), 202);
    assert_eq!(github("ping", "{}", &sign("secret-gh", "{}")), 202, "an event type not listed is accepted and dropped");
    assert_eq!(github("push", push, &sign("secret-gh", push)), 429, "rate 2/m");

    assert_eq!(bearer("tok", "wrong", "{}"), 401);
    assert_eq!(bearer("tok", "secret-tok", &"x".repeat(100)), 413);
    assert_eq!(bearer("tok", "secret-tok", r#"{"state":"arrived","where":"home"}"#), 202);

    let ev = env.ok(b, alex, &["events", "--kind", "hook.*", "--json"]);
    let ev: Vec<serde_json::Value> = serde_json::from_str(&ev).unwrap();
    assert_eq!(ev.len(), 2, "{ev:?}");
    assert_eq!(ev[0]["kind"], "hook.github-push");
    assert_eq!(ev[0]["actor"], "hook:gh");
    assert_eq!(ev[0]["sensitivity"], "open");
    assert_eq!(ev[0]["data"]["repository"], "someone/project");
    assert_eq!(ev[0]["data"]["message"], "Fix the parser…", "the first line only");
    assert_eq!(ev[0]["data"]["project"], "base");
    assert_eq!(ev[1]["kind"], "hook.tok");
    assert_eq!(ev[1]["data"]["state"], "arrived");
    let sams = env.ok(b, sam, &["events", "--kind", "hook.*"]);
    assert!(sams.contains("hook.github-push") && !sams.contains("hook.tok"), "private hook events stay private: {sams}");

    // Hook entries and secrets are read per call: disabling needs no restart.
    fs::write(h.join("workflows/hooks/tok.md"), hook_entry("tok", "verify: bearer\nenabled: false\n")).unwrap();
    assert_eq!(bearer("tok", "secret-tok", "{}"), 404);
}

/// A running `cb chat` with the console adapter: JSON lines in and out.
struct ChatProc {
    child: Server,
    out: std::sync::mpsc::Receiver<serde_json::Value>,
    err: std::sync::mpsc::Receiver<String>,
}

impl ChatProc {
    fn start(env: &Env, dir: &Path, token: &str) -> ChatProc {
        use std::io::BufRead;
        let mut child = env.cmd(dir, token, &["chat"]).stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped()).spawn().unwrap();
        let (otx, out) = std::sync::mpsc::channel();
        let (etx, err) = std::sync::mpsc::channel();
        let stdout = child.stdout.take().unwrap();
        let stderr = child.stderr.take().unwrap();
        std::thread::spawn(move || {
            for l in std::io::BufReader::new(stdout).lines().map_while(Result::ok) {
                let _ = otx.send(serde_json::from_str(&l).unwrap_or(serde_json::Value::String(l)));
            }
        });
        std::thread::spawn(move || {
            for l in std::io::BufReader::new(stderr).lines().map_while(Result::ok) {
                let _ = etx.send(l);
            }
        });
        let p = ChatProc { child: Server(child), out, err };
        p.wait_err("following the hub's events");
        p
    }

    fn wait_err(&self, want: &str) -> String {
        let until = Instant::now() + Duration::from_secs(10);
        let mut seen = Vec::new();
        while Instant::now() < until {
            if let Ok(l) = self.err.recv_timeout(Duration::from_millis(100)) {
                if l.contains(want) {
                    return l;
                }
                seen.push(l);
            }
        }
        panic!("cb chat never said {want:?}; it said {seen:?}");
    }

    /// Reads output lines until one has `key`; returns it and the ones before it.
    fn wait(&self, key: &str) -> (serde_json::Value, Vec<serde_json::Value>) {
        let until = Instant::now() + Duration::from_secs(10);
        let mut before = Vec::new();
        while Instant::now() < until {
            if let Ok(v) = self.out.recv_timeout(Duration::from_millis(100)) {
                if v.get(key).is_some() {
                    return (v, before);
                }
                before.push(v);
            }
        }
        let err: Vec<String> = self.err.try_iter().collect();
        panic!("cb chat never printed {key:?}; it printed {before:?}, and on stderr {err:?}");
    }

    fn say(&mut self, line: serde_json::Value) {
        let stdin = self.child.0.stdin.as_mut().unwrap();
        writeln!(stdin, "{line}").unwrap();
        stdin.flush().unwrap();
    }

    fn quiet(&self) -> Vec<serde_json::Value> {
        let mut got = Vec::new();
        while let Ok(v) = self.out.recv_timeout(Duration::from_millis(700)) {
            got.push(v);
        }
        got
    }
}

/// `cb chat` against the real hub, with the console adapter in place of Discord.
fn chat_adapter(env: &Env, alex: &str, personal_node: &str, sam: &str) {
    let cb_dir = tempfile::tempdir().unwrap();
    let c = cb_dir.path();
    // A node cleared for private sees that private things happened, so it can post pointers to them.
    env.ok(c, "", &["hub", "node", "add", "chatbox", "--clearance", "private"]);
    let o = env.cmd(c, "", &["hub", "token", "issue", "--node", "chatbox"]).output().unwrap();
    let node = String::from_utf8(o.stdout).unwrap().trim().to_string();
    let node = node.as_str();
    fs::write(
        c.join("config.yaml"),
        "version: 1\nchat:\n  adapter: console\n  allow: [\"42\"]\n  events: [work.done, work.failed, hook.*]\n",
    )
    .unwrap();
    assert!(env.fails(c, sam, &["chat"]).contains("needs a node token"), "a user token is refused");

    // A node with personal clearance never even sees private messages.
    {
        let chat = ChatProc::start(env, c, personal_node);
        let d = tempfile::tempdir().unwrap();
        fs::write(d.path().join("config.yaml"), "version: 1\n").unwrap();
        env.ok(d.path(), alex, &["msg", "send", "task:hidden-1", "--sensitivity", "private", "the", "secret"]);
        assert!(chat.quiet().is_empty(), "nothing posted");
    }
    let mut chat = ChatProc::start(env, c, node);

    // A message to a task makes its project's channel and the task's thread, once.
    let d = tempfile::tempdir().unwrap();
    let dp = d.path();
    fs::write(dp.join("config.yaml"), "version: 1\n").unwrap();
    fs::write(dp.join("config.local.yaml"), "node: box1\n").unwrap();
    env.ok(dp, alex, &["work", "add", "Ship the adapter", "--role", "builder", "--id", "chatp-1", "--kind", "task", "--project", "chatp"]);
    env.ok(dp, alex, &["msg", "send", "task:chatp-1", "hello", "thread"]);
    let (post, before) = chat.wait("post");
    let channel = before.iter().find(|v| v.get("channel").is_some()).expect("a channel was made");
    assert_eq!(channel["name"], "chatp");
    let thread = before.iter().find(|v| v.get("thread").is_some()).expect("a thread was made");
    assert_eq!(thread["name"], "chatp-1: Ship the adapter");
    assert_eq!(thread["channel"], channel["channel"]);
    let t = thread["thread"].as_str().unwrap().to_string();
    assert_eq!(post["post"], t.as_str());
    assert_eq!(post["text"], "**user:alex**: hello thread");

    // Private content stays out of the chat: only a pointer.
    env.ok(dp, alex, &["msg", "send", "task:chatp-1", "--sensitivity", "private", "the", "secret"]);
    let (post, before) = chat.wait("post");
    assert!(before.is_empty(), "no new thread: {before:?}");
    let text = post["text"].as_str().unwrap();
    assert!(text.contains("private message") && text.contains("cb msg show") && !text.contains("secret"), "{text}");

    // A person in the thread reaches the dispatcher, with the task and where to answer.
    env.ok(dp, alex, &["roster", "add", "dispatcher"]);
    env.ok(dp, alex, &["join", "--role", "dispatcher"]);
    chat.say(serde_json::json!({ "place": t, "message": "m1", "user": "7", "name": "Stranger", "text": "let me in" }));
    chat.say(serde_json::json!({ "place": "c-elsewhere", "message": "m2", "user": "42", "name": "Alex", "text": "not for the bot" }));
    chat.say(serde_json::json!({ "place": t, "message": "m3", "user": "42", "name": "Alex", "text": "please review it" }));
    let (ack, _) = chat.wait("ack");
    assert_eq!(ack["ack"], "m3", "only the allowed user's message in the thread is relayed");
    let inbox = env.ok(dp, alex, &["msg", "inbox"]);
    assert!(inbox.contains("(console:42 (Alex)) -> role:dispatcher [chatp-1]: please review it"), "{inbox}");
    let reply_to = format!("chat:console.{t}.m3");
    assert!(inbox.contains(&format!("answer with: cb msg send {reply_to}")), "{inbox}");
    assert!(!inbox.contains("let me in") && !inbox.contains("not for the bot"), "{inbox}");

    // The dispatcher answers where the person wrote.
    env.ok(dp, alex, &["msg", "send", &reply_to, "on", "it"]);
    let (post, _) = chat.wait("post");
    assert_eq!(post["post"], t.as_str());
    assert_eq!(post["reply_to"], "m3");
    assert!(post["text"].as_str().unwrap().ends_with(": on it"), "{post}");

    // Chosen events go to the task's thread; others are left out.
    env.ok(dp, alex, &["log", "--kind", "log.note", "--task", "chatp-1", "not posted"]);
    env.ok(dp, alex, &["work", "claim", "chatp-1"]);
    env.ok(dp, alex, &["work", "done", "chatp-1", "--result", "shipped"]);
    let (post, before) = chat.wait("post");
    assert_eq!(post["post"], t.as_str());
    assert_eq!(post["text"], "✅ **chatp-1** done: shipped");
    assert!(before.is_empty(), "{before:?}");
    env.ok(dp, alex, &["leave"]);

    // A restart picks up after the last event it handled and keeps the map.
    drop(chat);
    let chat = ChatProc::start(env, c, node);
    assert!(chat.quiet().is_empty(), "nothing old is posted again");
    env.ok(dp, alex, &["msg", "send", "task:chatp-1", "after", "restart"]);
    let (post, before) = chat.wait("post");
    assert!(before.is_empty() && post["post"] == t.as_str(), "the same thread: {before:?} {post}");

    // Only nodes and admins read or change the map.
    let agent: ureq::Agent = ureq::Agent::config_builder().http_status_as_error(false).build().into();
    let places = |token: &str| {
        agent.get(format!("{}/v1/chat/places?adapter=console", env.url)).header("Authorization", format!("Bearer {token}")).call().unwrap()
    };
    assert_eq!(places(sam).status().as_u16(), 403);
    let mut ok = places(node);
    assert_eq!(ok.status().as_u16(), 200);
    let map: Vec<serde_json::Value> = ok.body_mut().read_json().unwrap();
    assert!(map.iter().any(|p| p["kind"] == "task" && p["key"] == "chatp-1" && p["place"] == t.as_str()), "{map:?}");
    assert!(env.fails(dp, sam, &["msg", "show", "999999"]).contains("no message 999999"));
}

/// `POST /mcp` on the hub: the same tools as `cb mcp`, over HTTP with a token.
fn mcp_over_http(env: &Env, b: &Path, alex: &str, node: &str, sam: &str) {
    let agent: ureq::Agent = ureq::Agent::config_builder().http_status_as_error(false).build().into();
    let url = format!("{}/mcp", env.url);
    let call = |token: &str, session: Option<&str>, body: serde_json::Value| {
        let mut req = agent.post(&url).header("Accept", "application/json, text/event-stream");
        if !token.is_empty() {
            req = req.header("Authorization", format!("Bearer {token}"));
        }
        if let Some(s) = session {
            req = req.header("Mcp-Session-Id", s);
        }
        let mut r = req.send_json(&body).unwrap();
        let status = r.status().as_u16();
        let sid = r.headers().get("mcp-session-id").map(|v| v.to_str().unwrap().to_string());
        let v: serde_json::Value = r.body_mut().read_json().unwrap_or(serde_json::Value::Null);
        (status, sid, v)
    };
    let tool = |session: &str, id: i64, name: &str, args: serde_json::Value| {
        let (status, _, v) = call(
            node,
            Some(session),
            serde_json::json!({ "jsonrpc": "2.0", "id": id, "method": "tools/call", "params": { "name": name, "arguments": args } }),
        );
        assert_eq!(status, 200, "{v}");
        assert_eq!(v["result"]["isError"], false, "{name}: {v}");
        serde_json::from_str::<serde_json::Value>(v["result"]["content"][0]["text"].as_str().unwrap()).unwrap()
    };
    let init = serde_json::json!({ "jsonrpc": "2.0", "id": 1, "method": "initialize", "params": { "protocolVersion": "2025-06-18", "capabilities": {}, "clientInfo": { "name": "t", "version": "0" } } });

    assert_eq!(call("", None, init.clone()).0, 401);
    assert_eq!(call("cbt_nope", None, init.clone()).0, 401);
    let (status, sid, v) = call(node, None, init.clone());
    assert_eq!(status, 200);
    assert_eq!(v["result"]["serverInfo"]["name"], "cloudbase");
    let sid = sid.expect("initialize answers with an Mcp-Session-Id");
    assert_eq!(call(node, Some(&sid), serde_json::json!({ "jsonrpc": "2.0", "method": "notifications/initialized" })).0, 202);
    assert_eq!(call(node, None, serde_json::json!({ "jsonrpc": "2.0", "id": 2, "method": "tools/list" })).0, 400, "a session is needed");
    assert_eq!(
        call(sam, Some(&sid), serde_json::json!({ "jsonrpc": "2.0", "id": 2, "method": "tools/list" })).0,
        404,
        "another token's session"
    );
    let (_, _, v) = call(node, Some(&sid), serde_json::json!({ "jsonrpc": "2.0", "id": 2, "method": "tools/list" }));
    assert!(v["result"]["tools"].as_array().unwrap().iter().any(|t| t["name"] == "work_next"), "{v}");

    // Join on the token's own node, claim, finish.
    let joined = tool(&sid, 3, "join", serde_json::json!({ "role": "mcpworker", "new": true }));
    assert!(joined["instance"].as_str().unwrap().starts_with("mcpworker.claude.box1."), "{joined}");
    tool(&sid, 4, "work_add", serde_json::json!({ "title": "Over HTTP", "role": "mcpworker", "id": "mcp-1" }));
    let next = tool(&sid, 5, "work_next", serde_json::json!({}));
    assert_eq!(next["work"]["id"], "mcp-1", "{next}");
    let done = tool(&sid, 6, "work_finish", serde_json::json!({ "id": "mcp-1", "outcome": "done", "result": "fine" }));
    assert_eq!(done["status"], "done");
    let who = tool(&sid, 7, "whoami", serde_json::json!({}));
    assert_eq!(who["session"], joined["session"]);

    assert_eq!(agent.get(&url).header("Authorization", format!("Bearer {node}")).call().unwrap().status().as_u16(), 405);
    let r = agent.delete(&url).header("Authorization", format!("Bearer {node}")).header("Mcp-Session-Id", &sid).call().unwrap();
    assert_eq!(r.status().as_u16(), 204);
    assert_eq!(call(node, Some(&sid), serde_json::json!({ "jsonrpc": "2.0", "id": 8, "method": "tools/list" })).0, 404, "ended");
    let roster = env.ok(b, alex, &["roster", "--json"]);
    let rows: Vec<serde_json::Value> = serde_json::from_str(&roster).unwrap();
    let slot = rows.iter().find(|r| r["id"] == joined["instance"]).unwrap();
    assert!(slot["session"].is_null(), "ending the MCP session ends its hub session: {slot}");
}
