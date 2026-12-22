//! The hub: live state in Postgres behind `cb serve`.
//!
//! `store` holds every operation once. `serve` exposes them over HTTP, `admin` runs the few that
//! need direct database access (migrations, users, nodes, tokens), and `client`, `commands` and
//! `mcp` are the ways people and agents reach a running hub.

pub mod admin;
pub mod agents;
pub mod client;
pub mod commands;
pub mod hooks;
pub mod mcp;
pub mod mcp_http;
pub mod serve;
pub mod store;
pub mod stream;

use crate::config::Config;
use anyhow::{bail, Context, Result};
use rand::Rng;
use sha2::{Digest, Sha256};
use sqlx::postgres::{PgConnectOptions, PgPoolOptions};
use sqlx::PgPool;
use std::str::FromStr;

pub const DEFAULT_URL: &str = "http://127.0.0.1:7400";
pub const DEFAULT_LISTEN: &str = "127.0.0.1:7400";
pub const DEFAULT_DATABASE: &str = "postgres:///cloudbase?host=/var/run/postgresql";
pub const TOKEN_ENV: &str = "CB_HUB_TOKEN";
pub const SESSION_ENV: &str = "CB_SESSION";

pub static MIGRATOR: sqlx::migrate::Migrator = sqlx::migrate!("./migrations");

/// Turns 30s, 10m, 2h or 1d into a duration.
pub fn parse_duration(t: &str) -> Result<chrono::Duration> {
    let t = t.trim();
    let (num, unit) = t.split_at(t.len().saturating_sub(1));
    let n: i64 = num.parse().with_context(|| format!("{t:?} is not a duration such as 30s, 10m, 2h or 1d"))?;
    Ok(match unit {
        "s" => chrono::Duration::seconds(n),
        "m" => chrono::Duration::minutes(n),
        "h" => chrono::Duration::hours(n),
        "d" => chrono::Duration::days(n),
        _ => bail!("{t:?} is not a duration such as 30s, 10m, 2h or 1d"),
    })
}

/// Settings the hub reads, with the engine's fallbacks.
#[derive(Debug, Clone)]
pub struct HubSettings {
    pub listen: String,
    pub database: String,
    pub lease: chrono::Duration,
    pub heartbeat: chrono::Duration,
    /// `hub.hooks.listen`: the public listener for incoming webhooks, off when unset.
    pub hooks_listen: Option<String>,
    /// Where hook entries and their secrets are read: `hub.hooks.base`, else the base `cb serve` runs in.
    pub hooks_base: Option<std::path::PathBuf>,
    pub hook_limits: hooks::Limits,
    pub default_sensitivity: String,
    /// `agents.root` and the limits of the agent tree.
    pub agents: agents::AgentSettings,
}

impl HubSettings {
    pub fn from_config(cfg: &Config) -> Result<HubSettings> {
        Ok(HubSettings {
            listen: cfg.get_str("hub.listen").unwrap_or_else(|| DEFAULT_LISTEN.into()),
            database: cfg.get_str("hub.database").unwrap_or_else(|| DEFAULT_DATABASE.into()),
            lease: parse_duration(&cfg.get_str("work.lease").unwrap_or_else(|| "10m".into()))?,
            heartbeat: parse_duration(&cfg.get_str("work.heartbeat").unwrap_or_else(|| "2m".into()))?,
            hooks_listen: cfg.get_str("hub.hooks.listen").filter(|l| !l.trim().is_empty()),
            hooks_base: cfg.path("hub.hooks.base").or_else(|| cfg.has_base().then(|| cfg.base.clone())),
            hook_limits: hooks::Limits {
                max_body: match cfg.get_str("hub.hooks.max_body") {
                    Some(t) => hooks::parse_size(&t).map_err(anyhow::Error::msg)?,
                    None => hooks::DEFAULT_MAX_BODY,
                },
                rate: hooks::Rate::parse(&cfg.get_str("hub.hooks.rate").unwrap_or_else(|| hooks::DEFAULT_RATE.into()))
                    .map_err(anyhow::Error::msg)?,
            },
            default_sensitivity: cfg.get_str("sensitivity.default").unwrap_or_else(|| store::DEFAULT_SENSITIVITY.into()),
            agents: agents::AgentSettings::from_config(cfg)?,
        })
    }
}

/// Connects to Postgres. A URL with no user name signs in as the operating-system user, which
/// suits peer authentication over the local socket.
pub async fn connect(database: &str) -> Result<PgPool> {
    let mut opts = PgConnectOptions::from_str(database).with_context(|| format!("hub.database {database:?} is not a Postgres URL"))?;
    if !database.contains('@') {
        if let Ok(user) = std::env::var("USER") {
            opts = opts.username(&user);
        }
    }
    PgPoolOptions::new()
        .max_connections(8)
        .acquire_timeout(std::time::Duration::from_secs(5))
        .connect_with(opts)
        .await
        .with_context(|| "cannot connect to the hub's database (hub.database)".to_string())
}

/// Lowercase letters and digits, for readable random ids.
pub fn random_id(len: usize) -> String {
    const ALPHABET: &[u8] = b"abcdefghijkmnpqrstuvwxyz23456789";
    let mut rng = rand::rng();
    (0..len).map(|_| ALPHABET[rng.random_range(0..ALPHABET.len())] as char).collect()
}

pub fn new_token() -> String {
    let bytes: [u8; 24] = rand::rng().random();
    format!("cbt_{}", hex::encode(bytes))
}

pub fn hash_token(token: &str) -> String {
    hex::encode(Sha256::digest(token.as_bytes()))
}

pub fn token_prefix(token: &str) -> String {
    token.chars().take(12).collect()
}

/// Ids people and agents type: lowercase letters, digits, dots, dashes and underscores.
pub fn valid_id(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= 120
        && id.chars().all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || matches!(c, '.' | '-' | '_'))
        && id.chars().next().is_some_and(|c| c.is_ascii_alphanumeric())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn durations_and_ids() {
        assert_eq!(parse_duration("10m").unwrap(), chrono::Duration::minutes(10));
        assert_eq!(parse_duration("2h").unwrap(), chrono::Duration::hours(2));
        assert!(parse_duration("10").is_err());
        assert!(parse_duration("m").is_err());
        assert!(valid_id("builder.claude.box1.k3f9"));
        assert!(valid_id("base-23"));
        assert!(!valid_id("Base 23"));
        assert!(!valid_id(".hidden"));
        let t = new_token();
        assert!(t.starts_with("cbt_") && t.len() == 52);
        assert_eq!(hash_token(&t).len(), 64);
    }
}
