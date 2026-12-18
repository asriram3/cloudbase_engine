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
}

impl Env {
    fn cmd(&self, dir: &Path, token: &str, args: &[&str]) -> Command {
        let mut c = Command::new(env!("CARGO_BIN_EXE_cb"));
        c.args(args)
            .args(["--set", &format!("hub.database={}", self.db), "--set", &format!("hub.url={}", self.url), "--set", "work.lease=3s"])
            .current_dir(dir)
            .env_remove("CLOUDBASE_DIR")
            .env_remove("CB_SESSION")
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
    let env = Env { db: pg.url.clone(), url: format!("http://127.0.0.1:{port}") };
    let nowhere = tempfile::tempdir().unwrap();
    let n = nowhere.path();

    // Admin, straight on the database. Serving refuses an unmigrated database.
    let o = env.cmd(n, "", &["serve", "--listen", &format!("127.0.0.1:{port}")]).output().unwrap();
    assert!(!o.status.success() && text(&o).contains("cb hub migrate"), "{}", text(&o));
    assert!(env.ok(n, "", &["hub", "migrate"]).contains("Applied 1 migration"));
    assert!(env.ok(n, "", &["hub", "migrate"]).contains("up to date"));
    env.ok(n, "", &["hub", "user", "add", "alex", "--admin", "--clearance", "private"]);
    env.ok(n, "", &["hub", "node", "add", "box1"]);
    let user_token = String::from_utf8(env.cmd(n, "", &["hub", "token", "issue", "--user", "alex"]).output().unwrap().stdout)
        .unwrap()
        .trim()
        .to_string();
    let node_token = String::from_utf8(env.cmd(n, "", &["hub", "token", "issue", "--node", "box1"]).output().unwrap().stdout)
        .unwrap()
        .trim()
        .to_string();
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
    assert!(env.fails(b, u, &["join", "--role", "builder"]).contains("already has session"));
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
        ];
        for c in calls {
            writeln!(stdin, "{c}").unwrap();
        }
    }
    drop(mcp.stdin.take());
    let out = mcp.wait_with_output().unwrap();
    let lines: Vec<serde_json::Value> = String::from_utf8_lossy(&out.stdout).lines().map(|l| serde_json::from_str(l).unwrap()).collect();
    assert_eq!(lines.len(), 7, "one reply per request, none for the notification: {}", text(&out));
    assert_eq!(lines[0]["result"]["serverInfo"]["name"], "cloudbase");
    assert!(lines[1]["result"]["tools"].as_array().unwrap().iter().any(|t| t["name"] == "work_next"));
    let tool_text = |i: usize| lines[i]["result"]["content"][0]["text"].as_str().unwrap().to_string();
    assert!(tool_text(2).contains("builder.claude.box1"), "{}", tool_text(2));
    assert!(tool_text(3).contains("base-99"), "{}", tool_text(3));
    assert!(tool_text(4).contains("\"status\": \"queued\""), "{}", tool_text(4));
    assert_eq!(lines[5]["result"]["isError"], true);
    assert!(tool_text(6).contains("requeued"), "{}", tool_text(6));
    assert!(env.ok(b, u, &["roster"]).contains("free"));

    drop(server);
}
