---
id: adr
type: type
title: Architecture decision record
created: 2026-12-18
updated: 2026-12-18
sensitivity: open
required: [project, status]
fields:
  project: { format: link }
  status: { values: [proposed, accepted, superseded, rejected] }
  superseded_by: { format: link }
---

A decision that matters beyond its task: hard to reverse, surprising, or a real trade-off.
