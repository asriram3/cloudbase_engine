# Keeping every machine's base in step: `cb sync`

The base is one git repo with a clone on every machine: a server, a laptop where a person edits the base as an
Obsidian vault, a runner user's clone. Agents commit and push when they finish their work, but nothing pulls, and a
person's edits in an editor are never committed by themselves. `cb sync` closes that gap. Run it by hand or on a
timer (`sync.enabled`), and every clone ends up with the same base within one interval of the others.

## What one run does

1. **Safety first.** It does nothing, and says why, when the repo is in the middle of a rebase, merge, cherry-pick,
   revert or bisect; when HEAD is detached or on a branch other than `sync.branch` (default `main`); when there
   are unresolved conflicts; or when there is no remote `sync.remote` (default `origin`). It never force-pushes,
   never stashes, never discards or overwrites a local change, and never resolves a conflict by guessing.
2. **Auto-commit** (only with `sync.autocommit: true`, meant for machines where a person edits in an editor).
   It commits the uncommitted changes under `sync.paths` (default: everything git does not ignore; `.cb/` never),
   but only when:
   - no edited file has changed for `sync.quiet` (default 5m), so a note being typed is not committed half-way;
   - `cb lint` finds no errors in the edited entries (warnings are fine). Otherwise the edits wait, and the run
     says which files and why;
   - `config.local.yaml`, `.env`, `secrets/` and `.cb/` are git-ignored (run `cb setup` if not).

   The commit message is `sync: edits on <node>`, with the files listed in its body.
3. **Pull.** It fetches `sync.remote`. With no local commits, it moves the branch forward to the remote's. With
   local commits, it rebases them onto the remote's in a scratch worktree under `.cb/sync/`, so the checkout people
   and editors use is never left half-way through a rebase. Uncommitted changes stay where they are: when an
   incoming commit touches a file with uncommitted edits, nothing moves and the run reports the files (`blocked`).
4. **Conflicts.** When local commits conflict with the remote's, the rebase is abandoned and nothing changes on
   either side. The run reports the files, runs `sync.on_conflict` (if set) with a one-line summary as its
   argument (also in `CB_SYNC_SUMMARY`), and posts a `base.sync_conflict` event to the hub (if this machine has a
   hub token). The same conflict is alerted once, not on every run. A person resolves it by hand, e.g.
   `cd <base> && git pull --rebase`, and the next run clears it.
5. **Push.** A plain push of the branch, retried up to `sync.retries` times (default 3), fetching and rebasing again
   each time the remote has moved on.
6. **After new commits came in,** the workspace instructions in the repos root (`cb help workspace`) are rewritten
   if they are out of date, so their project table follows the base. Files that `cb setup` never wrote, or that
   are missing, are left alone. When anything changed and this machine has a hub token, a `base.synced` event
   goes to the hub (`commit`, `node`, `pulled`, `pushed`). Not reaching the hub never fails a sync.

It exits with 0 when the base is in step (or as close as allowed: edits waiting for quiet or lint count as fine),
and 1 when it refused, was blocked, met a conflict, or could not reach the remote. Two runs never overlap: a
second one finds the lock in `.cb/sync/` and leaves the work to the first.

## Commands

- `cb sync` runs once.
- `cb sync --dry-run` says what it would do. It fetches the remote (that changes no files, only git's record of
  the remote), and tries a rebase in the scratch worktree to see whether it would conflict, but changes nothing
  else, alerts no one and records nothing.
- `cb sync status` (or `cb sync --status`, `--json` for scripts) shows the branch, ahead/behind as of the last
  fetch, uncommitted files, the schedule, the last run's result and time, the last success, and any conflict
  waiting. It fetches nothing and changes nothing.

The state lives in the base's git-ignored `.cb/sync/` folder: `state.json` (last run, last success, the conflict
waiting), `lock`, the scratch worktree while a run needs it, and `launchd.log` on macOS.

## Running on a timer

With `sync.enabled: true` (set it in `config.local.yaml`: it is a per-machine choice), `cb setup` installs a timer
that runs `cb --base <base> sync` every `sync.every` (default 15m), and keeps it up to date when the settings
change. It is safe to rerun, `--dry-run` shows the plan, and it never overwrites a file it did not write. With
`sync.enabled: false` it removes the files it wrote.

- **Linux:** a systemd user service and timer, `~/.config/systemd/user/cb-sync.service` and `cb-sync.timer`,
  enabled and started with `systemctl --user`. A user's timers run only while that user is logged in, unless
  lingering is on. On a headless server, an admin turns it on once: `loginctl enable-linger <user>`.
  `cb setup` says when it is off.
- **Service users** (e.g. a runner user with no login session): use the system-level templates in the engine's
  `deploy/systemd/` (`cb-sync.service` and `cb-sync.timer`) instead. Edit `User=` and the base path, copy them to
  `/etc/systemd/system/`, then `systemctl enable --now cb-sync.timer`. `cb doctor` recognises the system timer.
- **macOS:** a launchd agent, `~/Library/LaunchAgents/cloudbase.sync.plist`, loaded with `launchctl bootstrap`.
  It runs at login and every interval; its output goes to `.cb/sync/launchd.log`.

The timer runs without a terminal, so pushing and fetching must work without a prompt: an SSH key without a
passphrase, a key in an agent the timer can reach (on macOS, the login keychain), or a credential helper.
`cb sync` sets `GIT_TERMINAL_PROMPT=0`, so a missing credential fails the run rather than hanging it.

`CB_SYNC_NO_SCHEDULER=1` makes `cb setup` write the files without calling `systemctl` or `launchctl` (tests and
packagers use it), and `cb doctor` skip asking whether the timer runs.

## `cb doctor`

Under **Sync**: whether it is enabled; whether the timer is installed and up to date, and running; how long ago the
last successful sync was (a warning when it is more than three intervals ago, or never); a failed last run; and a
conflict waiting. All are warnings.

## Settings

| Key | Where | Default | Meaning |
|---|---|---|---|
| `sync.enabled` | config.local.yaml | `false` | Whether `cb setup` installs the timer. |
| `sync.every` | either | `15m` | How often the timer runs `cb sync`. |
| `sync.remote` | either | `origin` | The git remote. |
| `sync.branch` | either | `main` | The branch it syncs; on any other, it does nothing. |
| `sync.autocommit` | config.local.yaml | `false` | Commit quiet, lint-clean edits before pulling. |
| `sync.quiet` | either | `5m` | How long no edited file may have changed before auto-commit. |
| `sync.paths` | either | `[]` | What auto-commit covers, relative to the base (git pathspecs); empty is everything. |
| `sync.retries` | either | `3` | Refused pushes retried, rebasing each time. |
| `sync.on_conflict` | config.local.yaml | unset | A command run (through `sh`) once per conflict, with the summary as its argument. |

For example, on a laptop where the base is an Obsidian vault:

```yaml
# config.local.yaml
sync:
  enabled: true
  every: 10m
  autocommit: true
  on_conflict: ~/bin/notify-me
```
