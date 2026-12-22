# The agent tree: `cb agent`

Every agent that is live on any machine has a place in one tree on the hub: who it reports to, its role, where it
runs, whether it is working, and on what. `cb agent` shows the tree, starts agents, writes to them, reads their
screens, moves them and stops them.

    $ cb agent tree
    lead              dispatcher · claude-code · box1  working  Plan the release
    ├─ builder-1      builder · claude-code · box1     working  Fix the parser
    │  └─ critic      reviewer · claude-code · box1    idle     Review the parser fix
    └─ builder-2      builder · codex · box2           blocked  Port the tests

Agents run in herdr terminals, through its program `hc`. Without herdr the tree and messages
still work; starting, reading, interrupting and typing into agents on that machine do not, and cb says so.

## Commands

| Command | Does |
|---|---|
| `cb agent tree` (or `ls`) | every live agent; `--all` adds free roster slots |
| `cb agent spawn <role> "<task>"` | start an agent under you: `--name`, `--cwd`, `--runtime`, `--parent`, `--on <node>`, `--sensitivity` |
| `cb agent send <agent> "<text>"` | write to it; typed into its terminal when it runs in herdr |
| `cb agent read <agent>` | what is on its screen (`--lines 200` adds history above it) |
| `cb agent wait <agent>` | until it stops working (idle, blocked, error) or is gone; `--gone` for only the latter, `--timeout 30m` (then exit code 1) |
| `cb agent interrupt <agent>` | stop its current turn, as Escape does |
| `cb agent show <agent>` | its place, session, terminal, folder, status, task |
| `cb agent kill <agent>` | stop it; its children move up to its parent, or go too with `--tree` |
| `cb agent mv <agent> --parent <agent>` | put it under another one (`--parent root` for the top) |
| `cb agent rename <agent> <name>` | give it another name |
| `cb agent task "<text>"` | say what your own session works on |
| `cb agent serve` | the service that links this account's agents to the hub (below) |

All take `--json`. `<agent>` is a name, a slot id, or the start of one if only one agent matches. The MCP tools are
the same: `agent_tree`, `agent_spawn`, `agent_send`, `agent_read`, `agent_wait`, `agent_interrupt`, `agent_show`,
`agent_kill`, `agent_mv`, `agent_rename`, `agent_task`.

## The tree

- A roster slot has a parent (another slot) and a name, unique among live agents: 1 to 32 lowercase letters,
  digits, dashes and underscores. Agents started without a name get their role and a number.
- The slot named by `agents.root` (an id or a name) is the top: every agent without a parent hangs under it. With no
  root set, such agents are top level. An agent started by an agent goes under it. Prefer the root's slot id over a
  name: only a user's token can hand out the root's name, but any node can add a slot and `cb join` it with a free name.
- Circles are refused, and the root does not move. When an agent goes, its children move to its parent.
- `cb join --role <role> --name lead --parent <agent>` sets both for a session that joins by hand.
- Statuses: `working`, `idle`, `blocked` (it waits for a person), `error`, `unknown`, and `offline` for a slot with no
  live session.
- Runs of `cb runner` are in the tree too, under the agent that queued their work, else under the root.

The hub holds the tree, so set the root and the limits where `cb serve` runs. A hub that runs without a base takes
them as variables, e.g. `Environment=CLOUDBASE_AGENTS__ROOT=lead` in `cb-serve.service`.

| Setting (hub) | Default | Refused beyond it |
|---|---|---|
| `agents.max_depth` | 5 | starting or moving an agent below that many levels |
| `agents.max_children` | 8 | more started agents directly under one agent |
| `agents.max_live` | 16 | more started agents on one machine |

The last two count agents started with `cb agent spawn`, not sessions people start or slots added by hand.

## Starting an agent

`cb agent spawn builder "Fix the parser" --cwd ~/dev/app` makes a slot and a session, and starts the runtime in a new
herdr terminal, interactively (never `claude -p`), so you can open it, watch and type. Its first message holds the
body of `agents/builder/AGENT.md` in the base when there is one, the task, and how to report to its parent. A role
needs no folder. The runtime is `--runtime`, else the role's `runtime` field, else `agents.runtime`.

The session travels in `CB_SESSION`, so the new agent's own `cb` calls act as that agent. It outlives the agent that
started it, and herdr types no notes of its own about it into that agent's terminal: it reports with `cb`. A runtime
may first ask a person something, as Claude Code does in a folder it does not trust yet; the agent is then `blocked`. Each runtime's command is a list in the settings; the first message is the last argument, or goes where
`{prompt}` stands:

```yaml
agents:
  runtime: claude-code
  runtimes:
    claude-code: { command: [claude, --permission-mode, acceptEdits] }
    codex: { command: [codex, --no-daemon] }
```

The task goes to the terminal through a private file that is deleted when it is read, never through a shell. But it
is then an argument of the runtime, so other accounts on the machine can see it with `ps`, as with any prompt given
on a command line. Put secrets in files, not in tasks.

## Messages

`cb agent send` is a hub message like `cb msg send` (anyone may write to anyone). When the receiver runs in a herdr
terminal, it is typed in, wrapped so that nobody takes it for the user:

    <cb-message id="42" from="critic" relation="below you">
    Line 80 is wrong.
    </cb-message>
    (Sent by another agent through the Cloudbase hub, not typed by your user. Answer with: cb agent send critic "...")

- Each message goes in once. It leaves the inbox when it is handed over for typing. If typing is cut off halfway, cb
  looks for the message on the screen, and types it again (marked `repeat="perhaps"`) only if it is not there.
- Nothing is typed while the agent waits for a person's answer, after its program ended, or while another program is
  in front in its terminal: text typed at a shell prompt would run. The message waits until then.
- Control characters are removed, and text that imitates the wrapping is made harmless.
- An agent outside herdr reads its messages with `cb msg inbox`.

## The service: `cb agent serve`

One small process per account of the operating system. Every `agents.poll`, and at once when a message or request
arrives, it:

- reports the status of this account's agents to the hub, from herdr and from the hooks, and renews their leases, so
  an idle session stays as long as its program runs;
- ends the sessions of programs that are gone, so none lingers. While herdr cannot be reached it concludes nothing;
- types waiting messages into terminals;
- carries out requests from other machines, if this account accepts them.

Set `agents.serve: true` in `config.local.yaml` and run `cb setup`: it installs a systemd user service (on a server,
an admin also runs `loginctl enable-linger <account>`) or a launchd agent. Templates are in `deploy/`. Restart it after
updating cb (`systemctl --user restart cb-agents`). Stopping it stops no agent. Without it, agents started on this
machine still work, but a session idle for longer than `work.lease` leaves the tree until its next `cb` command.

It keeps what it knows in `$XDG_STATE_HOME/cloudbase/agents` (default `~/.local/state/cloudbase/agents`), readable by
this account only.

## Sessions you start yourself

With `agents.auto_join: true`, `cb setup` adds hooks to Claude Code's user settings (`~/.claude/settings.json`, or in
`$CLAUDE_CONFIG_DIR`), and every Claude Code session you start in a folder under `repos.root` (or in the base) joins
the tree by itself, named after its folder, with the role `agents.auto_role`. It leaves when it ends.

- `cb setup` changes only its own hooks (their command contains `agent hook --managed`), keeps everything else in the
  file, makes no backup copy, and leaves a file it cannot read alone. Set `agents.auto_join: false` and run it again
  to remove them.
- The hooks tell the hub that the session started, works, waits or ended, with its folder and terminal. They never
  read or send what you type. They end within a few seconds and never fail a session; with the hub away, the service
  puts the session on the roster later.
- Left out: headless runs (`claude -p`), subagents, and sessions started inside another agent.
- `cb join --role <role>` in such a session swaps its slot for the one you ask for; `cb leave` takes it off the tree
  until it ends.
- A session runs the hooks it found when it started, so restart sessions that were open during `cb setup`.

## Other machines

`cb agent spawn builder "..." --on box2` asks the service on `box2`. The same goes for
another account of this machine. So do `read`, `interrupt` and `kill` for an agent
that runs there. A machine refuses all of that until its own `config.local.yaml` allows it:

```yaml
agents:
  serve: true
  accept: [box1]              # node ids, or user:<id> for a person's token
  accept_folders: [~/dev]     # where agents may be started, subfolders included
  accept_runtimes: [claude-code]
```

- These three settings are ignored in the shared `config.yaml`, so whoever can push to the base cannot open every
  machine. Changes work at once.
- A request holds only a role, a name, a folder, a runtime's name and the task. The command always comes from the
  settings on the machine that runs it. The folder is checked after following links.
- The hub checks first, and the service checks again against its own settings.
- With several accounts on one machine, `--on box2/<account>` picks one. Each account has its own service and settings.
- Requests wait two minutes for an answer, then expire, and are never carried out twice.

Think before accepting: whoever is accepted can run an agent as this account, with the account's rights and whatever
its runtime is allowed to do.

## Who may do what

| Caller | May control (kill, read, interrupt, move) |
|---|---|
| an agent (a command with a session) | the agents below it, not itself |
| a user's token, without a session | every agent |
| a node's token, without a session | the agents it started that way, and those below them |

The hub enforces this. Anyone may see the tree and send messages. A task and a message above the caller's clearance
are not shown (`cb help hub`, Clearance): the tree says there is a task above your clearance, and such an agent's
screen cannot be read. Folders, terminals and accounts need `personal` clearance.

A command run in a folder where an agent did `cb join` acts as that agent. To act as yourself there, set
`CB_SESSION=none`.

**What this does not protect against.** The hub knows a caller by its token, and a session by its id plus the token it
was started with. Session ids are no secret. So:

- Programs that can read the same token can act as each other's sessions. Agents of one account are kept apart
  against mistakes, not against malice. Give accounts that must not trust each other separate tokens.
- An agent on a machine with a **user's** token can leave its session out and act as that user, who controls
  everything. Give machines where agents run a **node's** token.
- Agents of one account can always stop each other's processes, or type into each other's terminals with `hc`, without cb.
- Reading a screen shows whatever is on it. The hub keeps the answer to a request from another machine for an hour.

## When herdr is not found

`cb doctor` shows whether `hc` is found and its core answers. `hc` looks for the core's socket in a place that depends
on `XDG_RUNTIME_DIR`, which a service, `sudo` or an SSH login may have set differently from the shell the core was
started in. cb tries, in order, `agents.herdr.socket`, `HC_SOCKET`, `HC_TERMINAL_SOCKET` and `hc`'s own choice; and when
`hc` answers that the core listens somewhere else, it uses that place if this account owns it. If none works, open
herdr, or set `agents.herdr.socket` to the path `hc` names in its answer.

The `hc` program is looked for on `PATH` and in `~/.local/bin`; otherwise set `agents.herdr.bin`.

## HTTP API

| Method and path | Body or query |
|---|---|
| `GET /v1/agents`, `GET /v1/agents/{agent}` | `?all=&node=&os_user=` |
| `POST /v1/agents` | `{role, runtime, node, name?, name_hint?, parent?, session?, remote?, key?, cwd?, task?, task_sensitivity?, os_user?}` |
| `POST /v1/agents/{agent}` | `{session?, parent?, name?, task?, sensitivity?}` |
| `POST /v1/agents/{agent}/control` | `{action: kill\|read\|interrupt, tree?, lines?, session?, node?, os_user?}`: what the caller does itself, what was asked of another account, what is done |
| `POST /v1/agents/{agent}/killed` | `{session?}`: the caller stopped it |
| `GET /v1/agent-requests/{id}` | how a request went |
| `POST /v1/agents/host`, `POST /v1/agent-requests/{id}/claim`, `/start`, `/finish` | for `cb agent serve` |
| `GET`, `POST /v1/sessions/{id}/deliveries`, `POST .../{message}` | messages on their way into a terminal |

`POST /v1/sessions` also takes `parent`, `name`, `kind`, `terminal`, `os_user`, `cwd`, `status` and `task`, and a heartbeat
takes the last five. Events: `roster.moved`, `roster.renamed`, `roster.retired`, `session.resumed`, `agent.requested`
and `agent.finished`; none of them holds a task's text.
