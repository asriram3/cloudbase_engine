//! `cb wiki lint`: the wiki's own checks, on top of `cb lint`. It reports; it never changes a file.

use super::{names, similarity, tokens, Wiki};
use crate::config::Config;
use crate::graph::Graph;
use crate::report::{self, count, Finding, Level};
use std::collections::BTreeSet;

pub fn findings(w: &Wiki) -> Vec<Finding> {
    let mut out = Vec::new();
    let entries = &w.scan.entries;
    let reg = &w.scan.registry;
    let g = Graph::build(entries);
    let wiki: Vec<usize> = (0..entries.len()).filter(|&i| w.is_wiki_entry(&entries[i]) && entries[i].front.is_some()).collect();
    let max_words = w.cfg.get("wiki.max_words").and_then(|v| v.as_u64()).unwrap_or(400) as usize;
    let threshold = super::duplicate_threshold(w.cfg);

    // likely duplicates: names that look alike
    let name_sets: Vec<Vec<BTreeSet<String>>> = wiki.iter().map(|&i| names(&entries[i]).iter().map(|n| tokens(n)).collect()).collect();
    for a in 0..wiki.len() {
        for b in a + 1..wiki.len() {
            let s = similarity(&name_sets[a], &name_sets[b]);
            if s >= threshold {
                let (ea, eb) = (&entries[wiki[a]], &entries[wiki[b]]);
                out.push(Finding::warning(
                    "duplicate",
                    Some(&ea.rel),
                    format!(
                        "looks like the same thing as `{}` ({}%): merge them (keep one, add the other's names to `aliases`, `cb wiki rename` if the id changes), or make the titles more specific",
                        eb.id().unwrap_or(&eb.rel),
                        (s * 100.0).round()
                    ),
                ));
            }
        }
    }

    for &i in &wiki {
        let e = &entries[i];
        let path = Some(e.rel.as_str());
        if g.degree(i) == 0 {
            out.push(Finding::info("orphan", path, "links to nothing and nothing links to it: link it to what it is about"));
        }
        let mut seen = BTreeSet::new();
        for l in &g.out[i] {
            if l.target.is_none() && seen.insert(crate::graph::key(&l.raw)) {
                out.push(Finding::warning("broken-link", path, format!("[[{}]] points at no entry", l.raw)));
            }
        }
        let words = crate::entries::strip_code(&e.body).split_whitespace().count();
        let sections = e.body.lines().filter(|l| l.starts_with("## ")).count();
        if words > max_words {
            out.push(Finding::warning(
                "oversized",
                path,
                format!(
                    "{words} words{}: split it into smaller linked entries, one thing each (wiki.max_words is {max_words})",
                    if sections > 1 { format!(" in {sections} sections") } else { String::new() }
                ),
            ));
        }
        if e.field("draft").and_then(|v| v.as_bool()) == Some(true) {
            let why = if e.field("inferred").and_then(|v| v.as_bool()) == Some(true) { "an inferred draft" } else { "a draft" };
            out.push(Finding::info("draft", path, format!("{why}: waits for the user's approval")));
        }
    }

    // types and relations this base defined but nothing uses
    let used_types: BTreeSet<&str> = entries.iter().filter_map(|e| e.type_name()).collect();
    let used_fields: BTreeSet<&str> =
        entries.iter().filter_map(|e| e.front.as_ref()).flat_map(|m| m.keys().filter_map(|k| k.as_str())).collect();
    for t in reg.types.values().filter(|t| t.source != "engine") {
        let extended = reg.types.values().any(|o| o.extends.as_deref() == Some(t.id.as_str()));
        if !used_types.contains(t.id.as_str()) && !extended {
            out.push(Finding::info("unused-type", Some(&t.source), format!("no entry has type `{}`: use it or remove it", t.id)));
        }
    }
    for r in reg.relations.values().filter(|r| r.source != "engine") {
        if !used_fields.contains(r.id.as_str()) {
            out.push(Finding::info(
                "unused-relation",
                Some(&r.source),
                format!("no entry uses the relationship `{}`: use it or remove it", r.id),
            ));
        }
    }
    // overlapping types: a base type whose name looks like another type's
    let tnames: Vec<(&str, &str, Vec<BTreeSet<String>>)> = reg
        .types
        .values()
        .map(|t| {
            let mut n = vec![tokens(&t.id.replace('-', " "))];
            if let Some(title) = &t.title {
                n.push(tokens(title));
            }
            (t.id.as_str(), t.source.as_str(), n)
        })
        .collect();
    for a in 0..tnames.len() {
        for b in a + 1..tnames.len() {
            let ((ia, sa, na), (ib, sb, nb)) = (&tnames[a], &tnames[b]);
            if (*sa == "engine" && *sb == "engine") || similarity(na, nb) < 1.0 {
                continue;
            }
            let path = if *sa != "engine" { *sa } else { *sb };
            out.push(Finding::info(
                "overlapping-types",
                Some(path),
                format!("types `{ia}` and `{ib}` look like the same thing: merge them"),
            ));
        }
    }
    out
}

pub fn run(cfg: &Config, json: bool, strict: bool) -> anyhow::Result<bool> {
    let w = Wiki::load(cfg);
    let f = findings(&w);
    if json {
        report::print_json(&f)?;
    } else {
        let n = w.scan.entries.iter().filter(|e| w.is_wiki_entry(e)).count();
        println!("Checked {n} wiki entries in {}/ (cb lint checks every entry against its type).", w.entries_rel());
        report::print(&f, true);
    }
    Ok(!(strict && count(&f, Level::Warning) > 0))
}

/// A few words for `cb doctor`: (problems worth a warning, summary).
pub fn health(cfg: &Config) -> (bool, String) {
    let w = Wiki::load(cfg);
    let f = findings(&w);
    let n = w.scan.entries.iter().filter(|e| w.is_wiki_entry(e)).count();
    let by = |rule: &str| f.iter().filter(|x| x.rule == rule).count();
    let mut bits = vec![format!("{n} entries")];
    for (rule, what) in [
        ("duplicate", "likely duplicates"),
        ("broken-link", "broken links"),
        ("oversized", "oversized"),
        ("orphan", "orphans"),
        ("draft", "drafts waiting"),
    ] {
        let c = by(rule);
        if c > 0 {
            bits.push(format!("{c} {what}"));
        }
    }
    (by("duplicate") + by("broken-link") + by("oversized") > 0, format!("cb wiki lint: {}", bits.join(", ")))
}
