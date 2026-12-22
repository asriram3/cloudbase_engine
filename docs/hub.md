# The hub

The hub is `cb serve`: one program in front of a Postgres database that holds the **live state** of a base. Git keeps lasting content (tasks, decisions, the wiki); the hub keeps what changes by the minute:

- **users** and **nodes** (machines), each with **tokens**;
- the **roster**: lasting, named slots such as `builder.claude.box1.k3f9`, one per role, runtime and node;
- **sessions**: one run of a runtime holding one slot under a **lease**;
- **work**: tickets, tasks, side quests and runs waiting in a role's queue, or assigned to one slot;
- **events**: the record of everything that happened;
- **messages** between slots, roles and tasks.

Work, messages and events each carry a **sensitivity**, and users and nodes a **clearance** (see [Clearance](#clearance)).

The hub is deterministic code with no AI in it. Only the engine touches the tables: everyone else goes through the HTTP API, the `cb` commands below, or `cb mcp`.

## How work flows

1. **Queue.** Someone queues work for a role: `cb work add "Fix the parser" --role builder --id base-23`. Higher `--priority` goes first. `--instance <slot>` assigns it to one slot instead.
2. **Join.** A session takes a free slot of its role: `cb join --role builder`. The session is saved per working folder: in `.cb/session.json` in the base for a caller inside the base (each git worktree of the base has its own), and in `.cb/sessions/<folder>-<hash>.json` in the base for a caller elsewhere, keyed by the git top-level of the current folder (or the folder itself outside git). So sessions in two project repos never collide, and `cb whoami`, `cb leave`, `cb heartbeat` and `cb mcp` act on the current folder's session. `CB_SESSION` overrides the file. `--new` adds a slot when none is free.
3. **Claim.** `cb work next` claims the best waiting work: assigned to this slot first, then the role's queue by priority and age. `cb work claim <id>` claims one piece.
4. **Report.** `cb log <text>` records an event, tied to the work the session holds. `cb msg send` and `cb msg inbox` talk to other slots.
5. **Finish.** `cb work done <id>`, `cb work fail <id>`, or `cb work release <id>` to put it back. `cb leave` ends the session.

**Leases.** A session's lease lasts `work.lease` (default 10m). Every `cb work`, `cb log` and `cb msg` command renews it, and `cb heartbeat` renews it on its own; `cb mcp` renews it in the background every `work.heartbeat`. When a lease lapses, the hub ends the session and puts its claimed work back in the queue, so a crashed agent never holds work forever. The slot and its waiting messages stay.

## Commands

| Command | Does |
|---|---|
| `cb join --role R` / `--instance I` | start a session in a slot (`--runtime`, `--node`, `--new`; `--parent` and `--name` for the agent tree) |
| `cb leave` | end the session; held work goes back to the queue |
| `cb heartbeat` | renew the lease; shows waiting messages |
| `cb whoami` | who the token belongs to, and the current session |
| `cb roster` / `cb roster add R` | list slots and who holds them; add a slot |
| `cb work list` / `add` / `show` / `next` / `claim` / `done` / `fail` / `release` / `cancel` | the queue |
| `cb log <text>` | record an event (`--kind log.decision`, `--work`, `--task`, `--data '{...}'`, `--sensitivity`) |
| `cb msg send <to> <text>` | to `instance:<id>`, `role:<role>` (any one live instance), `task:<id>`, `chat:<adapter>.<place>`, or a bare name: a slot, a role, an agent's name or a task (`--task`, `--reply-to`) |
| `cb msg inbox` | read waiting messages for the slot, its role and the work it holds (`--peek` keeps them unread) |
| `cb msg show <id>` | one message by id, without marking it read |
| `cb events` | the record (`--kind work.*`, `--work`, `--task`, `--since`); `--follow` keeps printing new events live |
| `cb task log <task>` | render the task's `log.md` from its events; `--write` puts it in the task folder |
| `cb agent ...` | the agent tree: see, start, write to, move and stop agents (`cb help agents`) |
| `cb mcp` | the same operations as MCP tools for agents, on stdin/stdout (or over HTTP: [MCP over HTTP](#mcp-over-http)) |
| `cb serve` | run the hub |
| `cb hub ...` | admin straight on the database (below) |

Every client command takes `--json`. `cb work add` and `cb msg send` take `--sensitivity open|personal|private` (default `personal`), and `cb work list --task <id>` lists one task's work.

Events named `session.*`, `work.*`, `roster.*`, `agent.*` and `message.*` are written by the hub itself; `cb runner` writes `runner.*`; incoming webhooks write `hook.*` (see `cb help hooks`); `cb log` uses `log` or your own kinds such as `log.decision`.

## Messages

A message goes to a slot (`instance:<id>`), a role (`role:<role>`: the first live instance to read its inbox takes it), a task (`task:<id>`: whoever holds work of that task), or a place in the chat (`chat:<adapter>.<place>`, e.g. `chat:discord.<channel id>`, which only the chat adapter reads; see `cb help chat`). Besides its text, a message can carry:

- `--task <id>`: the task it is about, so it lands in that task's log (a message to `task:<id>` always is);
- `--reply-to <recipient>`: where answers should go. Messages the chat adapter relays from people carry `reply_to: chat:discord.<channel>.<message>` and an `author` (`discord:<user id> (<name>)`); `cb msg inbox` prints `answer with: cb msg send <reply_to> "..."` under them.

`cb msg show <id>` (and `GET /v1/messages/{id}`) reads one message without marking it read, up to the caller's clearance, as the chat adapter does for the `message.sent` events it posts.

## Live events

`cb serve` keeps **one** Postgres connection listening on `cb_events` (the events table notifies it on every insert) and fans new events out to every streaming client, so a hundred followers cost the database one connection. Clients stream from `GET /v1/events/stream`, as Server-Sent Events:

```
GET /v1/events/stream?after=120&kind=work.*      (also work=, task=; Last-Event-ID works as after)

id: 121
data: {"id":121,"kind":"work.claimed","work":"base-23",...}

: caught-up
: keep-alive
```

- With `after`, the stored events after that id come first, then `: caught-up`, then live events. Without it, only new events.
- `kind` filters as in `cb events`: an exact kind (`log`), or a family (`work` or `work.*`).
- A `: keep-alive` comment comes every 15 seconds when nothing happens; clients treat 45 quiet seconds as a dead connection.
- The hub reads new rows itself on each notification and every 5 seconds as well, so a dropped `LISTEN` connection only delays events. It rereads a short window behind the newest id, so an event whose transaction committed late is still sent.
- The stream holds nothing above the caller's clearance, like everything else.

`cb events --follow` prints the last `--limit` events, then streams; if the hub cannot stream (an older hub, a proxy in the way) it polls every two seconds instead and tries the stream again each minute. Runners use the same loop, `client::follow_events`, to wake up when work or a message arrives. Agents on `cb mcp` have `events_wait`: it returns at once with stored events after `after`, otherwise with the first new event, or empty at the timeout; it returns `last` to pass as the next `after`.

## Task logs

The spec makes the hub the only writer of each task's `log.md`. The hub runs as a system user that cannot read anyone's base, so it **renders** the log and a client **writes** it:

```sh
cb task log base-1            # print the log
cb task log base-1 --write    # write data/projects/<code>/tasks/base-1/log.md if it changed
cb task log base-23 --write   # a work id finds its task
```

**What belongs to a task.** A work item belongs to a task through its `task` field (`cb work add ... --task base-1`), or by being work of kind `task` whose id is the task's id. The task's log gathers every event that names the task (`cb log --task base-1`, a message to `task:base-1`) or names work that belongs to it. Events recorded about work take the work's task on their own, so `cb log` inside a session holding `base-23` lands in `base-1`'s log.

**The file.** A `log` entry with front matter `id: <task>-log`, `type: log`, `task: "[[<task>]]"`, `created` and `updated` (the dates of the first and last event) and `sensitivity` (the task's own, or the base's `sensitivity.default`). Then a table of the task's work and its status, and the events by day, in UTC. The text depends only on the events, so rendering again with nothing new changes nothing and `--write` leaves the file alone: a runner can refresh it after each piece of work and commit only real changes.

**Sensitivity.** The log holds nothing above the task's sensitivity, even for a caller with higher clearance, because it lands in git next to the task. A caller whose clearance is below the task's gets a log that may be missing events and a warning; refresh such logs as someone cleared for the task.

`GET /v1/tasks/{id}/log?sensitivity=personal` returns the file as `text/markdown`; add `format=json` for `{task, sensitivity, capped, events, last_event, markdown}`.

## Clearance

Every user and node has a clearance, `open`, `personal` or `private` (`cb hub user add --clearance`, `cb hub node add --clearance`; a node defaults to `personal`). Work, messages and events have a sensitivity, default `personal`. The hub never serves anything above the caller's clearance:

| Where | Above your clearance |
|---|---|
| `cb work list`, `cb work show`, `cb work cancel` | left out, or "no work <id>", as if it did not exist |
| `cb work next`, `cb work claim` | never handed out |
| `cb msg inbox`, unread counts | left out, and left unread for someone cleared to read it |
| `cb events`, the stream, `events_wait` | left out |
| `cb task log` | left out (and capped at the task's sensitivity) |

- Anyone may queue work or send a message **above** their own clearance; they just cannot read it back.
- An event takes the sensitivity of its work (or message), or higher with `cb log --sensitivity`. A message about a piece of work is at least as sensitive as the work.
- Session and roster events are `personal`.
- Being an admin does not lift clearance: give an admin `--clearance private` to see everything.

## Settings

```yaml
# config.yaml
hub:
  url: http://hub.example:7400        # where clients reach the hub, on the private network
work:
  lease: 10m
  heartbeat: 2m
```

| Key | Default | For |
|---|---|---|
| `hub.url` | `http://127.0.0.1:7400` | clients |
| `hub.listen` | `127.0.0.1:7400` | `cb serve`; bind a private address, never a public one |
| `hub.database` | `postgres:///cloudbase?host=/var/run/postgresql` | `cb serve` and `cb hub`; with no user name it signs in as the system user (peer authentication) |
| `hub.token_file` | `secrets/hub-token` | this machine's token, relative to the base |

`CB_HUB_TOKEN` overrides the token file and `CB_SESSION` names a session without the session file (`none` for no session at all). Clients and `cb serve` also work with no base at all (engine defaults plus `CLOUDBASE_*` variables, e.g. `CLOUDBASE_HUB__URL`), for machines that only reach the hub and for a hub run by a system user that cannot read the base.

## Setting up a hub

On the hub's machine, with Postgres running and a database owned by the hub's system user (here `cloudbase`):

```sh
sudo -u cloudbase cb hub migrate                 # create or upgrade the tables; safe to rerun
sudo -u cloudbase cb hub user add me --admin --clearance private
sudo -u cloudbase cb hub node add laptop          # --clearance open|personal|private (default personal)
sudo -u cloudbase cb hub token issue --user me --label "laptop secrets/hub-token"
```

The token is printed once; only its hash is stored. Save it on the client in `secrets/hub-token` (mode 600; `cb setup` fixes the mode). Issue node tokens with `--node <id>` for runners. `cb hub token list` shows tokens by prefix, `cb hub token revoke <prefix>` revokes one, and `cb hub status` shows the schema version and row counts.

Run `cb serve` as a service: the engine ships `deploy/systemd/cb-serve.service`, which runs it as `cloudbase` with the binary at `/usr/local/bin/cb`. `cb serve` refuses to start against a database that still needs `cb hub migrate`.

## Permissions so far

- Every call but `GET /v1/health` needs a token.
- A session can only be used by the user or node that started it (or an admin).
- A node may only add or take slots on itself.
- Only the user who queued work, or an admin, may cancel it.
- An agent controls only the agents below it in the tree; see `cb help agents`, which also says what this does not protect against.
- Nothing above the caller's clearance is served; see [Clearance](#clearance).

## Checking

`cb doctor` has a Hub section: it finds the token, checks its file mode, checks the hub answers and the token is accepted, and checks the saved session is still live. Problems there are warnings until a base uses a hub.

## HTTP API

JSON in and out, `Authorization: Bearer <token>`; errors are `{"error": "..."}` with status 400, 401, 403, 404, 409 or 410 (the session's lease lapsed: join again).

| Method and path | Body or query |
|---|---|
| `GET /v1/health` | no token needed |
| `GET /v1/whoami` | |
| `GET /v1/roster`, `POST /v1/roster` | `{role, runtime, node, id?}` |
| `POST /v1/sessions` | `{role? or instance?, runtime?, node?, client?, create?}` |
| `POST /v1/sessions/{id}/heartbeat`, `DELETE /v1/sessions/{id}` | |
| `GET /v1/agents`, `POST /v1/agents`, `/v1/agents/...`, `/v1/agent-requests/...`, `/v1/sessions/{id}/deliveries` | the agent tree; see `cb help agents` |
| `GET /v1/work`, `POST /v1/work` | `?status=open\|all\|queued,...&role=&session=&task=`; `{title, role? or instance?, id?, kind?, project?, task?, priority?, sensitivity?}` |
| `GET /v1/work/{id}` | |
| `POST /v1/work/next`, `POST /v1/work/{id}/claim` | `{session}` |
| `POST /v1/work/{id}/finish` | `{session, outcome: done\|failed\|release, result?}` |
| `POST /v1/work/{id}/cancel` | |
| `GET /v1/events`, `POST /v1/events` | `?since=&kind=&work=&task=&limit=`; `{kind?, text?, data?, session?, work?, task?, sensitivity?}` |
| `GET /v1/events/stream` | `?after=&kind=&work=&task=`; Server-Sent Events (see [Live events](#live-events)) |
| `POST /v1/messages` | `{to, body, session?, work?, task?, reply_to?, author?, sensitivity?}` |
| `GET /v1/messages/{id}` | one message, not marked read |
| `GET /v1/chat/places`, `POST /v1/chat/places` | `?adapter=&kind=&key=&place=`; `{adapter, kind: project\|task\|home, key, place, parent?}`: the chat adapter's map (nodes and admins only) |
| `GET /v1/chat/cursors/{adapter}`, `POST /v1/chat/cursors/{adapter}` | `{last_event}`: how far the chat adapter has read the events (nodes and admins only) |
| `GET /v1/tasks/{id}/log` | `?sensitivity=&format=md\|json` |
| `GET /v1/inbox` | `?session=&peek=` |
| `POST /mcp`, `DELETE /mcp` | MCP over HTTP (below) |

## MCP over HTTP

`cb serve` also serves the MCP tools of `cb mcp` itself, at `POST /mcp` on its private address, in MCP's
streamable HTTP transport. A runtime in a container, or on a machine without the `cb` binary, can then use the
hub with just its URL and a token:

```json
{ "mcpServers": { "cloudbase": { "type": "http", "url": "http://hub.example:7400/mcp",
                                 "headers": { "Authorization": "Bearer cbt_..." } } } }
```

- Every request carries `Authorization: Bearer <token>`: a node's token for a runtime (then `join` takes slots on
  that node by default), or a user's. The tools act as that token, under its clearance, exactly as `cb mcp` does.
- `initialize` answers with an `Mcp-Session-Id` header, which the client sends back on every later request. A
  session belongs to the token that started it: any other token, or an unknown or expired id, gets 404, and the
  client initializes again.
- Answers are plain JSON, one per request (batches are refused). Notifications get 202. `GET /mcp` answers 405:
  the hub sends nothing unasked; `events_wait` is how to wait for events.
- `DELETE /mcp` ends the MCP session and the hub session it joined, so the slot frees at once.
- While a client keeps calling, the hub renews the lease of the hub session it joined, every `work.heartbeat`,
  as `cb mcp` does in the background. An MCP session unused for 30 minutes is forgotten: its lease then lapses
  and its held work goes back to the queue. There is no session file: `join` first in each MCP session.

## Not yet

Budgets, approvals and per-role permissions. `cb runner`, which starts agents for queued work, is in `cb help runner`. It polls for now; next it will wake on the event stream and refresh task logs with `cb task log --write`.
