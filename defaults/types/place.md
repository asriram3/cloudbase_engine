---
id: place
type: type
title: Place
created: 2026-12-22
updated: 2026-12-22
sensitivity: open
extends: entity
fields:
  geo: { format: geo, description: "Where it is: { lat: 48.85, lon: 2.35, radius: 150 }, radius in metres." }
---

A place: a city, a home, an office, a trail. `geo` lets location visits attach to it. Subtypes such as `city`
extend it.
