---
id: entity
type: type
title: Entity
created: 2026-12-22
updated: 2026-12-22
sensitivity: open
extends: entry
recommended: [aliases]
fields:
  significance: { values: [low, medium, high], description: How much it matters to the user, in their own words or as an inferred draft. }
  feelings: { format: list, description: "The user's feelings about it, from their own words." }
---

The family of things the wiki knows about: people, groups, places, events, things, works, ideas and practices.
Relationships between entities are front-matter fields defined in `data/types/relations/`. Meaning goes in
`significance`, `feelings`, `symbolizes`, `reminds_me_of` and a `## What it means to me` section, written only
from the user's own words, or as an `inferred: true` draft.
