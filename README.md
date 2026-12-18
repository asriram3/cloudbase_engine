# cloudbase_engine

The public engine behind a personal multi-agent base of operations: the tooling (Rust and other scripts, services and CLIs)
that lets agents on many nodes (servers, laptops, phones, microcontrollers) find work, coordinate and report back.

The engine holds **no personal data**. It runs against a separate, private "base" folder that holds the actual
projects, tasks, agents, wiki and config, and finds it through that base's `config.yaml`.

Status: 0.1, the skeleton. `cb` finds a base, merges its settings, reads its entries and types and checks them.
The hub, runners and agents come next.

## Build and run

    cargo build --release          # needs Rust (rustup.rs)
    ./target/release/cb help       # the docs, also in docs/
    cb init ~/dev/mybase           # a new base from the starter template
    cb setup                       # prepare this machine for a base
    cb lint                        # check every entry against its type
    cb doctor                      # check this machine and its base

## Layout

- `crates/cb/`: the `cb` program (Rust).
- `defaults/`: engine defaults built into `cb`: settings, the settings schema, and the default types.
- `templates/starter/`: the generic base `cb init` creates.
- `docs/`: one page per feature, shown by `cb help <topic>`.
