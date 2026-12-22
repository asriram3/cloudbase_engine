//! `cb wiki capture`: one small entry straight into data/wiki/entries/, after a duplicate check.

use super::{add_to_list, as_link, names, set_field, similarity, slug, tokens, valid_id, yaml_list, yaml_str, Wiki};
use crate::config::Config;
use crate::entries;
use crate::graph::Graph;
use crate::lint::{self, Scan};
use crate::report::{Finding, Level};
use crate::types::Registry;
use crate::util::today;
use anyhow::{bail, Context, Result};
use clap::Args;
use serde_json::json;
use std::io::Read;

#[derive(Args)]
pub struct CaptureArgs {
    /// The entry's title: one specific thing, e.g. "Prefers morning workouts".
    pub title: String,
    /// The entry's text. Or --stdin.
    pub text: Option<String>,
    /// Read the text from standard input.
    #[arg(long)]
    pub stdin: bool,
    /// The entry's type, e.g. preference, person, place (`cb types` lists them). Not needed with --update.
    #[arg(long = "type", short = 't')]
    pub ty: Option<String>,
    /// What the entry is about (an id); repeatable.
    #[arg(long)]
    pub about: Vec<String>,
    /// A related entry (an id); repeatable.
    #[arg(long)]
    pub related: Vec<String>,
    /// Any other relationship, e.g. --link lives_in=some-city; repeatable.
    #[arg(long = "link", value_name = "RELATION=ID")]
    pub links: Vec<String>,
    #[arg(long)]
    pub tag: Vec<String>,
    /// A life area, e.g. health; areas in wiki.draft_areas make the entry a private draft.
    #[arg(long)]
    pub area: Vec<String>,
    /// Another name for it; repeatable.
    #[arg(long)]
    pub alias: Vec<String>,
    /// Where it came from, e.g. data/wiki/sources/research/x.md; repeatable.
    #[arg(long)]
    pub source: Vec<String>,
    /// open, personal or private. Otherwise the type's default, then sensitivity.default.
    #[arg(long)]
    pub sensitivity: Option<String>,
    /// Any other field, e.g. --field significance=high; the value is read as YAML. Repeatable.
    #[arg(long = "field", value_name = "KEY=VALUE")]
    pub fields: Vec<String>,
    /// The id to use instead of one made from the title.
    #[arg(long)]
    pub id: Option<String>,
    /// Mark it a draft that waits for the user's approval.
    #[arg(long)]
    pub draft: bool,
    /// Mark it inferred: suggested by an agent, not the user's own words. Inferred entries are drafts.
    #[arg(long)]
    pub inferred: bool,
    /// Write a new entry even though it looks like a duplicate.
    #[arg(long, conflicts_with = "update")]
    pub force: bool,
    /// Add to this existing entry instead: the text is appended and the links, tags and aliases merged.
    #[arg(long, value_name = "ID")]
    pub update: Option<String>,
    /// Show what would be written, and write nothing.
    #[arg(long)]
    pub dry_run: bool,
    #[arg(long)]
    pub json: bool,
}

struct Plan {
    relations: Vec<(String, Vec<String>)>,
    tags: Vec<String>,
    areas: Vec<String>,
    aliases: Vec<String>,
    sources: Vec<String>,
    fields: Vec<(String, String)>,
}

fn key_value(s: &str, what: &str) -> Result<(String, String)> {
    match s.split_once('=') {
        Some((k, v)) if !k.trim().is_empty() => Ok((k.trim().to_string(), v.trim().to_string())),
        _ => bail!("{what} {s:?} is not KEY=VALUE"),
    }
}

fn plan(a: &CaptureArgs) -> Result<Plan> {
    let mut relations: Vec<(String, Vec<String>)> = Vec::new();
    let mut add = |rel: &str, target: &str| {
        let link = as_link(target);
        match relations.iter_mut().find(|(r, _)| r == rel) {
            Some((_, v)) => v.push(link),
            None => relations.push((rel.to_string(), vec![link])),
        }
    };
    for x in &a.about {
        add("about", x);
    }
    for x in &a.related {
        add("related", x);
    }
    for l in &a.links {
        let (rel, target) = key_value(l, "--link")?;
        add(&rel, &target);
    }
    let fields = a.fields.iter().map(|f| key_value(f, "--field")).collect::<Result<Vec<_>>>()?;
    Ok(Plan { relations, tags: a.tag.clone(), areas: a.area.clone(), aliases: a.alias.clone(), sources: a.source.clone(), fields })
}

pub fn run(cfg: &Config, a: CaptureArgs) -> Result<bool> {
    let w = Wiki::load(cfg);
    let mut text = a.text.clone().unwrap_or_default();
    if a.stdin {
        std::io::stdin().read_to_string(&mut text).context("cannot read standard input")?;
    }
    let text = text.trim().to_string();
    let p = plan(&a)?;
    for (rel, _) in &p.relations {
        if !w.scan.registry.relations.contains_key(rel) && !matches!(rel.as_str(), "about" | "related") {
            bail!("`{rel}` is not a relationship; `cb types` lists them, and a new one is defined in data/types/relations/{rel}.md");
        }
    }
    if let Some(s) = &a.sensitivity {
        if !matches!(s.as_str(), "open" | "personal" | "private") {
            bail!("--sensitivity is open, personal or private, not {s:?}");
        }
    }
    let graph = Graph::build(&w.scan.entries);
    for (_, targets) in &p.relations {
        for t in targets {
            if graph.resolve(t).is_none() {
                println!("  ! {t} points at no entry yet; capture it too, or fix the id");
            }
        }
    }
    match &a.update {
        Some(id) => update(&w, &graph, id, &a, &p, &text),
        None => create(&w, &graph, &a, &p, &text),
    }
}

fn draft_areas(cfg: &Config) -> Vec<String> {
    match cfg.get("wiki.draft_areas") {
        Some(_) => cfg.get_list("wiki.draft_areas"),
        None => vec!["health".into(), "finance".into()],
    }
}

fn create(w: &Wiki, graph: &Graph, a: &CaptureArgs, p: &Plan, text: &str) -> Result<bool> {
    let reg = &w.scan.registry;
    let Some(ty) = a.ty.as_deref() else { bail!("--type is needed for a new entry, e.g. --type preference (`cb types` lists them)") };
    let Some(resolved) = reg.resolve(ty) else {
        bail!("`{ty}` is not a type{}; `cb types` lists them, and a new one is defined in data/types/{ty}.md", suggest(reg, ty))
    };

    // Possible duplicates: entries whose names look like this one's.
    let mut mine = vec![tokens(&a.title)];
    mine.extend(p.aliases.iter().map(|x| tokens(x)));
    if let Some(id) = &a.id {
        mine.push(tokens(&id.replace('-', " ")));
    }
    let threshold = super::duplicate_threshold(w.cfg);
    let mut dups: Vec<(f64, usize)> = w
        .scan
        .entries
        .iter()
        .enumerate()
        .filter(|(_, e)| e.front.is_some() && e.type_name() != Some("type") && e.type_name() != Some("relation"))
        .map(|(i, e)| (similarity(&mine, &names(e).iter().map(|n| tokens(n)).collect::<Vec<_>>()), i))
        .filter(|(s, _)| *s >= threshold)
        .collect();
    dups.sort_by(|x, y| y.0.total_cmp(&x.0));
    dups.truncate(5);
    let dup_json: Vec<_> = dups
        .iter()
        .map(|(s, i)| {
            let e = &w.scan.entries[*i];
            json!({ "id": e.id(), "type": e.type_name(), "title": e.str_field("title"), "path": e.rel, "score": (s * 100.0).round() / 100.0 })
        })
        .collect();
    if !dups.is_empty() && !a.force {
        if a.json {
            println!("{}", serde_json::to_string_pretty(&json!({ "action": "refused", "duplicates": dup_json }))?);
        } else {
            println!("Not written: these entries look like the same thing:");
            for (s, i) in &dups {
                let e = &w.scan.entries[*i];
                println!(
                    "  {:<32} {:<12} {}  ({}%)",
                    e.id().unwrap_or("?"),
                    e.type_name().unwrap_or("?"),
                    e.str_field("title").unwrap_or(""),
                    (s * 100.0).round()
                );
            }
            println!("\nAdd to one with --update <id>, or, if this is really something else, write it anyway with --force.");
        }
        return Ok(false);
    }

    // The id: from the title, with a qualifier only on a clash.
    let taken = |id: &str| graph.resolve(id).is_some();
    let id = match &a.id {
        Some(id) => {
            if !valid_id(id) {
                bail!("--id {id:?} is not an id: lowercase letters, digits and single hyphens");
            }
            if taken(id) {
                bail!("the id `{id}` is taken; choose a more specific one");
            }
            id.clone()
        }
        None => {
            let base = slug(&a.title);
            if base.is_empty() {
                bail!("cannot make an id from the title {:?}; give one with --id", a.title);
            }
            let mut id = base.clone();
            if taken(&id) {
                id = format!("{base}-{ty}");
            }
            let mut n = 2;
            while taken(&id) {
                id = format!("{base}-{n}");
                n += 1;
            }
            id
        }
    };

    let drafty: Vec<String> = draft_areas(w.cfg).into_iter().filter(|x| p.areas.contains(x)).collect();
    let draft = a.draft || a.inferred || !drafty.is_empty();
    let default_sens = w.cfg.get_str("sensitivity.default").unwrap_or_else(|| "personal".into());
    let sensitivity = a.sensitivity.clone().unwrap_or_else(|| {
        if !drafty.is_empty() {
            "private".into()
        } else {
            resolved.default_sensitivity.clone().unwrap_or(default_sens)
        }
    });

    let d = today();
    let mut fm =
        format!("---\nid: {id}\ntype: {ty}\ntitle: {}\ncreated: {d}\nupdated: {d}\nsensitivity: {sensitivity}\n", yaml_str(&a.title));
    if draft {
        fm.push_str("draft: true\n");
    }
    if a.inferred {
        fm.push_str("inferred: true\n");
    }
    for (k, v) in [("areas", &p.areas), ("tags", &p.tags), ("aliases", &p.aliases), ("sources", &p.sources)] {
        if !v.is_empty() {
            fm.push_str(&format!("{k}: {}\n", yaml_list(v)));
        }
    }
    for (rel, links) in &p.relations {
        fm.push_str(&format!("{rel}: {}\n", yaml_list(links)));
    }
    for (k, v) in &p.fields {
        fm.push_str(&format!("{k}: {v}\n"));
    }
    let mut doc = format!("{fm}---\n\n# {}\n", a.title);
    if !text.is_empty() {
        doc.push_str(&format!("\n{text}\n"));
    }
    let rel = format!("{}/{id}.md", w.entries_rel());

    // Check it as cb lint would, before anything is written.
    let problems = check_new(w, &rel, &doc);
    let errors: Vec<&Finding> = problems.iter().filter(|f| f.level == Level::Error).collect();
    if !errors.is_empty() {
        for f in &errors {
            println!("  error {} [{}]", f.message, f.rule);
        }
        println!("Not written: fix the above (a missing field is set with --field key=value).");
        return Ok(false);
    }
    let action = if a.dry_run { "would-create" } else { "created" };
    if !a.dry_run {
        let path = w.cfg.base.join(&rel);
        std::fs::create_dir_all(path.parent().expect("has a parent"))?;
        std::fs::write(&path, &doc).with_context(|| format!("cannot write {}", path.display()))?;
    }
    if a.json {
        let out = json!({ "action": action, "id": id, "path": rel, "draft": draft, "sensitivity": sensitivity, "duplicates": dup_json });
        println!("{}", serde_json::to_string_pretty(&out)?);
        return Ok(true);
    }
    if a.dry_run {
        println!("Would write {rel}:\n\n{doc}");
    } else {
        println!("Wrote {rel} ({ty}, {sensitivity}{})", if draft { ", draft" } else { "" });
    }
    if !drafty.is_empty() {
        println!("  It is a private draft: entries in {} wait for the user's approval (wiki.draft_areas).", drafty.join(", "));
    }
    for f in problems.iter().filter(|f| f.level == Level::Warning) {
        println!("  warning {} [{}]", f.message, f.rule);
    }
    Ok(true)
}

fn update(w: &Wiki, graph: &Graph, id: &str, a: &CaptureArgs, p: &Plan, text: &str) -> Result<bool> {
    let Some(i) = graph.by_id(id) else { bail!("no entry has the id `{id}`; `cb wiki query {id}` searches for it") };
    let e = &w.scan.entries[i];
    if let Some(ty) = &a.ty {
        if e.type_name() != Some(ty.as_str()) {
            bail!("`{id}` is a `{}`, not a `{ty}`", e.type_name().unwrap_or("?"));
        }
    }
    let path = w.cfg.base.join(&e.rel);
    let old = std::fs::read_to_string(&path).with_context(|| format!("cannot read {}", path.display()))?;
    let mut doc = old.clone();
    for (rel, links) in &p.relations {
        doc = add_to_list(&doc, rel, links);
    }
    for (k, v) in [("areas", &p.areas), ("tags", &p.tags), ("aliases", &p.aliases), ("sources", &p.sources)] {
        doc = add_to_list(&doc, k, v);
    }
    for (k, v) in &p.fields {
        doc = set_field(&doc, k, v);
    }
    if a.inferred {
        doc = set_field(&doc, "inferred", "true");
    }
    if a.draft || a.inferred || draft_areas(w.cfg).iter().any(|x| p.areas.contains(x)) {
        doc = set_field(&doc, "draft", "true");
    }
    if let Some(s) = &a.sensitivity {
        doc = set_field(&doc, "sensitivity", s);
    }
    if !text.is_empty() {
        if !doc.ends_with('\n') {
            doc.push('\n');
        }
        doc.push_str(&format!("\n{text}\n"));
    }
    if doc == old {
        println!("{} already holds all of that; nothing changed.", e.rel);
        return Ok(true);
    }
    doc = set_field(&doc, "updated", &today());
    let problems = check_new(w, &e.rel, &doc);
    let errors: Vec<&Finding> = problems.iter().filter(|f| f.level == Level::Error).collect();
    if !errors.is_empty() {
        for f in &errors {
            println!("  error {} [{}]", f.message, f.rule);
        }
        println!("Not written: the update would break the entry.");
        return Ok(false);
    }
    let action = if a.dry_run { "would-update" } else { "updated" };
    if !a.dry_run {
        std::fs::write(&path, &doc).with_context(|| format!("cannot write {}", path.display()))?;
    }
    if a.json {
        println!("{}", serde_json::to_string_pretty(&json!({ "action": action, "id": e.id(), "path": e.rel }))?);
    } else if a.dry_run {
        println!("Would update {}:\n\n{doc}", e.rel);
    } else {
        println!("Updated {}", e.rel);
    }
    Ok(true)
}

/// cb lint's findings for one entry, as if it were already in the base.
fn check_new(w: &Wiki, rel: &str, doc: &str) -> Vec<Finding> {
    let mut list: Vec<entries::Entry> = w.scan.entries.iter().filter(|e| e.rel != rel).cloned().collect();
    list.push(entries::parse(rel.to_string(), doc));
    let scan = Scan { registry: Registry::load(&list), entries: list };
    lint::lint(&scan, w.cfg).into_iter().filter(|f| f.path.as_deref() == Some(rel) && f.level != Level::Info).collect()
}

fn suggest(reg: &Registry, ty: &str) -> String {
    let t = tokens(&ty.replace('-', " "));
    let close: Vec<&String> = reg.types.keys().filter(|k| super::name_score(&t, &tokens(&k.replace('-', " "))) >= 0.5).collect();
    if close.is_empty() {
        String::new()
    } else {
        format!(" (did you mean {}?)", close.iter().map(|c| format!("`{c}`")).collect::<Vec<_>>().join(", "))
    }
}
