# cargo heft clean

`cargo heft clean` prints a cleaning plan: what `cargo heft disk` found that
could be removed, grouped by the command that removes it. It is a dry run.
Nothing is removed, and there is no option that removes anything; `--apply`
comes later, once the plan has been checked by users (#54).

## What it measures

The same as `cargo heft disk`, counted the same way: the Cargo home, the
rustup home and, with `--projects <DIR>`, the target directories of the
workspaces under `DIR`. See [disk.md](disk.md) for where it looks and how
each part is counted.

## Which parts are in the plan

Each part has a class, as in `cargo heft disk`:

| Class | Risk | What removing it costs |
|---|---|---|
| `rebuilt` | `low` | recreated on this machine without the network: `registry/src` from `registry/cache`, `git/checkouts` from `git/db`, a target directory by the next build |
| `download` | `medium` | fetched again by the next build: `registry/index`, `registry/cache`, `git/db`, a toolchain; offline builds fail until then |
| `keep` | `never` | never in the plan |

- `--rebuilt` and `--download` choose the classes. With neither, only
  `rebuilt` is planned.
- `--exclude <X>` leaves a part out. `X` is a part's name (`registry/src`,
  `git/db`, `toolchains/1.80.0-aarch64-apple-darwin`), a toolchain directory
  alone (`1.80.0-aarch64-apple-darwin`), a path, or a directory above it. It
  can be given more than once. Excluded parts are listed.

Never in the plan, whatever is asked: `bin/` (installed tools), settings and
credentials (`config.toml`, `credentials.toml`), the default toolchain, a
toolchain set by `rustup override`, `RUSTUP_TOOLCHAIN` or a
`rust-toolchain(.toml)` in the current directory or above it, and any file
cargo-heft does not recognise.

## The commands

| Parts | Command |
|---|---|
| the Cargo home caches | `cargo +nightly -Zgc clean gc` |
| a toolchain | `rustup toolchain uninstall <name>` |
| a target directory | `cargo clean --manifest-path <workspace>/Cargo.toml` |

The plan delegates to Cargo and rustup: it names the command that removes a
part the way the tool that made it expects, not a path to delete.
`cargo clean gc` is nightly-only and removes cache entries by age, so the plan
counts what is under those paths, the most it could free.

## Output

The text output lists each command with its total, then one line per path:
bytes, class, risk, absolute path and category. Warnings go to stderr.

`--json` prints:

```json
{
  "schema_version": 1,
  "dry_run": true,
  "classes": ["rebuilt", "download"],
  "would_free_bytes": 229376,
  "actions": [
    {
      "command": "rustup toolchain uninstall 1.80.0-aarch64-apple-darwin",
      "bytes": 81920,
      "paths": [
        {
          "path": "/Users/me/.rustup/toolchains/1.80.0-aarch64-apple-darwin",
          "bytes": 81920,
          "category": "toolchain",
          "class": "download",
          "risk": "medium"
        }
      ]
    }
  ],
  "excluded": [],
  "warnings": ["download: the next build fetches these again; offline builds fail until then"],
  "unreadable": []
}
```

- `schema_version` is this report's own: it goes up when a key is removed or
  renamed or a value changes meaning.
- `would_free_bytes` is the sum of the actions' `bytes`, and each action's
  `bytes` the sum of its paths'.
- `actions` are ordered by size, largest first; so are the paths in each.
- `category` is the Cargo home part (`registry/src` ...), `toolchain` or
  `target directory`.
