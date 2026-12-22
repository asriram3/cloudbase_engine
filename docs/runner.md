# The runner: `cb runner`

`cb runner` is a long-running process on a node. It watches the hub for work waiting for this node's
roster slots and starts a headless agent runtime for each piece, in a fresh git worktree of the base.
It talks only to the hub's HTTP API, with this node's token (found like every client command's:
`CB_HUB_TOKEN`, else `hub.token_file`).

## What it does

The runner owns every roster slot whose node is this machine and whose runtime it starts
(`runner.runtimes`). Every `runner.poll`, and whenever a run ends, it looks for free slots with queued
work: work assigned to the slot first, then the slot role's queue by priority and age (the same order as
`cb work next`). For each, up to `runner.max_concurrent` runs at a time, it:

1. starts a session on the slot and claims the work (`work.claimed`);
2. makes a git worktree of the base at `<runner.worktree_root>/<work>-<session>`, on a new branch
   `cb/<work>-<session>` from the base's current `HEAD`;
3. starts the slot's runtime there with a prompt holding the work's title, kind, project and task, the
   **body** of the work's entry (the entry whose id is the work's id, such as the ticket `base-23`, else
   the entry of its task), and how to report with `cb`;
4. keeps the session's lease alive with heartbeats while the runtime runs;
5. when the runtime exits, settles the work (below), ends the session and cleans up.

The runtime gets these variables, so the agent's own `cb log`, `cb msg` and `cb work done` calls act on
the session the runner started: `CB_SESSION`, `CB_HUB_TOKEN`, `CB_WORK` (the work id), `CLOUDBASE_DIR`
(the worktree), `CLOUDBASE_HUB__URL` and `CLOUDBASE_NODE`. A worktree has no `config.local.yaml` or
`secrets/`, which are git-ignored, so the runner passes these along instead.

A run shows in `cb agent tree` (see `cb help agents`) under the agent that queued its work, or under the root when a
person did. `cb agent kill` on it stops the run and fails its work.

Its output goes to `<runner.worktree_root>/<work>-<session>.log`. The runner records `runner.started` and
`runner.finished` events on the work (exit code, seconds taken, outcome).

## How a run ends

| What happened | The work | The worktree |
|---|---|---|
| the agent ran `cb work done` | done | removed |
| the agent ran `cb work fail` | failed | kept |
| the agent ran `cb work release` | back in the queue | removed |
| the runtime exited with **75** ("not now", `EX_TEMPFAIL`) | back in the queue | removed |
| the runtime exited 0 without finishing the work | failed: "exited without marking the work done" | kept |
| the runtime exited with another code, or was killed | failed, with the code | kept |
| it ran past `runner.timeout` | stopped, then failed: "timed out" | kept |
| the runner was stopped (SIGTERM or Ctrl-C) | stopped, then back in the queue | kept |
| the session's lease was lost (the hub was unreachable too long) | the hub already put it back | kept |

A runtime that exits 0 without finishing is marked failed, not done: nobody checked the work, and
putting it back could repeat the same run forever. Failed work keeps its log path in its result.

When work goes back to the queue, its slot waits `runner.retry_after` before taking work again, so a
runtime that keeps saying "not now" does not spin.

A kept worktree is there to look at. Remove it with `git worktree remove <path>` and its branch with
`git branch -D cb/<work>-<session>`. When a worktree is removed, its branch goes too, unless it holds
commits that are not in the base's `HEAD` (pushed or not); then the branch stays and the runner says so.

Stopping: on SIGTERM or SIGINT the runner sends SIGTERM to each runtime's process group, waits 10 seconds,
then SIGKILLs what is left. It hands each one's work back to the queue, ends the sessions and exits.

`cb runner --once` starts what can start now, waits for those runs, keeps going until nothing more can
start, and exits. It is handy for testing and from cron.

## Runtimes

Each runtime is a small adapter in the engine that says how to start its program for one prompt. The
runner does the rest (folder, variables, log, timeout, stopping) the same way for all of them. This
engine has one:

- **`claude-code`** runs `<runner.claude.bin> -p "<prompt>" <runner.claude.args...>`. A headless run
  cannot ask for permission, so the default arguments allow edits and `cb` and `git` commands:
  `--permission-mode acceptEdits --allowedTools "Bash(cb *) Bash(git *)"`. Set `runner.claude.args` to
  allow more, or pick a model (`--model ...`). Claude subscription work always runs as the real `claude`.

Slots whose runtime has no adapter, or is not in `runner.runtimes`, are left alone.

## Settings

All in `config.local.yaml`, since they are about this machine:

```yaml
runner:
  enabled: true
  runtimes: [claude-code]
  max_concurrent: 2
  poll: 30s
  timeout: 2h
  claude:
    bin: claude
    args: [--permission-mode, acceptEdits, --allowedTools, "Bash(cb *) Bash(git *)", --model, opus]
```

| Key | Default | Meaning |
|---|---|---|
| `runner.enabled` | `false` | `cb runner` refuses to start unless true. |
| `runner.runtimes` | `[claude-code]` | Runtimes this machine starts. |
| `runner.max_concurrent` | `1` | Runs at a time on this machine. |
| `runner.poll` | `30s` | How often to ask the hub for new work. |
| `runner.timeout` | `2h` | Longest a run may take. |
| `runner.retry_after` | `5m` | How long a slot waits after its work went back to the queue. |
| `runner.worktree_root` | `.cb/worktrees` | Worktrees and logs, relative to the base. Keep it git-ignored. |
| `runner.claude.bin` | `claude` | The `claude` program: a name on `PATH` or a path. |
| `runner.claude.args` | see above | Options added after `-p "<prompt>"`. |

The lease and heartbeat come from the hub (`work.lease`, `work.heartbeat`); the runner beats at least
three times per lease.

## Setting up a runner

1. On the hub, add the node and issue its token: `cb hub node add box1`, then
   `cb hub token issue --node box1`. Save the token as `secrets/hub-token` in this machine's base clone.
2. Add slots for the node: `cb roster add builder --node box1` (once per slot you want).
3. In `config.local.yaml`, set `node: box1` and `runner: { enabled: true }`.
4. `cb doctor` checks the runtime's program is found and the worktree folder is git-ignored.
5. Try it: `cb work add "Say hello in the log" --role builder`, then `cb runner --once`.
6. Run it as a service with `deploy/systemd/cb-runner.service` (below).

## As a service

The engine ships `deploy/systemd/cb-runner.service`. It runs as the node's working user (for example
`claude`), never root, in that user's base clone. Edit `User=`, `WorkingDirectory=` and `PATH` to match,
copy it to `/etc/systemd/system/`, then `systemctl enable --now cb-runner`. `systemctl stop cb-runner`
sends SIGTERM to the runner only (`KillMode=mixed`), so it can stop its runs and hand their work back.

It cannot use `ProtectHome=`: the base clone, its worktrees, the agents' own settings and sign-in (for
Claude Code, `~/.claude`) and usually the `claude` program itself live in the working user's home, and
agents must write there. It uses `ProtectSystem=full` instead of `strict` for the same reason. Keep the
working user separate from the hub's user, so an agent cannot read the database or the hub's secrets.

## Security notes

- Agents run with this node's hub token (`CB_HUB_TOKEN`), so they can do anything the node can. Tokens
  per slot are planned.
- Agents run with the working user's rights inside the worktree. Choose `runner.claude.args` with care;
  `--dangerously-skip-permissions` is only for machines with nothing to lose.

## Not yet

- **Event streaming.** The runner polls. The hub will stream events (Postgres `LISTEN`/`NOTIFY` over HTTP);
  the runner's main loop already waits on a channel of wake-ups, so the stream becomes one more sender
  and polling stays as a fallback.
- Worktrees of project repos (today every run gets a worktree of the base), budgets, approvals, and the
  Hermes and Discord adapters.
