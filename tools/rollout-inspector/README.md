# Rollout Inspector

Local tools to inspect Codex rollout `.jsonl` files in two ways:

- Browser renderer for thread-like viewing (`tools/rollout-inspector/server.js`)
- CLI payload analyzer for large/redundant blobs (`tools/rollout-inspector/analyze-rollout.js`)

## 1) Start the web inspector

```bash
node tools/rollout-inspector/server.js --port 8787 --codex-home ~/.codex
```

Open:

- `http://127.0.0.1:8787`

API endpoints:

- `GET /api/files?root=/path/to/.codex` lists recent files under `sessions/`, `archived_sessions/`, and `ephemeral_sessions/`; add `directory=1` to list beneath `root` directly with summaries
- `GET /api/thread?file=/abs/path/rollout.jsonl` returns a simplified thread view
- `GET /api/analyze?file=/abs/path/rollout.jsonl&top=20&largeKb=256` returns large/redundant payload analysis

The rollout list is ordered by modification time from oldest to newest. The
rollout list and conversation view scroll independently.

## 1b) One-shot CLI: open a specific rollout file in browser

```bash
node tools/rollout-inspector/view-rollout.js 019c336c-9ced-7553-a843-15c04790ca4f
```

The positional argument may be a session-id without `.jsonl`. The inspector
searches `~/.codex/sessions`, `~/.codex/archived_sessions`, and
`~/.codex/ephemeral_sessions`; an explicit rollout path remains supported. Pass
a directory to browse all rollouts beneath it, with expandable summaries for
each rollout:

```bash
view-rollout ~/.codex/ephemeral_sessions/2026/10/07
view-rollout .
```

Useful options:

- `--no-open`: print URL only (do not launch browser)
- `--no-analyze`: load thread view only
- `--port <n>`: preferred local port (default: 8787)
- `--codex-home <path>`: root used for "Recent Files"
- `--from <time>`: include records at or after a timestamp
- `--to <time>`: include records at or before a timestamp

Time bounds accept `YYYY-MM-DD`, `YYYY-MM-DDTHH`, `YYYY-MM-DDTHH:MM`, or
`YYYY-MM-DDTHH:MM:SS` (optionally with milliseconds). Omitted fields are zero,
and bounds are interpreted as UTC to match rollout timestamps. For example:

```bash
view-rollout 01a17d0f-7e1c-7de0-a541-d11609f34cca --from 2026-11-01T19:04 --to 2026-11-01T19:30
```

With either bound present, only records in that range are parsed into the thread
view, and automatic payload analysis is skipped.

If the requested port is occupied, `view-rollout` selects the next available
port and prints the selected port to stderr.

## 1c) Print an `apply_patch` call by rollout ordinal

`codex fork` can already fork at a rollout ordinal and open the TUI:

```bash
codex fork 01a10124-0804-7d23-9982-884fcc825955 --after-ordinal 750
```

The fork includes history through ordinal 750. To inspect the patch submitted at
another ordinal, use the standalone read-only helper:

```bash
node tools/rollout-inspector/show-patch.js 01a10124-0804-7d23-9982-884fcc825955 --ordinal 418
```

The target may also be an explicit `.jsonl` or `.jsonl.zst` rollout path. By
default, session IDs are resolved under `~/.codex/sessions`,
`~/.codex/archived_sessions`, and `~/.codex/ephemeral_sessions`; use
`--codex-home <path>` for a different Codex home. The patch is written to
stdout, so it can also be saved or piped to a diff viewer.

If you already have a path from `grep`/`find`, pass it directly (with or without
the `.jsonl` suffix):

```bash
node tools/rollout-inspector/view-rollout.js "$(find ~/.codex/sessions -name 'rollout-*.jsonl' | head -n1)"
```

## 2) Run CLI analysis

```bash
node tools/rollout-inspector/analyze-rollout.js ~/.codex/sessions/2026/03/08/rollout-....jsonl
```

Options:

- `--top <n>`: top list size
- `--large-kb <n>`: threshold used for "huge payload" candidates
- `--json`: emit structured JSON report

## What “redundant” means here

The analyzer reports:

- Exact duplicate large payloads (same SHA-256 hash, repeated lines)
- Near-duplicate large payloads (normalized text fingerprints)
- Repeated tool call signatures with large outputs (`function_call` args + output size)
- Direct prune candidates (very large `function_call_output` lines)

This is designed to identify likely pruning opportunities without mutating the source files.
