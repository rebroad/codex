# Experiment: zccache vs in-process sccache under sandbox conditions

Benchmark two Rust compiler caches under sandbox-realistic conditions: each
build a separate sandboxed command, no network during timed runs, writable
paths limited to the workspace. Do not modify repository source; put scripts,
caches and results in a scratch dir (`.cache-bench/` or `/tmp/cache-bench`)
and commit nothing.

## Tools

- **sccache:** use the `sccache` already on the PATH. It is my modified
  in-process build (no daemon, no socket). Do not fetch, build or substitute
  any other sccache. Record `which sccache`, `sccache --version` and the
  binary timestamp. If it is missing or will not run, stop and report.
- **zccache:** use release 1.15.29 (https://github.com/zackees/zccache).
  Its speed comes from a persistent daemon (filesystem watcher, in-memory
  metadata, Unix-socket IPC, hardlink delivery), which a sandbox may not
  let persist. If obtaining it needs network the sandbox lacks, stop and
  report the exact command as a blocker.

## Setup

- Target: a mid-size Rust crate/workspace in this repo if one exists;
  otherwise create a scratch Cargo workspace with a few crates and common
  dependencies (serde, tokio), and say so in the report. Pre-fetch
  dependencies so timed runs use `cargo build --offline`.
- Every timed run: `CARGO_INCREMENTAL=0`, same profile and RUSTFLAGS,
  `cargo clean` (target only) between runs, cache dirs inside the scratch
  dir (`SCCACHE_DIR`, `ZCCACHE_CACHE_DIR`).
- Note on sockets: in the Codex sandbox, Unix socket binds are refused
  unless `sandbox_workspace_write.network_access = true` (which also grants
  general network access), or the socket path is allowlisted in newer
  versions. Do not enable network access to make a condition pass; if a
  socket bind/connect is refused, record the exact error as a finding.

## Conditions

Rotate the order between repetitions.

- **A. Baseline:** no cache wrapper.
- **B. In-process sccache:** `RUSTC_WRAPPER=sccache`.
- **C. zccache, cold daemon:** `RUSTC_WRAPPER=zccache`; kill the daemon
  before every timed build, as sandbox process-tree teardown would.
- **D. zccache, warm daemon (control):** daemon left running across builds
  in one shell session.
- **E. zccache, private session:** zccache's private daemon session /
  sub-agent recipe: session-scoped daemon with owner-PID lifetime, socket
  and cache inside the workspace, daemon started per build session and
  exiting with it.

## Protocol (per condition)

1. One priming build to populate the cache (untimed).
2. Five clean-rebuild runs: time each; record hit/miss counts
   (`sccache --show-stats`, `zccache status`) before and after.
3. Three touch-one-file runs: change codegen in a leaf crate, rebuild,
   record time and hits; revert between runs.
4. Correctness: hash the artifacts from a clean rebuild and confirm they
   match the baseline's. Any mismatch fails that condition.
5. Record all sandbox friction with exact error text: socket refusals,
   hardlink/reflink failures (and whether `ZCCACHE_MODE=COPY` was needed),
   writes outside the workspace, watcher errors, hangs.

## Report

Write `RESULTS.md` in the scratch dir and summarise:

- Table: condition × scenario (clean rebuild, touch-one-file), median wall
  time and hit rate.
- Cold vs warm daemon delta (C vs D), and whether the private session (E)
  recovers any of it.
- Head-to-head: B vs C vs E under sandbox conditions.
- Sandbox friction encountered, with error text.
- Caveats (page cache not dropped, machine load, etc.).
- Plain conclusion: under sandbox constraints, which cache is fastest, and
  by how much?

Keep the benchmark script(s) in the scratch dir for re-runs. Commit nothing.
