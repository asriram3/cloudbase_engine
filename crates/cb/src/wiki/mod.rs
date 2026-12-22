//! `cb wiki`: the wiki's tools. Capture, query, check, rename, index and ingest; see `cb help wiki`.
//!
//! The files are the record: every command reads the base fresh and writes plain markdown.

mod capture;
mod check;
mod index;
mod ingest;
mod query;
mod rename;

use crate::config::{value_to_plain, Config};
use crate::embedded::default_text;
use crate::entries::Entry;
use crate::lint::{self, Scan};
use crate::util::today;
use anyhow::{Context, Result};
use clap::Subcommand;
use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

pub use check::health;
pub use index::{index_state, IndexState};

/// Files waiting in the wiki's inbox.
pub fn inbox_count(cfg: &Config) -> usize {
    ingest::inbox_files(&cfg.base.join(wiki_rel(cfg)).join("sources/inbox")).len()
}

#[derive(Subcommand)]
pub enum WikiCmd {
    /// Write one small entry into the wiki, after checking for duplicates.
    Capture(capture::CaptureArgs),
    /// Find entries by type (subtypes too), field, tag, text or link.
    Query(query::QueryArgs),
    /// Show one entry: its fields, its relationships and their computed reverses.
    Show {
        id: String,
        #[arg(long)]
        json: bool,
    },
    /// Wiki checks on top of cb lint: duplicates, orphans, broken links, oversized entries, unused types. Report only.
    Lint {
        #[arg(long)]
        json: bool,
        /// Exit with 1 when there are warnings.
        #[arg(long)]
        strict: bool,
    },
    /// Rename an entry's id across the whole base: its file, its id and every link to it. Dry run unless --apply.
    Rename {
        old: String,
        new: String,
        /// Also change the title; the old title is kept in `aliases`.
        #[arg(long)]
        title: Option<String>,
        /// Make the change; without it, only show what would change.
        #[arg(long)]
        apply: bool,
    },
    /// Regenerate data/wiki/index.md and add a line to data/wiki/log.md.
    Index {
        /// Show whether the index is up to date, without writing.
        #[arg(long)]
        check: bool,
    },
    /// List what waits in data/wiki/sources/inbox/ and the steps an agent follows to file it. Never changes sources/.
    Ingest {
        #[arg(long)]
        json: bool,
    },
    /// Print the wiki's rules: the engine's defaults, then this base's RULES.md, which wins.
    Rules,
}

/// The base, read once, with the wiki's folders.
pub struct Wiki<'a> {
    pub cfg: &'a Config,
    pub scan: Scan,
    /// `data/wiki`, relative to the base.
    pub rel: String,
}

impl<'a> Wiki<'a> {
    pub fn load(cfg: &'a Config) -> Wiki<'a> {
        Wiki { cfg, scan: lint::scan(cfg), rel: wiki_rel(cfg) }
    }
    pub fn dir(&self) -> PathBuf {
        self.cfg.base.join(&self.rel)
    }
    pub fn entries_rel(&self) -> String {
        format!("{}/entries", self.rel)
    }
    pub fn is_wiki_entry(&self, e: &Entry) -> bool {
        e.rel.starts_with(&format!("{}/", self.entries_rel()))
    }
}

/// The wiki folder relative to the base: `<paths.data>/wiki`.
pub fn wiki_rel(cfg: &Config) -> String {
    let data = cfg.path("paths.data").unwrap_or_else(|| cfg.base.join("data"));
    let rel = data.strip_prefix(&cfg.base).map(|p| p.to_string_lossy().replace('\\', "/")).unwrap_or_else(|_| "data".into());
    let rel = rel.trim_matches('/');
    if rel.is_empty() {
        "wiki".into()
    } else {
        format!("{rel}/wiki")
    }
}

/// The folders a wiki needs, relative to the base.
pub fn folders(cfg: &Config) -> Vec<String> {
    let w = wiki_rel(cfg);
    ["entries", "sources/inbox", "sources/research"].iter().map(|f| format!("{w}/{f}")).collect()
}

pub fn run(cfg: &Config, cmd: Option<WikiCmd>) -> Result<bool> {
    let Some(cmd) = cmd else {
        overview(cfg);
        return Ok(true);
    };
    match cmd {
        WikiCmd::Capture(a) => capture::run(cfg, a),
        WikiCmd::Query(a) => query::run(cfg, a),
        WikiCmd::Show { id, json } => query::show(cfg, &id, json),
        WikiCmd::Lint { json, strict } => check::run(cfg, json, strict),
        WikiCmd::Rename { old, new, title, apply } => rename::run(cfg, &old, &new, title.as_deref(), apply),
        WikiCmd::Index { check } => index::run(cfg, check),
        WikiCmd::Ingest { json } => ingest::run(cfg, json),
        WikiCmd::Rules => {
            print_rules(cfg);
            Ok(true)
        }
    }
}

fn overview(cfg: &Config) {
    let w = Wiki::load(cfg);
    let n = w.scan.entries.iter().filter(|e| w.is_wiki_entry(e)).count();
    let inbox = ingest::inbox_files(&w.dir().join("sources/inbox")).len();
    println!("The wiki at {}/: {n} entries in {}/, {inbox} sources waiting in the inbox.", w.rel, w.entries_rel());
    println!("\nBefore writing to the wiki, read its rules: `cb wiki rules` (the engine's defaults, then {}/RULES.md, which wins).", w.rel);
    println!("\nCommands (cb wiki <command> --help):");
    for (c, what) in [
        ("capture", "write one small entry, after a duplicate check"),
        ("query", "find entries by type, field, tag, text or link"),
        ("show", "one entry with its relationships and computed reverses"),
        ("lint", "duplicates, orphans, broken links, oversized entries, unused types"),
        ("rename", "rename an id and every link to it (dry run unless --apply)"),
        ("index", "regenerate index.md and log the run in log.md"),
        ("ingest", "what waits in sources/inbox/ and how to file it"),
        ("rules", "how to write good wiki entries"),
    ] {
        println!("  {c:<8} {what}");
    }
    println!("\nMore: cb help wiki");
}

/// The engine's default rules, then the base's RULES.md.
pub fn print_rules(cfg: &Config) {
    println!("{}", default_text("wiki/RULES.md").trim_end());
    let path = cfg.base.join(wiki_rel(cfg)).join("RULES.md");
    match std::fs::read_to_string(&path) {
        Ok(text) => {
            let body = crate::entries::split(&text).map(|(_, b)| b).unwrap_or(text);
            println!("\n---\n\n# This base's rules ({}/RULES.md): where they differ from the above, these win\n", wiki_rel(cfg));
            println!("{}", body.trim());
        }
        Err(_) => println!("\n---\n\nThis base has no {}/RULES.md yet; the defaults above apply.", wiki_rel(cfg)),
    }
}

// ---------- ids and names ----------

/// A readable id from a title: lowercase ASCII words joined by hyphens, at most 8 words.
pub fn slug(title: &str) -> String {
    let folded: String = title.chars().map(fold).collect();
    let words: Vec<String> =
        folded.to_lowercase().split(|c: char| !c.is_ascii_alphanumeric()).filter(|w| !w.is_empty()).map(str::to_string).collect();
    let mut out = String::new();
    for w in words.iter().take(8) {
        if !out.is_empty() && out.len() + w.len() >= 60 {
            break;
        }
        if !out.is_empty() {
            out.push('-');
        }
        out.push_str(w);
    }
    out
}

/// Accented Latin letters to their plain letter, so `Café` gives `cafe`.
fn fold(c: char) -> char {
    match c {
        'à'..='å' | 'À'..='Å' => 'a',
        'ç' | 'Ç' => 'c',
        'è'..='ë' | 'È'..='Ë' => 'e',
        'ì'..='ï' | 'Ì'..='Ï' => 'i',
        'ñ' | 'Ñ' => 'n',
        'ò'..='ö' | 'ø' | 'Ò'..='Ö' | 'Ø' => 'o',
        'ù'..='ü' | 'Ù'..='Ü' => 'u',
        'ý' | 'ÿ' | 'Ý' => 'y',
        c => c,
    }
}

pub fn valid_id(id: &str) -> bool {
    regex::Regex::new(r"^[a-z0-9]+(-[a-z0-9]+)*$").unwrap().is_match(id)
}

const STOPWORDS: &[&str] = &[
    "a", "an", "the", "of", "on", "in", "at", "to", "and", "or", "for", "with", "by", "is", "are", "be", "it", "its", "this", "that",
    "from", "as",
];

/// The words of a name that matter, lowercased, with a plural `s` dropped.
pub fn tokens(s: &str) -> BTreeSet<String> {
    let folded: String = s.chars().map(fold).collect::<String>().to_lowercase();
    let all: Vec<String> = folded
        .split(|c: char| !c.is_alphanumeric())
        .filter(|w| !w.is_empty())
        .map(|w| if w.len() > 3 && w.ends_with('s') && !w.ends_with("ss") { w[..w.len() - 1].to_string() } else { w.to_string() })
        .collect();
    let kept: BTreeSet<String> = all.iter().filter(|w| !STOPWORDS.contains(&w.as_str())).cloned().collect();
    if kept.is_empty() {
        all.into_iter().collect()
    } else {
        kept
    }
}

/// Every name an entry goes by: title, id and aliases.
pub fn names(e: &Entry) -> Vec<String> {
    let mut out = Vec::new();
    if let Some(t) = e.field("title").and_then(value_to_plain) {
        out.push(t);
    }
    out.push(e.id().unwrap_or(e.stem()).replace('-', " "));
    out.extend(crate::graph::aliases(e));
    out
}

/// Two words match when equal, or when long and one typo apart (a letter added, dropped, changed or swapped).
fn same_word(a: &str, b: &str) -> bool {
    a == b || (a.len() >= 5 && b.len() >= 5 && edits_at_most_one(a, b))
}

fn edits_at_most_one(a: &str, b: &str) -> bool {
    let (a, b): (Vec<char>, Vec<char>) = (a.chars().collect(), b.chars().collect());
    if a.len().abs_diff(b.len()) > 1 {
        return false;
    }
    if a.len() == b.len() {
        // one changed letter, or two neighbours swapped
        let diff: Vec<usize> = (0..a.len()).filter(|&i| a[i] != b[i]).collect();
        return match diff.as_slice() {
            [] | [_] => true,
            [i, j] => *j == i + 1 && a[*i] == b[*j] && a[*j] == b[*i],
            _ => false,
        };
    }
    let (mut i, mut j, mut edits) = (0, 0, 0);
    while i < a.len() && j < b.len() {
        if a[i] == b[j] {
            i += 1;
            j += 1;
            continue;
        }
        edits += 1;
        if edits > 1 {
            return false;
        }
        match a.len().cmp(&b.len()) {
            std::cmp::Ordering::Greater => i += 1,
            std::cmp::Ordering::Less => j += 1,
            std::cmp::Ordering::Equal => {
                i += 1;
                j += 1;
            }
        }
    }
    edits + (a.len() - i) + (b.len() - j) <= 1
}

/// How alike two names are, from 0 to 1: the share of words they have in common (Dice), typos forgiven.
pub fn name_score(a: &BTreeSet<String>, b: &BTreeSet<String>) -> f64 {
    if a.is_empty() || b.is_empty() {
        return 0.0;
    }
    let common = a.iter().filter(|x| b.iter().any(|y| same_word(x, y))).count();
    2.0 * common as f64 / (a.len() + b.len()) as f64
}

/// The best score between any name of one and any name of the other.
pub fn similarity(a: &[BTreeSet<String>], b: &[BTreeSet<String>]) -> f64 {
    let mut best: f64 = 0.0;
    for x in a {
        for y in b {
            best = best.max(name_score(x, y));
        }
    }
    best
}

/// `wiki.duplicate_score`: from which score (a percentage) two names count as likely duplicates.
pub fn duplicate_threshold(cfg: &Config) -> f64 {
    cfg.get("wiki.duplicate_score").and_then(|v| v.as_f64()).unwrap_or(70.0) / 100.0
}

/// A link written as `x` or `[[x]]`, as `"[[x]]"`.
pub fn as_link(s: &str) -> String {
    let s = s.trim();
    if s.starts_with("[[") && s.ends_with("]]") {
        s.to_string()
    } else {
        format!("[[{s}]]")
    }
}

// ---------- front matter, edited as text so the rest of the file stays as written ----------

/// A YAML scalar, quoted when it would not read back as the same text.
pub fn yaml_str(s: &str) -> String {
    let plain = !s.is_empty()
        && s.trim() == s
        && !s.starts_with(|c: char| "[]{}\"'*&!|>%@`#,?:-".contains(c))
        && !s.contains(": ")
        && !s.contains(" #")
        && !s.ends_with(':')
        && !matches!(s.to_lowercase().as_str(), "true" | "false" | "yes" | "no" | "null" | "~" | "on" | "off")
        && s.parse::<f64>().is_err()
        && !regex::Regex::new(r"^\d{4}-\d{2}-\d{2}").unwrap().is_match(s);
    if plain {
        s.to_string()
    } else {
        format!("\"{}\"", s.replace('\\', "\\\\").replace('"', "\\\""))
    }
}

/// `[a, "[[b]]"]`
pub fn yaml_list(items: &[String]) -> String {
    format!("[{}]", items.iter().map(|i| yaml_str(i)).collect::<Vec<_>>().join(", "))
}

/// The line range of the front matter's fields (after the opening `---`, before the closing one).
fn front_range(lines: &[String]) -> Option<(usize, usize)> {
    if lines.first().map(|l| l.trim_end()) != Some("---") {
        return None;
    }
    let end = lines.iter().skip(1).position(|l| matches!(l.trim_end(), "---" | "..."))? + 1;
    Some((1, end))
}

fn split_lines(text: &str) -> Vec<String> {
    text.split_inclusive('\n').map(str::to_string).collect()
}

/// The top-level field `key` in front-matter lines: its line and how many continuation lines follow.
fn find_key(lines: &[String], (start, end): (usize, usize), key: &str) -> Option<(usize, usize)> {
    let at = (start..end).find(|&i| {
        let l = &lines[i];
        l.strip_prefix(key).is_some_and(|rest| rest.starts_with(':')) && !l.starts_with(' ')
    })?;
    let more = (at + 1..end).take_while(|&i| lines[i].starts_with(' ') || lines[i].starts_with("- ") || lines[i].trim().is_empty()).count();
    Some((at, more))
}

/// Sets a top-level field to a value written as YAML (replacing it, or adding it at the end).
pub fn set_field(text: &str, key: &str, yaml: &str) -> String {
    let mut lines = split_lines(text);
    let Some(range) = front_range(&lines) else { return text.to_string() };
    let line = format!("{key}: {yaml}\n");
    match find_key(&lines, range, key) {
        Some((at, more)) => {
            lines.splice(at..at + 1 + more, [line]);
        }
        None => lines.insert(range.1, line),
    }
    lines.concat()
}

/// Adds items missing from a list field, keeping the ones there. A single value becomes a list.
pub fn add_to_list(text: &str, key: &str, items: &[String]) -> String {
    if items.is_empty() {
        return text.to_string();
    }
    let current: Vec<String> = match crate::entries::split(text) {
        Ok((Some(m), _)) => match m.get(key) {
            Some(serde_yaml::Value::Sequence(s)) => s.iter().filter_map(value_to_plain).collect(),
            Some(v) => value_to_plain(v).into_iter().collect(),
            None => Vec::new(),
        },
        _ => return text.to_string(),
    };
    let mut all = current.clone();
    for i in items {
        let k = crate::graph::key(i);
        if !all.iter().any(|c| crate::graph::key(c) == k) {
            all.push(i.clone());
        }
    }
    if all == current {
        return text.to_string();
    }
    set_field(text, key, &yaml_list(&all))
}

// ---------- log.md ----------

pub const GENERATED_WIKI: &str = "cb wiki";

/// Whether a file was written by `cb wiki` (its front matter says `generated: cb wiki...`).
pub fn is_generated(text: &str) -> bool {
    crate::entries::split(text)
        .ok()
        .and_then(|(m, _)| m)
        .and_then(|m| m.get("generated").and_then(value_to_plain))
        .is_some_and(|g| g.starts_with(GENERATED_WIKI))
}

/// Appends `- [date] op | what` to data/wiki/log.md, creating it if missing. A hand-written log.md is left alone.
pub fn append_log(cfg: &Config, op: &str, what: &str) -> Result<()> {
    let path = cfg.base.join(wiki_rel(cfg)).join("log.md");
    let d = today();
    let text = match std::fs::read_to_string(&path) {
        Ok(t) if is_generated(&t) => set_field(&t, "updated", &d),
        Ok(_) => {
            println!("  ! {} was not written by cb wiki, so the run is not logged there", rel_to(&cfg.base, &path));
            return Ok(());
        }
        Err(_) => format!(
            "---\nid: wiki-log\ntype: log\ntitle: Wiki log\ncreated: {d}\nupdated: {d}\nsensitivity: personal\ngenerated: {GENERATED_WIKI}\n---\n\n\
             <!-- Written by `cb wiki`: append-only, one line per operation, newest last. -->\n\n# Wiki log\n\n"
        ),
    };
    let mut text = text;
    if !text.ends_with('\n') {
        text.push('\n');
    }
    text.push_str(&format!("- [{d}] {op} | {what}\n"));
    std::fs::create_dir_all(path.parent().expect("has a parent"))?;
    std::fs::write(&path, text).with_context(|| format!("cannot write {}", path.display()))
}

pub fn rel_to(base: &Path, p: &Path) -> String {
    p.strip_prefix(base).map(|r| r.to_string_lossy().replace('\\', "/")).unwrap_or_else(|_| p.display().to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn slugs() {
        assert_eq!(slug("Prefers morning workouts"), "prefers-morning-workouts");
        assert_eq!(slug("Café in São Paulo!"), "cafe-in-sao-paulo");
        assert_eq!(slug("one two three four five six seven eight nine ten"), "one-two-three-four-five-six-seven-eight");
        assert!(valid_id(&slug("Shed: Rakes & Wi-Fi")));
    }

    #[test]
    fn similar_names() {
        let s = |a: &str, b: &str| name_score(&tokens(a), &tokens(b));
        assert_eq!(s("Prefers morning workouts", "prefers morning workout"), 1.0);
        assert!(s("Prefers morning workouts", "Prefers mornign workouts") > 0.9, "a typo");
        assert!(s("The garden shed tools", "garden shed tools list") >= 0.8);
        assert!(s("Morning coffee", "Evening tea") < 0.3);
        assert!(edits_at_most_one("garden", "gardn") && !edits_at_most_one("garden", "grdn"));
        assert!(edits_at_most_one("garden", "gadren"), "a swap");
        assert!(!edits_at_most_one("garden", "gxrdxn"), "two changes");
    }

    #[test]
    fn front_matter_edits_keep_the_rest() {
        let t = "---\nid: a\ntitle: A\ntags: [x]\nabout:\n  - \"[[p]]\"\nupdated: 2026-01-01\n---\n\nBody: keep\n";
        let t2 = add_to_list(t, "tags", &["y".into(), "x".into()]);
        assert!(t2.contains("tags: [x, y]\n"), "{t2}");
        let t3 = add_to_list(&t2, "about", &["[[q]]".into(), "[[P]]".into()]);
        assert!(t3.contains("about: [\"[[p]]\", \"[[q]]\"]\nupdated"), "{t3}");
        let t4 = set_field(&t3, "updated", "2026-02-02");
        assert!(t4.contains("updated: 2026-02-02\n---\n\nBody: keep\n"), "{t4}");
        let t5 = add_to_list(&t4, "aliases", &["Old name".into()]);
        assert!(t5.contains("aliases: [Old name]\n---"), "{t5}");
        assert_eq!(yaml_str("a: b"), "\"a: b\"");
        assert_eq!(yaml_str("2026-01-01"), "\"2026-01-01\"");
        assert_eq!(yaml_str("plain words"), "plain words");
    }
}
