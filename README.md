# claudebase_engine

The public engine behind a personal multi-agent base of operations: the tooling (Rust and other scripts, services and CLIs)
that lets agents on many nodes (servers, laptops, phones, microcontrollers) find work, coordinate and report back.

The engine holds **no personal data**. It runs against a separate, private "base" folder that holds the actual
projects, tasks, agents, wiki and config, and finds it through that base's `config.yaml`.

Status: early design. Nothing to run yet.
