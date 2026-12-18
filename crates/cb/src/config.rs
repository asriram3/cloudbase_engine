//! Settings in layers: engine defaults < config.yaml < config.local.yaml < CLOUDBASE_* variables < --set flags.

use crate::base::{CONFIG, LOCAL_CONFIG};
use crate::embedded::default_text;
use crate::report::Finding;
use anyhow::{anyhow, bail, Context, Result};
use regex::Regex;
use serde_yaml::{Mapping, Value};
use std::path::{Path, PathBuf};

pub const ENV_PREFIX: &str = "CLOUDBASE_";
/// Variables that steer the engine itself rather than set a key.
const ENV_RESERVED: &[&str] = &["CLOUDBASE_DIR"];
pub const SUPPORTED_LAYOUT_VERSIONS: &[i64] = &[1];

#[derive(Debug, Clone)]
pub struct Layer {
    /// Shown to people: "engine defaults", "config.yaml", ...
    pub name: String,
    /// Which schema placement applies: shared, local, or any.
    pub place: Place,
    pub value: Value,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Place {
    Defaults,
    Shared,
    Local,
    Override,
}

#[derive(Debug, Clone)]
pub struct Config {
    pub base: PathBuf,
    pub layers: Vec<Layer>,
    pub merged: Value,
    /// Problems met while reading (a broken config.local.yaml, a bad --set).
    pub load_findings: Vec<Finding>,
}

impl Config {
    /// Loads every layer. `config.yaml` must parse; other layers that fail to parse are reported, not fatal.
    pub fn load(base: &Path, sets: &[String]) -> Result<Config> {
        Self::load_with_env(base, sets, std::env::vars().collect())
    }

    pub fn load_with_env(base: &Path, sets: &[String], env: Vec<(String, String)>) -> Result<Config> {
        Self::build(Some(base), sets, env)
    }

    /// Engine defaults, CLOUDBASE_* variables and --set flags only: for machines that reach the hub
    /// without a base (and for `cb serve` run by a system user that cannot read one).
    pub fn without_base(sets: &[String]) -> Result<Config> {
        Self::build(None, sets, std::env::vars().collect())
    }

    /// The base's settings when a base is found, otherwise [`Config::without_base`].
    pub fn load_or_defaults(flag: Option<&Path>, sets: &[String]) -> Result<Config> {
        match crate::base::find(flag) {
            Ok((base, _)) => Self::load(&base, sets),
            Err(e) if flag.is_some() || std::env::var_os("CLOUDBASE_DIR").is_some_and(|v| !v.is_empty()) => Err(e),
            Err(_) => Self::without_base(sets),
        }
    }

    pub fn has_base(&self) -> bool {
        self.layers.iter().any(|l| l.place == Place::Shared)
    }

    fn build(base: Option<&Path>, sets: &[String], env: Vec<(String, String)>) -> Result<Config> {
        let mut layers = Vec::new();
        let mut load_findings = Vec::new();

        let defaults: Value = serde_yaml::from_str(default_text("config.yaml")).context("engine defaults do not parse")?;
        layers.push(Layer { name: "engine defaults".into(), place: Place::Defaults, value: defaults });

        if let Some(base) = base {
            let shared_path = base.join(CONFIG);
            let text = std::fs::read_to_string(&shared_path).with_context(|| format!("cannot read {}", shared_path.display()))?;
            let shared = parse_mapping(&text).with_context(|| format!("{CONFIG} does not parse"))?;
            layers.push(Layer { name: CONFIG.into(), place: Place::Shared, value: shared });

            let local_path = base.join(LOCAL_CONFIG);
            if local_path.exists() {
                let text = std::fs::read_to_string(&local_path).with_context(|| format!("cannot read {}", local_path.display()))?;
                match parse_mapping(&text) {
                    Ok(v) => layers.push(Layer { name: LOCAL_CONFIG.into(), place: Place::Local, value: v }),
                    Err(e) => load_findings.push(Finding::error(
                        "config-parse",
                        Some(LOCAL_CONFIG),
                        format!("does not parse, so it was ignored: {e}"),
                    )),
                }
            }
        }

        let mut env_layer = Value::Mapping(Mapping::new());
        let mut env: Vec<_> = env.into_iter().filter(|(k, _)| k.starts_with(ENV_PREFIX) && !ENV_RESERVED.contains(&k.as_str())).collect();
        env.sort();
        for (k, v) in env {
            let key = env_key(&k);
            if key.is_empty() {
                continue;
            }
            set_path(&mut env_layer, &key, scalar(&v));
        }
        if env_layer.as_mapping().is_some_and(|m| !m.is_empty()) {
            layers.push(Layer { name: "environment (CLOUDBASE_*)".into(), place: Place::Override, value: env_layer });
        }

        let mut flag_layer = Value::Mapping(Mapping::new());
        for s in sets {
            match s.split_once('=') {
                Some((k, v)) if !k.trim().is_empty() => set_path(&mut flag_layer, k.trim(), scalar(v)),
                _ => load_findings.push(Finding::error("bad-set", None, format!("--set {s:?} is not key=value"))),
            }
        }
        if flag_layer.as_mapping().is_some_and(|m| !m.is_empty()) {
            layers.push(Layer { name: "--set flags".into(), place: Place::Override, value: flag_layer });
        }

        let mut merged = Value::Mapping(Mapping::new());
        for layer in &layers {
            merge(&mut merged, &layer.value);
        }
        let base = match base {
            Some(b) => b.to_path_buf(),
            None => std::env::current_dir().unwrap_or_else(|_| PathBuf::from(".")),
        };
        Ok(Config { base, layers, merged, load_findings })
    }

    pub fn get(&self, key: &str) -> Option<&Value> {
        get_path(&self.merged, key)
    }

    pub fn get_str(&self, key: &str) -> Option<String> {
        self.get(key).and_then(value_to_plain)
    }

    pub fn get_list(&self, key: &str) -> Vec<String> {
        match self.get(key) {
            Some(Value::Sequence(s)) => s.iter().filter_map(value_to_plain).collect(),
            _ => Vec::new(),
        }
    }

    /// The layer that set `key` last, for `cb config get --source`.
    pub fn source_of(&self, key: &str) -> Option<&str> {
        self.layers.iter().rev().find(|l| get_path(&l.value, key).is_some()).map(|l| l.name.as_str())
    }

    /// A base-relative path setting, resolved against the base.
    pub fn path(&self, key: &str) -> Option<PathBuf> {
        self.get_str(key).map(|p| resolve_path(&self.base, &p))
    }
}

pub fn resolve_path(base: &Path, p: &str) -> PathBuf {
    if let Some(rest) = p.strip_prefix("~/") {
        if let Some(home) = std::env::var_os("HOME") {
            return PathBuf::from(home).join(rest);
        }
    }
    let path = Path::new(p);
    if path.is_absolute() {
        path.to_path_buf()
    } else {
        base.join(p.strip_prefix("./").unwrap_or(p))
    }
}

fn parse_mapping(text: &str) -> Result<Value> {
    let v: Value = serde_yaml::from_str(text)?;
    match v {
        Value::Mapping(_) => Ok(v),
        Value::Null => Ok(Value::Mapping(Mapping::new())),
        _ => bail!("the top level must be a map of keys"),
    }
}

/// `CLOUDBASE_HUB__URL` -> `hub.url`: a double underscore separates levels.
pub fn env_key(var: &str) -> String {
    var[ENV_PREFIX.len()..].to_lowercase().replace("__", ".")
}

/// Reads a value given on the command line or in a variable: YAML scalars, lists and maps are understood.
fn scalar(text: &str) -> Value {
    serde_yaml::from_str(text).unwrap_or_else(|_| Value::String(text.to_string()))
}

pub fn merge(dst: &mut Value, src: &Value) {
    match (dst, src) {
        (Value::Mapping(d), Value::Mapping(s)) => {
            for (k, v) in s {
                match d.get_mut(k) {
                    Some(existing) if existing.is_mapping() && v.is_mapping() => merge(existing, v),
                    _ => {
                        d.insert(k.clone(), v.clone());
                    }
                }
            }
        }
        (d, s) => *d = s.clone(),
    }
}

pub fn get_path<'a>(v: &'a Value, key: &str) -> Option<&'a Value> {
    let mut cur = v;
    for part in key.split('.') {
        cur = cur.as_mapping()?.get(part)?;
    }
    Some(cur)
}

pub fn set_path(v: &mut Value, key: &str, new: Value) {
    let parts: Vec<&str> = key.split('.').collect();
    let mut cur = v;
    for (i, part) in parts.iter().enumerate() {
        if !cur.is_mapping() {
            *cur = Value::Mapping(Mapping::new());
        }
        let map = cur.as_mapping_mut().expect("just made a map");
        let k = Value::String(part.to_string());
        if i == parts.len() - 1 {
            map.insert(k, new);
            return;
        }
        cur = map.entry(k).or_insert_with(|| Value::Mapping(Mapping::new()));
    }
}

/// A scalar as plain text; None for maps, lists and null.
pub fn value_to_plain(v: &Value) -> Option<String> {
    match v {
        Value::String(s) => Some(s.clone()),
        Value::Number(n) => Some(n.to_string()),
        Value::Bool(b) => Some(b.to_string()),
        _ => None,
    }
}

/// Text for `cb config get`: a scalar as itself, anything else as YAML.
pub fn render(v: &Value) -> Result<String> {
    if let Some(s) = value_to_plain(v) {
        return Ok(s);
    }
    let text = serde_yaml::to_string(v)?;
    Ok(text.trim_end().to_string())
}

// ---------------------------------------------------------------- checking

#[derive(Debug)]
struct Spec<'a> {
    ty: &'a str,
    values: Option<Vec<String>>,
    keys: Option<&'a Mapping>,
    open: bool,
    place: Option<&'a str>,
}

fn spec(v: &Value) -> Spec<'_> {
    let m = v.as_mapping();
    let field = |k: &str| m.and_then(|m| m.get(k));
    Spec {
        ty: field("type").and_then(Value::as_str).unwrap_or("string"),
        values: field("values").and_then(Value::as_sequence).map(|s| s.iter().filter_map(value_to_plain).collect()),
        keys: field("keys").and_then(Value::as_mapping),
        open: field("open").and_then(Value::as_bool).unwrap_or(false),
        place: field("where").and_then(Value::as_str),
    }
}

/// Checks every layer against the engine's schema, plus the engine version range and the layout version.
pub fn check(cfg: &Config) -> Vec<Finding> {
    let schema: Value = serde_yaml::from_str(default_text("config.schema.yaml")).expect("engine config schema parses");
    let schema = schema.as_mapping().expect("schema is a map");
    let mut out = cfg.load_findings.clone();

    for layer in cfg.layers.iter().filter(|l| l.place != Place::Defaults) {
        if let Some(m) = layer.value.as_mapping() {
            check_map(m, schema, "", layer, &mut out);
        }
    }

    let shared = cfg.layers.iter().find(|l| l.place == Place::Shared);
    match shared.and_then(|l| get_path(&l.value, "version")) {
        None => out.push(Finding::error("missing-key", Some(CONFIG), "`version` is required")),
        Some(v) => match v.as_i64() {
            Some(n) if SUPPORTED_LAYOUT_VERSIONS.contains(&n) => {}
            Some(n) => out.push(Finding::error(
                "layout-version",
                Some(CONFIG),
                format!("layout version {n} is not supported by this engine (supports {SUPPORTED_LAYOUT_VERSIONS:?}); run `cb migrate` once it exists"),
            )),
            None => {}
        },
    }
    out.extend(engine_range(cfg));
    out
}

/// Whether this engine is inside the base's `engine` range. In 0.x a mismatch only warns.
pub fn engine_range(cfg: &Config) -> Vec<Finding> {
    let mine = semver::Version::parse(env!("CARGO_PKG_VERSION")).expect("crate version is semver");
    let Some(range) = cfg.get_str("engine") else {
        return vec![Finding::warning(
            "engine-range",
            Some(CONFIG),
            format!("no `engine` range set; add e.g. engine: \">={}.{}, <{}.{}\"", mine.major, mine.minor, mine.major, mine.minor + 1),
        )];
    };
    match semver::VersionReq::parse(&range) {
        Err(_) => vec![], // reported as a bad value by the schema check
        Ok(req) if req.matches(&mine) => vec![],
        Ok(_) => {
            let level_msg = format!("this engine is {mine}, outside the base's range {range:?}");
            if mine.major == 0 {
                vec![Finding::warning("engine-range", Some(CONFIG), format!("{level_msg}; carrying on while the engine is 0.x"))]
            } else {
                vec![Finding::error("engine-range", Some(CONFIG), level_msg)]
            }
        }
    }
}

fn check_map(m: &Mapping, schema: &Mapping, prefix: &str, layer: &Layer, out: &mut Vec<Finding>) {
    for (k, v) in m {
        let Some(name) = k.as_str() else {
            out.push(Finding::error("bad-key", Some(&layer.name), format!("key {k:?} under {prefix:?} is not text")));
            continue;
        };
        let full = if prefix.is_empty() { name.to_string() } else { format!("{prefix}.{name}") };
        let Some(s) = schema.get(name).map(spec) else {
            out.push(Finding::warning("unknown-key", Some(&layer.name), format!("unknown key `{full}`")));
            continue;
        };
        match (s.place, layer.place) {
            (Some("local"), Place::Shared) => out.push(Finding::warning(
                "misplaced-key",
                Some(&layer.name),
                format!("`{full}` is a per-machine setting; move it to {LOCAL_CONFIG}"),
            )),
            (Some("shared"), Place::Local) => out.push(Finding::warning(
                "misplaced-key",
                Some(&layer.name),
                format!("`{full}` is shared by every machine; move it to {CONFIG}"),
            )),
            _ => {}
        }
        if let Err(e) = check_value(v, &s) {
            out.push(Finding::error("bad-value", Some(&layer.name), format!("`{full}`: {e}")));
            continue;
        }
        if s.ty == "map" && !s.open {
            if let (Some(sub), Some(keys)) = (v.as_mapping(), s.keys) {
                check_map(sub, keys, &full, layer, out);
            }
        }
    }
}

fn check_value(v: &Value, s: &Spec) -> Result<()> {
    let text = value_to_plain(v);
    let need_text = || text.clone().ok_or_else(|| anyhow!("expected {}, found {}", s.ty, kind_of(v)));
    match s.ty {
        "map" => {
            if !v.is_mapping() {
                bail!("expected a map, found {}", kind_of(v))
            }
        }
        "list" => {
            if !v.is_sequence() {
                bail!("expected a list, found {}", kind_of(v))
            }
        }
        "integer" => {
            if v.as_i64().is_none() {
                bail!("expected a whole number, found {}", kind_of(v))
            }
        }
        "boolean" => {
            if v.as_bool().is_none() {
                bail!("expected true or false, found {}", kind_of(v))
            }
        }
        "duration" => {
            let t = need_text()?;
            if !Regex::new(r"^\d+(s|m|h|d)$").unwrap().is_match(&t) {
                bail!("{t:?} is not a duration such as 30s, 10m, 2h or 1d")
            }
        }
        "percent" => {
            let t = need_text()?;
            if !Regex::new(r"^\d+(\.\d+)?%$").unwrap().is_match(&t) {
                bail!("{t:?} is not a percentage such as 20%")
            }
        }
        "version-range" => {
            let t = need_text()?;
            semver::VersionReq::parse(&t).map_err(|e| anyhow!("{t:?} is not a version range such as \">=0.1, <0.2\": {e}"))?;
        }
        "url" => {
            let t = need_text()?;
            if !Regex::new(r"^[a-z][a-z0-9+.-]*://\S+$").unwrap().is_match(&t) {
                bail!("{t:?} is not a URL such as http://hub:7400")
            }
        }
        _ => {
            need_text()?;
        }
    }
    if let (Some(allowed), Some(t)) = (&s.values, &text) {
        if !allowed.contains(t) {
            bail!("{t:?} is not one of {}", allowed.join(", "))
        }
    }
    Ok(())
}

pub fn kind_of(v: &Value) -> &'static str {
    match v {
        Value::Null => "nothing",
        Value::Bool(_) => "true/false",
        Value::Number(_) => "a number",
        Value::String(_) => "text",
        Value::Sequence(_) => "a list",
        Value::Mapping(_) => "a map",
        Value::Tagged(_) => "a tagged value",
    }
}
