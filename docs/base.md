# Finding the base

Every command except `cb init` and `cb help` works on one base. `cb` looks for it in this order:

1. `--base <dir>`
2. the `CLOUDBASE_DIR` environment variable
3. the current folder and each folder above it
4. the pointer file `$XDG_CONFIG_HOME/cloudbase/base` (default `~/.config/cloudbase/base`): one line, the base's
   absolute path. `cb setup` writes it, so `cb` works from any folder on the machine, such as a project repo.

A folder is a base when it has a `config.yaml` with a top-level `version` key. `cb doctor` says how the base
was found, and warns when the pointer is missing or points elsewhere. A pointer to a folder that is no longer a
base is reported as stale; rerun `cb setup` in the base. `cb init` needs no base and no pointer.

Examples:

    cb lint                         # inside the base, any folder under it, or anywhere once cb setup ran
    cb --base ~/dev/mybase doctor
    CLOUDBASE_DIR=~/dev/mybase cb config get paths.data
