//! `cb help [topic]`: the engine's docs, compiled in, so every machine has them.

use crate::embedded::DOCS;
use anyhow::{bail, Result};

pub fn topics() -> Vec<(String, String)> {
    let mut out: Vec<(String, String)> = DOCS
        .files()
        .filter_map(|f| {
            let name = f.path().file_stem()?.to_str()?.to_string();
            if name == "README" {
                return None;
            }
            let text = f.contents_utf8().unwrap_or("");
            let title = text.lines().find(|l| l.starts_with("# ")).map(|l| l[2..].trim().to_string()).unwrap_or_default();
            Some((name, title))
        })
        .collect();
    out.sort();
    out
}

pub fn run(topic: Option<&str>) -> Result<()> {
    match topic {
        None => {
            if let Some(index) = DOCS.get_file("README.md").and_then(|f| f.contents_utf8()) {
                println!("{}", index.trim_end());
            }
            println!("\nTopics (cb help <topic>):");
            for (name, title) in topics() {
                println!("  {name:<10} {title}");
            }
            println!("\nCommands: cb --help, or cb <command> --help.");
        }
        Some(t) => match DOCS.get_file(format!("{t}.md")).and_then(|f| f.contents_utf8()) {
            Some(text) => println!("{}", text.trim_end()),
            None => {
                let names: Vec<String> = topics().into_iter().map(|(n, _)| n).collect();
                bail!("no help topic {t:?}; topics: {}", names.join(", "))
            }
        },
    }
    Ok(())
}
