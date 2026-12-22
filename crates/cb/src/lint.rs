//! `cb lint`: checks every entry against its type, ids, dates and links.

use crate::config::{value_to_plain, Config};
use crate::entries::{self, Entry};
use crate::graph::Graph;
use crate::report::Finding;
use crate::types::{FieldSpec, Registry};
use regex::Regex;
use serde_yaml::Value;
use std::collections::{BTreeMap, BTreeSet};

pub struct Scan {
    pub entries: Vec<Entry>,
    pub registry: Registry,
}

pub fn scan(cfg: &Config) -> Scan {
    let entries = entries::scan(&cfg.base, &cfg.get_list("lint.exclude"), &cfg.get_list("lint.not_entries"));
    let registry = Registry::load(&entries);
    Scan { entries, registry }
}

pub fn lint(scan: &Scan, cfg: &Config) -> Vec<Finding> {
    let mut out = scan.registry.check();
    let id_re = Regex::new(r"^[a-z0-9]+(-[a-z0-9]+)*$").unwrap();
    let date_re = Regex::new(r"^\d{4}-\d{2}-\d{2}([T ]\d{2}:\d{2}(:\d{2})?(Z|[+-]\d{2}:?\d{2})?)?$").unwrap();

    // ids, file stems, paths and aliases that a [[link]] may point at
    let graph = Graph::build(&scan.entries);
    let mut by_id: BTreeMap<String, Vec<&str>> = BTreeMap::new();
    for e in &scan.entries {
        if let Some(id) = e.id() {
            by_id.entry(id.to_string()).or_default().push(&e.rel);
        }
    }
    for (id, paths) in &by_id {
        if paths.len() > 1 {
            for p in paths {
                out.push(Finding::error(
                    "duplicate-id",
                    Some(p),
                    format!(
                        "id `{id}` is also used by {}; ids must be unique across the base, so give one a more specific id",
                        others(paths, p)
                    ),
                ));
            }
        }
    }

    let default_sensitivity = cfg.get_str("sensitivity.default").unwrap_or_else(|| "personal".into());

    for (idx, e) in scan.entries.iter().enumerate() {
        let path = Some(e.rel.as_str());
        if let Some(problem) = &e.problem {
            out.push(Finding::error("front-matter", path, problem.clone()));
            continue;
        }
        let Some(front) = &e.front else {
            out.push(Finding::error(
                "no-front-matter",
                path,
                "has no front matter; every markdown file is an entry with id, type, title, created and updated",
            ));
            continue;
        };
        for k in front.keys() {
            if k.as_str().is_none() {
                out.push(Finding::error("bad-field", path, format!("field name {k:?} is not text")));
            }
        }

        let ty = e.type_name();
        let resolved = ty.and_then(|t| scan.registry.resolve(t));
        if let Some(t) = ty {
            if resolved.is_none() {
                out.push(Finding::warning(
                    "unknown-type",
                    path,
                    format!("type `{t}` is not registered; add a definition at data/types/{t}.md (`cb help entries`)"),
                ));
            }
        }
        let resolved = resolved.unwrap_or_else(|| scan.registry.resolve(crate::types::ROOT).expect("root type exists"));

        // required and recommended fields, with the kind's extras
        let mut required = resolved.required.clone();
        let mut recommended = resolved.recommended.clone();
        let mut fields = resolved.fields.clone();
        if !resolved.kinds.is_empty() {
            if let Some(kind) = e.field("kind") {
                let k = value_to_plain(kind).unwrap_or_default();
                match resolved.kinds.get(&k) {
                    Some(kd) => {
                        required.extend(kd.required.iter().cloned());
                        recommended.extend(kd.recommended.iter().cloned());
                        fields.extend(kd.fields.iter().map(|(a, b)| (a.clone(), b.clone())));
                    }
                    None => out.push(Finding::error(
                        "bad-kind",
                        path,
                        format!(
                            "kind `{k}` is not a kind of `{}` ({})",
                            ty.unwrap_or("?"),
                            resolved.kinds.keys().cloned().collect::<Vec<_>>().join(", ")
                        ),
                    )),
                }
            }
        }
        for f in &required {
            if !front.contains_key(f.as_str()) || front.get(f.as_str()).is_some_and(Value::is_null) {
                out.push(Finding::error("missing-field", path, format!("required field `{f}` is missing")));
            }
        }
        for f in &recommended {
            if !front.contains_key(f.as_str()) {
                let treated = resolved.default_sensitivity.as_deref().unwrap_or(&default_sensitivity);
                let note = if f == "sensitivity" { format!(" (treated as {treated})") } else { String::new() };
                out.push(Finding::info("recommended-field", path, format!("recommended field `{f}` is not set{note}")));
            }
        }
        for (name, spec) in &fields {
            if let Some(v) = front.get(name.as_str()) {
                if v.is_null() {
                    continue;
                }
                if let Err(msg) = check_field(v, spec, &date_re, &id_re) {
                    out.push(Finding::error("bad-value", path, format!("`{name}`: {msg}")));
                }
            }
        }

        // id against the file name
        if let Some(id) = e.id() {
            let fixed = resolved.file.as_deref();
            match fixed {
                Some(name) if e.file_name() != name => {
                    out.push(Finding::warning("file-name", path, format!("a `{}` entry is always named {name}", ty.unwrap_or("?"))))
                }
                Some(_) => {}
                // Case is ignored, as Obsidian does, so TENETS.md may hold id `tenets`.
                None if e.stem().to_lowercase() != id.to_lowercase() => out.push(Finding::warning(
                    "file-name",
                    path,
                    format!("id `{id}` does not match the file name; rename the file to {id}.md or change the id"),
                )),
                None => {}
            }
        }

        // dates in order
        for (a, b, what) in [("created", "updated", "updated"), ("start", "end", "end")] {
            if let (Some(c), Some(u)) = (e.field(a).and_then(value_to_plain), e.field(b).and_then(value_to_plain)) {
                if date_re.is_match(&c) && date_re.is_match(&u) && u[..10] < c[..10] {
                    out.push(Finding::warning("dates", path, format!("{what} {u} is before {a} {c}")));
                }
            }
        }

        // relationships: links of the right types, and no stored reverses
        for (k, v) in front {
            let Some(name) = k.as_str() else { continue };
            if let Some(rel) = scan.registry.relations.get(name) {
                out.extend(check_relation(scan, &graph, idx, ty, name, v, rel, fields.get(name)));
            } else if let Some(rel) = scan.registry.reverse_of(name) {
                out.push(Finding::warning(
                    "stored-reverse",
                    path,
                    format!(
                        "`{name}` is the computed reverse of `{}`; write `{}` on the other entries instead, never both sides",
                        rel.id, rel.id
                    ),
                ));
            }
        }

        // links
        let mut seen = BTreeSet::new();
        for l in &graph.out[idx] {
            let key = crate::graph::key(&l.raw);
            if seen.insert(key) && l.target.is_none() {
                out.push(Finding::warning("broken-link", path, format!("[[{}]] points at no entry", l.raw)));
            }
        }
    }
    out
}

/// One relationship field: links only, from an allowed type, to entries of allowed types.
#[allow(clippy::too_many_arguments)]
fn check_relation(
    scan: &Scan,
    graph: &Graph,
    idx: usize,
    ty: Option<&str>,
    name: &str,
    v: &Value,
    rel: &crate::types::Relation,
    spec: Option<&FieldSpec>,
) -> Vec<Finding> {
    let e = &scan.entries[idx];
    let path = Some(e.rel.as_str());
    let mut out = Vec::new();
    if v.is_null() {
        return out;
    }
    let items: Vec<&Value> = match v {
        Value::Sequence(s) => s.iter().collect(),
        other => vec![other],
    };
    // A field with its own format (such as `about: links`) is already checked against it.
    let formatted = spec.is_some_and(|s| s.format.is_some());
    if !formatted && !items.iter().all(|x| x.as_str().is_some_and(is_link)) {
        out.push(Finding::error(
            "bad-relation",
            path,
            format!("`{name}` is a relationship, so it holds links: write \"[[id]]\" or [\"[[a]]\", \"[[b]]\"]"),
        ));
        return out;
    }
    let known = |t: &str| scan.registry.types.contains_key(t);
    if let Some(t) = ty.filter(|t| known(t)) {
        if !scan.registry.is_any(t, &rel.from) {
            out.push(Finding::error(
                "relation-from",
                path,
                format!("`{name}` connects {} to {}, but this entry is a `{t}`", list(&rel.from), list(&rel.to)),
            ));
        }
    }
    for item in items {
        let Some(s) = item.as_str() else { continue };
        for raw in entries::links_in(s) {
            let Some(target) = graph.resolve(&raw) else { continue }; // a broken link, reported below
            let Some(tt) = scan.entries[target].type_name().filter(|t| known(t)) else { continue };
            if !scan.registry.is_any(tt, &rel.to) {
                out.push(Finding::error("relation-to", path, format!("`{name}` points at {}, but [[{raw}]] is a `{tt}`", list(&rel.to))));
            }
        }
    }
    out
}

fn list(types: &[String]) -> String {
    if types.is_empty() {
        "any entry".into()
    } else {
        types.iter().map(|t| format!("`{t}`")).collect::<Vec<_>>().join(" or ")
    }
}

fn others(paths: &[&str], me: &str) -> String {
    paths.iter().filter(|p| **p != me).cloned().collect::<Vec<_>>().join(", ")
}

fn is_link(s: &str) -> bool {
    let s = s.trim();
    s.starts_with("[[") && s.ends_with("]]") && s.len() > 4
}

fn check_field(v: &Value, spec: &FieldSpec, date_re: &Regex, id_re: &Regex) -> Result<(), String> {
    let text = value_to_plain(v);
    match spec.format.as_deref() {
        Some("date") => match &text {
            Some(t) if date_re.is_match(t) => {}
            _ => return Err(format!("{} is not a date like 2026-01-31", show(v))),
        },
        Some("id") => match &text {
            Some(t) if id_re.is_match(t) => {}
            _ => return Err(format!("{} is not an id: lowercase letters, digits and single hyphens", show(v))),
        },
        Some("number") => {
            if !v.is_number() {
                return Err(format!("{} is not a number", show(v)));
            }
        }
        Some("boolean") => {
            if !v.is_bool() {
                return Err(format!("{} is not true or false", show(v)));
            }
        }
        Some("list") => {
            if !v.is_sequence() {
                return Err(format!("{} is not a list; write [a, b]", show(v)));
            }
        }
        Some("map") => {
            if !v.is_mapping() {
                return Err(format!("{} is not a map", show(v)));
            }
        }
        Some("geo") => check_geo(v)?,
        Some("link") => match &text {
            Some(t) if is_link(t) => {}
            _ => return Err(format!("{} is not a link; write \"[[id]]\" in quotes", show(v))),
        },
        Some("links") => match v {
            Value::Sequence(s) if s.iter().all(|x| x.as_str().is_some_and(is_link)) => {}
            _ => return Err(format!("{} is not a list of links; write [\"[[a]]\", \"[[b]]\"]", show(v))),
        },
        Some("string") if text.is_none() => {
            return Err(format!("{} is not text", show(v)));
        }
        _ => {}
    }
    if let Some(allowed) = &spec.values {
        match &text {
            Some(t) if allowed.contains(t) => {}
            _ => return Err(format!("{} is not one of {}", show(v), allowed.join(", "))),
        }
    }
    if let Some(p) = &spec.pattern {
        match (Regex::new(p), &text) {
            (Ok(re), Some(t)) if re.is_match(t) => {}
            (Err(_), _) => return Err(format!("the type's pattern {p:?} is not a valid regular expression")),
            _ => return Err(format!("{} does not match the pattern {p}", show(v))),
        }
    }
    Ok(())
}

/// `{ lat: 30.27, lon: -97.74, radius: 150 }`: degrees, and metres for the optional radius.
fn check_geo(v: &Value) -> Result<(), String> {
    let bad = || "is not a place's position; write { lat: 30.27, lon: -97.74, radius: 150 } (radius in metres)".to_string();
    let m = v.as_mapping().ok_or_else(bad)?;
    let num = |k: &str| m.get(k).and_then(Value::as_f64);
    match (num("lat"), num("lon")) {
        (Some(lat), Some(lon)) if (-90.0..=90.0).contains(&lat) && (-180.0..=180.0).contains(&lon) => {}
        _ => return Err(bad()),
    }
    if m.contains_key("radius") && !num("radius").is_some_and(|r| r >= 0.0) {
        return Err("`radius` is not a number of metres".into());
    }
    Ok(())
}

fn show(v: &Value) -> String {
    match value_to_plain(v) {
        Some(t) => format!("{t:?}"),
        None => crate::config::kind_of(v).to_string(),
    }
}
