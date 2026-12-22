//! The base as one graph: every entry, the `[[links]]` it holds (in which field), and what links to it.

use crate::config::value_to_plain;
use crate::entries::{self, Entry};
use serde_yaml::Value;
use std::collections::HashMap;

#[derive(Debug, Clone)]
pub struct Link {
    /// The front-matter field holding the link, or None for the body (a plain mention).
    pub field: Option<String>,
    /// The link's target as written, e.g. `some-city` for `[[some-city|Some City]]`.
    pub raw: String,
    /// The entry it points at, if any.
    pub target: Option<usize>,
}

pub struct Graph<'a> {
    pub entries: &'a [Entry],
    keys: HashMap<String, usize>,
    pub out: Vec<Vec<Link>>,
    /// For each entry, (source entry, field) of every link pointing at it.
    pub incoming: Vec<Vec<(usize, Option<String>)>>,
}

/// How a link target is compared: case ignored, `.md` dropped.
pub fn key(s: &str) -> String {
    s.trim().trim_end_matches(".md").to_lowercase()
}

/// The aliases an entry lists.
pub fn aliases(e: &Entry) -> Vec<String> {
    match e.field("aliases") {
        Some(Value::Sequence(s)) => s.iter().filter_map(value_to_plain).collect(),
        Some(v) => value_to_plain(v).into_iter().collect(),
        None => Vec::new(),
    }
}

impl<'a> Graph<'a> {
    pub fn build(entries: &'a [Entry]) -> Graph<'a> {
        let mut keys = HashMap::new();
        // Ids win over file names, which win over paths, which win over aliases.
        for (i, e) in entries.iter().enumerate() {
            if let Some(id) = e.id() {
                keys.entry(key(id)).or_insert(i);
            }
        }
        for (i, e) in entries.iter().enumerate() {
            keys.entry(key(e.stem())).or_insert(i);
        }
        for (i, e) in entries.iter().enumerate() {
            keys.entry(key(&e.rel)).or_insert(i);
        }
        for (i, e) in entries.iter().enumerate() {
            for a in aliases(e) {
                keys.entry(key(&a)).or_insert(i);
            }
        }
        let mut g = Graph { entries, keys, out: Vec::new(), incoming: vec![Vec::new(); entries.len()] };
        for e in entries {
            let mut links: Vec<Link> = Vec::new();
            if let Some(front) = &e.front {
                for (k, v) in front {
                    let field = k.as_str().map(str::to_string);
                    for raw in entries::links_in_value(v) {
                        links.push(Link { target: g.resolve(&raw), field: field.clone(), raw });
                    }
                }
            }
            for raw in entries::links_in(&e.body) {
                links.push(Link { target: g.resolve(&raw), field: None, raw });
            }
            g.out.push(links);
        }
        for (src, links) in g.out.iter().enumerate() {
            for l in links {
                if let Some(t) = l.target {
                    g.incoming[t].push((src, l.field.clone()));
                }
            }
        }
        g
    }

    /// The entry a link target names: an id, a file name, a path in the base or an alias.
    pub fn resolve(&self, raw: &str) -> Option<usize> {
        let raw = raw.trim().trim_start_matches("[[").trim_end_matches("]]");
        let raw = raw.split(['|', '#']).next().unwrap_or(raw);
        self.keys.get(&key(raw)).copied()
    }

    /// The entry with exactly this id (case ignored).
    pub fn by_id(&self, id: &str) -> Option<usize> {
        let k = key(id);
        self.entries.iter().position(|e| e.id().is_some_and(|i| key(i) == k))
    }

    /// Links from entry `i` to other entries, and to itself, are both counted.
    pub fn degree(&self, i: usize) -> usize {
        self.out[i].len() + self.incoming[i].len()
    }
}
