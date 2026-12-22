# Preparing a machine: `cb setup`

`cb setup` prepares this machine for an existing base. It is safe to rerun and never overwrites a choice.
`--dry-run` shows what it would change.

1. **Tools:** git is required; it reports whether optional tools are installed (Claude Code, Tailscale).
2. **`config.local.yaml`:** if missing, writes it with this machine's `node` and `repos.root`. The node is the
   `fleet/nodes/` entry whose id or `hostname` field matches the hostname, or `--node <name>`.
   `--repos-root` sets the repos folder (default: the base's parent folder).
3. **Node entry:** creates `fleet/nodes/<node>.md` if there is none.
4. **Secrets:** creates `secrets/` (mode 700), and `.env` from `.env.example` (mode 600) if missing. On a machine
   that serves hooks (`hub.hooks.listen`), makes a random secret in `secrets/hooks/<name>` (mode 600) for each
   enabled hook that has none, and says how to read it for the sender (see `cb help hooks`). When `chat.adapter`
   is `discord` and there is no `secrets/discord-bot-token`, prints the steps to make the bot and save its token
   (see `cb help chat`); it never asks for or writes the token itself.
5. **Git:** makes sure `config.local.yaml`, `.env`, `secrets/` and `.cb/` are git-ignored, adding lines to `.gitignore`
   if not.
6. **Pointer:** writes the base's absolute path to `$XDG_CONFIG_HOME/cloudbase/base` (default
   `~/.config/cloudbase/base`), so `cb` finds the base from any folder (see `cb help base`). A stale pointer (to a
   folder that is no longer a base) is replaced; one pointing at another base is kept, with a note.
7. **Workspace instructions:** writes `AGENTS.md` and `CLAUDE.md` in the repos root, so coding agents started in
   any project repo know the base, and links `~/.codex/AGENTS.md` to them when Codex has none of its own. Never
   overwrites a file it did not generate. See `cb help workspace`.
8. **Wiki folders:** creates any missing `data/wiki/entries/`, `sources/inbox/` and `sources/research/`, each with a
   `.gitkeep` (see `cb help wiki`).
9. **Sync timer:** with `sync.enabled: true`, installs or updates a timer that runs `cb sync` every
   `sync.every`: a systemd user service and timer on Linux (note `loginctl enable-linger` on headless servers), a
   launchd agent on macOS. With it false, removes the timer files it wrote. Never overwrites a file it did not
   write. See `cb help sync`.
10. **Agents:** with `agents.auto_join: true`, adds cb's hooks to Claude Code's `settings.json`, so sessions you start
   join the agent tree; with it false, removes them. Nothing else in that file changes, and no backup is made. With
   `agents.serve: true`, installs and starts `cb agent serve` as a service of this account (a systemd user service,
   or a launchd agent); with it false, stops and removes it. See `cb help agents`.
11. **Checks:** runs `cb config check` and `cb lint` and summarises them.

Later engine versions add: asking for tokens into `secrets/`, registering the node with the hub, and the tour.
