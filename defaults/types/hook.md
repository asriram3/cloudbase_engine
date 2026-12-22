---
id: hook
type: type
title: Incoming webhook
created: 2026-12-22
updated: 2026-12-22
sensitivity: open
required: [verify]
recommended: [sender, event, enabled, sensitivity]
fields:
  verify: { values: [github, hmac, bearer], description: "How calls are checked: GitHub's X-Hub-Signature-256, an HMAC-SHA256 header, or a bearer token." }
  sender: { format: string, description: "Who calls it, e.g. GitHub, an iPhone Shortcut, a board." }
  event: { format: string, pattern: "^hook(\\.[a-z0-9][a-z0-9_-]*)+$", description: "The event kind each call becomes; default hook.<id>." }
  enabled: { format: boolean, description: "Off until true." }
  header: { format: string, description: "For verify: hmac, the header holding the hex signature (default X-Signature)." }
  prefix: { format: string, description: "For verify: hmac, text before the signature, such as sha256=." }
  max_body: { format: string, pattern: "^[0-9]+(k|m|kb|mb)?$", description: "Largest body accepted, e.g. 256k; default hub.hooks.max_body." }
  rate: { format: string, pattern: "^[0-9]+/(s|m|h|d)$", description: "Most accepted calls per period, e.g. 30/m; default hub.hooks.rate." }
  project: { format: string, description: "A project code: the chat adapter posts these events in its channel." }
  task: { format: string, description: "A task id the events belong to." }
  events: { format: list, description: "For GitHub: the event types (X-GitHub-Event) to record; others are accepted and dropped." }
  keep: { format: list, description: "JSON pointers of payload fields to keep in the event, e.g. /repository/full_name." }
---

An incoming webhook: `POST /hooks/<id>` on the hooks listener becomes a hub event. Lives in
`workflows/hooks/<id>.md`; its secret is the file `secrets/hooks/<id>`, never this entry. See `cb help hooks`.
