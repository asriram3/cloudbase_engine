# Entries and types

Every markdown file in a base is an **entry**, except repo instruction files (`AGENTS.md`, `CLAUDE.md`,
`README.md`) and the folders in `lint.exclude` (by default `.git`, `.scratch`, `.obsidian`, `.trash`,
`secrets`, `node_modules`, `target`, `data/wiki/sources`).

An entry starts with YAML front matter holding five required fields:

    ---
    id: prefers-morning-workouts
    type: preference
    title: Prefers morning workouts
    created: 2026-01-31
    updated: 2026-01-31
    ---

- `id` is readable, unique across the whole base, and matches the file name (case is ignored).
- Any other field is allowed. Link to other entries with `[[id]]`, in the text or in fields (quoted: `"[[id]]"`).
- `sensitivity` is `open`, `personal` or `private`; unset means the base's `sensitivity.default`.

## Types

A **type** is a class of entries, defined by an entry of type `type`. It names its parent with `extends`
(the root type `entry` if left out) and lists `required` and `recommended` fields. `fields` gives each field's
`format`, allowed `values`, a `pattern` or a `description`. `kinds` are subtypes chosen by an entry's `kind`
field; each kind can add fields. `file` fixes the file name, as for a task's `decisions.md`.

    ---
    id: recipe
    type: type
    title: Recipe
    created: 2026-01-31
    updated: 2026-01-31
    extends: note
    required: [serves]
    fields:
      serves: { format: number }
      course: { values: [starter, main, dessert] }
    ---

Formats: `string`, `id`, `date`, `number`, `boolean`, `list`, `map`, `geo` (`{ lat, lon, radius }`), `link` and
`links`. A type may also set `default_sensitivity` for its new entries (people are `private`).

The engine ships default types (`entry`, `type`, `relation`, `doc`, `note`, `index`, `project`, `task`, `ticket`,
`adr`, `decisions`, `log`, `node`, `runtime`, `account`, `agent-type`, `skill`, `profile`, `hook`), and the wiki's two
families: entities (`entity`: `person`, `group`, `place`, `event`, `thing`, `work`, `idea`, `practice`) and
statements (`statement`: `fact`, `preference`, `rule`, `learning`, `memory`, `quote`); see `cb help wiki`.
A base adds its own in `data/types/<id>.md`. A base type with the same id replaces the engine's whole definition.

## Relationships

A **relationship** is a front-matter field holding links, such as `lives_in: "[[some-city]]"`. Each is defined
by an entry of type `relation` in `data/types/relations/<name>.md` (its id is the field name, in `snake_case`):
`from` and `to` list the types it connects (subtypes count; empty means any), `reverse` names it from the other
side, and the body says what it means. Reverses are computed, never written. The engine ships a small set
(`about`, `related`, `part_of`, `member_of`, `lives_in`, ...); a base definition replaces the engine's.

- `cb types` lists every type and relationship and where each is defined.
- `cb types <id>` shows a type with everything it inherits, or a relationship.

## Checking: `cb lint`

`cb lint` reads every entry and reports:

- **errors:** no or broken front matter, a missing required field, a value of the wrong format or not allowed,
  an unknown kind, an id used twice, a type that extends an unknown type or itself; a relationship that holds
  something other than links, on an entry whose type may not hold it, or pointing at an entry of the wrong type;
  two relationships with the same reverse.
- **warnings:** a type with no definition, an id that does not match the file name, `updated` before `created`
  (or `end` before `start`), a `[[link]]` that points at no entry, a stored reverse (such as `home_of`), a
  relationship connecting an unknown type.
- **info** (with `--verbose`): unset recommended fields, base types that replace the engine's.

It exits with 1 when there are errors (`--strict`: warnings too) and prints JSON with `--json`.
