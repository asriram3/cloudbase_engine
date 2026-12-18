# Finding the base

Every command except `cb init` and `cb help` works on one base. `cb` looks for it in this order:

1. `--base <dir>`
2. the `CLOUDBASE_DIR` environment variable
3. the current folder and each folder above it

A folder is a base when it has a `config.yaml` with a top-level `version` key. `cb doctor` says how the base
was found.

Examples:

    cb lint                         # inside the base, or any folder under it
    cb --base ~/dev/mybase doctor
    CLOUDBASE_DIR=~/dev/mybase cb config get paths.data
