---
id: agent-type
type: type
title: Agent type
created: 2026-12-18
updated: 2026-12-18
sensitivity: open
file: AGENT.md
recommended: [clearance]
fields:
  clearance: { values: [open, personal, private] }
  runtime: { description: "What cb agent spawn starts for this role, e.g. claude-code; default agents.runtime." }
---

A role, such as manager or researcher. Its folder `agents/<type>/` holds `AGENT.md`, `skills/` and
`learnings/`, shared by all its instances.
