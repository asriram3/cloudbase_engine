//! A fresh git worktree of the base for each run, and the prompt that starts the runtime there.

use crate::entries;
use crate::hub::store::Work;
use anyhow::{bail, Context, Result};
use std::path::{Path, PathBuf};
use std::process::Command;

/// The body of the work given to the agent is capped, so a huge entry cannot swamp the prompt.
const MAX_BODY: usize = 20_000;

fn git(dir: &Path, args: &[&str]) -> Result<String> {
    let o = Command::new("git").arg("-C").arg(dir).args(args).output().context("cannot run git")?;
    if !o.status.success() {
        bail!("git {} failed: {}", args.join(" "), String::from_utf8_lossy(&o.stderr).trim());
    }
    Ok(String::from_utf8_lossy(&o.stdout).trim().to_string())
}

/// The top of the git repo holding the base.
pub fn repo_root(base: &Path) -> Result<PathBuf> {
    let top = git(base, &["rev-parse", "--show-toplevel"]).with_context(|| format!("{} is not in a git repo", base.display()))?;
    Ok(PathBuf::from(top))
}

pub struct Worktree {
    pub path: PathBuf,
    pub branch: String,
    repo: PathBuf,
}

impl Worktree {
    /// `git worktree add -b cb/<work>-<session> <root>/<work>-<session> HEAD`.
    pub fn create(repo: &Path, root: &Path, work: &str, session: &str) -> Result<Worktree> {
        std::fs::create_dir_all(root).with_context(|| format!("cannot create {}", root.display()))?;
        let name = format!("{work}-{session}");
        let path = root.join(&name);
        let branch = format!("cb/{name}");
        git(repo, &["worktree", "add", "-q", "-b", &branch, &path.to_string_lossy(), "HEAD"])?;
        Ok(Worktree { path, branch, repo: repo.to_path_buf() })
    }

    /// Removes the worktree, and its branch if nothing on it would be lost (`git branch -d`).
    /// Returns whether the branch was kept.
    pub fn remove(&self) -> Result<bool> {
        git(&self.repo, &["worktree", "remove", "--force", &self.path.to_string_lossy()])?;
        Ok(git(&self.repo, &["branch", "-d", &self.branch]).is_err())
    }
}

/// The text of the entry the work is about: the one whose id is the work's id (a ticket), else its task.
pub fn work_body(dir: &Path, work: &Work, exclude: &[String], not_entries: &[String]) -> Option<(String, String)> {
    let all = entries::scan(dir, exclude, not_entries);
    let wanted = [Some(work.id.as_str()), work.task.as_deref()];
    for id in wanted.into_iter().flatten() {
        if let Some(e) = all.iter().find(|e| e.id() == Some(id)) {
            let mut body = e.body.trim().to_string();
            if body.len() > MAX_BODY {
                let mut cut = MAX_BODY;
                while !body.is_char_boundary(cut) {
                    cut -= 1;
                }
                body.truncate(cut);
                body.push_str("\n\n[... cut; read the whole entry in the base]");
            }
            return Some((e.rel.clone(), body));
        }
    }
    None
}

/// What the runtime is asked to do. The same for every runtime: it only assumes the agent can run `cb`.
pub fn prompt(work: &Work, instance: &str, body: Option<&(String, String)>) -> String {
    let mut p = format!("You are {instance}, a {} on this Cloudbase base, started by `cb runner` to do one piece of work.\n\n", work.role);
    p.push_str(&format!("# Work {}: {}\n\n", work.id, work.title));
    let mut facts = vec![format!("kind: {}", work.kind)];
    if let Some(pr) = &work.project {
        facts.push(format!("project: {pr}"));
    }
    if let Some(t) = &work.task {
        facts.push(format!("task: {t}"));
    }
    p.push_str(&facts.join(", "));
    p.push_str("\n\n");
    match body {
        Some((rel, text)) if !text.is_empty() => p.push_str(&format!("From {rel}:\n\n{text}\n\n")),
        Some((rel, _)) => p.push_str(&format!("Its entry is {rel}.\n\n")),
        None => {}
    }
    p.push_str(&format!(
        "# How to work\n\n\
         You are in a fresh git worktree of the base, on your own branch. Your hub session is already started and \
         this work is already claimed for you: CB_SESSION is set, so `cb` commands act on it. Do not run `cb join` or `cb leave`.\n\n\
         - Record progress and decisions as you go: `cb log \"<what happened>\"`.\n\
         - Check for messages now and then: `cb msg inbox`.\n\
         - When the work is finished: `cb work done {id} --result \"<one line>\"`.\n\
         - If you cannot finish it: `cb work fail {id} --result \"<why>\"`, or `cb work release {id}` to hand it back to the queue.\n\
         - Commit what you change in small commits. Follow the base's AGENTS.md.\n\n\
         If you exit without one of those, the runner marks the work failed.\n",
        id = work.id
    ));
    p
}

#[cfg(test)]
mod tests {
    use super::*;

    fn work() -> Work {
        Work {
            id: "base-7".into(),
            kind: "ticket".into(),
            title: "Write the notes".into(),
            role: "builder".into(),
            instance: None,
            project: Some("base".into()),
            task: Some("base-1".into()),
            priority: 0,
            status: "claimed".into(),
            session: Some("s-x".into()),
            result: None,
            created_by: "user:alex".into(),
            created: chrono::Utc::now(),
            updated: chrono::Utc::now(),
            sensitivity: "personal".into(),
        }
    }

    #[test]
    fn body_from_the_ticket_then_the_task() {
        let d = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(d.path().join("t")).unwrap();
        std::fs::write(d.path().join("t/task.md"), "---\nid: base-1\n---\nThe task.\n").unwrap();
        let w = work();
        let (rel, body) = work_body(d.path(), &w, &[], &[]).unwrap();
        assert_eq!((rel.as_str(), body.as_str()), ("t/task.md", "The task."));
        std::fs::write(d.path().join("t/ticket.md"), "---\nid: base-7\n---\nThe ticket.\n").unwrap();
        let b = work_body(d.path(), &w, &[], &[]).unwrap();
        assert_eq!(b.1, "The ticket.");
        let p = prompt(&w, "builder.claude.box1.a", Some(&b));
        assert!(p.contains("# Work base-7: Write the notes") && p.contains("The ticket.") && p.contains("cb work done base-7"));
    }
}
