---
id: entry
type: type
title: Entry
created: 2026-12-18
updated: 2026-12-18
sensitivity: open
required: [id, type, title, created, updated]
recommended: [sensitivity]
fields:
  id: { format: id, description: Readable, unique across the base, and the file name. }
  type: { format: string, description: The entry's type; one definition in data/types/. }
  title: { format: string }
  created: { format: date }
  updated: { format: date }
  sensitivity: { values: [open, personal, private] }
  areas: { format: list }
  tags: { format: list }
  aliases: { format: list }
  sources: { format: list }
  related: { format: links }
  about: { format: links, description: The profile or entry this one is about. }
---

The root type. Every markdown file in the base is an entry with these five fields, except repo instruction
files (AGENTS.md, CLAUDE.md, README.md) and excluded folders. Any other field is allowed.
