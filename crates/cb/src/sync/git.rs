//! The git operations `cb sync` needs, run as plain `git` commands in the base's folder.
//! Nothing here force-pushes, stashes, or discards a change.

use anyhow::{bail, Context, Result};
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

pub struct Git {
    pub dir: PathBuf,
}

/// Every git command runs without prompts: a timer has no one to answer them.
fn command(dir: &Path) -> Command {
    let mut c = Command::new("git");
    c.arg("-C")
        .arg(dir)
        .env("GIT_TERMINAL_PROMPT", "0")
        .env("GIT_EDITOR", "true")
        .env("GIT_SEQUENCE_EDITOR", "true")
        .env("GIT_MERGE_AUTOEDIT", "no")
        .env("LC_ALL", "C");
    c
}

pub fn stderr_of(o: &Output) -> String {
    let e = String::from_utf8_lossy(&o.stderr).trim().to_string();
    if e.is_empty() {
        String::from_utf8_lossy(&o.stdout).trim().to_string()
    } else {
        e
    }
}

impl Git {
    pub fn new(dir: &Path) -> Git {
        Git { dir: dir.to_path_buf() }
    }

    pub fn output(&self, args: &[&str]) -> Result<Output> {
        command(&self.dir).args(args).output().context("cannot run git")
    }

    /// Runs git and returns its trimmed output, or fails with what git said.
    pub fn run(&self, args: &[&str]) -> Result<String> {
        let o = self.output(args)?;
        if !o.status.success() {
            bail!("git {} failed: {}", args.join(" "), stderr_of(&o));
        }
        Ok(String::from_utf8_lossy(&o.stdout).trim().to_string())
    }

    /// Runs git with `input` on its standard input, e.g. for `--pathspec-from-file=-`.
    pub fn run_with_input(&self, args: &[&str], input: &[u8]) -> Result<String> {
        use std::io::Write;
        use std::process::Stdio;
        let mut child = command(&self.dir)
            .args(args)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .context("cannot run git")?;
        child.stdin.take().expect("piped").write_all(input)?;
        let o = child.wait_with_output()?;
        if !o.status.success() {
            bail!("git {} failed: {}", args.join(" "), stderr_of(&o));
        }
        Ok(String::from_utf8_lossy(&o.stdout).trim().to_string())
    }

    pub fn ok(&self, args: &[&str]) -> bool {
        self.output(args).map(|o| o.status.success()).unwrap_or(false)
    }

    pub fn is_repo(&self) -> bool {
        self.run(&["rev-parse", "--is-inside-work-tree"]).is_ok_and(|t| t == "true")
    }

    /// The base's folder relative to the top of its repo, e.g. "" or "base/".
    pub fn prefix(&self) -> String {
        self.run(&["rev-parse", "--show-prefix"]).unwrap_or_default()
    }

    /// An operation git is in the middle of, which `cb sync` must never step into.
    pub fn in_progress(&self) -> Option<&'static str> {
        let marks = [
            ("rebase-merge", "a rebase"),
            ("rebase-apply", "a rebase or `git am`"),
            ("MERGE_HEAD", "a merge"),
            ("CHERRY_PICK_HEAD", "a cherry-pick"),
            ("REVERT_HEAD", "a revert"),
            ("BISECT_LOG", "a bisect"),
        ];
        for (mark, what) in marks {
            if let Ok(p) = self.run(&["rev-parse", "--git-path", mark]) {
                let p = Path::new(&p);
                let p = if p.is_absolute() { p.to_path_buf() } else { self.dir.join(p) };
                if p.exists() {
                    return Some(what);
                }
            }
        }
        None
    }

    /// The checked-out branch, or None when HEAD is detached.
    pub fn branch(&self) -> Option<String> {
        self.run(&["symbolic-ref", "--quiet", "--short", "HEAD"]).ok().filter(|b| !b.is_empty())
    }

    pub fn rev(&self, what: &str) -> Option<String> {
        self.run(&["rev-parse", "--verify", "--quiet", &format!("{what}^{{commit}}")]).ok().filter(|r| !r.is_empty())
    }

    /// Paths with unresolved conflicts in the index.
    pub fn unmerged(&self) -> Vec<String> {
        self.run(&["diff", "--name-only", "--diff-filter=U"]).map(|t| lines(&t)).unwrap_or_default()
    }

    /// (ahead, behind): commits HEAD has that `other` lacks, and the reverse.
    pub fn ahead_behind(&self, other: &str) -> Result<(u32, u32)> {
        let t = self.run(&["rev-list", "--left-right", "--count", &format!("HEAD...{other}")])?;
        let mut it = t.split_whitespace().map(|n| n.parse::<u32>().unwrap_or(0));
        Ok((it.next().unwrap_or(0), it.next().unwrap_or(0)))
    }

    /// Changed paths (relative to the repo's top), staged or not, including new files git does not ignore.
    pub fn changes(&self, pathspecs: &[String]) -> Result<Vec<Change>> {
        let mut args: Vec<&str> = vec!["status", "--porcelain=v1", "-z", "--untracked-files=all", "--"];
        args.extend(pathspecs.iter().map(String::as_str));
        let o = self.output(&args)?;
        if !o.status.success() {
            bail!("git status failed: {}", stderr_of(&o));
        }
        Ok(parse_status(&String::from_utf8_lossy(&o.stdout)))
    }

    /// Paths that differ between two commits.
    pub fn diff_names(&self, a: &str, b: &str) -> Vec<String> {
        self.run(&["diff", "--name-only", "--no-renames", a, b]).map(|t| lines(&t)).unwrap_or_default()
    }

    /// Whether git ignores `rel`, a path relative to the base that need not exist.
    pub fn ignores(&self, rel: &str) -> bool {
        self.ok(&["check-ignore", "-q", "--no-index", rel])
    }

    /// `git fetch <remote> +refs/heads/<branch>:refs/remotes/<remote>/<branch>`.
    pub fn fetch(&self, remote: &str, branch: &str) -> Result<Fetch> {
        let spec = format!("+refs/heads/{branch}:refs/remotes/{remote}/{branch}");
        let o = self.output(&["fetch", "--quiet", "--no-tags", remote, &spec])?;
        if o.status.success() {
            return Ok(Fetch::Done);
        }
        let e = stderr_of(&o);
        if e.contains("couldn't find remote ref") {
            return Ok(Fetch::NoBranch);
        }
        bail!("cannot fetch from {remote}: {e}")
    }

    /// A plain push of HEAD to the remote branch. Never forced.
    pub fn push(&self, remote: &str, branch: &str) -> Result<(), String> {
        let o =
            self.output(&["push", "--quiet", "--porcelain", remote, &format!("HEAD:refs/heads/{branch}")]).map_err(|e| e.to_string())?;
        if o.status.success() {
            Ok(())
        } else {
            let mut e = stderr_of(&o);
            if e.is_empty() || e.starts_with("To ") {
                e = String::from_utf8_lossy(&o.stdout).trim().to_string();
            }
            Err(e)
        }
    }
}

pub enum Fetch {
    Done,
    /// The remote has no such branch yet.
    NoBranch,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Change {
    /// Two status letters, e.g. " M", "??", "D ".
    pub code: String,
    /// Relative to the repo's top.
    pub path: String,
    /// For a rename or copy, the old path.
    pub orig: Option<String>,
}

pub fn parse_status(out: &str) -> Vec<Change> {
    let mut v = Vec::new();
    let mut parts = out.split('\0');
    while let Some(item) = parts.next() {
        if item.len() < 4 {
            continue;
        }
        let code = item[..2].to_string();
        let path = item[3..].to_string();
        // A rename or copy is followed by its old path.
        let orig = if code.starts_with('R') || code.starts_with('C') { parts.next().map(str::to_string) } else { None };
        v.push(Change { code, path, orig });
    }
    v
}

fn lines(t: &str) -> Vec<String> {
    t.lines().map(str::trim).filter(|l| !l.is_empty()).map(str::to_string).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn status_lines() {
        let out = " M a.md\0?? new dir/b.md\0R  c.md\0old.md\0D  gone.md\0";
        let v = parse_status(out);
        let paths: Vec<&str> = v.iter().map(|c| c.path.as_str()).collect();
        assert_eq!(paths, ["a.md", "new dir/b.md", "c.md", "gone.md"]);
        assert_eq!(v[1].code, "??");
        assert_eq!(v[2].orig.as_deref(), Some("old.md"));
    }
}
