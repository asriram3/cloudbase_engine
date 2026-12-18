//! Findings: what checks report, printed for people or as JSON.

use serde::Serialize;

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Level {
    Error,
    Warning,
    Info,
}

#[derive(Debug, Clone, Serialize)]
pub struct Finding {
    pub level: Level,
    /// Short rule name, stable for scripts, e.g. `missing-field`.
    pub rule: &'static str,
    /// File the finding is about, relative to the base, if any.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub path: Option<String>,
    pub message: String,
}

impl Finding {
    pub fn new(level: Level, rule: &'static str, path: Option<&str>, message: impl Into<String>) -> Self {
        Finding { level, rule, path: path.map(str::to_string), message: message.into() }
    }
    pub fn error(rule: &'static str, path: Option<&str>, message: impl Into<String>) -> Self {
        Self::new(Level::Error, rule, path, message)
    }
    pub fn warning(rule: &'static str, path: Option<&str>, message: impl Into<String>) -> Self {
        Self::new(Level::Warning, rule, path, message)
    }
    pub fn info(rule: &'static str, path: Option<&str>, message: impl Into<String>) -> Self {
        Self::new(Level::Info, rule, path, message)
    }
}

pub fn count(findings: &[Finding], level: Level) -> usize {
    findings.iter().filter(|f| f.level == level).count()
}

/// Prints findings sorted by file, then a one-line summary. Info lines only when `verbose`.
pub fn print(findings: &[Finding], verbose: bool) {
    let mut sorted: Vec<&Finding> = findings.iter().filter(|f| verbose || f.level != Level::Info).collect();
    sorted.sort_by(|a, b| (&a.path, a.level, &a.message).cmp(&(&b.path, b.level, &b.message)));
    for f in sorted {
        let level = match f.level {
            Level::Error => "error  ",
            Level::Warning => "warning",
            Level::Info => "info   ",
        };
        match &f.path {
            Some(p) => println!("{level} {p}: {} [{}]", f.message, f.rule),
            None => println!("{level} {} [{}]", f.message, f.rule),
        }
    }
    let (e, w, i) = (count(findings, Level::Error), count(findings, Level::Warning), count(findings, Level::Info));
    let info = if verbose || i == 0 { format!("{i} info") } else { format!("{i} info, shown with --verbose") };
    println!("{e} errors, {w} warnings, {info}");
}

pub fn print_json(findings: &[Finding]) -> anyhow::Result<()> {
    println!("{}", serde_json::to_string_pretty(findings)?);
    Ok(())
}
