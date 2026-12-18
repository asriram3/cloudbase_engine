//! Entries: the markdown files of a base, with their YAML front matter.

use serde_yaml::{Mapping, Value};
use std::path::{Path, PathBuf};
use walkdir::WalkDir;

#[derive(Debug, Clone)]
pub struct Entry {
    /// Path relative to the base, with `/` separators.
    pub rel: String,
    pub front: Option<Mapping>,
    pub body: String,
    /// Why the front matter could not be read, if it could not.
    pub problem: Option<String>,
}

impl Entry {
    pub fn field(&self, key: &str) -> Option<&Value> {
        self.front.as_ref()?.get(key)
    }
    pub fn str_field(&self, key: &str) -> Option<&str> {
        self.field(key)?.as_str()
    }
    pub fn id(&self) -> Option<&str> {
        self.str_field("id")
    }
    pub fn type_name(&self) -> Option<&str> {
        self.str_field("type")
    }
    pub fn file_name(&self) -> &str {
        self.rel.rsplit('/').next().unwrap_or(&self.rel)
    }
    pub fn stem(&self) -> &str {
        self.file_name().strip_suffix(".md").unwrap_or(self.file_name())
    }
}

/// Splits `---` front matter from the body. Returns (front, body), or a problem.
pub fn split(text: &str) -> Result<(Option<Mapping>, String), String> {
    let text = text.strip_prefix('\u{feff}').unwrap_or(text);
    let mut lines = text.split_inclusive('\n');
    let first = lines.next().unwrap_or("");
    if first.trim_end() != "---" {
        return Ok((None, text.to_string()));
    }
    let mut yaml = String::new();
    let mut consumed = first.len();
    let mut closed = false;
    for line in lines.by_ref() {
        consumed += line.len();
        let t = line.trim_end();
        if t == "---" || t == "..." {
            closed = true;
            break;
        }
        yaml.push_str(line);
    }
    if !closed {
        return Err("front matter starts with --- but never ends with a --- line".into());
    }
    let body = text[consumed..].to_string();
    match serde_yaml::from_str::<Value>(&yaml) {
        Ok(Value::Mapping(m)) => Ok((Some(m), body)),
        Ok(Value::Null) => Ok((Some(Mapping::new()), body)),
        Ok(_) => Err("front matter is not a map of fields".into()),
        Err(e) => Err(format!("front matter is not valid YAML: {e}")),
    }
}

pub fn parse(rel: String, text: &str) -> Entry {
    match split(text) {
        Ok((front, body)) => Entry { rel, front, body, problem: None },
        Err(p) => Entry { rel, front: None, body: text.to_string(), problem: Some(p) },
    }
}

/// Every markdown file under `base` except excluded folders and the named non-entry files.
pub fn scan(base: &Path, exclude: &[String], not_entries: &[String]) -> Vec<Entry> {
    let excluded: Vec<PathBuf> = exclude.iter().map(|e| base.join(e.trim_matches('/'))).collect();
    let mut out = Vec::new();
    let walker =
        WalkDir::new(base).follow_links(false).sort_by_file_name().into_iter().filter_entry(|e| !excluded.iter().any(|x| e.path() == x));
    for item in walker.filter_map(Result::ok) {
        if !item.file_type().is_file() {
            continue;
        }
        let name = item.file_name().to_string_lossy();
        if !name.ends_with(".md") || not_entries.iter().any(|n| n == name.as_ref()) {
            continue;
        }
        let rel = item.path().strip_prefix(base).unwrap_or(item.path()).to_string_lossy().replace('\\', "/");
        match std::fs::read_to_string(item.path()) {
            Ok(text) => out.push(parse(rel, &text)),
            Err(e) => out.push(Entry { rel, front: None, body: String::new(), problem: Some(format!("cannot be read: {e}")) }),
        }
    }
    out
}

/// `[[target]]`, `[[target|label]]` and `[[target#heading]]` links, outside code.
pub fn links_in(text: &str) -> Vec<String> {
    let re = regex::Regex::new(r"\[\[([^\[\]|#]+)(?:#[^\[\]|]*)?(?:\|[^\[\]]*)?\]\]").unwrap();
    re.captures_iter(&strip_code(text)).map(|c| c[1].trim().to_string()).filter(|t| !t.is_empty()).collect()
}

/// Removes fenced code blocks and inline code, where `[[...]]` is an example, not a link.
pub fn strip_code(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut fence: Option<String> = None;
    for line in text.split_inclusive('\n') {
        let t = line.trim_start();
        if let Some(f) = &fence {
            if t.starts_with(f.as_str()) {
                fence = None;
            }
            out.push('\n');
            continue;
        }
        if t.starts_with("```") || t.starts_with("~~~") {
            fence = Some(t[..3].to_string());
            out.push('\n');
            continue;
        }
        let mut in_code = false;
        for ch in line.chars() {
            if ch == '`' {
                in_code = !in_code;
                continue;
            }
            if !in_code {
                out.push(ch);
            }
        }
    }
    out
}

/// Every link in the front matter's text values.
pub fn links_in_value(v: &Value) -> Vec<String> {
    match v {
        Value::String(s) => links_in(s),
        Value::Sequence(s) => s.iter().flat_map(links_in_value).collect(),
        Value::Mapping(m) => m.values().flat_map(links_in_value).collect(),
        _ => Vec::new(),
    }
}
