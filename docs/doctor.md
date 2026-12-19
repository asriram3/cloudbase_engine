# Checking a machine: `cb doctor`

`cb doctor` checks this machine and its base, and changes nothing. It reports `ok`, `warn` or `FAIL` for:

- how the base was found, whether its settings read, `cb config check`, and the engine version range;
- `config.local.yaml` and the node: set, and with an entry in `fleet/nodes/`;
- git installed;
- `config.local.yaml`, `.env` and `secrets/`: git-ignored and not committed; `secrets/` private to its owner;
- the hub: the token, that the hub answers and accepts it, and that the saved session is live (warnings only);
- the runner, when `runner.enabled` is true: each of `runner.runtimes` has an adapter and its program
  (e.g. `claude`) is found, and the worktree folder is git-ignored (see `cb help runner`);
- `cb lint`: errors and warnings across all entries.

It exits with 1 if anything failed. Run it after `cb setup`, after an upgrade, or whenever something seems off.
