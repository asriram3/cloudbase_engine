---
id: task
type: type
title: Task
created: 2026-12-18
updated: 2026-12-18
sensitivity: open
required: [project, status]
recommended: [projects]
fields:
  project: { format: link, description: The task's one home project. }
  projects: { format: links, description: Other projects it also serves. }
  status: { values: [idea, active, paused, done, dropped] }
kinds:
  side-quest:
    description: A task too small for tickets, kept in one file under side-quests/.
---

One goal with a finish line. A task is a folder `tasks/<id>/` holding its main entry `<id>.md` (intention and
acceptance criteria first), `decisions.md`, `tickets/`, `log.md` and any outputs.
