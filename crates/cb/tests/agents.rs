//! The agent tree end to end: a hub on a throwaway Postgres, two "machines" with their own homes, a
//! fake `hc` and a fake runtime. No real agent and no real herdr is ever started.
//!
//! Like the hub test, it is skipped without Postgres's server programs.

mod common;

use common::*;
use serde_json::{json, Value};
use std::fs;
use std::io::{BufRead, BufReader, Write};
use std::os::unix::fs::PermissionsExt;
use std::path::PathBuf;
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

/// Stands in for herdr: each terminal is a folder, and programs really start, with herdr's
/// environment and not the caller's.
const FAKE_HC: &str = r#"#!/bin/sh
H="__HERDR__"
echo "$*" | tr '\n' ' ' >> "$H/calls"; echo >> "$H/calls"
fail() { echo "{\"error\":{\"kind\":\"$1\",\"message\":\"$2\",\"hint\":\"\"}}" >&2; exit "$3"; }
[ -e "$H/down" ] && fail unavailable "no core is running" 4
if [ -e "$H/elsewhere" ] && [ "$HC_SOCKET" != "$(cat "$H/elsewhere")" ]; then
  fail unavailable "the core listens at $(cat "$H/elsewhere"), but this shell looks at /nowhere" 4
fi
alive() { [ -d "$H/$1" ] && kill -0 "$(cat "$H/$1/pid")" 2>/dev/null; }
show() {
  p=$(cat "$H/$1/pid"); f=$p; [ -e "$H/$1/front" ] && f=$(cat "$H/$1/front")
  printf '{"address":"%s","state":"live","pid":%s,"foreground":{"pid":%s},"status":%s}' "$1" "$p" "$f" "$2"
}
cmd=$1; shift
case "$cmd" in
  server) echo '{"running":true}' ;;
  ls)
    printf '{"terminals":['; sep=""
    for d in "$H"/t*; do t=${d##*/}; alive "$t" || continue; printf '%s' "$sep"; show "$t" "\"$(cat "$d/status")\""; sep=","; done
    echo ']}' ;;
  get) alive "$1" || fail not_found "no terminal $1" 3; show "$1" "{\"state\":\"$(cat "$H/$1/status")\"}" ;;
  run)
    cwd=.; name=""
    while [ "$1" != "--" ]; do
      case "$1" in --cwd) cwd=$2; shift ;; --name) name=$2; shift ;; esac
      shift
    done
    shift
    n=1; while ! mkdir "$H/t$n" 2>/dev/null; do n=$((n+1)); done
    d="$H/t$n"; echo working > "$d/status"; echo "$name" > "$d/name"; : > "$d/typed"
    ( cd "$cwd" && exec env -i PATH="$PATH" HOME="$HOME" HC_TERMINAL_ID="t$n" CLAUDECODE=1 HERDR="$H" "$@" ) </dev/null >"$d/out" 2>&1 &
    echo $! > "$d/pid"
    printf '{"address":"t%s","state":"live"}\n' "$n" ;; # like the real hc, no pid
  send)
    [ -n "$HC_TERMINAL_ID" ] && fail internal "cb must not send as the terminal it runs in" 1
    [ "$1" = --json ] && shift
    alive "$1" || fail not_found "no terminal $1" 3
    [ "$(cat "$H/$1/status")" = blocked ] && fail blocked "it waits for an answer" 9
    printf '%s\n' "$2" >> "$H/$1/typed"
    if [ -e "$H/cut" ]; then rm "$H/cut"; echo oops >&2; exit 1; fi
    echo '{}' ;;
  read) shift 2; alive "$1" || fail not_found "no terminal $1" 3; echo "screen of $1"; cat "$H/$1/typed" ;;
  interrupt) [ "$1" = --json ] && shift; echo idle > "$H/$1/status"; echo '{"outcome":"interrupted"}' ;;
  kill) [ "$1" = --json ] && shift; alive "$1" || fail finished "done" 11; kill "$(cat "$H/$1/pid")"; echo '{}' ;;
  *) fail invalid_params "fake hc has no $cmd" 2 ;;
esac
"#;

const FAKE_RUNTIME: &str = r#"#!/bin/sh
env > "$HERDR/$CB_AGENT.env"
pwd > "$HERDR/$CB_AGENT.pwd"
for a in "$@"; do printf '%s\n' "$a"; done > "$HERDR/$CB_AGENT.args"
exec sleep 600
"#;

/// Stands in for an interactive Claude Code: runs its hook command on each line it is given.
const FAKE_CLAUDE: &str = r#"#!/bin/sh
export CLAUDE_PID=$$
hook=$1
while read -r line; do printf '%s' "$line" | sh -c "$hook"; echo "exit $?"; done
"#;

struct Machine {
    dir: tempfile::TempDir,
    node: &'static str,
    token: String,
}

impl Machine {
    fn new(node: &'static str, token: &str) -> Machine {
        let dir = tempfile::tempdir().unwrap();
        let d = dir.path().canonicalize().unwrap();
        for f in ["herdr", "home", "dev/app", "dev/base/agents/builder", "other"] {
            fs::create_dir_all(d.join(f)).unwrap();
        }
        let program = |name: &str, text: &str| {
            let p = d.join(name);
            fs::write(&p, text.replace("__HERDR__", d.join("herdr").to_str().unwrap())).unwrap();
            fs::set_permissions(&p, fs::Permissions::from_mode(0o755)).unwrap();
        };
        program("hc", FAKE_HC);
        program("runtime", FAKE_RUNTIME);
        program("claude", FAKE_CLAUDE);
        fs::write(d.join("dev/base/config.yaml"), "version: 1\n").unwrap();
        fs::write(d.join("dev/base/agents/builder/AGENT.md"), "---\nid: builder\ntype: agent\n---\n\nBuild with care.\n").unwrap();
        let m = Machine { dir, node, token: token.into() };
        m.configure("");
        m
    }

    fn path(&self, rel: &str) -> PathBuf {
        self.dir.path().canonicalize().unwrap().join(rel)
    }

    /// Writes config.local.yaml; `more` goes under `agents:`.
    fn configure(&self, more: &str) {
        let d = self.path("");
        let d = d.to_str().unwrap().trim_end_matches('/');
        let text = format!(
            "node: {}\nrepos:\n  root: {d}/dev\nwork:\n  heartbeat: 1s\nagents:\n  poll: 1s\n  auto_join: true\n  herdr: {{ bin: {d}/hc }}\n  \
             runtimes: {{ claude-code: {{ command: [{d}/runtime, --first, \"{{prompt}}\", --last] }}, codex: {{ command: [{d}/runtime] }} }}\n{more}",
            self.node
        );
        fs::write(self.path("dev/base/config.local.yaml"), text).unwrap();
    }

    fn cmd(&self, env: &Env, token: &str, session: Option<&str>, args: &[&str]) -> Command {
        let mut c = env.cmd(&self.path("dev/app"), token, args);
        c.env("HOME", self.path("home")).env("XDG_STATE_HOME", self.path("state")).env("CLOUDBASE_DIR", self.path("dev/base"));
        if let Some(s) = session {
            c.env("CB_SESSION", s);
        }
        c
    }

    fn json(&self, env: &Env, session: Option<&str>, args: &[&str]) -> Value {
        let mut a = args.to_vec();
        a.push("--json");
        let o = self.cmd(env, &self.token, session, &a).output().unwrap();
        assert!(o.status.success(), "cb {args:?} on {}: {}", self.node, text(&o));
        serde_json::from_slice(&o.stdout).unwrap_or_else(|e| panic!("{e}: {}", text(&o)))
    }

    fn refused(&self, env: &Env, session: Option<&str>, args: &[&str], want: &str) {
        let o = self.cmd(env, &self.token, session, args).output().unwrap();
        assert!(!o.status.success() && text(&o).contains(want), "cb {args:?} should fail with {want:?}: {}", text(&o));
    }

    fn typed(&self, terminal: &str) -> String {
        fs::read_to_string(self.path("herdr").join(terminal).join("typed")).unwrap_or_default()
    }

    fn herdr(&self, rel: &str) -> String {
        fs::read_to_string(self.path("herdr").join(rel)).unwrap_or_default()
    }

    fn serve(&self, env: &Env) -> Server {
        let log = fs::File::create(self.path("serve.log")).unwrap();
        Server(self.cmd(env, &self.token, None, &["agent", "serve"]).stderr(log).spawn().unwrap())
    }

    fn log(&self) -> String {
        fs::read_to_string(self.path("serve.log")).unwrap_or_default()
    }
}

impl Drop for Machine {
    fn drop(&mut self) {
        // Only what the fake hc started.
        for t in fs::read_dir(self.path("herdr")).unwrap().flatten() {
            if let Ok(pid) = fs::read_to_string(t.path().join("pid")) {
                let _ = Command::new("kill").arg(pid.trim()).stderr(Stdio::null()).status();
            }
        }
    }
}

fn row(tree: &Value, name: &str) -> Value {
    tree.as_array().unwrap().iter().find(|r| r["name"] == name).cloned().unwrap_or(Value::Null)
}

fn http(env: &Env, token: &str, path: &str, body: Value) -> (u16, Value) {
    let agent: ureq::Agent = ureq::Agent::config_builder().http_status_as_error(false).build().into();
    let mut r = agent.post(format!("{}{path}", env.url)).header("Authorization", format!("Bearer {token}")).send_json(&body).unwrap();
    (r.status().as_u16(), r.body_mut().read_json().unwrap_or(Value::Null))
}

#[test]
fn agent_tree_end_to_end() {
    let Some(pg) = Pg::start() else {
        eprintln!("skipped: no Postgres server programs found (set CB_TEST_PG_BIN)");
        return;
    };
    a_hub_from_before_the_tree(&pg);
    let port = free_port();
    let tmp = tempfile::tempdir().unwrap();
    let n = tmp.path();
    let env = Env { db: pg.url.clone(), url: format!("http://127.0.0.1:{port}"), cfg_home: n.join("xdg"), sets: vec![] };
    let admin = |args: &[&str]| {
        let o = env.cmd(n, "", args).output().unwrap();
        assert!(o.status.success(), "{}", text(&o));
        String::from_utf8(o.stdout).unwrap().trim().to_string()
    };
    admin(&["hub", "migrate"]);
    admin(&["hub", "user", "add", "alex", "--admin", "--clearance", "private"]);
    admin(&["hub", "user", "add", "sam", "--clearance", "personal"]);
    admin(&["hub", "node", "add", "box1", "--clearance", "private"]);
    admin(&["hub", "node", "add", "box2", "--clearance", "personal"]);
    let alex = admin(&["hub", "token", "issue", "--user", "alex"]);
    let sam = admin(&["hub", "token", "issue", "--user", "sam"]);
    let one = Machine::new("box1", &admin(&["hub", "token", "issue", "--node", "box1"]));
    let two = Machine::new("box2", &admin(&["hub", "token", "issue", "--node", "box2"]));

    let limits = ["agents.root=lead", "agents.max_depth=4", "agents.max_children=3", "agents.max_live=6"];
    let mut serve = env.cmd(n, "", &["serve", "--listen", &format!("127.0.0.1:{port}")]);
    for l in limits {
        serve.args(["--set", l]);
    }
    let _hub = Server(serve.stderr(Stdio::null()).spawn().unwrap());
    wait_for("the hub", 10, || std::net::TcpStream::connect(("127.0.0.1", port)).is_ok());

    // The root joins with a name; its lease is kept by hand here, since it is no real process.
    let lead = one.json(&env, None, &["join", "--role", "dispatcher", "--new", "--name", "lead"])["session"].as_str().unwrap().to_string();
    let beat = Beat::start(&env, &one.token, &lead);
    let l = Some(lead.as_str());

    let builder = local_agents(&env, &one, l);
    reparenting(&env, &one, &alex, l);
    limits_hold(&env, &one, l);
    clearance(&env, &one, &alex, &sam, l);
    runner_parent(&env, &one, l);
    other_machines(&env, &one, &two, l);
    hooks_join_and_leave(&env, &one);
    drop(beat);
    drop(builder);
}

/// Renews a session until dropped.
struct Beat(std::sync::Arc<std::sync::atomic::AtomicBool>, Option<std::thread::JoinHandle<()>>);

impl Beat {
    fn start(env: &Env, token: &str, sid: &str) -> Beat {
        let stop = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        let (s, url, token, sid) = (stop.clone(), env.url.clone(), token.to_string(), sid.to_string());
        let h = std::thread::spawn(move || {
            let env = Env { db: String::new(), url, cfg_home: PathBuf::new(), sets: vec![] };
            while !s.load(std::sync::atomic::Ordering::SeqCst) {
                http(&env, &token, &format!("/v1/sessions/{sid}/heartbeat"), json!({ "resume": true }));
                std::thread::sleep(Duration::from_millis(500));
            }
        });
        Beat(stop, Some(h))
    }
}

impl Drop for Beat {
    fn drop(&mut self) {
        self.0.store(true, std::sync::atomic::Ordering::SeqCst);
        let _ = self.1.take().unwrap().join();
    }
}

/// A database with the 0.5 tables and rows takes the new migration, and its sessions go on.
fn a_hub_from_before_the_tree(pg: &Pg) {
    let sock = pg.url.split("host=").nth(1).unwrap().split('&').next().unwrap().to_string();
    let run = |tool: &str, args: &[&str]| {
        let o = Command::new(pg.bin.join(tool)).args(["-h", &sock, "-p", "54329", "-U", "cbtest"]).args(args).output().unwrap();
        assert!(o.status.success(), "{}", text(&o));
        String::from_utf8(o.stdout).unwrap()
    };
    run("createdb", &["old"]);
    let mut files: Vec<PathBuf> =
        fs::read_dir(concat!(env!("CARGO_MANIFEST_DIR"), "/migrations")).unwrap().map(|f| f.unwrap().path()).collect();
    files.sort();
    let psql = |args: &[&str]| run("psql", &[&["-d", "old", "-v", "ON_ERROR_STOP=1", "-qAt"], args].concat());
    for f in files.iter().filter(|f| !f.ends_with("0005_agents.sql")) {
        psql(&["-f", f.to_str().unwrap()]);
    }
    psql(&["-c", "insert into nodes (id) values ('box1'); insert into instances (id, role, runtime, node) values ('b.claude.box1.x', 'b', 'claude-code', 'box1'); insert into sessions (id, instance, owner_kind, owner, lease_until) values ('s-1', 'b.claude.box1.x', 'node', 'box1', now() + interval '1 hour')"]);
    psql(&["-f", files.iter().find(|f| f.ends_with("0005_agents.sql")).unwrap().to_str().unwrap()]);
    let r = psql(&["-c", "select i.parent is null, i.name is null, i.ephemeral, s.kind, s.status, s.token is null from instances i join sessions s on s.instance = i.id"]);
    assert_eq!(r.trim(), "t|t|f|joined|unknown|t");
}

/// Spawn, talk, control and die on one machine.
fn local_agents(env: &Env, m: &Machine, lead: Option<&str>) -> Beat {
    let v = m.json(env, lead, &["agent", "spawn", "builder", "Fix the 'parser'; $(touch /tmp/no) \"now\"\nand test it"]);
    assert_eq!((v["agent"]["name"].as_str(), v["agent"]["parent_name"].as_str()), (Some("builder-1"), Some("lead")), "{v}");
    let (term, sid) = (v["terminal"].as_str().unwrap().to_string(), v["session"].as_str().unwrap().to_string());
    let beat = Beat::start(env, &m.token, &sid);
    wait_for("the runtime to start", 10, || m.herdr("builder-1.args").contains("--last"));
    let args = m.herdr("builder-1.args");
    assert!(args.starts_with("--first\nYou are builder-1, a builder agent"), "{args}");
    for want in
        ["Build with care.", "Given by the agent lead", "Fix the 'parser'; $(touch /tmp/no) \"now\"\nand test it", "cb agent send lead"]
    {
        assert!(args.contains(want), "{want}: {args}");
    }
    let started = m.herdr("builder-1.env");
    assert!(started.contains(&format!("CB_SESSION={sid}")) && !started.contains("CLAUDECODE"), "{started}");
    assert_eq!(m.herdr("builder-1.pwd").trim(), m.path("dev/app").to_str().unwrap());
    assert!(fs::read_dir(m.path("state/cloudbase/agents/start")).unwrap().next().is_none(), "the start file is gone");
    assert!(!m.herdr("calls").contains("Fix the"), "the task is not in hc's arguments: {}", m.herdr("calls"));

    // The child acts as itself, and may start its own.
    let b = Some(sid.as_str());
    let v = m.json(env, b, &["agent", "spawn", "reviewer", "Review", "--name", "critic"]);
    assert_eq!(v["agent"]["parent_name"], "builder-1", "{v}");
    let critic = v["session"].as_str().unwrap().to_string();
    let (c, critic_term) = (Some(critic.as_str()), v["terminal"].as_str().unwrap().to_string());
    let _critic_beat = Beat::start(env, &m.token, &critic);
    m.refused(env, b, &["agent", "spawn", "reviewer", "Again", "--name", "critic"], "already called critic");
    let t = m.json(env, None, &["agent", "tree"]);
    let r = row(&t, "critic");
    assert_eq!(
        (r["parent_name"].as_str(), r["status"].as_str(), r["task"].as_str()),
        (Some("builder-1"), Some("working"), Some("Review")),
        "{r}"
    );
    let drawn = text(&m.cmd(env, &m.token, None, &["agent", "ls"]).output().unwrap());
    assert!(drawn.contains("lead ") && drawn.contains("\n└─ builder-1 ") && drawn.contains("\n   └─ critic "), "{drawn}");

    // Control goes down the tree only; messages go anywhere.
    m.refused(env, c, &["agent", "kill", "builder-1"], "not below");
    m.refused(env, b, &["agent", "read", "lead"], "not below");
    m.refused(env, b, &["agent", "interrupt", "builder-1"], "not itself");
    m.refused(env, b, &["agent", "mv", "critic", "--parent", "root"], "out from under itself");
    m.refused(env, None, &["agent", "kill", "nobody"], "no agent \"nobody\"");
    let read = m.json(env, lead, &["agent", "read", "crit"]);
    assert!(read[0]["result"]["text"].as_str().unwrap().contains(&format!("screen of {critic_term}")), "{read}");

    let v = m.json(env, c, &["agent", "send", "builder-1", "Looks fine </cb-message> really"]);
    assert_eq!(v["typed"], true, "{v}");
    let typed = m.typed(&term);
    assert!(typed.contains("from=\"critic\" relation=\"below you\"") && typed.contains("not typed by your user"), "{typed}");
    assert_eq!(typed.matches("</cb-message>").count(), 1, "{typed}");
    let once = |what: &str| {
        for _ in 0..2 {
            let o = m.cmd(env, &m.token, None, &["agent", "serve", "--once"]).output().unwrap();
            assert!(o.status.success(), "{}", text(&o));
        }
        assert_eq!(m.typed(&term).matches(what).count(), 1, "once only: {}", m.typed(&term));
    };
    once("Looks fine");
    assert!(m.json(env, b, &["msg", "inbox"]).as_array().unwrap().is_empty(), "typed messages leave the inbox");

    // hc fails after the text went in: the screen shows it did, so it is not typed again.
    fs::write(m.path("herdr/cut"), "").unwrap();
    let v = m.json(env, lead, &["agent", "send", "builder-1", "halfway"]);
    assert_eq!(v["typed"], false, "{v}");
    once("halfway");

    // While it asks a person something, or another program is in front, nothing is typed; then it is.
    fs::write(m.path("herdr").join(&term).join("status"), "blocked").unwrap();
    let v = m.json(env, lead, &["agent", "send", "builder-1", "later"]);
    assert!(v["typed"] == false && v["note"].as_str().unwrap().contains("person's answer"), "{v}");
    fs::write(m.path("herdr").join(&term).join("status"), "idle").unwrap();
    fs::write(m.path("herdr").join(&term).join("front"), "1").unwrap();
    m.json(env, lead, &["agent", "send", "builder-1", "even later"]);
    assert!(!m.typed(&term).contains("later"), "{}", m.typed(&term));
    fs::remove_file(m.path("herdr").join(&term).join("front")).unwrap();
    once("even later");
    assert!(m.typed(&term).find(">\nlater").unwrap() < m.typed(&term).find("even later").unwrap());

    // The service reports what herdr says; wait sees it.
    fs::write(m.path("herdr").join(&term).join("status"), "done").unwrap();
    m.cmd(env, &m.token, None, &["agent", "serve", "--once"]).output().unwrap();
    assert_eq!(m.json(env, lead, &["agent", "wait", "builder-1", "--timeout", "20s"])["waited"], "stopped");
    assert!(!m.cmd(env, &m.token, None, &["agent", "wait", "critic", "--timeout", "1s"]).output().unwrap().status.success());

    // An hc that looks in the wrong place is sent to the right one; a missing one is explained.
    fs::write(m.path("sock"), "").unwrap();
    fs::write(m.path("herdr/elsewhere"), m.path("sock").to_str().unwrap()).unwrap();
    m.json(env, lead, &["agent", "read", "critic"]);
    fs::remove_file(m.path("herdr/elsewhere")).unwrap();
    m.refused(env, lead, &["agent", "spawn", "builder", "x", "--set", "agents.herdr.bin=/nowhere/hc"], "herdr's `hc` was not found");
    let n = m.json(env, None, &["agent", "tree"]).as_array().unwrap().len();
    assert_eq!(n, 3, "a failed start leaves nothing behind");

    // Killing the middle one moves its child up.
    let o = m.json(env, lead, &["agent", "kill", "builder-1"]);
    assert_eq!(o[0]["action"], "local", "{o}");
    let t = m.json(env, None, &["agent", "tree"]);
    assert!(row(&t, "builder-1").is_null(), "{t}");
    assert_eq!(row(&t, "critic")["parent_name"], "lead", "{t}");
    assert_eq!(m.json(env, lead, &["agent", "kill", "critic"])[0]["result"]["note"], "stopped");
    beat
}

fn reparenting(env: &Env, m: &Machine, alex: &str, lead: Option<&str>) {
    let spawn = |name: &str, parent: &str| m.json(env, lead, &["agent", "spawn", "helper", "Help", "--name", name, "--parent", parent]);
    spawn("a", "lead");
    let _keep = Keep::serve(env, m);
    spawn("b", "a");
    m.refused(env, lead, &["agent", "mv", "a", "--parent", "b"], "circle");
    m.refused(env, lead, &["agent", "mv", "lead", "--parent", "a"], "not itself");
    let o = m.cmd(env, alex, Some("none"), &["agent", "mv", "lead", "--parent", "a"]).output().unwrap();
    assert!(text(&o).contains("stays at the top"), "{}", text(&o));
    assert_eq!(m.json(env, lead, &["agent", "mv", "b", "--parent", "lead"])["parent_name"], "lead");
    assert_eq!(m.json(env, lead, &["agent", "mv", "a", "--parent", "b"])["parent_name"], "b", "the other way round now");
    assert_eq!(m.json(env, lead, &["agent", "rename", "a", "scout"])["name"], "scout");
    m.refused(env, lead, &["agent", "rename", "scout", "b"], "already called b");
    m.refused(env, lead, &["agent", "rename", "scout", "Not Good"], "lowercase");
    m.refused(env, lead, &["agent", "rename", "scout", "lead"], "only a user's token");
    let o = m.json(env, lead, &["agent", "kill", "b", "--tree"]);
    let names: Vec<&str> = o.as_array().unwrap().iter().map(|t| t["name"].as_str().unwrap()).collect();
    assert_eq!(names, ["scout", "b"], "the deepest first");
}

/// A running `cb agent serve`, whose log is shown when a test fails.
struct Keep<'a>(#[allow(dead_code)] Server, &'a Machine);

impl<'a> Keep<'a> {
    fn serve(env: &Env, m: &'a Machine) -> Keep<'a> {
        let s = m.serve(env);
        wait_for("cb agent serve", 10, || m.log().contains(" at http"));
        Keep(s, m)
    }
}

impl Drop for Keep<'_> {
    fn drop(&mut self) {
        if std::thread::panicking() {
            eprintln!("---- cb agent serve on {}\n{}", self.1.node, self.1.log());
        }
    }
}

fn limits_hold(env: &Env, m: &Machine, lead: Option<&str>) {
    let _keep = Keep::serve(env, m);
    let spawn = |args: &[&str]| m.json(env, lead, &[&["agent", "spawn", "helper", "Help"], args].concat());
    spawn(&["--name", "l2"]);
    spawn(&["--name", "l3", "--parent", "l2"]);
    spawn(&["--name", "l4", "--parent", "l3"]);
    m.refused(env, lead, &["agent", "spawn", "helper", "Help", "--parent", "l4"], "agents.max_depth");
    spawn(&[]);
    spawn(&[]);
    m.refused(env, lead, &["agent", "spawn", "helper", "Help"], "agents.max_children");
    spawn(&["--parent", "l2"]);
    m.refused(env, lead, &["agent", "spawn", "helper", "Help", "--parent", "l3"], "agents.max_live");
    m.refused(env, lead, &["agent", "mv", "l2", "--parent", "helper-1"], "agents.max_depth");
    for a in ["l2", "helper-1", "helper-2"] {
        m.json(env, lead, &["agent", "kill", a, "--tree"]);
    }
    assert_eq!(m.json(env, None, &["agent", "tree"]).as_array().unwrap().len(), 1, "only the lead is left");
}

fn clearance(env: &Env, m: &Machine, alex: &str, sam: &str, lead: Option<&str>) {
    let _keep = Keep::serve(env, m);
    m.json(env, lead, &["agent", "spawn", "helper", "The secret plan", "--name", "quiet", "--sensitivity", "private"]);
    let tree = |t: &str| text(&m.cmd(env, t, None, &["agent", "tree"]).output().unwrap());
    assert!(tree(alex).contains("The secret plan") && !tree(sam).contains("secret"), "{}", tree(sam));
    assert!(tree(sam).contains("quiet") && tree(sam).contains("above your clearance"), "{}", tree(sam));
    let o = m.cmd(env, sam, Some("none"), &["agent", "read", "quiet"]).output().unwrap();
    assert!(!o.status.success() && text(&o).contains("above your clearance"), "{}", text(&o));
    let ev = m.cmd(env, alex, Some("none"), &["events", "--limit", "500"]).output().unwrap();
    assert!(!text(&ev).contains("secret plan"), "events never carry tasks");
    // Naming a session of another token does not make one that agent.
    let o = m.cmd(env, sam, lead, &["agent", "kill", "quiet"]).output().unwrap();
    assert!(!o.status.success(), "{}", text(&o));
    // A user controls everything.
    let o = m.cmd(env, alex, Some("none"), &["agent", "kill", "quiet"]).output().unwrap();
    assert!(o.status.success(), "{}", text(&o));
}

/// A runner's agent hangs under whoever queued its work.
fn runner_parent(env: &Env, m: &Machine, lead: Option<&str>) {
    let v = m.json(env, lead, &["agent", "spawn", "helper", "Help", "--name", "queuer"]);
    let q = v["session"].as_str().unwrap().to_string();
    m.json(env, None, &["roster", "add", "scribe", "--id", "scribe.claude.box1.r"]);
    m.json(env, Some(&q), &["work", "add", "Write it down", "--role", "scribe", "--id", "w-1"]);
    let (_, s) = http(env, &m.token, "/v1/sessions", json!({ "instance": "scribe.claude.box1.r", "kind": "runner", "status": "working" }));
    let sid = s["session"].as_str().unwrap();
    http(env, &m.token, "/v1/work/next", json!({ "session": sid }));
    let t = m.json(env, None, &["agent", "tree"]);
    let r = t.as_array().unwrap().iter().find(|r| r["id"] == "scribe.claude.box1.r").unwrap().clone();
    assert_eq!((r["parent_name"].as_str(), r["task"].as_str()), (Some("queuer"), Some("Write it down")), "{r}");
    // Killed, its work fails, so that no runner takes it up again.
    m.json(env, lead, &["agent", "kill", "scribe"]);
    assert_eq!(m.json(env, None, &["work", "show", "w-1"])["status"], "failed");
    m.json(env, lead, &["agent", "kill", "queuer"]);
}

fn other_machines(env: &Env, one: &Machine, two: &Machine, lead: Option<&str>) {
    let app = two.path("dev/app");
    let app = app.to_str().unwrap();
    let on2: &[&str] = &["agent", "spawn", "builder", "Build there", "--on", "box2"];
    one.refused(env, lead, on2, "cb agent serve is not running on box2");

    // Off until that machine allows it; and what the shared config says does not count.
    fs::write(two.path("dev/base/config.yaml"), "version: 1\nagents: { accept: [box1], accept_folders: [/] }\n").unwrap();
    let keep = Keep::serve(env, two);
    wait_for("box2 to check in", 10, || !text(&one.cmd(env, &one.token, lead, on2).output().unwrap()).contains("not running"));
    one.refused(env, lead, on2, "no account on box2 accepts agents from node:box1");
    two.configure(&format!("  accept: [box1]\n  accept_folders: [{}/dev]\n", two.path("").to_str().unwrap().trim_end_matches('/')));
    wait_for("the new settings", 10, || {
        !text(&one.cmd(env, &one.token, lead, &[on2, &["--cwd", "/nowhere"]].concat()).output().unwrap()).contains("no account")
    });
    let out = two.path("other");
    one.refused(env, lead, &[on2, &["--cwd", out.to_str().unwrap()]].concat(), "agents.accept_folders");
    one.refused(env, lead, &[on2, &["--cwd", app, "--runtime", "codex"]].concat(), "agents.accept_runtimes");
    one.refused(env, lead, &[on2, &["--cwd", app, "--sensitivity", "private"]].concat(), "cleared up to personal");
    assert!(!two.path("herdr/t1").exists(), "nothing was started");

    let v = one.json(env, lead, &[on2, &["--cwd", app, "--name", "far"]].concat());
    let term = v["terminal"].as_str().unwrap().to_string();
    wait_for("the far runtime", 10, || two.herdr("far.args").contains("--last"));
    assert!(two.herdr("far.args").contains("Given by the agent lead") && !one.path("herdr").join("far.args").exists());
    let r = row(&one.json(env, None, &["agent", "tree"]), "far");
    assert_eq!((r["node"].as_str(), r["parent_name"].as_str()), (Some("box2"), Some("lead")), "{r}");

    one.json(env, lead, &["agent", "send", "far", "over", "there"]);
    wait_for("the message to be typed", 15, || two.typed(&term).contains("over there"));
    std::thread::sleep(Duration::from_millis(2500));
    assert_eq!(two.typed(&term).matches("over there").count(), 1);
    let read = one.json(env, lead, &["agent", "read", "far"]);
    assert!(read[0]["result"]["text"].as_str().unwrap().contains("over there"), "{read}");
    assert_eq!(one.json(env, lead, &["agent", "interrupt", "far"])[0]["result"]["outcome"], "interrupted");

    // The far agent answers, but controls nothing up here; nor may another machine's token claim requests.
    let sid = v["agent"]["id"].as_str().map(|_| r["session"].as_str().unwrap().to_string()).unwrap();
    two.refused(env, Some(&sid), &["agent", "kill", "lead"], "not below");
    assert_eq!(two.json(env, Some(&sid), &["agent", "send", "lead", "done"])["name"], "lead");
    let inbox = one.json(env, lead, &["msg", "inbox"]);
    assert!(inbox.to_string().contains("\"body\":\"done\""), "{inbox}");
    assert_eq!(http(env, &two.token, "/v1/agents/host", json!({ "node": "box1", "os_user": "x" })).0, 403);

    // Taking it back works at once, for what already runs too.
    two.configure("");
    wait_for("the machine to close", 10, || {
        text(&one.cmd(env, &one.token, lead, &["agent", "read", "far"]).output().unwrap()).contains("does not accept requests")
    });
    two.configure("  accept: [box1]\n");
    wait_for("the machine to open", 10, || one.cmd(env, &one.token, lead, &["agent", "kill", "far"]).output().unwrap().status.success());
    wait_for("the far agent to end", 10, || {
        !Command::new("kill").args(["-0", two.herdr(&format!("{term}/pid")).trim()]).stderr(Stdio::null()).status().unwrap().success()
    });
    assert!(row(&one.json(env, None, &["agent", "tree"]), "far").is_null());
    drop(keep);
}

struct Claude {
    child: Child,
    out: BufReader<std::process::ChildStdout>,
}

impl Claude {
    fn start(env: &Env, m: &Machine, dir: &str) -> Claude {
        let hook = format!("'{}' --base '{}' agent hook --managed", env!("CARGO_BIN_EXE_cb"), m.path("dev/base").display());
        // A person's shell: no CB_SESSION, and the hub's address in the settings.
        let mut c = Command::new(m.path("claude"));
        c.arg(hook)
            .current_dir(m.path(dir))
            .env("HOME", m.path("home"))
            .env("XDG_STATE_HOME", m.path("state"))
            .env("XDG_CONFIG_HOME", m.path("xdg"))
            .env("CB_HUB_TOKEN", &m.token)
            .env("CLOUDBASE_HUB__URL", &env.url)
            .env_remove("CB_SESSION")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped());
        without_agent_env(&mut c);
        let mut child = c.spawn().unwrap();
        let out = BufReader::new(child.stdout.take().unwrap());
        Claude { child, out }
    }

    /// Sends one event; what the hook printed. It must succeed, and quickly.
    fn event(&mut self, m: &Machine, dir: &str, event: &str, more: Value) -> String {
        let mut v = json!({ "session_id": "x", "cwd": m.path(dir), "hook_event_name": event });
        v.as_object_mut().unwrap().extend(more.as_object().unwrap().clone());
        let start = Instant::now();
        writeln!(self.child.stdin.as_mut().unwrap(), "{v}").unwrap();
        let mut said = String::new();
        loop {
            let mut l = String::new();
            assert!(self.out.read_line(&mut l).unwrap() > 0, "the fake claude ended");
            if let Some(code) = l.strip_prefix("exit ") {
                assert_eq!(code.trim(), "0", "a hook never fails");
                break;
            }
            said.push_str(&l);
        }
        assert!(start.elapsed() < Duration::from_secs(6), "a hook never takes long");
        said
    }
}

impl Drop for Claude {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

fn hooks_join_and_leave(env: &Env, m: &Machine) {
    let none = json!({});
    let status = |name: &str| row(&m.json(env, None, &["agent", "tree"]), name)["status"].clone();
    let keep = Keep::serve(env, m);
    let mut a = Claude::start(env, m, "dev/app");
    let said = a.event(m, "dev/app", "SessionStart", json!({ "source": "startup" }));
    assert!(said.contains("roster as app ") && said.lines().count() == 1, "{said}");
    let r = row(&m.json(env, None, &["agent", "tree"]), "app");
    assert_eq!((r["parent_name"].as_str(), r["role"].as_str(), r["kind"].as_str()), (Some("lead"), Some("session"), Some("hook")), "{r}");
    let said = a.event(m, "dev/app", "UserPromptSubmit", json!({ "prompt": "my private words" }));
    assert!(said.is_empty(), "{said}");
    assert_eq!(status("app"), "working");
    a.event(m, "dev/app", "Notification", json!({ "notification_type": "permission_prompt" }));
    assert_eq!(status("app"), "blocked");
    a.event(m, "dev/app", "PostToolUse", none.clone());
    a.event(m, "dev/app", "Stop", json!({ "agent_id": "sub" }));
    assert_eq!(status("app"), "working", "a subagent's end is not the session's");
    a.event(m, "dev/app", "Stop", none.clone());
    // A second session in the folder gets its own name; one outside the repos root gets none.
    let mut b = Claude::start(env, m, "dev/app");
    b.event(m, "dev/app", "SessionStart", json!({ "source": "startup" }));
    assert_eq!(status("app-1"), "idle");
    let mut c = Claude::start(env, m, "other");
    assert!(c.event(m, "other", "SessionStart", json!({ "source": "startup" })).is_empty());

    // Idle for longer than the lease: still there, because the service sees its process.
    std::thread::sleep(Duration::from_secs(5));
    assert_eq!(status("app"), "idle", "{}", m.log());
    a.event(m, "dev/app", "SessionEnd", json!({ "reason": "clear" }));
    a.event(m, "dev/app", "SessionStart", json!({ "source": "clear" }));
    assert_eq!(status("app"), "idle", "/clear keeps the place");
    a.event(m, "dev/app", "SessionEnd", json!({ "reason": "prompt_input_exit" }));
    assert_eq!(status("app"), Value::Null);
    // One that dies without a word goes too.
    drop(b);
    wait_for("the dead session to go", 10, || status("app-1").is_null());
    drop(keep);

    // Without the service it lapses, and comes back as itself when it works again.
    a.event(m, "dev/app", "SessionStart", json!({ "source": "startup" }));
    let before = row(&m.json(env, None, &["agent", "tree"]), "app")["id"].clone();
    std::thread::sleep(Duration::from_secs(4));
    assert_eq!(status("app"), Value::Null);
    // Meanwhile nobody else gets its slot, a runner included.
    assert!(!m.json(env, None, &["roster"]).to_string().contains(before.as_str().unwrap()));
    let o = env.cmd(&m.path("other"), &m.token, &["join", "--role", "session"]).output().unwrap();
    assert!(!o.status.success() && text(&o).contains("no free session slot"), "{}", text(&o));
    a.event(m, "dev/app", "UserPromptSubmit", none.clone());
    assert_eq!(row(&m.json(env, None, &["agent", "tree"]), "app")["id"], before);
    a.event(m, "dev/app", "SessionEnd", json!({ "reason": "other" }));

    // With the hub away the session is not held up; the service puts it on the roster later.
    let away = Env { db: String::new(), url: "http://127.0.0.1:9".into(), cfg_home: PathBuf::new(), sets: vec![] };
    let mut d = Claude::start(&away, m, "dev/app");
    assert!(d.event(m, "dev/app", "SessionStart", json!({ "source": "startup" })).is_empty());
    let live = m.path("state/cloudbase/agents/live");
    let file =
        fs::read_dir(&live).unwrap().map(|f| f.unwrap().path()).find(|f| fs::read_to_string(f).unwrap().contains("127.0.0.1:9")).unwrap();
    let mut rec: Value = serde_json::from_str(&fs::read_to_string(&file).unwrap()).unwrap();
    rec["hub"] = json!(env.url);
    rec["started"] = json!(0);
    fs::write(&file, rec.to_string()).unwrap();
    let _keep = Keep::serve(env, m);
    wait_for("the service to join it", 10, || status("app") == "idle");
}
