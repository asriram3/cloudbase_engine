//! `cb wiki query` and `cb wiki show`: the base as a database of entries, and one entry with its graph.

use super::Wiki;
use crate::config::{value_to_plain, Config};
use crate::entries::Entry;
use crate::graph::{self, Graph};
use anyhow::{bail, Result};
use clap::Args;
use serde_json::{json, Value as Json};
use serde_yaml::Value;
use std::collections::BTreeMap;

#[derive(Args)]
pub struct QueryArgs {
    /// Words that must all appear in the id, title, aliases, tags or text.
    pub text: Option<String>,
    /// Only entries of this type or its subtypes; repeat for any of several.
    #[arg(long = "type", short = 't')]
    pub types: Vec<String>,
    /// A field test: `field=value` (a list holds it; a link points at it), `field!=value`, `field` (is set) or `!field` (is not). Repeatable.
    #[arg(long = "where", short = 'w', value_name = "TEST")]
    pub wheres: Vec<String>,
    /// Only entries with this tag; repeatable (all must match).
    #[arg(long)]
    pub tag: Vec<String>,
    /// Only entries in this area; repeatable (all must match).
    #[arg(long)]
    pub area: Vec<String>,
    /// Only entries that link to this one, in any field or the text.
    #[arg(long, value_name = "ID")]
    pub links_to: Option<String>,
    /// Only entries whose `about` links to this one.
    #[arg(long, value_name = "ID")]
    pub about: Option<String>,
    /// Only entries in data/wiki/entries/; otherwise the whole base.
    #[arg(long)]
    pub wiki: bool,
    /// Leave out entries above this sensitivity: open, personal or private.
    #[arg(long)]
    pub clearance: Option<String>,
    #[arg(long)]
    pub limit: Option<usize>,
    /// Print entries as JSON, with their fields and computed reverse relationships.
    #[arg(long)]
    pub json: bool,
}

fn rank(s: &str) -> u8 {
    match s {
        "open" => 0,
        "personal" => 1,
        _ => 2,
    }
}

/// Whether a field value matches a wanted value: equal text, a list holding it, or a link to the same entry.
fn value_matches(v: &Value, want: &str, g: &Graph) -> bool {
    match v {
        Value::Sequence(s) => s.iter().any(|x| value_matches(x, want, g)),
        other => {
            let Some(text) = value_to_plain(other) else { return false };
            if text.eq_ignore_ascii_case(want.trim()) {
                return true;
            }
            let links = crate::entries::links_in(&text);
            if links.is_empty() {
                return false;
            }
            let want_target = g.resolve(want);
            links.iter().any(|l| {
                graph::key(l) == graph::key(want.trim_start_matches("[[").trim_end_matches("]]"))
                    || (want_target.is_some() && g.resolve(l) == want_target)
            })
        }
    }
}

fn test(e: &Entry, t: &str, g: &Graph) -> bool {
    if let Some(field) = t.strip_prefix('!') {
        return e.field(field.trim()).is_none_or(Value::is_null);
    }
    if let Some((k, v)) = t.split_once("!=") {
        return !e.field(k.trim()).is_some_and(|x| value_matches(x, v, g));
    }
    if let Some((k, v)) = t.split_once('=') {
        return e.field(k.trim()).is_some_and(|x| value_matches(x, v, g));
    }
    e.field(t.trim()).is_some_and(|x| !x.is_null())
}

pub fn run(cfg: &Config, a: QueryArgs) -> Result<bool> {
    let w = Wiki::load(cfg);
    let reg = &w.scan.registry;
    for t in &a.types {
        if !reg.types.contains_key(t) {
            bail!("`{t}` is not a type; `cb types` lists them");
        }
    }
    let g = Graph::build(&w.scan.entries);
    let target = |id: &str| -> Result<usize> {
        match g.resolve(id) {
            Some(i) => Ok(i),
            None => bail!("no entry is called `{id}`"),
        }
    };
    let links_to = a.links_to.as_deref().map(target).transpose()?;
    let about = a.about.as_deref().map(target).transpose()?;
    let default_sens = cfg.get_str("sensitivity.default").unwrap_or_else(|| "personal".into());
    let words: Vec<String> = a.text.as_deref().unwrap_or("").split_whitespace().map(str::to_lowercase).collect();

    let mut hits: Vec<usize> = Vec::new();
    for (i, e) in w.scan.entries.iter().enumerate() {
        if e.front.is_none() || (a.wiki && !w.is_wiki_entry(e)) {
            continue;
        }
        let ty = e.type_name().unwrap_or("");
        if !a.types.is_empty() && !a.types.iter().any(|t| reg.is_a(ty, t)) {
            continue;
        }
        if let Some(c) = &a.clearance {
            let s = e
                .str_field("sensitivity")
                .map(str::to_string)
                .unwrap_or_else(|| reg.resolve(ty).and_then(|r| r.default_sensitivity).unwrap_or_else(|| default_sens.clone()));
            if rank(&s) > rank(c) {
                continue;
            }
        }
        if !a.tag.iter().all(|t| e.field("tags").is_some_and(|v| value_matches(v, t, &g))) {
            continue;
        }
        if !a.area.iter().all(|t| e.field("areas").is_some_and(|v| value_matches(v, t, &g))) {
            continue;
        }
        if !a.wheres.iter().all(|t| test(e, t, &g)) {
            continue;
        }
        if let Some(t) = links_to {
            if !g.out[i].iter().any(|l| l.target == Some(t)) {
                continue;
            }
        }
        if let Some(t) = about {
            if !g.out[i].iter().any(|l| l.target == Some(t) && l.field.as_deref() == Some("about")) {
                continue;
            }
        }
        if !words.is_empty() {
            let mut hay = super::names(e).join(" ");
            if let Some(v) = e.field("tags") {
                hay.push(' ');
                hay.push_str(&serde_yaml::to_string(v).unwrap_or_default());
            }
            hay.push(' ');
            hay.push_str(&e.body);
            let hay = hay.to_lowercase();
            if !words.iter().all(|wd| hay.contains(wd.as_str())) {
                continue;
            }
        }
        hits.push(i);
    }
    hits.sort_by(|x, y| w.scan.entries[*x].id().cmp(&w.scan.entries[*y].id()));
    let total = hits.len();
    if let Some(n) = a.limit {
        hits.truncate(n);
    }

    if a.json {
        let out: Vec<Json> = hits.iter().map(|&i| entry_json(&w, &g, i)).collect();
        println!("{}", serde_json::to_string_pretty(&out)?);
        return Ok(true);
    }
    if hits.is_empty() {
        println!("No entries match.");
        return Ok(true);
    }
    let width = hits.iter().map(|&i| w.scan.entries[i].id().unwrap_or("").len()).max().unwrap_or(2).clamp(2, 40);
    println!("{:<width$} {:<12} {:<50} PATH", "ID", "TYPE", "TITLE");
    for &i in &hits {
        let e = &w.scan.entries[i];
        let title: String = e.field("title").and_then(value_to_plain).unwrap_or_default();
        let title = if title.chars().count() > 50 { format!("{}…", title.chars().take(49).collect::<String>()) } else { title };
        println!("{:<width$} {:<12} {:<50} {}", e.id().unwrap_or("?"), e.type_name().unwrap_or("?"), title, e.rel);
    }
    if total > hits.len() {
        println!("({} of {total} shown; raise --limit to see more)", hits.len());
    } else {
        println!("({total} {})", if total == 1 { "entry" } else { "entries" });
    }
    Ok(true)
}

/// What links to entry `i`, grouped by the reverse name of the relationship (`mentioned_by` for body links).
fn reverses(w: &Wiki, g: &Graph, i: usize) -> BTreeMap<String, Vec<String>> {
    let mut out: BTreeMap<String, Vec<String>> = BTreeMap::new();
    for (src, field) in &g.incoming[i] {
        let name = match field {
            None => "mentioned_by".to_string(),
            Some(f) => match w.scan.registry.relations.get(f) {
                Some(rel) => rel.reverse_name(),
                None => format!("{f} (from)"),
            },
        };
        let id = w.scan.entries[*src].id().unwrap_or(&w.scan.entries[*src].rel).to_string();
        let list = out.entry(name).or_default();
        if !list.contains(&id) {
            list.push(id);
        }
    }
    out
}

fn entry_json(w: &Wiki, g: &Graph, i: usize) -> Json {
    let e = &w.scan.entries[i];
    let fields = e.front.as_ref().map(|m| serde_json::to_value(m).unwrap_or(Json::Null)).unwrap_or(Json::Null);
    json!({
        "id": e.id(),
        "type": e.type_name(),
        "title": e.field("title").and_then(value_to_plain),
        "path": e.rel,
        "fields": fields,
        "reverses": reverses(w, g, i),
    })
}

pub fn show(cfg: &Config, id: &str, as_json: bool) -> Result<bool> {
    let w = Wiki::load(cfg);
    let g = Graph::build(&w.scan.entries);
    let Some(i) = g.by_id(id).or_else(|| g.resolve(id)) else { bail!("no entry is called `{id}`; `cb wiki query {id}` searches") };
    if as_json {
        println!("{}", serde_json::to_string_pretty(&entry_json(&w, &g, i))?);
        return Ok(true);
    }
    let e = &w.scan.entries[i];
    let ty = e.type_name().unwrap_or("?");
    let chain = w.scan.registry.resolve(ty).map(|r| r.chain.join(" < ")).unwrap_or_else(|| format!("{ty} (not a registered type)"));
    println!("{} ({})", e.field("title").and_then(value_to_plain).unwrap_or_default(), e.id().unwrap_or("?"));
    println!("path:  {}", e.rel);
    println!("type:  {chain}");
    if let Some(front) = &e.front {
        let mut rels = Vec::new();
        println!("fields:");
        for (k, v) in front {
            let Some(k) = k.as_str() else { continue };
            if matches!(k, "id" | "type" | "title") {
                continue;
            }
            let shown = serde_json::to_string(v).unwrap_or_default();
            if w.scan.registry.relations.contains_key(k) {
                rels.push((k.to_string(), shown));
            } else {
                println!("  {k:<14} {shown}");
            }
        }
        if !rels.is_empty() {
            println!("relationships:");
            for (k, v) in rels {
                println!("  {k:<14} {v}");
            }
        }
    }
    let rev = reverses(&w, &g, i);
    if !rev.is_empty() {
        println!("computed reverses (links from other entries):");
        for (k, ids) in rev {
            println!("  {k:<14} {}", ids.join(", "));
        }
    }
    let broken: Vec<&str> = g.out[i].iter().filter(|l| l.target.is_none()).map(|l| l.raw.as_str()).collect();
    if !broken.is_empty() {
        println!("broken links:  {}", broken.join(", "));
    }
    Ok(true)
}
