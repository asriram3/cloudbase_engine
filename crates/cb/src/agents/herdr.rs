//! herdr's command-line program, `hc`: starting, reading, typing into and stopping terminals.
//!
//! `hc` finds its core through a socket whose place depends on XDG_RUNTIME_DIR, so a service or a
//! login shell may look in another place than the core listens. In order: `agents.herdr.socket`,
//! HC_SOCKET, HC_TERMINAL_SOCKET (set inside every herdr terminal), `hc`'s own choice; and when `hc`
//! says "the core listens at <path>", that path, if it is this account's own.

use crate::config::Config;
use anyhow::{bail, Result};
use serde_json::Value;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::Mutex;
use std::time::Duration;

pub const MISSING: &str =
    "herdr's `hc` was not found on this machine. Install herdr (its `hc` program), or set agents.herdr.bin to where it is; \
                           `cb agent` needs it to start, read and type into agents here (the tree and messages work without it)";

#[derive(Debug)]
pub struct HcError {
    /// hc's own word for it: not_found, finished, blocked, name_taken, unavailable, ...
    pub kind: String,
    pub message: String,
}

impl std::fmt::Display for HcError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "hc: {} ({})", self.message, self.kind)
    }
}

impl std::error::Error for HcError {}

pub fn kind_of(e: &anyhow::Error) -> &str {
    e.downcast_ref::<HcError>().map(|h| h.kind.as_str()).unwrap_or("")
}

/// One live terminal, as `hc get` tells it.
#[derive(Debug, Clone, Default)]
pub struct Terminal {
    pub address: String,
    pub live: bool,
    /// The program's own word: working, idle, done, blocked, error; none when it never said.
    pub status: Option<String>,
    pub pid: Option<i32>,
    /// The process group in the foreground now.
    pub foreground: Option<i32>,
}

impl Terminal {
    fn read(v: &Value) -> Terminal {
        let status = match v.get("status") {
            Some(Value::String(s)) => Some(s.clone()),
            Some(o) => o.get("state").and_then(Value::as_str).map(str::to_string),
            None => None,
        };
        let int = |v: Option<&Value>| v.and_then(Value::as_i64).map(|p| p as i32);
        Terminal {
            address: v.get("address").and_then(Value::as_str).unwrap_or_default().to_string(),
            live: v.get("state").and_then(Value::as_str) == Some("live"),
            status,
            pid: int(v.get("pid")),
            foreground: int(v.pointer("/foreground/pid")),
        }
    }
}

pub struct Hc {
    program: PathBuf,
    socket: Mutex<Option<PathBuf>>,
}

/// Where `hc` is: the setting, then PATH, then ~/.local/bin, which a service's PATH often lacks.
pub fn find_program(cfg: &Config) -> Option<PathBuf> {
    let name = cfg.get_str("agents.herdr.bin").unwrap_or_else(|| "hc".into());
    crate::runner::runtime::find_program(&name).or_else(|| {
        let home = PathBuf::from(std::env::var_os("HOME")?);
        crate::runner::runtime::find_program(&home.join(".local/bin").join(&name).to_string_lossy())
    })
}

fn env_path(name: &str) -> Option<PathBuf> {
    std::env::var_os(name).filter(|v| !v.is_empty()).map(PathBuf::from)
}

/// The path in "the core listens at <path>, but this shell looks at ...".
fn listens_at(message: &str) -> Option<PathBuf> {
    let rest = message.split("listens at ").nth(1)?;
    let path = rest.split(", but").next()?.trim();
    path.starts_with('/').then(|| PathBuf::from(path))
}

#[cfg(unix)]
fn ours(p: &Path) -> bool {
    use std::os::unix::fs::MetadataExt;
    std::fs::metadata(p).is_ok_and(|m| m.uid() == unsafe { libc::getuid() })
}

#[cfg(not(unix))]
fn ours(_p: &Path) -> bool {
    false
}

impl Hc {
    pub fn new(cfg: &Config) -> Result<Hc> {
        let Some(program) = find_program(cfg) else { bail!("{MISSING}") };
        let socket = cfg.path("agents.herdr.socket").or_else(|| env_path("HC_SOCKET")).or_else(|| env_path("HC_TERMINAL_SOCKET"));
        Ok(Hc { program, socket: Mutex::new(socket) })
    }

    pub fn program(&self) -> &Path {
        &self.program
    }

    /// The socket in use, when it is not hc's own choice.
    pub fn socket(&self) -> Option<PathBuf> {
        self.socket.lock().unwrap().clone()
    }

    fn once(&self, args: &[&str], as_caller: bool, timeout: Duration) -> Result<String> {
        let mut c = Command::new(&self.program);
        c.args(args).stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::piped());
        if let Some(s) = self.socket() {
            c.env("HC_SOCKET", s);
        }
        if !as_caller {
            // Not on behalf of the terminal this runs in: cb says itself who a message is from.
            c.env_remove("HC_TERMINAL_ID").env_remove("HC_SCOPE");
        }
        let mut child =
            c.spawn().map_err(|e| HcError { kind: "missing".into(), message: format!("cannot run {}: {e}", self.program.display()) })?;
        // Read both pipes on threads, so neither can fill up and stall it.
        let drain = |r: Option<Box<dyn std::io::Read + Send>>| {
            std::thread::spawn(move || {
                let mut b = Vec::new();
                if let Some(mut r) = r {
                    let _ = std::io::Read::read_to_end(&mut r, &mut b);
                }
                String::from_utf8_lossy(&b).into_owned()
            })
        };
        let out = drain(child.stdout.take().map(|p| Box::new(p) as Box<dyn std::io::Read + Send>));
        let err = drain(child.stderr.take().map(|p| Box::new(p) as Box<dyn std::io::Read + Send>));
        let until = std::time::Instant::now() + timeout;
        let status = loop {
            if let Some(s) = child.try_wait()? {
                break s;
            }
            if std::time::Instant::now() >= until {
                let _ = child.kill();
                let _ = child.wait();
                return Err(HcError { kind: "timeout".into(), message: format!("no answer in {}s", timeout.as_secs()) }.into());
            }
            std::thread::sleep(Duration::from_millis(10));
        };
        let (out, err) = (out.join().unwrap_or_default(), err.join().unwrap_or_default());
        if status.success() {
            return Ok(out);
        }
        // Errors are {"error": {kind, message, hint}} on stderr (or, for some, stdout).
        let parsed = [&err, &out].into_iter().find_map(|t| {
            let v: Value = serde_json::from_str(t.trim()).ok()?;
            let e = v.get("error")?;
            let s = |k: &str| e.get(k).and_then(Value::as_str).unwrap_or_default().to_string();
            Some(HcError { kind: s("kind"), message: s("message") })
        });
        Err(parsed
            .unwrap_or_else(|| HcError {
                kind: format!("exit {}", status.code().unwrap_or(-1)),
                message: err.trim().lines().last().unwrap_or("it failed without saying why").to_string(),
            })
            .into())
    }

    fn call(&self, args: &[&str], as_caller: bool, timeout: Duration) -> Result<String> {
        match self.once(args, as_caller, timeout) {
            Err(e) if kind_of(&e) == "unavailable" => {
                let said = e.downcast_ref::<HcError>().and_then(|h| listens_at(&h.message)).filter(|p| ours(p));
                match said {
                    Some(p) if self.socket().as_ref() != Some(&p) => {
                        *self.socket.lock().unwrap() = Some(p);
                        self.once(args, as_caller, timeout)
                    }
                    _ => Err(e),
                }
            }
            r => r,
        }
    }

    fn json(&self, args: &[&str], as_caller: bool, timeout: Duration) -> Result<Value> {
        let t = self.call(args, as_caller, timeout)?;
        serde_json::from_str(t.trim()).map_err(|e| {
            HcError { kind: "unreadable".into(), message: format!("`hc {}` did not answer in JSON: {e}", args.first().unwrap_or(&"")) }
                .into()
        })
    }

    /// Whether the core runs and can be reached. Asks only for its status, which starts nothing.
    pub fn reachable(&self) -> Result<Value> {
        self.json(&["server", "status", "--json"], false, Duration::from_secs(10))
    }

    /// Every live terminal of this account.
    pub fn list(&self) -> Result<Vec<Terminal>> {
        let v = self.json(&["ls", "--json"], false, Duration::from_secs(15))?;
        let rows = v.get("terminals").and_then(Value::as_array).or_else(|| v.as_array()).cloned().unwrap_or_default();
        // machine/t7 is another machine's terminal: not this account's to report.
        Ok(rows.iter().map(Terminal::read).filter(|t| t.live && !t.address.contains('/')).collect())
    }

    pub fn get(&self, t: &str) -> Result<Terminal> {
        Ok(Terminal::read(&self.json(&["get", t, "--json"], false, Duration::from_secs(15))?))
    }

    /// Starts a program in a new terminal that outlives whoever started it.
    pub fn run(&self, name: &str, cwd: &Path, argv: &[String]) -> Result<Terminal> {
        let cwd = cwd.to_string_lossy();
        let start = |name: Option<&str>| {
            let mut a = vec!["run", "--json", "--bg", "--outlive-parent", "--no-notify", "--cwd", &cwd];
            if let Some(n) = name {
                a.extend(["--name", n]);
            }
            a.push("--");
            a.extend(argv.iter().map(String::as_str));
            self.json(&a, true, Duration::from_secs(60))
        };
        let v = match start(Some(name)) {
            // A terminal that is not one of ours has the name; the address is what counts.
            Err(e) if kind_of(&e) == "name_taken" => start(None),
            r => r,
        }?;
        let t = Terminal::read(&v);
        if t.address.is_empty() {
            bail!("hc started the agent but did not say in which terminal");
        }
        // hc run does not say which process it started; hc get does.
        if t.pid.is_none() {
            if let Ok(seen) = self.get(&t.address) {
                return Ok(seen);
            }
        }
        Ok(t)
    }

    /// Pastes text and presses Enter. hc waits up to a minute for a person's unfinished draft.
    pub fn send(&self, t: &str, text: &str) -> Result<()> {
        self.call(&["send", "--json", t, text], false, Duration::from_secs(150)).map(|_| ())
    }

    pub fn screen(&self, t: &str, lines: u32) -> Result<String> {
        self.call(&["read", "--lines", &lines.to_string(), t], false, Duration::from_secs(60))
    }

    pub fn interrupt(&self, t: &str) -> Result<String> {
        let v = self.json(&["interrupt", "--json", t], false, Duration::from_secs(30))?;
        Ok(v.get("outcome").and_then(Value::as_str).unwrap_or("unknown").to_string())
    }

    /// Ends a terminal's program; one that is already gone counts as ended.
    pub fn kill(&self, t: &str) -> Result<()> {
        match self.call(&["kill", "--json", t], false, Duration::from_secs(60)) {
            Err(e) if matches!(kind_of(&e), "not_found" | "finished") => Ok(()),
            r => r.map(|_| ()),
        }
    }
}

/// herdr's word as the roster's: `done` is an agent waiting for its next task.
pub fn status_word(s: Option<&str>) -> &'static str {
    match s {
        Some("working") => "working",
        Some("idle" | "done") => "idle",
        Some("blocked") => "blocked",
        Some("error") => "error",
        _ => "unknown",
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_what_hc_says() {
        let m = "the core listens at /home/u/.local/state/herdr-core/default/default.sock, but this shell looks at /run/user/1/x.sock";
        assert_eq!(listens_at(m).unwrap(), PathBuf::from("/home/u/.local/state/herdr-core/default/default.sock"));
        assert!(listens_at("no core is running").is_none());
        let ls: Value = serde_json::json!({ "address": "t1", "state": "live", "status": "done", "turn": 3 });
        let get: Value =
            serde_json::json!({ "address": "t1", "state": "live", "status": { "state": "working" }, "pid": 5, "foreground": { "pid": 6 } });
        assert_eq!(status_word(Terminal::read(&ls).status.as_deref()), "idle");
        let t = Terminal::read(&get);
        assert_eq!((status_word(t.status.as_deref()), t.pid, t.foreground), ("working", Some(5), Some(6)));
        assert_eq!(status_word(None), "unknown");
    }
}
