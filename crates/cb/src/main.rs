//! `cb`: the Cloudbase engine.

mod agents;
mod base;
mod chat;
mod config;
mod doctor;
mod embedded;
mod entries;
mod graph;
mod help;
mod hub;
mod init;
mod lint;
mod report;
mod runner;
mod setup;
mod sync;
mod types;
mod util;
mod wiki;
mod workspace;

use anyhow::{Context, Result};
use clap::{Parser, Subcommand};
use report::{count, Level};
use std::path::PathBuf;
use std::process::ExitCode;

#[derive(Parser)]
#[command(name = "cb", version, about = "The Cloudbase engine: reads, checks and runs a base", disable_help_subcommand = true)]
struct Cli {
    /// The base folder. Otherwise CLOUDBASE_DIR, then the nearest folder upward with a config.yaml, then the pointer cb setup wrote.
    #[arg(long, global = true, value_name = "DIR")]
    base: Option<PathBuf>,
    /// Override one setting for this run, e.g. --set work.lease=5m. Repeatable.
    #[arg(long = "set", global = true, value_name = "KEY=VALUE")]
    sets: Vec<String>,
    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand)]
enum Command {
    /// Read and check settings.
    Config {
        #[command(subcommand)]
        action: ConfigAction,
    },
    /// Check every entry against its type, ids, dates and links.
    Lint {
        /// Print findings as JSON.
        #[arg(long)]
        json: bool,
        /// Also show info lines, such as unset recommended fields.
        #[arg(long, short)]
        verbose: bool,
        /// Fail on warnings too.
        #[arg(long)]
        strict: bool,
    },
    /// List the types and relationships, or show one with its fields.
    Types {
        /// A type or relationship id, e.g. ticket or lives_in.
        id: Option<String>,
    },
    /// Create a new base from the generic starter template. Never overwrites a file.
    Init {
        dir: PathBuf,
        /// Show what would be created without writing anything.
        #[arg(long)]
        dry_run: bool,
    },
    /// Prepare this machine for the base. Safe to rerun.
    Setup {
        /// This machine's node name, if its hostname matches no node entry.
        #[arg(long)]
        node: Option<String>,
        /// The folder holding your repos; defaults to the base's parent folder.
        #[arg(long)]
        repos_root: Option<String>,
        /// Show what would change without changing anything.
        #[arg(long)]
        dry_run: bool,
    },
    /// Check this machine and its base. Changes nothing.
    Doctor,
    /// Sync the base with its git remote: auto-commit quiet edits (if on), pull, rebase, push. See `cb help sync`.
    Sync {
        #[command(subcommand)]
        action: Option<SyncCmd>,
        /// Show what it would do. Fetches the remote, changes nothing else.
        #[arg(long)]
        dry_run: bool,
        /// Same as `cb sync status`.
        #[arg(long)]
        status: bool,
        /// With --status: print as JSON.
        #[arg(long)]
        json: bool,
    },
    /// Read the engine's docs: cb help, or cb help <topic>.
    Help { topic: Option<String> },

    /// Run the hub: the HTTP API over the live database.
    Serve {
        /// Address to listen on; otherwise hub.listen (default 127.0.0.1:7400).
        #[arg(long)]
        listen: Option<String>,
    },
    /// Hub admin, straight on the database: migrate, status, users, nodes, tokens.
    Hub {
        #[command(subcommand)]
        action: hub::admin::HubCmd,
    },
    /// Start a session: take a slot in the roster for a role.
    Join(hub::commands::JoinArgs),
    /// End this session; its held work goes back to the queue.
    Leave,
    /// Renew this session's lease and see waiting messages.
    Heartbeat,
    /// Show who your token is and the current session.
    Whoami {
        #[arg(long)]
        json: bool,
    },
    /// List the roster's slots and who holds them, or add one.
    Roster {
        #[arg(long, global = true)]
        json: bool,
        #[command(subcommand)]
        action: Option<hub::commands::RosterCmd>,
    },
    /// Queue, claim and finish work.
    Work {
        #[arg(long, global = true)]
        json: bool,
        #[command(subcommand)]
        action: hub::commands::WorkCmd,
    },
    /// Record what happened as an event.
    Log(hub::commands::LogArgs),
    /// Send and read messages between slots, roles and tasks.
    Msg {
        #[arg(long, global = true)]
        json: bool,
        #[command(subcommand)]
        action: hub::commands::MsgCmd,
    },
    /// Read the hub's event record, or follow it live with --follow.
    Events(hub::commands::EventsArgs),
    /// Task helpers: render a task's log.md from the hub's events.
    Task {
        #[arg(long, global = true)]
        json: bool,
        #[command(subcommand)]
        action: hub::commands::TaskCmd,
    },
    /// Serve the hub's operations to an agent over MCP (stdin/stdout).
    Mcp,
    /// The agent tree: see, start, write to, read, move and stop agents on every machine. See `cb help agents`.
    Agent {
        /// Print as JSON.
        #[arg(long, global = true)]
        json: bool,
        #[command(subcommand)]
        action: agents::commands::AgentCmd,
    },
    /// The wiki: capture, query, show, lint, rename, index, ingest and rules. See `cb help wiki`.
    Wiki {
        #[command(subcommand)]
        action: Option<wiki::WikiCmd>,
    },
    /// Run the chat adapter: mirror the hub into the chat and relay people's messages to the dispatcher. Runs until stopped.
    Chat,
    /// Start agents on this node for the work waiting for its slots. Runs until stopped.
    Runner {
        /// Start what can start now, wait for those runs to end, and exit.
        #[arg(long)]
        once: bool,
    },
}

#[derive(Subcommand)]
enum SyncCmd {
    /// Branch, ahead/behind, uncommitted files, and the last run. Changes nothing, fetches nothing.
    Status {
        #[arg(long)]
        json: bool,
    },
}

#[derive(Subcommand)]
enum ConfigAction {
    /// Print a merged setting, or all settings with no key.
    Get {
        /// A dotted key, e.g. work.lease.
        key: Option<String>,
        /// Also say which layer set it.
        #[arg(long)]
        source: bool,
        /// Print as JSON.
        #[arg(long)]
        json: bool,
    },
    /// Validate config.yaml, config.local.yaml, CLOUDBASE_* variables and --set flags.
    Check {
        #[arg(long)]
        json: bool,
    },
}

fn main() -> ExitCode {
    // Exit quietly when output is piped into something that stops reading, e.g. `cb events | head`.
    #[cfg(unix)]
    unsafe {
        libc::signal(libc::SIGPIPE, libc::SIG_DFL);
    }
    let cli = Cli::parse();
    match run(cli) {
        Ok(code) => code,
        Err(e) => {
            eprintln!("cb: {e:#}");
            ExitCode::from(2)
        }
    }
}

fn run(cli: Cli) -> Result<ExitCode> {
    let ok = |b: bool| if b { ExitCode::SUCCESS } else { ExitCode::from(1) };
    match cli.command {
        Command::Help { topic } => {
            help::run(topic.as_deref())?;
            Ok(ExitCode::SUCCESS)
        }
        Command::Init { dir, dry_run } => {
            init::run(&dir, dry_run)?;
            Ok(ExitCode::SUCCESS)
        }
        Command::Types { id } => {
            let (base, _) = base::find(cli.base.as_deref())?;
            let cfg = config::Config::load(&base, &cli.sets)?;
            let scan = lint::scan(&cfg);
            show_types(&scan.registry, id.as_deref())?;
            Ok(ExitCode::SUCCESS)
        }
        Command::Config { action } => {
            let (base, _) = base::find(cli.base.as_deref())?;
            let cfg = config::Config::load(&base, &cli.sets)?;
            match action {
                ConfigAction::Get { key, source, json } => {
                    let value = match &key {
                        Some(k) => cfg.get(k).cloned().with_context(|| format!("`{k}` is not set"))?,
                        None => cfg.merged.clone(),
                    };
                    if json {
                        println!("{}", serde_json::to_string_pretty(&value)?);
                    } else {
                        println!("{}", config::render(&value)?);
                    }
                    if let (true, Some(k)) = (source, &key) {
                        eprintln!("(set by {})", cfg.source_of(k).unwrap_or("?"));
                    }
                    Ok(ExitCode::SUCCESS)
                }
                ConfigAction::Check { json } => {
                    let findings = config::check(&cfg);
                    if json {
                        report::print_json(&findings)?;
                    } else {
                        report::print(&findings, true);
                    }
                    Ok(ok(count(&findings, Level::Error) == 0))
                }
            }
        }
        Command::Lint { json, verbose, strict } => {
            let (base, _) = base::find(cli.base.as_deref())?;
            let cfg = config::Config::load(&base, &cli.sets)?;
            let scan = lint::scan(&cfg);
            let findings = lint::lint(&scan, &cfg);
            if json {
                report::print_json(&findings)?;
            } else {
                println!("Checked {} entries against {} types.", scan.entries.len(), scan.registry.types.len());
                report::print(&findings, verbose);
            }
            let bad = count(&findings, Level::Error) + if strict { count(&findings, Level::Warning) } else { 0 };
            Ok(ok(bad == 0))
        }
        Command::Setup { node, repos_root, dry_run } => {
            let (base, _) = base::find(cli.base.as_deref())?;
            setup::run(&base, &cli.sets, &setup::Options { node, repos_root, dry_run })?;
            Ok(ExitCode::SUCCESS)
        }
        Command::Serve { listen } => {
            let cfg = config::Config::load_or_defaults(cli.base.as_deref(), &cli.sets)?;
            let mut settings = hub::HubSettings::from_config(&cfg)?;
            if let Some(l) = listen {
                settings.listen = l;
            }
            let rt = tokio::runtime::Builder::new_multi_thread().enable_all().build()?;
            rt.block_on(hub::serve::run(settings))?;
            Ok(ExitCode::SUCCESS)
        }
        Command::Hub { action } => {
            let cfg = config::Config::load_or_defaults(cli.base.as_deref(), &cli.sets)?;
            hub::admin::run(&hub::HubSettings::from_config(&cfg)?, action)?;
            Ok(ExitCode::SUCCESS)
        }
        Command::Join(a) => hub_cmd(&cli.base, &cli.sets, |c| hub::commands::join(c, a)),
        Command::Leave => hub_cmd(&cli.base, &cli.sets, hub::commands::leave),
        Command::Heartbeat => hub_cmd(&cli.base, &cli.sets, hub::commands::heartbeat),
        Command::Whoami { json } => hub_cmd(&cli.base, &cli.sets, |c| hub::commands::whoami(c, json)),
        Command::Roster { json, action } => hub_cmd(&cli.base, &cli.sets, |c| hub::commands::roster(c, action, json)),
        Command::Work { json, action } => hub_cmd(&cli.base, &cli.sets, |c| hub::commands::work(c, action, json)),
        Command::Log(a) => hub_cmd(&cli.base, &cli.sets, |c| hub::commands::log(c, a)),
        Command::Msg { json, action } => hub_cmd(&cli.base, &cli.sets, |c| hub::commands::msg(c, action, json)),
        Command::Events(a) => hub_cmd(&cli.base, &cli.sets, |c| hub::commands::events(c, a)),
        Command::Task { json, action } => hub_cmd(&cli.base, &cli.sets, |c| hub::commands::task(c, action, json)),
        Command::Agent { json, action } => {
            use agents::commands::AgentCmd;
            match action {
                AgentCmd::Hook { .. } => {
                    agents::hook::run(cli.base.as_deref(), &cli.sets);
                    Ok(ExitCode::SUCCESS)
                }
                AgentCmd::Exec { file } => {
                    agents::spawn::exec(&file)?;
                    Ok(ExitCode::SUCCESS)
                }
                AgentCmd::Serve { once } => {
                    agents::serve::run(cli.base, cli.sets, once)?;
                    Ok(ExitCode::SUCCESS)
                }
                action => {
                    let cfg = config::Config::load_or_defaults(cli.base.as_deref(), &cli.sets)?;
                    Ok(ok(agents::commands::run(&cfg, action, json)?))
                }
            }
        }
        Command::Mcp => {
            let cfg = config::Config::load_or_defaults(cli.base.as_deref(), &cli.sets)?;
            hub::mcp::run(cfg)?;
            Ok(ExitCode::SUCCESS)
        }
        Command::Chat => {
            let cfg = config::Config::load_or_defaults(cli.base.as_deref(), &cli.sets)?;
            chat::run(&cfg)?;
            Ok(ExitCode::SUCCESS)
        }
        Command::Runner { once } => {
            let cfg = config::Config::load_or_defaults(cli.base.as_deref(), &cli.sets)?;
            runner::run(&cfg, once)?;
            Ok(ExitCode::SUCCESS)
        }
        Command::Wiki { action } => {
            let (base, _) = base::find(cli.base.as_deref())?;
            let cfg = config::Config::load(&base, &cli.sets)?;
            Ok(ok(wiki::run(&cfg, action)?))
        }
        Command::Sync { action, dry_run, status, json } => {
            let (base, _) = base::find(cli.base.as_deref())?;
            let cfg = config::Config::load(&base, &cli.sets)?;
            match (action, status) {
                (Some(SyncCmd::Status { json: j }), _) => {
                    sync::print_status(&cfg, j || json)?;
                    Ok(ExitCode::SUCCESS)
                }
                (None, true) => {
                    sync::print_status(&cfg, json)?;
                    Ok(ExitCode::SUCCESS)
                }
                (None, false) => Ok(ok(sync::run(&cfg, &cli.sets, dry_run)?)),
            }
        }
        Command::Doctor => {
            let (base, by) = base::find(cli.base.as_deref())?;
            Ok(ok(doctor::run(&base, by, &cli.sets)))
        }
    }
}

/// Hub client commands read the base's settings when there is a base, else engine defaults.
fn hub_cmd(base: &Option<PathBuf>, sets: &[String], f: impl FnOnce(&config::Config) -> Result<()>) -> Result<ExitCode> {
    let cfg = config::Config::load_or_defaults(base.as_deref(), sets)?;
    f(&cfg)?;
    Ok(ExitCode::SUCCESS)
}

fn show_types(reg: &types::Registry, id: Option<&str>) -> Result<()> {
    match id {
        None => {
            println!("{:<14} {:<10} DEFINED IN", "TYPE", "EXTENDS");
            for t in reg.types.values() {
                let parent = t.extends.clone().unwrap_or_else(|| if t.id == types::ROOT { "-".into() } else { types::ROOT.into() });
                let src = if t.overrides_engine { format!("{} (replaces the engine's)", t.source) } else { t.source.clone() };
                println!("{:<14} {:<10} {}", t.id, parent, src);
            }
            println!("\n{:<14} {:<14} {:<30} DEFINED IN", "RELATION", "REVERSE", "CONNECTS");
            for r in reg.relations.values() {
                let side = |v: &[String]| if v.is_empty() { "any".to_string() } else { v.join("|") };
                let src = if r.overrides_engine { format!("{} (replaces the engine's)", r.source) } else { r.source.clone() };
                println!("{:<14} {:<14} {:<30} {}", r.id, r.reverse_name(), format!("{} -> {}", side(&r.from), side(&r.to)), src);
            }
        }
        Some(id) if !reg.types.contains_key(id) && reg.relations.contains_key(id) => {
            let r = &reg.relations[id];
            let side = |v: &[String]| if v.is_empty() { "any entry".to_string() } else { v.join(", ") };
            println!("{} ({id}), a relationship", r.title.clone().unwrap_or_else(|| id.to_string()));
            println!("defined in: {}", r.source);
            println!("from:       {}", side(&r.from));
            println!("to:         {}", side(&r.to));
            println!("reverse:    {}{}", r.reverse_name(), if r.symmetric { " (symmetric)" } else { " (computed, never written)" });
            if !r.meaning.is_empty() {
                println!("meaning:    {}", r.meaning);
            }
        }
        Some(id) => {
            let t = reg.types.get(id).with_context(|| format!("no type or relation `{id}`; `cb types` lists them"))?;
            let r = reg.resolve(id).expect("known type resolves");
            println!("{} ({})", t.title.clone().unwrap_or_else(|| id.to_string()), id);
            println!("defined in: {}", t.source);
            println!("chain:      {}", r.chain.join(" < "));
            println!("required:   {}", r.required.join(", "));
            println!("recommended: {}", if r.recommended.is_empty() { "-".into() } else { r.recommended.join(", ") });
            if let Some(f) = &r.file {
                println!("file name:  always {f}");
            }
            println!("fields:");
            for (name, s) in &r.fields {
                let mut bits = Vec::new();
                if let Some(f) = &s.format {
                    bits.push(f.clone());
                }
                if let Some(v) = &s.values {
                    bits.push(format!("one of {}", v.join("|")));
                }
                if let Some(p) = &s.pattern {
                    bits.push(format!("matches {p}"));
                }
                let desc = s.description.as_deref().map(|d| format!("  {d}")).unwrap_or_default();
                println!("  {name:<14} {}{desc}", bits.join(", "));
            }
            if !r.kinds.is_empty() {
                println!("kinds:");
                for (k, kd) in &r.kinds {
                    println!("  {k:<14} {}", kd.description.clone().unwrap_or_default());
                }
            }
        }
    }
    Ok(())
}
