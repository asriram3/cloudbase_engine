//! Finding the base: `--base`, then `CLOUDBASE_DIR`, then an upward search for its `config.yaml`,
//! then the pointer file `cb setup` writes (`$XDG_CONFIG_HOME/cloudbase/base`).

use anyhow::{bail, Context, Result};
use std::path::{Path, PathBuf};

pub const CONFIG: &str = "config.yaml";
pub const LOCAL_CONFIG: &str = "config.local.yaml";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FoundBy {
    Flag,
    Env,
    Search,
    Pointer,
}

impl FoundBy {
    pub fn describe(self) -> &'static str {
        match self {
            FoundBy::Flag => "the --base flag",
            FoundBy::Env => "CLOUDBASE_DIR",
            FoundBy::Search => "searching upward from the current folder",
            FoundBy::Pointer => "this machine's pointer file (written by cb setup)",
        }
    }
}

/// A folder is a base when it has a `config.yaml` with a top-level `version` key.
pub fn is_base(dir: &Path) -> bool {
    let Ok(text) = std::fs::read_to_string(dir.join(CONFIG)) else { return false };
    match serde_yaml::from_str::<serde_yaml::Value>(&text) {
        Ok(serde_yaml::Value::Mapping(m)) => m.contains_key("version"),
        _ => false,
    }
}

/// `$XDG_CONFIG_HOME/cloudbase/base`, or `~/.config/cloudbase/base`: one line, the base's absolute path.
pub fn pointer_path() -> Option<PathBuf> {
    let dir = match std::env::var_os("XDG_CONFIG_HOME").filter(|v| !v.is_empty()) {
        Some(d) => PathBuf::from(d),
        None => PathBuf::from(std::env::var_os("HOME").filter(|v| !v.is_empty())?).join(".config"),
    };
    Some(dir.join("cloudbase").join("base"))
}

/// The folder the pointer file names, if there is a pointer file.
pub fn read_pointer() -> Option<PathBuf> {
    let text = std::fs::read_to_string(pointer_path()?).ok()?;
    let line = text.lines().map(str::trim).find(|l| !l.is_empty() && !l.starts_with('#'))?;
    Some(PathBuf::from(line))
}

pub fn find(flag: Option<&Path>) -> Result<(PathBuf, FoundBy)> {
    if let Some(dir) = flag {
        return check(dir, FoundBy::Flag);
    }
    if let Some(dir) = std::env::var_os("CLOUDBASE_DIR").filter(|v| !v.is_empty()) {
        return check(Path::new(&dir), FoundBy::Env);
    }
    let cwd = std::env::current_dir().context("cannot read the current folder")?;
    for dir in cwd.ancestors() {
        if is_base(dir) {
            return Ok((dir.to_path_buf(), FoundBy::Search));
        }
    }
    let pointer = match (pointer_path(), read_pointer()) {
        (Some(file), Some(dir)) => match check(&dir, FoundBy::Pointer) {
            Ok(found) => return Ok(found),
            Err(e) => format!("\nThe pointer file {} is stale: {e:#}. Rerun `cb setup` in the base.", file.display()),
        },
        _ => String::new(),
    };
    bail!(
        "no base found: no folder from {} upward has a config.yaml with a `version` key, and this machine has no \
         pointer to one.{pointer}\n\
         Run inside a base, pass --base <dir>, set CLOUDBASE_DIR, run `cb setup` in the base once, or create one with `cb init <dir>`.",
        cwd.display()
    )
}

fn check(dir: &Path, by: FoundBy) -> Result<(PathBuf, FoundBy)> {
    let dir = dir.canonicalize().with_context(|| format!("base folder {} (from {}) does not exist", dir.display(), by.describe()))?;
    if !is_base(&dir) {
        bail!("{} (from {}) is not a base: it needs a config.yaml with a `version` key", dir.display(), by.describe());
    }
    Ok((dir, by))
}
