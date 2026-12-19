# The hub

The hub is `cb serve`: one program in front of a Postgres database that holds the **live state** of a base. Git keeps lasting content (tasks, decisions, the wiki); the hub keeps what changes by the minute:

- **users** and **nodes** (machines), each with **tokens**;
- the **roster**: lasting, named slots such as `builder.claude.box1.k3f9`, one per role, runtime and node;
- **sessions**: one run of a runtime holding one slot under a **lease**;
- **work**: tickets, tasks, side quests and runs waiting in a role's queue, or assigned to one slot;
- **events**: the record of everything that happened;
- **messages** between slots, roles and tasks.

The hub is deterministic code with no AI in it. Only the engine touches the tables: everyone else goes through the HTTP API, the `cb` commands below, or `cb mcp`.

## How work flows

1. **Queue.** Someone queues work for a role: `cb work add "Fix the parser" --role builder --id base-23`. Higher `--priority` goes first. `--instance <slot>` assigns it to one slot instead.
2. **Join.** A session takes a free slot of its role: `cb join --role builder`. The session is saved in `.cb/session.json` in the base (each git worktree has its own). `--new` adds a slot when none is free.
3. **Claim.** `cb work next` claims the best waiting work: assigned to this slot first, then the role's queue by priority and age. `cb work claim <id>` claims one piece.
4. **Report.** `cb log <text>` records an event, tied to the work the session holds. `cb msg send` and `cb msg inbox` talk to other slots.
5. **Finish.** `cb work done <id>`, `cb work fail <id>`, or `cb work release <id>` to put it back. `cb leave` ends the session.

**Leases.** A session's lease lasts `work.lease` (default 10m). Every `cb work`, `cb log` and `cb msg` command renews it, and `cb heartbeat` renews it on its own; `cb mcp` renews it in the background every `work.heartbeat`. When a lease lapses, the hub ends the session and puts its claimed work back in the queue, so a crashed agent never holds work forever. The slot and its waiting messages stay.

## Commands

| Command | Does |
|---|---|
| `cb join --role R` / `--instance I` | start a session in a slot (`--runtime`, `--node`, `--new`) |
| `cb leave` | end the session; held work goes back to the queue |
| `cb heartbeat` | renew the lease; shows waiting messages |
| `cb whoami` | who the token belongs to, and the current session |
| `cb roster` / `cb roster add R` | list slots and who holds them; add a slot |
| `cb work list` / `add` / `show` / `next` / `claim` / `done` / `fail` / `release` / `cancel` | the queue |
| `cb log <text>` | record an event (`--kind log.decision`, `--work`, `--task`, `--data '{...}'`) |
| `cb msg send <to> <text>` | to `instance:<id>`, `role:<role>` (any one live instance), `task:<id>`, or a bare name |
| `cb msg inbox` | read waiting messages for the slot, its role and the work it holds (`--peek` keeps them unread) |
| `cb events` | the record (`--kind work.*`, `--work`, `--task`, `--since`, `--follow`) |
| `cb mcp` | the same operations as MCP tools for agents, on stdin/stdout |
| `cb serve` | run the hub |
| `cb hub ...` | admin straight on the database (below) |

Every client command takes `--json`.

Events named `session.*`, `work.*`, `roster.*` and `message.*` are written by the hub itself; `cb runner` writes `runner.*`; `cb log` uses `log` or your own kinds such as `log.decision`.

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

`CB_HUB_TOKEN` overrides the token file and `CB_SESSION` names a session without the session file. Clients and `cb serve` also work with no base at all (engine defaults plus `CLOUDBASE_*` variables, e.g. `CLOUDBASE_HUB__URL`), for machines that only reach the hub and for a hub run by a system user that cannot read the base.

## Setting up a hub

On the hub's machine, with Postgres running and a database owned by the hub's system user (here `cloudbase`):

```sh
sudo -u cloudbase cb hub migrate                 # create or upgrade the tables; safe to rerun
sudo -u cloudbase cb hub user add me --admin --clearance private
sudo -u cloudbase cb hub node add laptop
sudo -u cloudbase cb hub token issue --user me --label "laptop secrets/hub-token"
```

The token is printed once; only its hash is stored. Save it on the client in `secrets/hub-token` (mode 600; `cb setup` fixes the mode). Issue node tokens with `--node <id>` for runners. `cb hub token list` shows tokens by prefix, `cb hub token revoke <prefix>` revokes one, and `cb hub status` shows the schema version and row counts.

Run `cb serve` as a service: the engine ships `deploy/systemd/cb-serve.service`, which runs it as `cloudbase` with the binary at `/usr/local/bin/cb`. `cb serve` refuses to start against a database that still needs `cb hub migrate`.

## Permissions so far

- Every call but `GET /v1/health` needs a token.
- A session can only be used by the user or node that started it (or an admin).
- A node may only add or take slots on itself.
- Only the user who queued work, or an admin, may cancel it.
- Clearance is recorded for each user but not yet applied: nothing the hub serves has a sensitivity yet.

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
| `GET /v1/work`, `POST /v1/work` | `?status=open\|all\|queued,...&role=&session=`; `{title, role? or instance?, id?, kind?, project?, task?, priority?}` |
| `GET /v1/work/{id}` | |
| `POST /v1/work/next`, `POST /v1/work/{id}/claim` | `{session}` |
| `POST /v1/work/{id}/finish` | `{session, outcome: done\|failed\|release, result?}` |
| `POST /v1/work/{id}/cancel` | |
| `GET /v1/events`, `POST /v1/events` | `?since=&kind=&work=&task=&limit=`; `{kind?, text?, data?, session?, work?, task?}` |
| `POST /v1/messages` | `{to, body, session?, work?}` |
| `GET /v1/inbox` | `?session=&peek=` |

## Not yet

Streaming events to runners (Postgres `LISTEN`/`NOTIFY` is already fired on every event), generating each task's `log.md` from its events, and applying clearance, budgets and approvals. `cb runner`, which starts agents for queued work, is in `cb help runner`.
