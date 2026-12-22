---
id: event
type: type
title: Event
created: 2026-12-22
updated: 2026-12-22
sensitivity: open
extends: entity
recommended: [start]
fields:
  start: { format: date }
  end: { format: date }
---

Something that happened, or will, at a time: a trip, a wedding, a move. Anything dated becomes its own small
event entry with `start` (and `end`), rather than a dated relationship.
