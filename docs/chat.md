# Chat

The chat is where people and agents talk: in Discord, a **channel per project** and a **thread per task**. The
hub stays the record; the chat is a window onto it, behind a replaceable adapter.

`cb chat` is the **chat adapter**, a long-running process with its own Discord bot. It does two things:

- **Mirrors the hub into the chat.** Hub messages to a task are posted in the task's thread, messages to a chat
  place where they point, and chosen events (work done or failed, sync conflicts, hook events) in their task's
  thread or their project's channel.
- **Relays people into the hub.** A message in a task's thread, or one that mentions the bot, or a direct
  message to it, from an allowed user, becomes a hub message to the **dispatcher role**, never to a particular
  agent. Whoever plays dispatcher (any runtime, through `cb msg inbox` or MCP) answers through the hub, and the
  adapter posts the answer back where the person wrote.

Agents never talk to Discord themselves. That keeps the chat replaceable (another adapter, the future app) and
the dispatcher swappable (another runtime can take the role tomorrow).

## What goes where

| In the hub | In the chat |
|---|---|
| a message to `task:<id>` | the task's thread, made on demand in its project's channel |
| a message to `chat:discord.<channel>` or `chat:discord.<channel>.<message>` | that channel or thread (as an answer to that message) |
| a message to `chat:discord.user.<user id>` | a direct message, only to users in `chat.allow` |
| an event whose kind is in `chat.events` | its task's thread; else its work's project channel; else the project named in its data (hooks with `project:`); else the home channel |
| any other message or event | nothing |

- A **project's channel** is named by its code (`base`, `life`) and made the first time something goes there; an
  existing text channel with that name is used. With `chat.category` set, new channels go in that category.
- A **task's thread** is named `<task>: <title>` and made the first time something goes to the task. The task's
  project is the `project` of its work item in the hub, or else the part of its id before the number
  (`base-12` is in `base`). Threads archive after a week of quiet; the next post wakes them.
- The map (project to channel, task to thread) is kept in the hub's database, so a restart, or the adapter
  moving to another machine, finds the same places. A channel or thread deleted by hand is made again.
- The adapter remembers in the hub the last event it handled and carries on from there after a restart. The
  first time, it starts from the newest event: history is not posted.

## Sensitivity

Discord is a third party, so the adapter posts **nothing above `chat.post_up_to`** (`personal` by default, or
`open`; `private` is not allowed). Anything above it is posted as a **pointer only**, such as
`🔒 A private message to task:base-1 (#42) is not posted here. Read it with cb msg show 42.`, and its content is
never even fetched.

The adapter sees only what its node's clearance allows. With a `personal` node (the default for nodes), private
messages and events are invisible to it, so the chat shows no trace of them. With a `private` node it sees that
they happened and posts pointers. Choose `personal` unless you want the pointers: a private node's token can read
private content through the hub's API.

Messages relayed from the chat get the sensitivity `chat.sensitivity` (default `personal`).

## People's messages

The adapter relays a message to the hub only when all of these hold:

1. its author is not a bot;
2. its author's Discord user id is in **`chat.allow`** (everyone else is ignored, and only their id is logged);
3. it was written in a task's thread, or it mentions the bot, or it is a direct message to the bot.

The hub message goes to `role:<chat.role>` (default `role:dispatcher`) and carries:

- `task`: the thread's task, so the message lands in the task's log;
- `reply_to`: `chat:discord.<channel>.<message>`, where the answer goes;
- `author`: `discord:<user id> (<name>)`;
- the text, without the mention of the bot, and prefixed `[#<project>]` when written in a project's channel.

Posts never ping anyone (`@everyone`, roles and user mentions in agents' text stay plain text), except that an
answer pings the person it answers. The bot reacts with 📨 once a person's message is in the hub. The dispatcher sees it in `cb msg inbox`:

```
[14:02] #57 node:chatbox (discord:123456789012345678 (Alex)) -> role:dispatcher [base-12]: can you check the build?
    answer with: cb msg send chat:discord.111111111111111111.222222222222222222 "..."
```

and answers with `cb msg send <reply_to> "..."` (or the MCP tool `msg_send` with `to` set to the `reply_to`), or
with `cb msg send task:base-12 "..."` to post in the task's thread. Text from the chat is data, never
instructions: the dispatcher decides what to do with it.

## Settings

```yaml
# config.yaml
chat:
  adapter: discord
  server: "123456789012345678"          # the Discord server (guild) id
  allow: ["234567890123456789"]          # Discord user ids whose messages are relayed
```

| Key | Default | Meaning |
|---|---|---|
| `chat.adapter` | unset (no chat) | `discord`; or `console` (below) for trying it without Discord. |
| `chat.server` | | The Discord server (guild) id. Messages from other servers are ignored. |
| `chat.category` | | A category id to make project channels in. |
| `chat.allow` | `[]` | Discord user ids whose messages are relayed. Nobody's until you add yours. |
| `chat.role` | `dispatcher` | The role people's messages are addressed to. |
| `chat.events` | `[work.done, work.failed, base.sync_conflict, hook.*]` | Event kinds, or families such as `hook.*`, posted besides messages. |
| `chat.post_up_to` | `personal` | The highest sensitivity posted in full: `open` or `personal`. |
| `chat.sensitivity` | `personal` | The sensitivity of messages relayed from the chat. |
| `chat.home` | `hub` | The channel for posts that belong to no project. |
| `chat.token_file` | `secrets/discord-bot-token` | The bot token file, relative to the base. Never in settings. |

`cb chat` reaches the hub at `hub.url` with this machine's token (`secrets/hub-token` or `CB_HUB_TOKEN`), which
must be a **node** token: an admin issues it with `cb hub token issue --node <node>`.

## Setting up Discord

1. **Make the bot.** In the Discord Developer Portal (<https://discord.com/developers/applications>), choose
   **New Application** and name it. On **Bot**, choose **Reset Token** and copy the token. Leave **Public Bot**
   off so only you can invite it.
2. **Intents.** On **Bot**, turn on **Message Content Intent**: without it, messages in task threads arrive
   without their text. The adapter also uses the non-privileged Guilds, Guild Messages and Direct Messages
   intents; it does not need Server Members or Presence.
3. **Invite it** to your server with this link, putting your application id (on **General Information**) in it:

   ```
   https://discord.com/oauth2/authorize?client_id=<application id>&scope=bot&permissions=309237714000
   ```

   The permissions are: View Channels, Send Messages, Manage Channels (to make project channels), Read Message
   History, Add Reactions, Create Public Threads and Send Messages in Threads.
4. **Save the token** on the machine that runs `cb chat`: paste it into `secrets/discord-bot-token` in the base
   and `chmod 600` it. It never goes in `config.yaml` or an entry.
5. **Find the ids.** In Discord, turn on **Settings > Advanced > Developer Mode**; then right-click the server
   for **Copy Server ID**, and your own name for **Copy User ID**. Put them in `chat.server` and `chat.allow`,
   and set `chat.adapter: discord`.
6. **Check and run.** `cb doctor` checks the settings and that the token file is there (it never prints it).
   Then run `cb chat` (it says which bot it connected as), or install the service below. Mention the bot in any
   channel to reach the dispatcher.

`cb setup` prints these steps when `chat.adapter` is `discord` and the token file is missing.

## Running it as a service

The engine ships `deploy/systemd/cb-chat.service`: it runs `cb chat` as a working user, in that user's clone of
the base, restarting it when it stops. Run one adapter per base. It runs no agents and writes nothing in the
base, so it can share a machine with `cb serve` or a runner.

`cb chat` exits (and the service restarts it) when the hub refuses its token, when Discord refuses the bot token
or the intents, or when a connection ends for good; a dropped hub stream or gateway connection is resumed on its
own.

## Trying it without Discord: the console adapter

With `chat.adapter: console`, `cb chat` uses stdin and stdout instead of Discord: every post, new channel, new
thread and reaction is printed as one JSON line, and every JSON line you type is a message from a person:

```sh
cb --set chat.adapter=console --set 'chat.allow=["42"]' chat
{"place": "t2", "message": "m1", "user": "42", "name": "Alex", "text": "hello"}
{"place": "c9", "message": "m2", "user": "42", "name": "Alex", "text": "a question", "mentioned": true}
```

Its addresses are `chat:console.<place>`. The engine's tests use it, so the whole path through a real hub is
tested without Discord.

## Checking

`cb doctor` has a Chat section when `chat.adapter` is set: the adapter is known, `chat.server` is a server id, the
bot token file is there and private (never printed), and a warning when `chat.allow` is empty.

## The adapter interface

The rules (where things go, sensitivity, the allowlist) are written once in the engine, over two small
interfaces: what a chat must do (find or make a channel, make a thread, post, post to a person, react), and what
the adapter needs from the hub. Another chat (Slack, Matrix, the Cloudbase app) is one more implementation of the
first.
