---
id: person
type: type
title: Person
created: 2026-12-22
updated: 2026-12-22
sensitivity: open
extends: entity
default_sensitivity: private
fields:
  birthday: { format: date }
---

One person. People entries are `private` unless set otherwise. A user of the base has a `profile`, which is a
person too.
