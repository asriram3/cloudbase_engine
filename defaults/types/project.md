---
id: project
type: type
title: Project
created: 2026-12-18
updated: 2026-12-18
sensitivity: open
required: [code, status]
recommended: [priority, areas, repos, users]
fields:
  code: { pattern: "^[A-Z]{4}$", description: "Four capital letters, e.g. LIFE; prefixes its task and ticket ids." }
  status: { values: [idea, active, paused, done, dropped] }
  priority: { format: string }
  repos: { format: list, description: Git remote URLs. }
  users: { format: links }
---

Ongoing work with no fixed end. Lives in `data/projects/<code>/<code>.md`, with its tasks in `tasks/`,
side quests in `side-quests/` and big decisions in `adrs/`. One counter per project numbers its tasks,
tickets and ADRs (`LIFE-1`, `LIFE-2`, ...).
