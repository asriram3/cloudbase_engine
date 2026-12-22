//! `cb setup`: prepares this machine for an existing base. Safe to rerun; never overwrites a choice.

use crate::base::LOCAL_CONFIG;
use crate::config::{self, Config};
use crate::lint;
use crate::report::{count, Level};
use crate::util::{self, git_ignores, is_git_repo, tilde, today};
use anyhow::{bail, Context, Result};
use std::io::Write;
use std::path::Path;

pub struct Options {
    pub node: Option<String>,
    pub repos_root: Option<String>,
    pub dry_run: bool,
}

/// Paths that must never be committed, and the .gitignore line that covers each.
pub const PRIVATE_PATHS: &[(&str, &str)] =
    &[(LOCAL_CONFIG, "/config.local.yaml"), (".env", "/.env"), ("secrets/", "/secrets/"), (".cb/", "/.cb/")];

struct Steps {
    dry_run: bool,
}

impl Steps {
    fn doing(&self, what: &str) {
        println!("  + {}{what}", if self.dry_run { "would " } else { "" });
    }
    fn kept(&self, what: &str) {
        println!("  = {what}");
    }
    fn note(&self, what: &str) {
        println!("  ! {what}");
    }
}

pub fn run(base: &Path, sets: &[String], opts: &Options) -> Result<()> {
    let s = Steps { dry_run: opts.dry_run };
    println!("Setting up this machine for the base at {}{}", tilde(base), if opts.dry_run { " (dry run: nothing changes)" } else { "" });

    println!("\nTools");
    match util::tool_version("git") {
        Some(v) => s.kept(&format!("git: {v}")),
        None => bail!("git is not installed; install it and rerun `cb setup`"),
    }
    for (tool, why) in [("claude", "Claude Code runtime"), ("tailscale", "private network client")] {
        match util::tool_version(tool) {
            Some(v) => s.kept(&format!("{tool}: {v}")),
            None => s.note(&format!("{tool} not found ({why}); only needed if this machine uses it")),
        }
    }

    println!("\nThis machine's settings ({LOCAL_CONFIG})");
    let cfg = Config::load(base, sets)?;
    let fleet = cfg.path("paths.fleet").unwrap_or_else(|| base.join("fleet"));
    let local = base.join(LOCAL_CONFIG);
    let mut planned_root = None;
    let node = if local.exists() {
        let node = cfg.get_str("node");
        s.kept(&format!("{LOCAL_CONFIG} exists; kept as it is (node: {})", node.as_deref().unwrap_or("not set")));
        if let (Some(want), Some(have)) = (&opts.node, &node) {
            if want != have {
                s.note(&format!("--node {want} differs from the file's node {have}; edit {LOCAL_CONFIG} to change it"));
            }
        }
        node
    } else {
        let node = match &opts.node {
            Some(n) => n.clone(),
            None => match guess_node(&fleet) {
                Some(n) => n,
                None => bail!(
                    "cannot tell which node this machine is: no entry in {} matches the hostname {:?}.\nRerun with --node <name>.",
                    tilde(&fleet.join("nodes")),
                    util::hostname().unwrap_or_default()
                ),
            },
        };
        let root = opts.repos_root.clone().unwrap_or_else(|| base.parent().map(tilde).unwrap_or_else(|| "~/dev".into()));
        let text = format!(
            "# This machine's settings. Git-ignored: never commit it. See `cb help config`.\nnode: {node}\nrepos:\n  root: {root}\n"
        );
        s.doing(&format!("write {LOCAL_CONFIG} (node: {node}, repos root: {root})"));
        planned_root = Some(root.clone());
        if !opts.dry_run {
            std::fs::write(&local, text).with_context(|| format!("cannot write {}", local.display()))?;
        }
        Some(node)
    };

    if let Some(node) = &node {
        let entry = fleet.join("nodes").join(format!("{node}.md"));
        if entry.exists() {
            s.kept(&format!("node entry {} exists", rel(base, &entry)));
        } else {
            s.doing(&format!("create node entry {} (fill in its details later)", rel(base, &entry)));
            if !opts.dry_run {
                std::fs::create_dir_all(entry.parent().unwrap())?;
                let d = today();
                let host = util::hostname().unwrap_or_default();
                std::fs::write(
                    &entry,
                    format!("---\nid: {node}\ntype: node\ntitle: {node}\ncreated: {d}\nupdated: {d}\nsensitivity: personal\nhostname: {host}\nroles: []\n---\n\nAdded by `cb setup`. Describe this machine here.\n"),
                )?;
            }
        }
    }

    println!("\nSecrets (kept only on this machine)");
    let secrets = base.join("secrets");
    if secrets.is_dir() {
        s.kept("secrets/ exists");
        if util::mode(&secrets).is_some_and(|m| m & 0o077 != 0) {
            s.doing("restrict secrets/ to its owner (mode 700)");
            if !opts.dry_run {
                util::set_mode(&secrets, 0o700)?;
            }
        }
    } else {
        s.doing("create secrets/ (mode 700)");
        if !opts.dry_run {
            std::fs::create_dir_all(&secrets)?;
            util::set_mode(&secrets, 0o700)?;
        }
    }
    let token = base.join(crate::hub::client::DEFAULT_TOKEN_FILE);
    if token.exists() {
        s.kept("secrets/hub-token exists");
        if util::mode(&token).is_some_and(|m| m & 0o077 != 0) {
            s.doing("restrict secrets/hub-token to its owner (mode 600)");
            if !opts.dry_run {
                util::set_mode(&token, 0o600)?;
            }
        }
    } else {
        let node = node.clone().unwrap_or_else(|| "<node>".into());
        println!("  - no secrets/hub-token: on the hub, an admin runs `cb hub token issue --node {node}`;");
        println!("    save what it prints to secrets/hub-token here (mode 600). See `cb help hub`.");
    }
    hook_secrets_step(&s, base, sets, opts.dry_run)?;
    chat_step(&s, base, sets);
    let env = base.join(".env");
    let example = base.join(".env.example");
    if env.exists() {
        s.kept(".env exists");
    } else if example.exists() {
        s.doing("create .env from .env.example (mode 600); fill in its values");
        if !opts.dry_run {
            std::fs::copy(&example, &env)?;
            util::set_mode(&env, 0o600)?;
        }
    } else {
        s.kept("no .env.example, so no .env is needed");
    }

    println!("\nKeeping private files out of git");
    if is_git_repo(base) {
        let missing: Vec<&str> = PRIVATE_PATHS.iter().filter(|(p, _)| !git_ignores(base, p)).map(|(_, line)| *line).collect();
        if missing.is_empty() {
            s.kept("config.local.yaml, .env, secrets/ and .cb/ are git-ignored");
        } else {
            s.doing(&format!("add {} to .gitignore", missing.join(", ")));
            if !opts.dry_run {
                let gi = base.join(".gitignore");
                let mut text = std::fs::read_to_string(&gi).unwrap_or_default();
                if !text.is_empty() && !text.ends_with('\n') {
                    text.push('\n');
                }
                text.push_str("\n# Private to each machine (added by cb setup)\n");
                for line in &missing {
                    text.push_str(line);
                    text.push('\n');
                }
                let mut f = std::fs::File::create(&gi)?;
                f.write_all(text.as_bytes())?;
            }
        }
    } else {
        s.note("the base is not a git repo yet; run `git init` there, then rerun `cb setup`");
    }

    pointer_step(&s, base, opts.dry_run)?;

    println!("\nWorkspace instructions for coding agents (cb help workspace)");
    let cfg = Config::load(base, sets)?;
    workspace_step(&s, &cfg, planned_root.as_deref(), opts.dry_run)?;

    println!("\nThe wiki's folders (cb help wiki)");
    let cfg = Config::load(base, sets)?;
    wiki_step(&s, &cfg, opts.dry_run)?;

    println!("\nSyncing the base on a timer (cb help sync)");
    for line in crate::sync::schedule::setup(&cfg, opts.dry_run)? {
        match line {
            crate::sync::schedule::Line::Doing(t) => s.doing(&t),
            crate::sync::schedule::Line::Kept(t) => s.kept(&t),
            crate::sync::schedule::Line::Note(t) => s.note(&t),
        }
    }

    println!("\nAgents (cb help agents)");
    for line in crate::agents::service::setup(&cfg, opts.dry_run)? {
        match line {
            crate::sync::schedule::Line::Doing(t) => s.doing(&t),
            crate::sync::schedule::Line::Kept(t) => s.kept(&t),
            crate::sync::schedule::Line::Note(t) => s.note(&t),
        }
    }

    println!("\nChecks");
    let findings = config::check(&cfg);
    let (e, w) = (count(&findings, Level::Error), count(&findings, Level::Warning));
    if e + w == 0 {
        s.kept("cb config check: no problems")
    } else {
        s.note(&format!("cb config check: {e} errors, {w} warnings"))
    }
    let scan = lint::scan(&cfg);
    let findings = lint::lint(&scan, &cfg);
    let (e, w) = (count(&findings, Level::Error), count(&findings, Level::Warning));
    let msg = format!("cb lint: {} entries, {e} errors, {w} warnings", scan.entries.len());
    if e + w == 0 {
        s.kept(&msg)
    } else {
        s.note(&format!("{msg}; run `cb lint` for details"))
    }

    println!("\nNot built yet (later engine versions add them here): tokens into secrets/, registering with the hub, the tour.");
    println!("Run `cb doctor` any time to check this machine.");
    Ok(())
}

/// The wiki's folders, each with a `.gitkeep` so git keeps it while it is empty. Never touches what is there.
fn wiki_step(s: &Steps, cfg: &Config, dry_run: bool) -> Result<()> {
    let mut missing = Vec::new();
    for rel in crate::wiki::folders(cfg) {
        let dir = cfg.base.join(&rel);
        if dir.is_dir() {
            continue;
        }
        missing.push(rel.clone());
        if !dry_run {
            std::fs::create_dir_all(&dir).with_context(|| format!("cannot create {}", dir.display()))?;
            std::fs::write(dir.join(".gitkeep"), "")?;
        }
    }
    if missing.is_empty() {
        s.kept(&format!("{}/ has entries/, sources/inbox/ and sources/research/", crate::wiki::wiki_rel(cfg)));
    } else {
        s.doing(&format!("create {}", missing.join(", ")));
    }
    Ok(())
}

/// On a machine that serves hooks (hub.hooks.listen), makes a random secret for each enabled hook
/// that has none, in secrets/hooks/<name> (mode 600). Never prints a secret.
fn hook_secrets_step(s: &Steps, base: &Path, sets: &[String], dry_run: bool) -> Result<()> {
    use crate::hub::hooks;
    let cfg = Config::load(base, sets)?;
    let Ok(settings) = crate::hub::HubSettings::from_config(&cfg) else { return Ok(()) };
    if settings.hooks_listen.is_none() {
        return Ok(());
    }
    let hooks_base = settings.hooks_base.clone().unwrap_or_else(|| base.to_path_buf());
    let same = hooks_base.canonicalize().ok() == base.canonicalize().ok();
    for (name, h) in hooks::list(&hooks_base, &settings.hook_limits, &settings.default_sensitivity) {
        let Ok(h) = h else {
            s.note(&format!("hook {name}: its entry cannot be read; `cb doctor` says why"));
            continue;
        };
        if !h.enabled || hooks::secret(&hooks_base, &name).is_some() {
            continue;
        }
        let shown = format!("{}/{name}", hooks::SECRETS_DIR);
        if !same {
            s.note(&format!("hook {name} has no secret: create {shown} in {} (mode 600)", tilde(&hooks_base)));
            continue;
        }
        s.doing(&format!("make a random secret for hook {name} in {shown} (mode 600); give it to the sender: `cat {shown}`"));
        if !dry_run {
            let path = hooks::secret_path(base, &name);
            std::fs::create_dir_all(path.parent().expect("has a parent"))?;
            util::set_mode(path.parent().expect("has a parent"), 0o700)?;
            let bytes: [u8; 32] = rand::random();
            std::fs::write(&path, hex::encode(bytes) + "\n")?;
            util::set_mode(&path, 0o600)?;
        }
    }
    Ok(())
}

/// When the base uses a chat adapter: says what is still needed for `cb chat`. Never asks for or
/// writes the bot token itself; the person pastes it into the file.
fn chat_step(s: &Steps, base: &Path, sets: &[String]) {
    let Ok(cfg) = Config::load(base, sets) else { return };
    if cfg.get_str("chat.adapter").as_deref() != Some("discord") {
        return;
    }
    let token =
        crate::chat::ChatSettings::from_config(&cfg).map(|c| c.token_file).unwrap_or_else(|_| base.join(crate::chat::DEFAULT_TOKEN_FILE));
    let shown = rel(base, &token);
    if token.exists() {
        s.kept(&format!("{shown} exists (the Discord bot token; only the machine running `cb chat` needs it)"));
        if util::mode(&token).is_some_and(|m| m & 0o077 != 0) {
            s.note(&format!("{shown} can be read by others; run `chmod 600 {shown}`"));
        }
        return;
    }
    println!("  - no {shown}. On the machine that runs `cb chat` (see `cb help chat`):");
    println!("    1. https://discord.com/developers/applications > New Application; on Bot, Reset Token and copy it.");
    println!("    2. On Bot, turn on the Message Content intent (Server Members and Presence are not needed).");
    println!("    3. Invite the bot: {}", crate::chat::discord::invite_url("<application id>"));
    println!("       (the application id is on General Information).");
    println!("    4. Save the token: paste it into {shown}, then `chmod 600 {shown}`.");
    println!("    5. Set chat.server (the server id) and chat.allow (your user id) in config.yaml, then run `cb doctor`.");
}

/// The pointer that lets `cb` find this base from any folder. Replaced only when missing or stale.
fn pointer_step(s: &Steps, base: &Path, dry_run: bool) -> Result<()> {
    println!("\nFinding the base from any folder");
    let Some(file) = crate::base::pointer_path() else {
        s.note("neither XDG_CONFIG_HOME nor HOME is set, so there is nowhere to keep the pointer to this base");
        return Ok(());
    };
    let write = |verb: &str| -> Result<()> {
        s.doing(&format!("{verb} {} (it points at {})", tilde(&file), tilde(base)));
        if !dry_run {
            std::fs::create_dir_all(file.parent().expect("has a parent"))?;
            std::fs::write(&file, format!("{}\n", base.display())).with_context(|| format!("cannot write {}", file.display()))?;
        }
        Ok(())
    };
    match crate::base::read_pointer() {
        None => write("write the pointer"),
        Some(dir) => {
            let same = dir.canonicalize().is_ok_and(|d| d == base.canonicalize().unwrap_or_else(|_| base.to_path_buf()));
            if same {
                s.kept(&format!("{} points at this base", tilde(&file)));
                Ok(())
            } else if crate::base::is_base(&dir) {
                s.note(&format!(
                    "{} points at another base, {}; kept. Delete it or put this base's path in it to switch",
                    tilde(&file),
                    tilde(&dir)
                ));
                Ok(())
            } else {
                write(&format!("replace the stale pointer to {} in", tilde(&dir)))
            }
        }
    }
}

fn workspace_step(s: &Steps, cfg: &Config, planned_root: Option<&str>, dry_run: bool) -> Result<()> {
    use crate::workspace::{self, Codex, Plan, State};
    let (root, files) = match workspace::plan(cfg, planned_root) {
        Plan::Skip(why) => {
            s.kept(&format!("skipped: {why}"));
            return Ok(());
        }
        Plan::Write { root, files } => (root, files),
    };
    let extra = cfg.get_str("workspace.extra").unwrap_or_else(|| workspace::DEFAULT_EXTRA.into());
    let mut agents_ours = true;
    for (i, (path, want)) in files.iter().enumerate() {
        let shown = tilde(path);
        let verb = match workspace::state(path, want) {
            State::Current => {
                s.kept(&format!("{shown} is up to date"));
                continue;
            }
            State::Missing => "write",
            State::Stale => "update",
            State::Foreign => {
                if i == 0 {
                    agents_ours = false;
                }
                s.note(&format!(
                    "{shown} exists and was not written by cb setup; left alone. To adopt it, move it away (merging \
                     anything worth keeping into {extra} in the base), then rerun cb setup"
                ));
                continue;
            }
        };
        s.doing(&format!("{verb} {shown}"));
        if !dry_run {
            std::fs::write(path, want).with_context(|| format!("cannot write {}", path.display()))?;
        }
    }
    if is_git_repo(&root) {
        s.note(&format!("{} is inside a git repo: keep its AGENTS.md and CLAUDE.md out of commits, they name your projects", tilde(&root)));
    }
    let target = root.join("AGENTS.md");
    match workspace::codex_state(cfg, &target) {
        Codex::NotUsed => {}
        Codex::Linked(link) => s.kept(&format!("{} links to the workspace AGENTS.md (for Codex)", tilde(&link))),
        Codex::Own(link) => s.note(&format!(
            "{} is Codex's own file; left alone, so Codex does not see the workspace instructions (see cb help workspace)",
            tilde(&link)
        )),
        Codex::Unlinked(link) if agents_ours => {
            s.doing(&format!("link {} to {} (Codex reads no folders above a repo)", tilde(&link), tilde(&target)));
            if !dry_run {
                symlink(&target, &link).with_context(|| format!("cannot link {}", link.display()))?;
            }
        }
        Codex::Unlinked(_) => {}
    }
    Ok(())
}

#[cfg(unix)]
fn symlink(target: &Path, link: &Path) -> std::io::Result<()> {
    std::os::unix::fs::symlink(target, link)
}

#[cfg(not(unix))]
fn symlink(_target: &Path, _link: &Path) -> std::io::Result<()> {
    Err(std::io::Error::new(std::io::ErrorKind::Unsupported, "links are only made on unix; copy the file by hand"))
}

fn rel(base: &Path, p: &Path) -> String {
    p.strip_prefix(base).map(|r| r.display().to_string()).unwrap_or_else(|_| p.display().to_string())
}

/// The node whose id or `hostname` field matches this machine's hostname.
fn guess_node(fleet: &Path) -> Option<String> {
    let host = util::hostname()?;
    let dir = fleet.join("nodes");
    for item in std::fs::read_dir(&dir).ok()?.flatten() {
        let path = item.path();
        if path.extension().and_then(|e| e.to_str()) != Some("md") {
            continue;
        }
        let text = std::fs::read_to_string(&path).ok()?;
        let e = crate::entries::parse(path.display().to_string(), &text);
        let id = e.id().unwrap_or(e.stem()).to_string();
        if id == host || e.str_field("hostname") == Some(host.as_str()) {
            return Some(id);
        }
    }
    None
}
