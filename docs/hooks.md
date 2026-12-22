# Incoming webhooks

A **hook** lets something outside the private network tell the hub that something happened: GitHub on a push,
a phone shortcut on arriving home, a board on a sensor reading. Each accepted call becomes one hub **event**
(`hook.*`), which agents, automations and the chat adapter can react to.

Hooks are served by `cb serve` on a **second listener**, `hub.hooks.listen`, that answers only
`POST /hooks/<name>`. That listener alone is exposed to the internet, through a reverse proxy with HTTPS; the
hub's API stays on the private network.

## A hook entry

Each hook is an entry of type `hook` in `workflows/hooks/<name>.md`:

```yaml
---
id: github-push
type: hook
title: Pushes to the engine repo
created: 2026-01-31
updated: 2026-01-31
sender: GitHub
verify: github            # github | hmac | bearer
event: hook.github-push   # the event kind; default hook.<name>; always hook.<something>
sensitivity: open         # of the events; default sensitivity.default
enabled: true             # off until true
project: base             # optional: the chat adapter posts these events in this project's channel
events: [push]            # optional, GitHub only: other event types are accepted and dropped
# rate: 30/m              # optional: most accepted calls per period (default hub.hooks.rate)
# max_body: 256k          # optional: largest body (default hub.hooks.max_body)
# task: base-1            # optional: the task the events belong to
# keep: [/repository/full_name, /ref]   # optional: payload fields to keep (JSON pointers)
---

What this hook is for, and what should happen when it fires.
```

Its secret is the file **`secrets/hooks/<name>`** (git-ignored, mode 600), never the entry or a setting. On the
machine that serves hooks, `cb setup` makes a random secret for every enabled hook that has none; read it with
`cat secrets/hooks/<name>` to give it to the sender. The entry and the secret are read on every call, so
editing an entry, disabling a hook or rotating a secret needs no restart.

## Checking calls

| `verify` | The caller sends |
|---|---|
| `github` | `X-Hub-Signature-256: sha256=<hex HMAC-SHA256 of the body, keyed with the secret>`, as GitHub does |
| `hmac` | the same HMAC in the header named by `header` (default `X-Signature`), after an optional `prefix` such as `sha256=` |
| `bearer` | `Authorization: Bearer <secret>`, for senders that cannot sign (phone shortcuts, simple boards) |

Signatures and tokens are compared in constant time.

## Answers

| Status | When |
|---|---|
| 202 | accepted: the call became an event (or, for a GitHub event type not in `events`, was dropped) |
| 401 | the signature or token does not match |
| 404 | no such hook, or it is disabled, broken or has no secret (the same answer for all, so nothing about the base leaks) |
| 405 | not a POST |
| 413 | the body is larger than the hook's `max_body` |
| 429 | the hook was called more than its `rate` allows; `Retry-After` says when to try again |

Bodies say no more than the status (`{"error": "no such hook"}`). The reason for a 404 on a hook that exists is
written to `cb serve`'s log. Only accepted calls count against a hook's rate, so a stranger with a bad signature
cannot use up the limit and lock the real sender out; limit strangers at the reverse proxy if they become noisy.

## The event

An accepted call is recorded as an event with actor `hook:<name>`, the entry's kind, sensitivity and task, and a
**small** summary of the payload, never the whole body:

- **GitHub:** `github_event` (the `X-GitHub-Event` header, e.g. `push` or `ping`), `delivery`, and when present
  `action`, `repository`, `ref`, `sender`, `head`, `message` (the head commit's first line), `commits` (how many),
  `number`, `title` and `url` of a pull request, `issue`, `workflow` and `conclusion`.
- **Others:** the `keep` fields if the entry lists them, otherwise the payload's top-level plain values (at most
  20). A body that is not JSON keeps only its size and content type.
- Text is cut to its first line and 300 characters, the summary to 4 KiB; `project` is added when the entry has one.

`cb events --kind hook.*` lists them; `cb events --kind hook.* --follow` watches them arrive.

## Settings

| Key | Default | Meaning |
|---|---|---|
| `hub.hooks.listen` | unset (off) | Where the hooks listener binds, e.g. `127.0.0.1:7401`. Bind a local address and let the reverse proxy reach it. |
| `hub.hooks.base` | the base `cb serve` runs in | A copy of the base the hub's system user can read, for hook entries and secrets. |
| `hub.hooks.max_body` | `1m` | Largest body for hooks that set no `max_body`. |
| `hub.hooks.rate` | `60/m` | Accepted calls per hook for hooks that set no `rate` (`N/s`, `N/m`, `N/h`, `N/d`). |

`cb serve` runs as the hub's own system user, which cannot read anyone's base. Give it a copy that holds just
what hooks need: for example a folder owned by the hub's user with `workflows/hooks/` and `secrets/hooks/`
(mode 700), and point `hub.hooks.base` at it, e.g. `CLOUDBASE_HUB__HOOKS__BASE=/srv/cloudbase/hooks-base`.

## Exposing it with Caddy

On the hub's machine, with DNS for a subdomain (here `hooks.example.com`) pointing at it, Caddy gets a
certificate on its own and forwards only `/hooks/*`:

```
hooks.example.com {
	@hooks path /hooks/*
	handle @hooks {
		request_body {
			max_size 2MB
		}
		reverse_proxy 127.0.0.1:7401
	}
	handle {
		respond 404
	}
}
```

Then open port 443 in the firewall, set `hub.hooks.listen: 127.0.0.1:7401` for `cb serve` (in its settings or
as `CLOUDBASE_HUB__HOOKS__LISTEN`) and restart it; it prints `hooks on 127.0.0.1:7401` and how many hooks are
enabled. Check from outside: `curl -i -X POST https://hooks.example.com/hooks/nope` answers 404.

## Setting up a GitHub webhook

1. Write the entry `workflows/hooks/github-push.md` as above (`verify: github`, `enabled: true`), and make sure
   `cb serve` can read it (see `hub.hooks.base`).
2. On the hub's machine, run `cb setup` (or `openssl rand -hex 32 > secrets/hooks/github-push` and
   `chmod 600` it), then `cat secrets/hooks/github-push`.
3. On GitHub, open the repository's **Settings > Webhooks > Add webhook**:
   - **Payload URL:** `https://hooks.example.com/hooks/github-push`
   - **Content type:** `application/json`
   - **Secret:** the secret from step 2
   - **SSL verification:** enabled
   - **Which events:** "Just the push event", or the ones you list in `events`
4. Save. GitHub sends a `ping` at once; **Recent Deliveries** should show 202, and `cb events --kind hook.*` a
   `hook.github-push` event with `github_event: ping`. (With `events: [push]`, the ping is accepted and dropped.)

For a sender that cannot sign, use `verify: bearer` and send `Authorization: Bearer <secret>`:

```sh
curl -X POST https://hooks.example.com/hooks/arrived-home -H "Authorization: Bearer $(cat secrets/hooks/arrived-home)" \
     -H "Content-Type: application/json" -d '{"place": "home", "state": "arrived"}'
```

## Checking

`cb doctor` has a Hooks section. On a machine with `hub.hooks.listen` set it checks the address (a warning for
one that binds every address), and for each hook entry that it reads, and that every enabled hook has its secret
in `secrets/hooks/` and that the secret is private. Elsewhere it only counts the entries.
