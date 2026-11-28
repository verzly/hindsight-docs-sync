# Hindsight Docs Sync

A CLI that downloads documentation repositories, converts them to Markdown, and ingests them into a Hindsight knowledge bank. It keeps a local snapshot so a failed sync can be retried without downloading again.

The repository ships no documentation. Source lists and the downloaded corpus stay out of Git.

## Operations

| Command | What it does |
| --- | --- |
| `start` | Download, then sync. This is the default when no command is given. |
| `download` | Clone or fetch the configured sources, convert them, and publish the snapshot. |
| `sync` | Upload the last snapshot to the bank. Run this again after a failed sync; it does not download. |

```sh
mise run start
mise run download
mise run sync
```

`sync` needs an existing snapshot in `<data>/documents`. If it does not exist, download first.

## Source lists

Sources are merged in this order, by `id`:

1. Built-in list: `--builtin`, or `<data>/builtin-sources.json` when it exists.
2. Local list: `--local`, or `<data>/sources.json` when it exists.
3. `--disable a,b` and `"enabled": false` remove entries.

A local entry replaces the built-in entry with the same `id` and keeps its position. `--sources FILE` replaces both lists with exactly that file. `--no-builtin` ignores the built-in list, which is how you run a local list only.

An entry looks like this:

```json
{
  "id": "rust-book",
  "repo": "https://github.com/rust-lang/book.git",
  "ref": "main",
  "paths": ["src"],
  "extensions": [".md"],
  "enabled": true
}
```

`repo` clones a Git repository, `website` crawls a documentation index, and `local` reads a folder under `<data>`. Only one of the three is allowed. `paths` are folders inside the source. `extensions` defaults to `.md` and `.mdx`; XML and RST files are converted with `pandoc`.

## Data layout

```
<data>/documents/            published snapshot and manifest.json
<data>/.cache/repos/         Git clones
<data>/.cache/converted/     pandoc conversion cache
<data>/.cache/sync.lock      one run at a time
<data>/sources.json          optional local list
<data>/builtin-sources.json  built-in list shipped by the Autark marketplace app
<data>/custom/               files for the built-in `custom` source
```

The snapshot is published atomically: a failed download keeps the previous `documents` folder.

## Rate limits

Ingest requests are paced by `--requests-per-second` (default 4, `0` disables pacing). A `429`, `408` or `5xx` response is retried with exponential backoff and jitter, and a `Retry-After` header wins over the backoff (capped at 60 seconds). `--retries` defaults to 4. `--batch-size` defaults to 2 documents and requests are also capped at 256 KiB.

A failed batch is retried one document at a time, so one oversized or broken file does not stop the run. Documents already ingested stay in the bank and the next `sync` skips them through the server-side upsert.

## Other options

| Option | Default | Meaning |
| --- | --- | --- |
| `--data-dir` | `.` | Snapshot, cache and source lists. |
| `--url` | `http://127.0.0.1:8890` | Hindsight API base URL. |
| `--bank` | `docs` | Knowledge bank id; created when missing. |
| `--workers` | `4` | Parallel conversion workers (1-32). |
| `--timeout` | `900` | HTTP timeout in seconds. |
| `--dry-run` | off | Validate and report without API calls. |
| `--replace-all` | off | Remove bank documents this corpus no longer contains. Requires `--yes`. |
| `--no-progress` | off | Plain output for CI. |

The API key is read from `HINDSIGHT_API_KEY` or `HINDSIGHT_API_TOKEN`; it never appears on the command line. Use `--no-progress` when output is captured.

## Autark

The app is installed from `verzly/autark-marketplace`. Autark downloads the binary with `bin`, writes the built-in list from the marketplace to `<data>/builtin-sources.json`, and maps the app settings to the flags above.

- Start runs `start`: download and sync.
- The Download and Sync actions run one operation each, so a failed sync can be repeated without downloading.
- Settings can add a local source file, disable built-in ids, or ignore the built-in list entirely.

## Build

`mise install` installs [mbx](https://mr-boxington.jdx.dev), which shares Cargo build caches; the tasks below run Cargo through it.

```sh
mise run build      # target/release/hindsight-docs-sync.exe
mise run test
mise run clippy
```

Versions use CalVer (`YYYY.MM.PATCH`, for example `2026.11.0`). A `v*` tag builds the Windows binary and publishes `hindsight-docs-sync.exe` to the GitHub release. Autark installs it with `bin`, so the asset name is the only one the installer sees.

## License

MIT.
