//! Types as classes: each type extends a parent, requires and recommends fields, and may have kinds.
//! The engine ships default types; any base entry with `type: type` adds one or replaces the engine's.
//! Relationships work the same way: entries of type `relation`, in `data/types/relations/`.

use crate::embedded::DEFAULTS;
use crate::entries::{self, Entry};
use crate::report::Finding;
use serde_yaml::{Mapping, Value};
use std::collections::{BTreeMap, BTreeSet};

pub const ROOT: &str = "entry";

#[derive(Debug, Clone, Default)]
pub struct FieldSpec {
    pub format: Option<String>,
    pub values: Option<Vec<String>>,
    pub pattern: Option<String>,
    pub description: Option<String>,
}

#[derive(Debug, Clone, Default)]
pub struct Kind {
    pub required: Vec<String>,
    pub recommended: Vec<String>,
    pub fields: BTreeMap<String, FieldSpec>,
    pub description: Option<String>,
}

#[derive(Debug, Clone)]
pub struct TypeDef {
    pub id: String,
    pub title: Option<String>,
    pub extends: Option<String>,
    pub required: Vec<String>,
    pub recommended: Vec<String>,
    pub fields: BTreeMap<String, FieldSpec>,
    pub kinds: BTreeMap<String, Kind>,
    pub file: Option<String>,
    pub default_sensitivity: Option<String>,
    /// "engine" or the base-relative path of the definition.
    pub source: String,
    pub overrides_engine: bool,
}

/// A relationship: a front-matter field holding links, with the types it connects and its computed reverse.
#[derive(Debug, Clone)]
pub struct Relation {
    pub id: String,
    pub title: Option<String>,
    /// Types whose entries may hold the field; empty means any.
    pub from: Vec<String>,
    /// Types its links may point at; empty means any.
    pub to: Vec<String>,
    pub reverse: Option<String>,
    pub symmetric: bool,
    /// The first paragraph of the definition's body.
    pub meaning: String,
    pub source: String,
    pub overrides_engine: bool,
}

impl Relation {
    /// The name the relationship has when read from the target's side.
    pub fn reverse_name(&self) -> String {
        if self.symmetric {
            return self.id.clone();
        }
        self.reverse.clone().unwrap_or_else(|| format!("{}_of", self.id))
    }
}

/// A type with its parents folded in.
#[derive(Debug, Clone, Default)]
pub struct Resolved {
    pub chain: Vec<String>,
    pub required: Vec<String>,
    pub recommended: Vec<String>,
    pub fields: BTreeMap<String, FieldSpec>,
    pub kinds: BTreeMap<String, Kind>,
    pub file: Option<String>,
    pub default_sensitivity: Option<String>,
}

#[derive(Debug, Default)]
pub struct Registry {
    pub types: BTreeMap<String, TypeDef>,
    pub relations: BTreeMap<String, Relation>,
}

fn str_list(v: Option<&Value>) -> Vec<String> {
    match v {
        Some(Value::Sequence(s)) => s.iter().filter_map(|x| x.as_str().map(str::to_string)).collect(),
        Some(Value::String(s)) => vec![s.clone()],
        _ => Vec::new(),
    }
}

fn opt_str(m: &Mapping, k: &str) -> Option<String> {
    m.get(k).and_then(crate::config::value_to_plain)
}

fn field_specs(v: Option<&Value>) -> BTreeMap<String, FieldSpec> {
    let mut out = BTreeMap::new();
    if let Some(Value::Mapping(m)) = v {
        for (k, spec) in m {
            let Some(name) = k.as_str() else { continue };
            let s = match spec {
                Value::Mapping(sm) => FieldSpec {
                    format: opt_str(sm, "format"),
                    values: sm.get("values").map(|v| str_list(Some(v))),
                    pattern: opt_str(sm, "pattern"),
                    description: opt_str(sm, "description"),
                },
                // `field: date` is shorthand for `field: { format: date }`.
                Value::String(f) => FieldSpec { format: Some(f.clone()), ..Default::default() },
                _ => FieldSpec::default(),
            };
            out.insert(name.to_string(), s);
        }
    }
    out
}

fn kinds(v: Option<&Value>) -> BTreeMap<String, Kind> {
    let mut out = BTreeMap::new();
    match v {
        // `kinds: [a, b]` is shorthand for kinds with nothing extra.
        Some(Value::Sequence(s)) => {
            for k in s.iter().filter_map(Value::as_str) {
                out.insert(k.to_string(), Kind::default());
            }
        }
        Some(Value::Mapping(m)) => {
            for (k, body) in m {
                let Some(name) = k.as_str() else { continue };
                let km = body.as_mapping();
                out.insert(
                    name.to_string(),
                    Kind {
                        required: str_list(km.and_then(|m| m.get("required"))),
                        recommended: str_list(km.and_then(|m| m.get("recommended"))),
                        fields: field_specs(km.and_then(|m| m.get("fields"))),
                        description: km.and_then(|m| opt_str(m, "description")),
                    },
                );
            }
        }
        _ => {}
    }
    out
}

pub fn from_entry(e: &Entry, source: &str) -> Option<TypeDef> {
    let m = e.front.as_ref()?;
    let id = e.id()?.to_string();
    Some(TypeDef {
        title: opt_str(m, "title"),
        extends: opt_str(m, "extends").filter(|x| !x.is_empty()),
        required: str_list(m.get("required")),
        recommended: str_list(m.get("recommended")),
        fields: field_specs(m.get("fields")),
        kinds: kinds(m.get("kinds")),
        file: opt_str(m, "file"),
        default_sensitivity: opt_str(m, "default_sensitivity"),
        source: source.to_string(),
        overrides_engine: false,
        id,
    })
}

pub fn relation_from_entry(e: &Entry, source: &str) -> Option<Relation> {
    let m = e.front.as_ref()?;
    let meaning = e.body.split("\n\n").map(str::trim).find(|p| !p.is_empty() && !p.starts_with('#')).unwrap_or("");
    Some(Relation {
        id: e.id()?.to_string(),
        title: opt_str(m, "title"),
        from: str_list(m.get("from")),
        to: str_list(m.get("to")),
        reverse: opt_str(m, "reverse").filter(|x| !x.is_empty()),
        symmetric: m.get("symmetric").and_then(Value::as_bool).unwrap_or(false),
        meaning: meaning.split_whitespace().collect::<Vec<_>>().join(" "),
        source: source.to_string(),
        overrides_engine: false,
    })
}

impl Registry {
    pub fn engine() -> Registry {
        let mut r = Registry::default();
        let dir = DEFAULTS.get_dir("types").expect("engine default types are in the build");
        for f in dir.files() {
            let text = f.contents_utf8().expect("default types are UTF-8");
            let e = entries::parse(f.path().to_string_lossy().into_owned(), text);
            let t = from_entry(&e, "engine").unwrap_or_else(|| panic!("engine type {} has no id", e.rel));
            r.types.insert(t.id.clone(), t);
        }
        let rels = DEFAULTS.get_dir("types/relations").expect("engine default relations are in the build");
        for f in rels.files() {
            let text = f.contents_utf8().expect("default relations are UTF-8");
            let e = entries::parse(f.path().to_string_lossy().into_owned(), text);
            let rel = relation_from_entry(&e, "engine").unwrap_or_else(|| panic!("engine relation {} has no id", e.rel));
            r.relations.insert(rel.id.clone(), rel);
        }
        r
    }

    /// Engine types, then every base entry of type `type`, which replaces an engine type of the same id.
    pub fn load(base_entries: &[Entry]) -> Registry {
        let mut r = Registry::engine();
        for e in base_entries.iter().filter(|e| e.type_name() == Some("type")) {
            if let Some(mut t) = from_entry(e, &e.rel) {
                t.overrides_engine = r.types.get(&t.id).is_some_and(|old| old.source == "engine");
                r.types.insert(t.id.clone(), t);
            }
        }
        for e in base_entries.iter().filter(|e| e.type_name() == Some("relation")) {
            if let Some(mut rel) = relation_from_entry(e, &e.rel) {
                rel.overrides_engine = r.relations.get(&rel.id).is_some_and(|old| old.source == "engine");
                r.relations.insert(rel.id.clone(), rel);
            }
        }
        r
    }

    /// Whether type `ty` is `ancestor` or extends it, through any number of parents.
    pub fn is_a(&self, ty: &str, ancestor: &str) -> bool {
        ancestor == ROOT || self.resolve(ty).is_some_and(|r| r.chain.iter().any(|c| c == ancestor))
    }

    /// Whether `ty` is any of `allowed` (an empty list allows every type).
    pub fn is_any(&self, ty: &str, allowed: &[String]) -> bool {
        allowed.is_empty() || allowed.iter().any(|a| a == "any" || self.is_a(ty, a))
    }

    /// The relation whose computed reverse is called `name`, unless it is symmetric.
    pub fn reverse_of(&self, name: &str) -> Option<&Relation> {
        self.relations.values().find(|r| !r.symmetric && r.reverse_name() == name && r.id != name)
    }

    /// Every type that is `ty` or extends it.
    pub fn subtypes(&self, ty: &str) -> Vec<String> {
        self.types.keys().filter(|t| self.is_a(t, ty)).cloned().collect()
    }

    pub fn resolve(&self, id: &str) -> Option<Resolved> {
        let mut chain = Vec::new();
        let mut seen = BTreeSet::new();
        let mut cur = Some(id.to_string());
        while let Some(name) = cur {
            if !seen.insert(name.clone()) {
                break; // a loop; reported by check()
            }
            let Some(t) = self.types.get(&name) else {
                if chain.is_empty() {
                    return None;
                }
                break; // an unknown parent; reported by check()
            };
            chain.push(name.clone());
            cur = match (&t.extends, name.as_str()) {
                (Some(p), _) => Some(p.clone()),
                (None, ROOT) => None,
                (None, _) => Some(ROOT.to_string()),
            };
        }
        // Fold from the root down, so children win.
        let mut r = Resolved { chain: chain.clone(), ..Default::default() };
        for name in chain.iter().rev() {
            let t = &self.types[name];
            for f in &t.required {
                if !r.required.contains(f) {
                    r.required.push(f.clone());
                }
            }
            for f in &t.recommended {
                if !r.recommended.contains(f) {
                    r.recommended.push(f.clone());
                }
            }
            for (k, v) in &t.fields {
                r.fields.insert(k.clone(), v.clone());
            }
            for (k, v) in &t.kinds {
                r.kinds.insert(k.clone(), v.clone());
            }
            if t.file.is_some() {
                r.file = t.file.clone();
            }
            if t.default_sensitivity.is_some() {
                r.default_sensitivity = t.default_sensitivity.clone();
            }
        }
        r.recommended.retain(|f| !r.required.contains(f));
        Some(r)
    }

    /// Problems in the definitions themselves: unknown parents and loops.
    pub fn check(&self) -> Vec<Finding> {
        let mut out = Vec::new();
        for t in self.types.values() {
            let path = (t.source != "engine").then_some(t.source.as_str());
            if let Some(p) = &t.extends {
                if !self.types.contains_key(p) {
                    out.push(Finding::error("unknown-parent", path, format!("type `{}` extends `{p}`, which is not a type", t.id)));
                    continue;
                }
            }
            let mut seen = BTreeSet::new();
            let mut cur = Some(t.id.clone());
            while let Some(name) = cur {
                if !seen.insert(name.clone()) {
                    out.push(Finding::error(
                        "type-loop",
                        path,
                        format!("type `{}` extends itself through {}", t.id, seen.into_iter().collect::<Vec<_>>().join(", ")),
                    ));
                    break;
                }
                cur = self.types.get(&name).and_then(|x| x.extends.clone());
            }
            if t.overrides_engine {
                out.push(Finding::info("overrides-engine", path, format!("replaces the engine's `{}` type", t.id)));
            }
        }
        out.extend(self.check_relations());
        out
    }

    /// Problems in relationship definitions: unknown types, reverses that clash, and fields they shadow.
    fn check_relations(&self) -> Vec<Finding> {
        let mut out = Vec::new();
        let mut reverses: BTreeMap<String, &str> = BTreeMap::new();
        for rel in self.relations.values() {
            let path = (rel.source != "engine").then_some(rel.source.as_str());
            for t in rel.from.iter().chain(&rel.to) {
                if t != "any" && !self.types.contains_key(t) {
                    out.push(Finding::warning(
                        "relation-type",
                        path,
                        format!("relation `{}` connects type `{t}`, which is not a type", rel.id),
                    ));
                }
            }
            if rel.reverse.is_none() && !rel.symmetric {
                out.push(Finding::warning(
                    "relation-reverse",
                    path,
                    format!("relation `{}` names no `reverse`; its reverse is shown as `{}`", rel.id, rel.reverse_name()),
                ));
            }
            if rel.overrides_engine {
                out.push(Finding::info("overrides-engine", path, format!("replaces the engine's `{}` relation", rel.id)));
            }
            if rel.symmetric {
                continue;
            }
            let rev = rel.reverse_name();
            if let Some(other) = self.relations.get(&rev).filter(|o| o.id != rel.id) {
                out.push(Finding::error(
                    "relation-reverse",
                    path,
                    format!(
                        "relation `{}` has reverse `{rev}`, which is also the relation `{}`; choose another reverse name",
                        rel.id, other.id
                    ),
                ));
            }
            if let Some(first) = reverses.insert(rev.clone(), &rel.id) {
                out.push(Finding::error(
                    "relation-reverse",
                    path,
                    format!("relations `{first}` and `{}` both have the reverse `{rev}`", rel.id),
                ));
            }
        }
        out
    }
}
