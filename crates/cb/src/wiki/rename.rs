//! `cb wiki rename <old> <new>`: an id changed everywhere at once, with a broken-link check after.
//!
//! The main path on machines without the Obsidian app. Dry run unless `--apply`.

use super::{add_to_list, set_field, valid_id, yaml_str, Wiki};
use crate::config::{value_to_plain, Config};
use crate::graph::{self, Graph};
use anyhow::{bail, Context, Result};
use regex::Regex;
use std::collections::BTreeSet;
use std::path::PathBuf;
use walkdir::WalkDir;

/// Applies `f` to the text outside fenced code blocks and inline code, where `[[...]]` is only an example.
fn map_outside_code(text: &str, mut f: impl FnMut(&str) -> String) -> String {
    let mut out = String::with_capacity(text.len());
    let mut fence: Option<String> = None;
    for line in text.split_inclusive('\n') {
        let t = line.trim_start();
        if let Some(fc) = &fence {
            if t.starts_with(fc.as_str()) {
                fence = None;
            }
            out.push_str(line);
            continue;
        }
        if t.starts_with("```") || t.starts_with("~~~") {
            fence = Some(t[..3].to_string());
            out.push_str(line);
            continue;
        }
        for (n, part) in line.split('`').enumerate() {
            if n > 0 {
                out.push('`');
            }
            if n % 2 == 0 {
                out.push_str(&f(part));
            } else {
                out.push_str(part);
            }
        }
    }
    out
}

/// Rewrites `[[old]]`, `[[old|label]]`, `[[old#heading]]` and path links `[[dir/old]]`. Returns the text and the count.
pub fn rewrite_links(text: &str, old_keys: &BTreeSet<String>, old_path: &str, new_id: &str, new_path: &str) -> (String, usize) {
    let re = Regex::new(r"\[\[([^\[\]|#]+)((?:#[^\[\]|]*)?(?:\|[^\[\]]*)?)\]\]").unwrap();
    let mut n = 0;
    let out = map_outside_code(text, |part| {
        re.replace_all(part, |c: &regex::Captures| {
            let target = graph::key(&c[1]);
            if target == old_path {
                n += 1;
                format!("[[{new_path}{}]]", &c[2])
            } else if old_keys.contains(&target) {
                n += 1;
                format!("[[{new_id}{}]]", &c[2])
            } else {
                c[0].to_string()
            }
        })
        .into_owned()
    });
    (out, n)
}

/// Every markdown file the rename may touch: the whole base except `lint.exclude` (so never sources/).
fn markdown_files(cfg: &Config) -> Vec<PathBuf> {
    let excluded: Vec<PathBuf> = cfg.get_list("lint.exclude").iter().map(|e| cfg.base.join(e.trim_matches('/'))).collect();
    WalkDir::new(&cfg.base)
        .follow_links(false)
        .sort_by_file_name()
        .into_iter()
        .filter_entry(|e| !excluded.iter().any(|x| e.path() == x))
        .filter_map(Result::ok)
        .filter(|e| e.file_type().is_file() && e.file_name().to_string_lossy().ends_with(".md"))
        .map(|e| e.into_path())
        .collect()
}

fn broken(g: &Graph) -> BTreeSet<(String, String)> {
    let mut out = BTreeSet::new();
    for (i, links) in g.out.iter().enumerate() {
        for l in links.iter().filter(|l| l.target.is_none()) {
            out.insert((g.entries[i].rel.clone(), graph::key(&l.raw)));
        }
    }
    out
}

pub fn run(cfg: &Config, old: &str, new: &str, title: Option<&str>, apply: bool) -> Result<bool> {
    let w = Wiki::load(cfg);
    let g = Graph::build(&w.scan.entries);
    let Some(i) = g.by_id(old) else { bail!("no entry has the id `{old}`; `cb wiki query {old}` searches for it") };
    let e = &w.scan.entries[i];
    let ty = e.type_name().unwrap_or("");
    if matches!(ty, "type" | "relation") {
        bail!("`{old}` defines a {ty}; renaming it means changing every entry that uses it, which cb wiki rename does not do");
    }
    if let Some(f) = w.scan.registry.resolve(ty).and_then(|r| r.file) {
        bail!("a `{ty}` entry is always named {f}, so its id is not its file name; edit its id by hand");
    }
    if !valid_id(new) {
        bail!("{new:?} is not an id: lowercase letters, digits and single hyphens");
    }
    if let Some(j) = g.resolve(new) {
        if j != i {
            bail!("`{new}` already names {}; choose another id", w.scan.entries[j].rel);
        }
    }
    let old_id = e.id().unwrap_or(old).to_string();
    let old_rel = e.rel.clone();
    let dir = old_rel.rsplit_once('/').map(|(d, _)| format!("{d}/")).unwrap_or_default();
    let new_rel = format!("{dir}{new}.md");
    if cfg.base.join(&new_rel).exists() {
        bail!("{new_rel} already exists");
    }
    let old_keys: BTreeSet<String> = [graph::key(&old_id), graph::key(e.stem())].into_iter().collect();
    let old_path = graph::key(&old_rel);
    let new_path = new_rel.trim_end_matches(".md").to_string();

    // The changes, worked out in full before anything is written.
    let mut changes: Vec<(PathBuf, String, usize)> = Vec::new();
    for path in markdown_files(cfg) {
        let Ok(text) = std::fs::read_to_string(&path) else { continue };
        let (mut out, n) = rewrite_links(&text, &old_keys, &old_path, new, &new_path);
        let rel = super::rel_to(&cfg.base, &path);
        if rel == old_rel {
            out = set_field(&out, "id", new);
            if let Some(t) = title {
                let old_title = e.field("title").and_then(value_to_plain).unwrap_or_default();
                out = set_field(&out, "title", &yaml_str(t));
                if !old_title.is_empty() && old_title != t {
                    out = add_to_list(&out, "aliases", &[old_title]);
                }
            }
            out = set_field(&out, "updated", &crate::util::today());
        }
        if out != text {
            changes.push((path, out, n));
        }
    }

    let verb = if apply { "now: " } else { "would " };
    let what = format!("{old_rel} to {new_rel} (id `{old_id}` to `{new}`)");
    if apply {
        println!("Renaming {what}");
    } else {
        println!("Dry run: would rename {what}");
    }
    if let Some(t) = title {
        println!("  {verb}set its title to {t:?}, keeping the old title in `aliases`");
    }
    let total: usize = changes.iter().map(|c| c.2).sum();
    for (path, _, n) in &changes {
        if *n > 0 {
            println!("  {verb}change {n} link{} in {}", if *n == 1 { "" } else { "s" }, super::rel_to(&cfg.base, path));
        }
    }
    println!("{total} links in {} files.", changes.iter().filter(|c| c.2 > 0).count());
    if !apply {
        println!("Nothing changed. Run again with --apply to make the change.");
        return Ok(true);
    }

    let before = broken(&g);
    for (path, text, _) in &changes {
        std::fs::write(path, text).with_context(|| format!("cannot write {}", path.display()))?;
    }
    std::fs::rename(cfg.base.join(&old_rel), cfg.base.join(&new_rel)).with_context(|| format!("cannot rename {old_rel}"))?;
    super::append_log(cfg, "rename", &format!("{old_id} → {new}"))?;

    // The broken-link check: nothing may point at the old id, and nothing newly broken.
    let after_scan = crate::lint::scan(cfg);
    let g2 = Graph::build(&after_scan.entries);
    let after = broken(&g2);
    let new_broken: Vec<&(String, String)> = after.iter().filter(|b| !before.contains(b)).collect();
    let still_old: Vec<&(String, String)> = after.iter().filter(|(_, k)| old_keys.contains(k)).collect();
    if new_broken.is_empty() && still_old.is_empty() {
        println!("Done. Broken-link check: no link points at `{old_id}` and no link broke ({} broken before and after).", after.len());
        Ok(true)
    } else {
        println!("Done, but the broken-link check found links that point at no entry:");
        for (p, k) in new_broken.iter().chain(still_old.iter()) {
            println!("  {p}: [[{k}]]");
        }
        Ok(false)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rewrites_every_link_form_outside_code() {
        let keys: BTreeSet<String> = ["old-one".to_string()].into_iter().collect();
        let text = "See [[old-one]], [[Old-One|the old]], [[old-one#Part]] and [[data/wiki/entries/old-one]].\n\
                    Not [[old-one-two]] nor `[[old-one]]`.\n```\n[[old-one]]\n```\nfield: \"[[old-one]]\"\n";
        let (out, n) = rewrite_links(text, &keys, "data/wiki/entries/old-one", "new-one", "data/wiki/entries/new-one");
        assert_eq!(n, 5, "{out}");
        assert!(out.contains("See [[new-one]], [[new-one|the old]], [[new-one#Part]] and [[data/wiki/entries/new-one]]."));
        assert!(out.contains("Not [[old-one-two]] nor `[[old-one]]`."));
        assert!(out.contains("```\n[[old-one]]\n```"));
        assert!(out.contains("field: \"[[new-one]]\""));
    }
}
