# Preparing a machine: `cb setup`

`cb setup` prepares this machine for an existing base. It is safe to rerun and never overwrites a choice.
`--dry-run` shows what it would change.

1. **Tools:** git is required; it reports whether optional tools are installed (Claude Code, Tailscale).
2. **`config.local.yaml`:** if missing, writes it with this machine's `node` and `repos.root`. The node is the
   `fleet/nodes/` entry whose id or `hostname` field matches the hostname, or `--node <name>`.
   `--repos-root` sets the repos folder (default: the base's parent folder).
3. **Node entry:** creates `fleet/nodes/<node>.md` if there is none.
4. **Secrets:** creates `secrets/` (mode 700), and `.env` from `.env.example` (mode 600) if missing.
5. **Git:** makes sure `config.local.yaml`, `.env` and `secrets/` are git-ignored, adding lines to `.gitignore`
   if not.
6. **Checks:** runs `cb config check` and `cb lint` and summarises them.

Later engine versions add: asking for tokens into `secrets/`, registering the node with the hub,
`cb agents sync`, and the tour.
