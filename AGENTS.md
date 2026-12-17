# cloudbase_engine: instructions for agents

This repo is **public**. Never commit personal information, secrets, real names, addresses, account details,
hostnames or IPs of private machines, or content copied from the private base. Use placeholders and examples instead.

- The engine is generic: it must work against any base folder, configured through that base's `config.yaml`.
- Keep the engine flexible and easy to change; prefer small pieces with clear interfaces.
- Commit in small, focused commits with clear messages.
- Every new feature ships, in the same change, with its docs in `docs/` and, if it needs them, its `cb setup` and `cb doctor` steps, so setup and the tour never fall behind the code.
- The starter base template used by `cb init` stays generic: no personal content, ever.
