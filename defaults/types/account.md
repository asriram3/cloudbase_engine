---
id: account
type: type
title: Account
created: 2026-12-18
updated: 2026-12-18
sensitivity: open
recommended: [provider, secret]
fields:
  secret: { format: string, description: "Where the secret is kept, e.g. secrets/<name>. Never the secret itself." }
---

A service account with its limits and reserve. It points to its secret; it never holds it.
