#!/usr/bin/env bash
set -euo pipefail

: "${CODEX_CARGO_HOST_REAL_LINKER:?CODEX_CARGO_HOST_REAL_LINKER is required}"

CODEX_CARGO_REAL_LINKER="${CODEX_CARGO_HOST_REAL_LINKER}" \
  exec "$(dirname -- "$0")/codex_linker_lock.sh" "$@"
