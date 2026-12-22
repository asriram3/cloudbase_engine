//! `cb agent ...`: arguments and printing. What the commands do is in `ops`.

use super::ops::{Ctx, Spawn};
use crate::config::Config;
use crate::hub::client::{self, Client};
use anyhow::{bail, Result};
use clap::Subcommand;
use serde_json::{json, Value};
use std::path::PathBuf;
use std::time::Duration;

#[derive(Subcommand)]
pub enum AgentCmd {
    /// Every live agent on every machine, as a tree: role, runtime, node, status and task.
    #[command(visible_alias = "ls")]
    Tree {
        /// Free roster slots too.
        #[arg(long, short)]
        all: bool,
    },
    /// Start an agent in a herdr terminal, here or on another machine, and give it a task.
    Spawn {
        /// Its role, e.g. builder; agents/<role>/AGENT.md is part of its first message when it exists.
        role: String,
        /// What it should do.
        task: String,
        /// Its name in the tree; otherwise the role and a number.
        #[arg(long)]
        name: Option<String>,
        /// The folder it works in; default: this one (on another machine: the first one allowed there).
        #[arg(long)]
        cwd: Option<String>,
        /// claude-code, codex or another from agents.runtimes; default: the role's, else agents.runtime.
        #[arg(long)]
        runtime: Option<String>,
        /// The agent it reports to; default: the agent that runs this command, else the root.
        #[arg(long)]
        parent: Option<String>,
        /// Another machine, as <node> or <node>/<account>, if it allows that (agents.accept there).
        #[arg(long, value_name = "NODE")]
        on: Option<String>,
        /// Who may see the task: open, personal (default) or private.
        #[arg(long)]
        sensitivity: Option<String>,
    },
    /// Write to an agent; typed into its terminal when it runs in herdr.
    Send {
        agent: String,
        #[arg(required = true)]
        text: Vec<String>,
        /// open, personal (default) or private.
        #[arg(long)]
        sensitivity: Option<String>,
    },
    /// Show what is on an agent's screen.
    Read {
        agent: String,
        /// Lines of history above the screen, too.
        #[arg(long, default_value_t = 0)]
        lines: u32,
    },
    /// Wait until an agent stops working: idle, blocked, failed or gone.
    Wait {
        agent: String,
        /// Wait until it is gone instead.
        #[arg(long)]
        gone: bool,
        /// Give up after this long, with exit code 1.
        #[arg(long, default_value = "30m")]
        timeout: String,
    },
    /// Interrupt an agent's current turn, as Escape does.
    Interrupt { agent: String },
    /// One agent: its place, session, terminal, folder, status and task.
    Show { agent: String },
    /// Stop an agent. What is below it moves up to its parent, or goes too with --tree.
    Kill {
        agent: String,
        #[arg(long)]
        tree: bool,
    },
    /// Put an agent under another one.
    Mv {
        agent: String,
        /// The new parent; `root` for the top.
        #[arg(long)]
        parent: String,
    },
    /// Give an agent another name.
    Rename { agent: String, name: String },
    /// Say what this session is working on, for the tree. Empty text clears it.
    Task {
        text: Vec<String>,
        #[arg(long)]
        sensitivity: Option<String>,
    },
    /// Link this account's agents to the hub: status, leases, messages, requests. Runs until stopped.
    Serve {
        /// One round, then exit.
        #[arg(long)]
        once: bool,
    },
    /// What Claude Code's hooks run; `cb setup` installs them.
    #[command(hide = true)]
    Hook {
        #[arg(long)]
        managed: bool,
    },
    /// Becomes the runtime, inside the new terminal.
    #[command(hide = true)]
    Exec { file: PathBuf },
}

fn s<'a>(v: &'a Value, k: &str) -> &'a str {
    v.get(k).and_then(Value::as_str).unwrap_or("")
}

fn label(v: &Value) -> &str {
    if s(v, "name").is_empty() {
        s(v, "id")
    } else {
        s(v, "name")
    }
}

/// The first line, without control characters, cut to fit.
fn brief(text: &str, max: usize) -> String {
    let line: String = text.trim().lines().next().unwrap_or("").chars().filter(|c| !c.is_control()).collect();
    if line.chars().count() <= max {
        return line;
    }
    line.chars().take(max - 1).collect::<String>() + "…"
}

fn task_of(v: &Value, max: usize) -> String {
    if v["task_hidden"] == true {
        return "(a task above your clearance)".into();
    }
    brief(s(v, "task"), max)
}

/// The rows as lines of a tree, roots first.
pub fn draw(rows: &[Value]) -> Vec<String> {
    let known: Vec<&str> = rows.iter().map(|r| s(r, "id")).collect();
    let parent = |r: &Value| Some(s(r, "parent").to_string()).filter(|p| known.contains(&p.as_str())).unwrap_or_default();
    fn walk(rows: &[Value], parent_of: &dyn Fn(&Value) -> String, above: &str, lead: &str, out: &mut Vec<(String, usize)>) {
        let kids: Vec<usize> = (0..rows.len()).filter(|i| parent_of(&rows[*i]) == above).collect();
        for (n, i) in kids.iter().enumerate() {
            let last = n + 1 == kids.len();
            let (mark, next) = match (above.is_empty(), last) {
                (true, _) => ("", ""),
                (false, true) => ("└─ ", "   "),
                (false, false) => ("├─ ", "│  "),
            };
            out.push((format!("{lead}{mark}{}", label(&rows[*i])), *i));
            if out.len() <= rows.len() {
                walk(rows, parent_of, s(&rows[*i], "id"), &format!("{lead}{next}"), out);
            }
        }
    }
    let mut lines = Vec::new();
    walk(rows, &parent, "", "", &mut lines);
    let width = |f: &dyn Fn(&(String, usize)) -> usize| lines.iter().map(f).max().unwrap_or(0);
    let what = |i: usize| format!("{} · {} · {}", s(&rows[i], "role"), s(&rows[i], "runtime"), s(&rows[i], "node"));
    let (a, b) = (width(&|l| l.0.chars().count()), width(&|l| what(l.1).chars().count()));
    lines
        .iter()
        .map(|(name, i)| {
            format!("{name:<a$}  {:<b$}  {:<8} {}", what(*i), s(&rows[*i], "status"), task_of(&rows[*i], 70)).trim_end().to_string()
        })
        .collect()
}

fn show(v: &Value) {
    println!("{} ({})", label(v), s(v, "id"));
    for k in ["role", "runtime", "node", "os_user", "status", "session", "kind", "owner", "terminal", "cwd", "spawned_by"] {
        if !s(v, k).is_empty() {
            println!("  {k:<11} {}", s(v, k));
        }
    }
    for (k, name) in [("above", "above it"), ("children", "below it")] {
        let l: Vec<&str> = v[k].as_array().into_iter().flatten().filter_map(Value::as_str).collect();
        if !l.is_empty() {
            println!("  {name:<11} {}", l.join(", "));
        }
    }
    if v["unread"].as_i64().unwrap_or(0) > 0 {
        println!("  {:<11} {} waiting", "messages", v["unread"]);
    }
    let task = if v["task_hidden"] == true { task_of(v, 80) } else { s(v, "task").to_string() };
    if !task.is_empty() {
        println!("  {:<11} {}", "task", task.trim().replace('\n', "\n              "));
    }
}

/// Runs a command. False means it did not work out (exit code 1), which was printed.
pub fn run(cfg: &Config, cmd: AgentCmd, json_out: bool) -> Result<bool> {
    let c = Client::from_config(cfg)?;
    let ctx = Ctx::new(cfg, &c, client::current_session(cfg), true);
    let print = |v: &Value| -> Result<()> {
        println!("{}", serde_json::to_string_pretty(v)?);
        Ok(())
    };
    match cmd {
        AgentCmd::Tree { all } => {
            let v = ctx.list(all)?;
            if json_out {
                print(&v)?;
                return Ok(true);
            }
            let rows = v.as_array().cloned().unwrap_or_default();
            if rows.is_empty() {
                println!("No live agents. `cb agent spawn <role> \"<task>\"` starts one; `cb help agents` explains the tree.");
            }
            draw(&rows).iter().for_each(|l| println!("{l}"));
        }
        AgentCmd::Spawn { role, task, name, cwd, runtime, parent, on, sensitivity } => {
            let v = ctx.spawn(Spawn { role, task, name, cwd, runtime, parent, on, sensitivity })?;
            if json_out {
                print(&v)?;
                return Ok(true);
            }
            let a = &v["agent"];
            let under = if s(a, "parent_name").is_empty() { String::new() } else { format!(", under {}", s(a, "parent_name")) };
            println!("Started {} ({}) in terminal {} on {}{under}.", s(a, "name"), s(a, "id"), s(&v, "terminal"), s(&v, "node"));
            println!("cb agent send {0} \"...\" writes to it; cb agent wait {0} waits for it.", s(a, "name"));
        }
        AgentCmd::Send { agent, text, sensitivity } => {
            let v = ctx.send(&agent, &text.join(" "), sensitivity.as_deref())?;
            if json_out {
                print(&v)?;
            } else if v["typed"] == true {
                println!("Sent message {} to {}, and typed it into its terminal.", v["message"], s(&v, "name"));
            } else {
                println!("Sent message {} to {}: {}.", v["message"], s(&v, "name"), s(&v, "note"));
            }
        }
        AgentCmd::Show { agent } => {
            let v = ctx.show(&agent)?;
            if json_out {
                print(&v)?;
            } else {
                show(&v);
            }
        }
        AgentCmd::Read { agent, lines } => return controlled(&ctx, &agent, "read", false, lines, json_out),
        AgentCmd::Interrupt { agent } => return controlled(&ctx, &agent, "interrupt", false, 0, json_out),
        AgentCmd::Kill { agent, tree } => return controlled(&ctx, &agent, "kill", tree, 0, json_out),
        AgentCmd::Wait { agent, gone, timeout } => {
            let t = crate::hub::parse_duration(&timeout)?.to_std().unwrap_or(Duration::ZERO);
            let v = ctx.wait(&agent, gone, t)?;
            let timed_out = s(&v, "waited") == "timeout";
            if json_out {
                print(&v)?;
            } else {
                println!("{} is {}{}.", label(&v), s(&v, "status"), if timed_out { format!(" after {timeout}") } else { String::new() });
            }
            return Ok(!timed_out);
        }
        AgentCmd::Mv { agent, parent } => {
            let v = ctx.change(&agent, json!({ "parent": parent }))?;
            if json_out {
                print(&v)?;
            } else if s(&v, "parent_name").is_empty() {
                println!("{} is at the top.", label(&v));
            } else {
                println!("{} is under {}.", label(&v), s(&v, "parent_name"));
            }
        }
        AgentCmd::Rename { agent, name } => {
            let v = ctx.change(&agent, json!({ "name": name }))?;
            if json_out {
                print(&v)?;
            } else {
                println!("{} is called {}.", s(&v, "id"), s(&v, "name"));
            }
        }
        AgentCmd::Task { text, sensitivity } => {
            let me = ctx.me()?;
            let v = ctx.change(s(&me, "id"), json!({ "task": text.join(" "), "sensitivity": sensitivity }))?;
            if json_out {
                print(&v)?;
            } else {
                println!("{}: {}", label(&v), if s(&v, "task").is_empty() { "no task" } else { s(&v, "task") });
            }
        }
        AgentCmd::Serve { .. } | AgentCmd::Hook { .. } | AgentCmd::Exec { .. } => bail!("not run here"),
    }
    Ok(true)
}

fn controlled(ctx: &Ctx, agent: &str, action: &str, tree: bool, lines: u32, json_out: bool) -> Result<bool> {
    let out = ctx.control(agent, action, tree, lines)?;
    let fine = out.iter().all(|t| t.get("error").is_none());
    if json_out {
        println!("{}", serde_json::to_string_pretty(&out)?);
        return Ok(fine);
    }
    for t in &out {
        let name = s(t, "name");
        if let Some(e) = t.get("error").and_then(Value::as_str) {
            eprintln!("{name}: {e}");
            continue;
        }
        let r = &t["result"];
        match action {
            "read" => println!("{}", s(r, "text").trim_end()),
            "interrupt" => println!("{name}: {}", if s(r, "outcome").is_empty() { "interrupted" } else { s(r, "outcome") }),
            _ => println!("{name}: {}", s(r, "note")),
        }
    }
    Ok(fine)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn draws_the_tree() {
        let r = |id: &str, name: &str, parent: Option<&str>, task: &str| json!({ "id": id, "name": name, "parent": parent, "role": "r", "runtime": "x", "node": "box1", "status": "idle", "task": task });
        let rows = [
            r("a", "root", None, "Lead\nmore"),
            r("b", "one", Some("a"), ""),
            r("c", "two", Some("a"), "\u{1b}[31mred"),
            r("d", "deep", Some("b"), ""),
            r("e", "lost", Some("not listed"), ""),
        ];
        let l = draw(&rows);
        let names: Vec<&str> = l.iter().map(|l| l.split("  r ·").next().unwrap().trim_end()).collect();
        assert_eq!(names, ["root", "├─ one", "│  └─ deep", "└─ two", "lost"], "{l:#?}");
        assert!(l[0].ends_with("idle     Lead"), "{:?}", l[0]);
        assert!(l[3].ends_with("[31mred") && !l[3].contains('\u{1b}'));
        assert_eq!(brief(&"x".repeat(100), 10).chars().count(), 10);
    }
}
