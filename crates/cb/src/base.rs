//! Finding the base: `--base`, then `CLOUDBASE_DIR`, then an upward search for its `config.yaml`.

use anyhow::{bail, Context, Result};
use std::path::{Path, PathBuf};

pub const CONFIG: &str = "config.yaml";
pub const LOCAL_CONFIG: &str = "config.local.yaml";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FoundBy {
    Flag,
    Env,
    Search,
}

impl FoundBy {
    pub fn describe(self) -> &'static str {
        match self {
            FoundBy::Flag => "the --base flag",
            FoundBy::Env => "CLOUDBASE_DIR",
            FoundBy::Search => "searching upward from the current folder",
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
    bail!(
        "no base found: no folder from {} upward has a config.yaml with a `version` key.\n\
         Run inside a base, pass --base <dir>, set CLOUDBASE_DIR, or create one with `cb init <dir>`.",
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
