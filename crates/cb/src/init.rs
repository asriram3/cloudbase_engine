//! `cb init <dir>`: a new base from the engine's generic starter template. Never overwrites a file.

use crate::embedded::STARTER;
use crate::util::{tilde, today};
use anyhow::{Context, Result};
use include_dir::Dir;
use std::path::Path;

pub fn run(dir: &Path, dry_run: bool) -> Result<()> {
    let date = today();
    let mut created = 0;
    let mut kept = 0;
    let verb = if dry_run { "would create" } else { "created" };
    println!("{} a base at {}", if dry_run { "Would set up" } else { "Setting up" }, tilde(dir));
    walk(&STARTER, dir, &date, dry_run, verb, &mut created, &mut kept)?;
    println!("\n{created} {}, {kept} already there and kept.", if dry_run { "files would be created" } else { "files created" });
    if !dry_run {
        println!("\nNext:\n  cd {}\n  git init            # the base is meant to be a private git repo\n  cb setup            # prepare this machine\n  cb help             # what is where", tilde(dir));
    }
    Ok(())
}

fn walk(d: &Dir, root: &Path, date: &str, dry_run: bool, verb: &str, created: &mut usize, kept: &mut usize) -> Result<()> {
    for f in d.files() {
        let rel = f.path();
        // `gitignore` is stored without its dot so that it never acts on the engine repo itself.
        let rel_out = match rel.file_name().and_then(|n| n.to_str()) {
            Some("gitignore") => rel.with_file_name(".gitignore"),
            _ => rel.to_path_buf(),
        };
        let target = root.join(&rel_out);
        if target.exists() {
            println!("  = kept     {}", rel_out.display());
            *kept += 1;
            continue;
        }
        println!("  + {verb:<8} {}", rel_out.display());
        *created += 1;
        if dry_run {
            continue;
        }
        if let Some(parent) = target.parent() {
            std::fs::create_dir_all(parent).with_context(|| format!("cannot create {}", parent.display()))?;
        }
        let bytes = match f.contents_utf8() {
            Some(text) => text.replace("{{today}}", date).into_bytes(),
            None => f.contents().to_vec(),
        };
        std::fs::write(&target, bytes).with_context(|| format!("cannot write {}", target.display()))?;
    }
    for sub in d.dirs() {
        walk(sub, root, date, dry_run, verb, created, kept)?;
    }
    Ok(())
}
