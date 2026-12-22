//! `cb hub ...`: the few operations that go straight to the database. Run them on the hub's machine
//! as the system user that owns the database (e.g. `sudo -u cloudbase cb hub migrate`).

use super::{hash_token, new_token, token_prefix, valid_id, HubSettings};
use anyhow::{bail, Context, Result};
use chrono::{DateTime, Utc};
use clap::Subcommand;
use sqlx::PgPool;

#[derive(Subcommand)]
pub enum HubCmd {
    /// Bring the database schema up to this engine's version. Safe to rerun.
    Migrate,
    /// Show the schema version and counts. Changes nothing.
    Status,
    /// People who use the hub.
    User {
        #[command(subcommand)]
        action: UserCmd,
    },
    /// Machines that join the hub.
    Node {
        #[command(subcommand)]
        action: NodeCmd,
    },
    /// Bearer tokens for users and nodes.
    Token {
        #[command(subcommand)]
        action: TokenCmd,
    },
}

#[derive(Subcommand)]
pub enum UserCmd {
    /// Add a user, or update their name, clearance and admin flag.
    Add {
        id: String,
        #[arg(long)]
        name: Option<String>,
        /// open, personal or private.
        #[arg(long, default_value = "personal")]
        clearance: String,
        #[arg(long)]
        admin: bool,
    },
    List,
}

#[derive(Subcommand)]
pub enum NodeCmd {
    /// Add a node (matching an entry in fleet/nodes/), or update its title and clearance. Safe to rerun.
    Add {
        id: String,
        #[arg(long)]
        title: Option<String>,
        /// open, personal or private; a new node gets personal.
        #[arg(long)]
        clearance: Option<String>,
    },
    List,
}

#[derive(Subcommand)]
pub enum TokenCmd {
    /// Issue a token. It is printed once and only its hash is stored.
    Issue {
        #[arg(long, conflicts_with = "node", required_unless_present = "node")]
        user: Option<String>,
        #[arg(long)]
        node: Option<String>,
        /// A note on where the token lives, e.g. "macbook secrets/hub-token".
        #[arg(long)]
        label: Option<String>,
    },
    List,
    /// Revoke a token by the prefix `cb hub token list` shows.
    Revoke {
        prefix: String,
    },
}

type NodeRow = (String, Option<String>, Option<DateTime<Utc>>, String);
type TokenRow = (String, String, String, Option<String>, DateTime<Utc>, Option<DateTime<Utc>>, Option<DateTime<Utc>>);

pub fn run(settings: &HubSettings, cmd: HubCmd) -> Result<()> {
    let rt = tokio::runtime::Builder::new_multi_thread().enable_all().build()?;
    rt.block_on(async {
        let pool = super::connect(&settings.database).await?;
        let r = dispatch(&pool, cmd).await;
        pool.close().await;
        r
    })
}

async fn dispatch(pool: &PgPool, cmd: HubCmd) -> Result<()> {
    match cmd {
        HubCmd::Migrate => {
            let before = applied(pool).await?;
            super::MIGRATOR.run(pool).await.context("migration failed")?;
            let after = applied(pool).await?;
            let new: Vec<_> = after.iter().filter(|v| !before.contains(v)).collect();
            if new.is_empty() {
                println!("Schema is up to date ({} migrations).", after.len());
            } else {
                println!("Applied {} migration(s): {new:?}", new.len());
            }
        }
        HubCmd::Status => {
            let done = applied(pool).await?;
            let all: Vec<i64> = super::MIGRATOR.iter().map(|m| m.version).collect();
            let pending: Vec<_> = all.iter().filter(|v| !done.contains(v)).collect();
            println!("migrations: {} applied, {} pending {:?}", done.len(), pending.len(), pending);
            if pending.len() < all.len() {
                for t in
                    ["users", "nodes", "tokens", "instances", "sessions", "work", "events", "messages", "agent_hosts", "agent_requests"]
                {
                    let (n,): (i64,) = sqlx::query_as(&format!("select count(*) from {t}")).fetch_one(pool).await?;
                    println!("{t:<10} {n}");
                }
            }
        }
        HubCmd::User { action: UserCmd::Add { id, name, clearance, admin } } => {
            if !valid_id(&id) {
                bail!("user id {id:?} must be lowercase letters, digits, dots and dashes");
            }
            if !["open", "personal", "private"].contains(&clearance.as_str()) {
                bail!("clearance must be open, personal or private");
            }
            let name = name.unwrap_or_else(|| id.clone());
            sqlx::query(
                "insert into users (id, name, clearance, admin) values ($1, $2, $3, $4)
                 on conflict (id) do update set name = excluded.name, clearance = excluded.clearance, admin = excluded.admin",
            )
            .bind(&id)
            .bind(&name)
            .bind(&clearance)
            .bind(admin)
            .execute(pool)
            .await?;
            println!("user {id}: clearance {clearance}{}", if admin { ", admin" } else { "" });
        }
        HubCmd::User { action: UserCmd::List } => {
            let rows: Vec<(String, String, String, bool)> =
                sqlx::query_as("select id, name, clearance, admin from users order by id").fetch_all(pool).await?;
            println!("{:<16} {:<10} {:<6} NAME", "USER", "CLEARANCE", "ADMIN");
            for (id, name, c, a) in rows {
                println!("{id:<16} {c:<10} {:<6} {name}", if a { "yes" } else { "" });
            }
        }
        HubCmd::Node { action: NodeCmd::Add { id, title, clearance } } => {
            if !valid_id(&id) {
                bail!("node id {id:?} must be lowercase letters, digits, dots and dashes");
            }
            if clearance.as_deref().is_some_and(|c| !["open", "personal", "private"].contains(&c)) {
                bail!("clearance must be open, personal or private");
            }
            let (c,): (String,) = sqlx::query_as(
                "insert into nodes (id, title, clearance) values ($1, $2, coalesce($3, 'personal'))
                 on conflict (id) do update set title = coalesce(excluded.title, nodes.title), clearance = coalesce($3, nodes.clearance)
                 returning clearance",
            )
            .bind(&id)
            .bind(&title)
            .bind(&clearance)
            .fetch_one(pool)
            .await?;
            println!("node {id}: clearance {c}");
        }
        HubCmd::Node { action: NodeCmd::List } => {
            let rows: Vec<NodeRow> =
                sqlx::query_as("select id, title, last_seen, clearance from nodes order by id").fetch_all(pool).await?;
            println!("{:<16} {:<10} {:<22} TITLE", "NODE", "CLEARANCE", "LAST SEEN");
            for (id, t, seen, c) in rows {
                println!(
                    "{id:<16} {c:<10} {:<22} {}",
                    seen.map(|s| s.format("%Y-%m-%d %H:%M").to_string()).unwrap_or("-".into()),
                    t.unwrap_or_default()
                );
            }
        }
        HubCmd::Token { action: TokenCmd::Issue { user, node, label } } => {
            let (kind, subject) = match (user, node) {
                (Some(u), _) => ("user", u),
                (_, Some(n)) => ("node", n),
                _ => bail!("give --user or --node"),
            };
            let table = if kind == "user" { "users" } else { "nodes" };
            let found: Option<(String,)> =
                sqlx::query_as(&format!("select id from {table} where id = $1")).bind(&subject).fetch_optional(pool).await?;
            if found.is_none() {
                bail!("no {kind} {subject}; add it first with `cb hub {kind} add {subject}`");
            }
            let token = new_token();
            sqlx::query("insert into tokens (hash, prefix, subject_kind, subject, label) values ($1, $2, $3, $4, $5)")
                .bind(hash_token(&token))
                .bind(token_prefix(&token))
                .bind(kind)
                .bind(&subject)
                .bind(&label)
                .execute(pool)
                .await?;
            eprintln!("Token for {kind} {subject}. It is shown only now; store it in the client's secrets/hub-token (mode 600).");
            println!("{token}");
        }
        HubCmd::Token { action: TokenCmd::List } => {
            let rows: Vec<TokenRow> =
                sqlx::query_as("select prefix, subject_kind, subject, label, created, last_used, revoked from tokens order by created")
                    .fetch_all(pool)
                    .await?;
            println!("{:<13} {:<20} {:<17} {:<17} LABEL", "PREFIX", "FOR", "CREATED", "LAST USED");
            let fmt = |d: Option<DateTime<Utc>>| d.map(|d| d.format("%Y-%m-%d %H:%M").to_string()).unwrap_or("-".into());
            for (p, k, s, l, c, u, r) in rows {
                let label = l.unwrap_or_default();
                let revoked = if r.is_some() { " (revoked)" } else { "" };
                println!("{p:<13} {:<20} {:<17} {:<17} {label}{revoked}", format!("{k}:{s}"), fmt(Some(c)), fmt(u));
            }
        }
        HubCmd::Token { action: TokenCmd::Revoke { prefix } } => {
            let r =
                sqlx::query("update tokens set revoked = now() where prefix = $1 and revoked is null").bind(&prefix).execute(pool).await?;
            match r.rows_affected() {
                0 => bail!("no live token with prefix {prefix}"),
                n => println!("revoked {n} token(s)"),
            }
        }
    }
    Ok(())
}

async fn applied(pool: &PgPool) -> Result<Vec<i64>> {
    let exists: (bool,) = sqlx::query_as("select to_regclass('_sqlx_migrations') is not null").fetch_one(pool).await?;
    if !exists.0 {
        return Ok(Vec::new());
    }
    Ok(sqlx::query_as::<_, (i64,)>("select version from _sqlx_migrations where success order by version")
        .fetch_all(pool)
        .await?
        .into_iter()
        .map(|r| r.0)
        .collect())
}
