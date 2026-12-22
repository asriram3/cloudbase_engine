# Settings

Settings come in layers. Each one overrides the ones before it:

1. **engine defaults**, built into `cb`
2. **`config.yaml`**: the base's settings, shared by every machine and committed. Never secrets.
3. **`config.local.yaml`**: this machine only, git-ignored. `cb setup` writes it.
4. **`CLOUDBASE_*` environment variables**: a double underscore separates levels, so
   `CLOUDBASE_WORK__LEASE=5m` sets `work.lease`. (`CLOUDBASE_DIR` chooses the base instead; see `cb help base`.)
5. **`--set key=value` flags**, for one run: `cb --set work.lease=5m config get work.lease`

Maps merge key by key; anything else is replaced whole.

## Commands

- `cb config get <key>` prints one merged setting (`--json`, and `--source` to say which layer set it).
  `cb config get` with no key prints them all. Agents and scripts read settings this way.
- `cb config check` validates every layer against the engine's schema. Unknown keys warn; wrong types are
  errors. It also checks the base's `engine` range: while the engine is 0.x, a version outside it only warns.

## Keys

| Key | Where | Meaning |
|---|---|---|
| `version` | config.yaml | Layout version of the base. This engine supports 1. |
| `engine` | config.yaml | Engine versions the base works with, e.g. `">=0.5, <0.6"`. |
| `paths.data`, `paths.agents`, `paths.fleet` | either | Folders inside the base. |
| `hub.url` | either | The hub's address on the private network. |
| `hub.listen` | either | Where `cb serve` listens (`host:port`); a private address only. |
| `hub.database` | either | The Postgres URL for `cb serve` and `cb hub`. |
| `hub.token_file` | config.local.yaml | This machine's hub token, relative to the base (default `secrets/hub-token`). See `cb help hub`. |
| `hub.hooks.listen`, `hub.hooks.base` | either | The public listener for incoming webhooks (off when unset), and the base it reads hook entries and secrets from. See `cb help hooks`. |
| `hub.hooks.max_body`, `hub.hooks.rate` | either | Defaults for hooks that set no limits: largest body (`1m`) and accepted calls per period (`60/m`). |
| `work.lease`, `work.heartbeat` | either | Durations such as `10m`, `2m`. |
| `budgets.reserve` | either | A percentage such as `20%`. |
| `chat.adapter`, `chat.server`, `chat.category` | config.yaml | The chat the base talks through (`discord`), its server id, and a category for project channels. See `cb help chat`. |
| `chat.allow`, `chat.role`, `chat.events` | config.yaml | Chat user ids whose messages are relayed, the role they go to (`dispatcher`), and the events posted. |
| `chat.post_up_to`, `chat.sensitivity`, `chat.home` | config.yaml | Highest sensitivity posted in full (`personal`), the sensitivity of relayed messages, the channel for posts with no project (`hub`). |
| `chat.token_file` | either | The bot token file, relative to the base (default `secrets/discord-bot-token`). |
| `sensitivity.default` | either | `open`, `personal` or `private`. |
| `apps.<name>` | either | Each app's own settings. |
| `lint.exclude`, `lint.not_entries` | either | What `cb lint` skips. |
| `wiki.max_words`, `wiki.duplicate_score`, `wiki.draft_areas` | either | The wiki's oversized-entry limit (400 words), how alike names must be to count as duplicates (70%), and the areas whose new entries are private drafts (health, finance). See `cb help wiki`. |
| `node` | config.local.yaml | This machine's node, matching `fleet/nodes/<node>.md`. |
| `repos.root`, `repos.paths` | config.local.yaml | Where repos are cloned on this machine. |
| `workspace.enabled`, `workspace.extra`, `workspace.codex` | either | The workspace instruction files `cb setup` writes, the base's own additions to them, and the Codex link. See `cb help workspace`. |
| `workspace.root` | config.local.yaml | Where to write them; defaults to `repos.root`. |
| `runner.enabled`, `runner.runtimes` | config.local.yaml | Whether this machine runs agents (`cb runner`), and which runtimes. |
| `runner.max_concurrent`, `runner.poll`, `runner.timeout`, `runner.retry_after` | config.local.yaml | Runs at a time (default 1), how often to ask the hub (30s), the longest a run may take (2h), how long a slot waits after its work went back (5m). |
| `runner.worktree_root` | config.local.yaml | Where run worktrees and logs go, relative to the base (default `.cb/worktrees`, git-ignored). |
| `agents.root` | the hub | The slot id or name at the top of the agent tree. The hub reads it and the next three: set them where `cb serve` runs (e.g. `CLOUDBASE_AGENTS__ROOT`). See `cb help agents`. |
| `agents.max_depth`, `agents.max_children`, `agents.max_live` | the hub | Levels in the tree (5), agents one agent may have started (8), started agents on one machine (16; `cb agent serve` checks this one too, per account). |
| `agents.auto_join`, `agents.auto_role` | either | Whether `cb setup` adds hooks to Claude Code, so sessions a person starts join the tree (off), and their role (`session`). |
| `agents.serve`, `agents.poll` | config.local.yaml | Whether `cb setup` installs `cb agent serve` as a service of this account (off), and how often it looks (5s). |
| `agents.runtime`, `agents.runtimes.<name>.command` | either | What `cb agent spawn` starts by default (`claude-code`), and each runtime's command as a list; the first message goes last, or where `{prompt}` stands. |
| `agents.accept`, `agents.accept_folders`, `agents.accept_runtimes` | config.local.yaml only | Which other machines may start and control agents here (nobody), in which folders (none), with which runtimes (`[claude-code]`). Ignored in `config.yaml`. |
| `agents.herdr.bin`, `agents.herdr.socket` | config.local.yaml | herdr's `hc` program (`hc`), and its core's socket when `hc` looks in the wrong place. |
| `sync.enabled`, `sync.every` | config.local.yaml | Whether `cb setup` installs a timer that runs `cb sync`, and how often (default off, 15m). See `cb help sync`. |
| `sync.autocommit`, `sync.quiet`, `sync.paths` | config.local.yaml | Commit a person's quiet (default 5m), lint-clean edits under the paths (default all) before pulling. |
| `sync.remote`, `sync.branch`, `sync.retries`, `sync.on_conflict` | either | The remote and branch synced (origin, main), refused pushes retried (3), and a command run once per conflict. |
| `runner.claude.bin`, `runner.claude.args` | config.local.yaml | The `claude` program, and options added after `-p "<prompt>"`. See `cb help runner`. |

Secrets never go in settings: they live in `secrets/` and `.env`, which are git-ignored.
