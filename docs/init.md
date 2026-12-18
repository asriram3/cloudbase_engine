# Starting a base: `cb init`

`cb init <dir>` creates a new base from the engine's generic starter template: `config.yaml`, `AGENTS.md`,
`CLAUDE.md`, `README.md`, `TENETS.md`, `.gitignore`, `.env.example`, the folder layout and a `LIFE` project.

- It never overwrites a file: rerun it to add whatever is missing.
- `--dry-run` lists what it would create.
- Afterwards: `git init` in the new folder, then `cb setup`.
