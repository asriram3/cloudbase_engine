//! `cb wiki ingest`: what waits in data/wiki/sources/inbox/, and the steps an agent follows to file it.
//! The filing itself is an agent's job. This command reads; it never changes sources/.

use super::Wiki;
use crate::config::Config;
use anyhow::Result;
use serde_json::json;
use std::path::{Path, PathBuf};
use walkdir::WalkDir;

/// Files in the inbox (any format), oldest first, without dotfiles and `.gitkeep`.
pub fn inbox_files(inbox: &Path) -> Vec<PathBuf> {
    let mut out: Vec<(std::time::SystemTime, PathBuf)> = WalkDir::new(inbox)
        .follow_links(false)
        .into_iter()
        .filter_entry(|e| e.depth() == 0 || !e.file_name().to_string_lossy().starts_with('.'))
        .filter_map(Result::ok)
        .filter(|e| e.file_type().is_file())
        .map(|e| (e.metadata().ok().and_then(|m| m.modified().ok()).unwrap_or(std::time::UNIX_EPOCH), e.into_path()))
        .collect();
    out.sort();
    out.into_iter().map(|(_, p)| p).collect()
}

fn steps(w: &str) -> Vec<String> {
    [
        "Read the rules first: `cb wiki rules` (the engine's defaults, then RULES.md, which wins).".to_string(),
        "Take one source at a time. Read all of it; never edit it: sources are the record.".to_string(),
        "List what it says as small, specific things: the entities it names (people, places, events, works...) and the statements about them (facts, preferences, rules, memories, quotes).".to_string(),
        "For each thing, look for an entry that already covers it: `cb wiki query <words>`. `cb wiki capture` also refuses likely duplicates.".to_string(),
        format!("Add to an existing entry with `cb wiki capture \"<title>\" \"<text>\" --update <id> --source {w}/sources/<file>`, or write a new one with `cb wiki capture \"<title>\" \"<text>\" --type <type> --about <id> --source {w}/sources/<file>`."),
        "Link the pieces: `--about`, `--related`, and relationships such as `--link lives_in=<place>` (`cb types` lists them). Anything dated is its own event or memory entry.".to_string(),
        "Never invent meaning or feelings: write them only from the user's own words, or capture them with `--inferred` as a draft. Health and finance entries are drafts until the user approves them (`--area health`).".to_string(),
        "Label sensitivity: other people's details and anything health, finance or location related are `private`. Never copy secrets: point to where they are kept.".to_string(),
        format!("When the source is filed, move it unchanged out of the inbox, e.g. `git mv {w}/sources/inbox/<file> {w}/sources/<file>`."),
        "Finish with `cb wiki index`, `cb wiki lint` and `cb lint`, and fix what they report.".to_string(),
    ]
    .to_vec()
}

pub fn run(cfg: &Config, json: bool) -> Result<bool> {
    let w = Wiki::load(cfg);
    let inbox = w.dir().join("sources/inbox");
    let files = inbox_files(&inbox);
    let rel_inbox = format!("{}/sources/inbox", w.rel);
    if json {
        let list: Vec<_> = files
            .iter()
            .map(|p| {
                let size = std::fs::metadata(p).map(|m| m.len()).unwrap_or(0);
                json!({ "path": super::rel_to(&cfg.base, p), "bytes": size })
            })
            .collect();
        let out = json!({ "inbox": rel_inbox, "exists": inbox.is_dir(), "files": list, "steps": steps(&w.rel) });
        println!("{}", serde_json::to_string_pretty(&out)?);
        return Ok(true);
    }
    if !inbox.is_dir() {
        println!("There is no {rel_inbox}/ yet; `cb setup` creates the wiki's folders.");
        return Ok(true);
    }
    if files.is_empty() {
        println!("Nothing waits in {rel_inbox}/.");
    } else {
        let n = files.len();
        println!("{n} {} in {rel_inbox}/ (oldest first):", if n == 1 { "source waits" } else { "sources wait" });
        for p in &files {
            let size = std::fs::metadata(p).map(|m| m.len()).unwrap_or(0);
            println!("  {}  ({})", super::rel_to(&cfg.base, p), human(size));
        }
    }
    println!("\nTo file a source (an agent's job; this command changes nothing):");
    for (i, s) in steps(&w.rel).iter().enumerate() {
        println!("  {}. {s}", i + 1);
    }
    Ok(true)
}

fn human(bytes: u64) -> String {
    match bytes {
        b if b < 1024 => format!("{b} B"),
        b if b < 1024 * 1024 => format!("{:.1} KB", b as f64 / 1024.0),
        b => format!("{:.1} MB", b as f64 / (1024.0 * 1024.0)),
    }
}
