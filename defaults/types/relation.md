---
id: relation
type: type
title: Relationship
created: 2026-12-22
updated: 2026-12-22
sensitivity: open
recommended: [from, to, reverse]
fields:
  id: { pattern: "^[a-z0-9]+(_[a-z0-9]+)*$", description: "The field name: lowercase words joined by underscores, e.g. lives_in." }
  from: { format: list, description: "Types whose entries may hold this field (subtypes too); empty means any." }
  to: { format: list, description: "Types its links may point at (subtypes too); empty means any." }
  reverse: { pattern: "^[a-z0-9]+(_[a-z0-9]+)*$", description: "The name of the computed reverse, as seen from the target. Never written in entries." }
  symmetric: { format: boolean, description: "True when the reverse is the relationship itself, as for related." }
---

A relationship: a front-matter field holding links, such as `lives_in: "[[some-city]]"`. Each one has a definition in
`data/types/relations/<name>.md` whose id is the field name. Its body says what it means. The reverse is computed
from the other side and never written twice. A plain `[[link]]` in the body means only "mentions".
