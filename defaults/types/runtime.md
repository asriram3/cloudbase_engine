---
id: runtime
type: type
title: Runtime profile
created: 2026-12-18
updated: 2026-12-18
sensitivity: open
recommended: [command, account, roles]
fields:
  account: { format: link }
  roles: { format: list }
  nodes: { format: links }
---

How one agent runtime is started and what it may do: model, account, command, roles, work kinds,
clearance and slots per node. Lives in `fleet/runtimes/`.
