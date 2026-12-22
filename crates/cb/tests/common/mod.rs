//! What the hub tests share: a throwaway Postgres cluster and the real binary, kept away from the
//! home of whoever runs them.
#![allow(dead_code)]

use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Output};
use std::time::{Duration, Instant};

pub fn pg_bin() -> Option<PathBuf> {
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

pub struct Pg {
    pub bin: PathBuf,
    data: PathBuf,
    pub url: String,
    _dir: tempfile::TempDir,
}

impl Pg {
    pub fn start() -> Option<Pg> {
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

pub struct Server(pub Child);

impl Drop for Server {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

pub fn text(o: &Output) -> String {
    format!("{}{}", String::from_utf8_lossy(&o.stdout), String::from_utf8_lossy(&o.stderr))
}

pub struct Env {
    pub db: String,
    pub url: String,
    /// An empty XDG_CONFIG_HOME, so a pointer file on the test machine never leaks in.
    pub cfg_home: PathBuf,
    /// More settings for every command, as `--set` takes them.
    pub sets: Vec<String>,
}

impl Env {
    pub fn cmd(&self, dir: &Path, token: &str, args: &[&str]) -> Command {
        let mut c = Command::new(env!("CARGO_BIN_EXE_cb"));
        c.args(args)
            .args(["--set", &format!("hub.database={}", self.db), "--set", &format!("hub.url={}", self.url), "--set", "work.lease=3s"])
            .current_dir(dir)
            .env_remove("CLOUDBASE_DIR")
            .env_remove("CB_SESSION")
            // The home, state and herdr of whoever runs the tests stay out of it.
            .env("HOME", self.cfg_home.join("home"))
            .env("XDG_CONFIG_HOME", &self.cfg_home)
            .env("XDG_STATE_HOME", self.cfg_home.join("state"))
            .env("CB_SYNC_NO_SCHEDULER", "1")
            .env("CB_HUB_TOKEN", token);
        for s in &self.sets {
            c.args(["--set", s]);
        }
        without_agent_env(&mut c);
        c
    }

    pub fn ok(&self, dir: &Path, token: &str, args: &[&str]) -> String {
        let o = self.cmd(dir, token, args).output().unwrap();
        assert!(o.status.success(), "cb {args:?} failed: {}", text(&o));
        text(&o)
    }

    pub fn fails(&self, dir: &Path, token: &str, args: &[&str]) -> String {
        let o = self.cmd(dir, token, args).output().unwrap();
        assert!(!o.status.success(), "cb {args:?} should fail: {}", text(&o));
        text(&o)
    }
}

pub fn free_port() -> u16 {
    std::net::TcpListener::bind("127.0.0.1:0").unwrap().local_addr().unwrap().port()
}

pub fn wait_for(what: &str, secs: u64, mut f: impl FnMut() -> bool) {
    let start = Instant::now();
    while !f() {
        assert!(start.elapsed() < Duration::from_secs(secs), "timed out waiting for {what}");
        std::thread::sleep(Duration::from_millis(200));
    }
}

/// Drops what a herdr terminal or a Claude Code session around the tests would add.
pub fn without_agent_env(c: &mut Command) {
    for (k, _) in std::env::vars() {
        if k.starts_with("HC_") || k.starts_with("CLAUDE") || k == "CB_AGENT" || k == "CB_WORK" {
            c.env_remove(k);
        }
    }
}
