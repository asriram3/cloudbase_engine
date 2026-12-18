---
id: node
type: type
title: Node
created: 2026-12-18
updated: 2026-12-18
sensitivity: open
recommended: [roles, os]
fields:
  roles: { format: list }
  hostname: { format: string, description: "The machine's hostname, so cb setup can match it to this entry." }
---

A machine in the fleet: a server, laptop, phone or board. Lives in `fleet/nodes/<node>.md`.
