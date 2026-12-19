//! Runtimes behind one small trait, so `cb runner` can start Claude Code today and Hermes or others later.
//!
//! An adapter only says how to start its program headless for one prompt. The runner does the rest the
//! same way for every runtime: the working folder, the environment (`CB_SESSION` and friends), the log
//! file, the process group, the timeout and stopping.

use crate::config::Config;
use std::path::{Path, PathBuf};
use std::process::Command;

pub trait Runtime: Send + Sync {
    /// The runtime's id, as in the roster (`claude-code`).
    fn id(&self) -> &str;
    /// The program it starts, as configured: a name looked up on PATH, or a path.
    fn program(&self) -> &str;
    /// The command that runs one prompt headless. The runner sets its folder, environment and output.
    fn command(&self, prompt: &str) -> Command;
}

/// Claude Code: `claude -p "<prompt>" <args...>`.
pub struct ClaudeCode {
    pub bin: String,
    pub args: Vec<String>,
}

pub const CLAUDE_CODE: &str = "claude-code";

impl Runtime for ClaudeCode {
    fn id(&self) -> &str {
        CLAUDE_CODE
    }
    fn program(&self) -> &str {
        &self.bin
    }
    fn command(&self, prompt: &str) -> Command {
        let mut c = Command::new(&self.bin);
        // The prompt comes first: some options after it (such as --allowedTools) take several values.
        c.arg("-p").arg(prompt).args(&self.args);
        // A runner started from inside a Claude Code session must not make the child think it is nested.
        c.env_remove("CLAUDECODE");
        c
    }
}

/// The runtimes this engine has adapters for.
pub const KNOWN: &[&str] = &[CLAUDE_CODE];

/// The adapter for a runtime id, with its settings, if the engine has one.
pub fn adapter(id: &str, cfg: &Config) -> Option<Box<dyn Runtime>> {
    match id {
        CLAUDE_CODE => Some(Box::new(ClaudeCode {
            bin: cfg.get_str("runner.claude.bin").unwrap_or_else(|| "claude".into()),
            args: cfg.get_list("runner.claude.args"),
        })),
        _ => None,
    }
}

/// Where a program would be found: a path as given, or the first match on PATH.
pub fn find_program(program: &str) -> Option<PathBuf> {
    let runnable = |p: &Path| {
        use std::os::unix::fs::PermissionsExt;
        p.is_file() && p.metadata().map(|m| m.permissions().mode() & 0o111 != 0).unwrap_or(false)
    };
    if program.contains('/') {
        let p = crate::config::resolve_path(Path::new("."), program);
        return runnable(&p).then_some(p);
    }
    std::env::split_paths(&std::env::var_os("PATH")?).map(|d| d.join(program)).find(|p| runnable(p))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn claude_command_puts_the_prompt_first() {
        let r = ClaudeCode { bin: "claude".into(), args: vec!["--allowedTools".into(), "Bash(cb *)".into()] };
        let c = r.command("do it");
        let args: Vec<_> = c.get_args().map(|a| a.to_string_lossy().to_string()).collect();
        assert_eq!(args, ["-p", "do it", "--allowedTools", "Bash(cb *)"]);
        assert!(find_program("sh").is_some());
        assert!(find_program("surely-not-a-program-here").is_none());
    }
}
