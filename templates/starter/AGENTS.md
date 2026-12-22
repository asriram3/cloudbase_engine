# Base instructions for agents

This folder is a private **base**: projects, tasks, agents, notes and settings for one person or household,
run by the Cloudbase engine (`cb`). Any coding agent should read this file first. The principles every change
follows are in [TENETS.md](TENETS.md).

## Layout

- `agents/`: one folder per agent type, with its definition, skills and learnings.
- `apps/`: personal one-off apps.
- `workflows/`: multi-step procedures, plus `automations/` (jobs fired by a time or event) and `hooks/` (incoming webhooks).
- `scripts/`: runnable helper scripts.
- `notes/`: general notes that belong to no single task.
- `data/projects/<code>/`: one folder per project, with its tasks, side quests and decisions.
- `data/types/`: this base's own entry types, and overrides of the engine's (`cb types` lists them all), with
  relationships in `data/types/relations/`.
- `data/wiki/`: the wiki. `entries/` holds many small linked entries; `sources/` holds originals, never edited
  (`inbox/` for new ones); `RULES.md` holds this base's wiki rules. Read `cb wiki rules` before writing to it.
- `fleet/`: one entry per machine (`nodes/`), runtime profile (`runtimes/`) and account (`accounts/`).
- `secrets/` and `.env`: keys and tokens. **Git-ignored; never commit them.**
- `config.yaml`: settings for every machine. `config.local.yaml`: this machine only, git-ignored.

## Conventions

- Every markdown file except AGENTS.md, CLAUDE.md and README.md is an **entry** with front matter `id`, `type`, `title`, `created`, `updated`. Ids are unique across the base and match the file name. Link with `[[id]]`.
- Label sensitive entries `sensitivity: private`. Entries default to `personal`; `open` is fine for any agent. Real secrets never go in entries.
- Run `cb lint` after changing entries, and `cb doctor` when something seems off.
- Write what you learn about the user or the world to the wiki with `cb wiki capture`, which checks for duplicates first (`cb help wiki`).
- Scripts are safe to rerun and say what they will change before changing anything outside the base.
- Commit in small, focused commits with clear messages.
