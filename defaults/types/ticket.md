---
id: ticket
type: type
title: Ticket
created: 2026-12-18
updated: 2026-12-18
sensitivity: open
required: [kind, status, task]
recommended: [blocked_by]
fields:
  task: { format: link }
  parent: { format: link, description: The parent ticket, for child tickets. }
  status: { values: [open, claimed, resolved, out-of-scope] }
  blocked_by: { format: links }
kinds:
  research: { description: Find something out. }
  grilling: { description: Decide something with the user. }
  prototype: { description: Build something rough to learn from. }
  chore: { description: A plain piece of work. }
---

One decision or step inside a task. Decisions are written as intention, decision and acceptance criteria.
`claimed` is used only until the hub's database holds claims.
