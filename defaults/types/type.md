---
id: type
type: type
title: Type
created: 2026-12-18
updated: 2026-12-22
sensitivity: open
recommended: [extends]
fields:
  extends: { format: string, description: The parent type; entry when left out. }
  required: { format: list }
  recommended: { format: list }
  fields: { format: map, description: "Each field's format, allowed values, pattern and description." }
  kinds: { format: map, description: Subtypes, chosen by an entry's kind field; each may add fields. }
  file: { format: string, description: A fixed file name for this type, such as decisions.md. }
  default_sensitivity: { values: [open, personal, private], description: "Sensitivity for new entries of this type, such as private for people." }
---

A type is a class of entries. Its definition entry says what it extends and which fields it requires,
recommends and allows. The engine ships default types; a base adds its own or overrides one by giving a
definition with the same id. An override replaces the engine's definition: copy it with `cb types <id>` first.

Field formats: `string`, `id`, `date`, `number`, `boolean`, `list`, `map`, `geo` (`{ lat, lon, radius }`),
`link` (`"[[id]]"`) and `links` (a list of links). A field may also give `values` (the allowed values) and `pattern` (a regular expression).
