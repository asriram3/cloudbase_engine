# cloudbase_engine

The public engine behind a personal multi-agent base of operations: the tooling (Rust and other scripts, services and CLIs)
that lets agents on many nodes (servers, laptops, phones, microcontrollers) find work, coordinate and report back.

The engine holds **no personal data**. It runs against a separate, private "base" folder that holds the actual
projects, tasks, agents, wiki and config, and finds it through that base's `config.yaml`.

Status: 0.6, the hub core, the runner, workspace instructions, the wiki tools, cb sync, webhooks, the chat adapter and the agent tree. `cb` finds a base, merges its settings, reads its entries and types and checks them,
and `cb serve` runs the hub: users, nodes, tokens, the roster, sessions with leases, work queues, events and
messages in Postgres, with clearance on what each caller may see and live events streamed from Postgres `LISTEN`/`NOTIFY`,
reached through an HTTP API, the `cb` commands and `cb mcp`. `cb task log` writes a task's `log.md` from its events, and
`cb runner` starts a headless agent (`claude -p`) in a fresh worktree for queued work. `cb setup` points `cb` at the
base from any folder and writes workspace instructions (`AGENTS.md`, `CLAUDE.md`) in the repos root, so a coding agent
started in any project repo knows the base and its project (`cb help workspace`). `cb sync` keeps every machine's clone
of the base in step through git, on a timer if wanted (`cb help sync`). `cb agent` shows every live agent on every
machine as one tree, and starts, messages and stops them in herdr terminals (`cb help agents`). Chat and Hermes adapters come next.

## Build and run

    cargo build --release          # needs Rust (rustup.rs)
    ./target/release/cb help       # the docs, also in docs/
    cb init ~/dev/mybase           # a new base from the starter template
    cb setup                       # prepare this machine for a base
    cb lint                        # check every entry against its type
    cb doctor                      # check this machine and its base
    cb sync                        # pull, rebase and push the base (cb help sync)
    cb agent tree                  # who is working on what, everywhere (cb help agents)
    cb serve                       # run the hub (see cb help hub)
    cb join --role builder         # take a slot; then cb work next, cb log, cb work done

## Layout

- `crates/cb/`: the `cb` program (Rust).
- `defaults/`: engine defaults built into `cb`: settings, the settings schema, and the default types.
- `templates/starter/`: the generic base `cb init` creates.
- `templates/workspace/`: the workspace instructions `cb setup` writes in the repos root.
- `crates/cb/migrations/`: the hub's database schema, applied by `cb hub migrate`.
- `deploy/systemd/`, `deploy/launchd/`: service templates, such as `cb-serve.service`.
- `docs/`: one page per feature, shown by `cb help <topic>`.

## Tests

    cargo test                     # the hub test needs Postgres's server programs (initdb, pg_ctl);
                                   # it is skipped without them, or point CB_TEST_PG_BIN at their folder
