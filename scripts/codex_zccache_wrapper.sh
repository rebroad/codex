#!/usr/bin/env bash
set -euo pipefail

# Cargo holds file descriptor 9 for the shared target lock. Close it before
# talking to the private daemon so the daemon cannot retain the target lock.
exec 9>&- || true

# Rust compiler metadata requests cannot produce reusable artifacts. Pass them
# directly through and reserve the cache daemon for actual compilations.
rustc_command="${1:-}"
shift || true
for arg in "$@"; do
  case "${arg}" in
    -vV|--version|--print|--print=*)
      exec "${rustc_command}" "$@"
      ;;
  esac
done
set -- "${rustc_command}" "$@"

# Cargo emits -C extra-filename for dependency artifacts and also -o for final
# binaries. Rustc ignores the former combination and warns under -D warnings.
has_output=false
for arg in "$@"; do
  if [[ "${arg}" == "-o" ]]; then
    has_output=true
    break
  fi
done

if [[ "${has_output}" == true ]]; then
  original_args=("$@")
  filtered_args=()
  index=0
  while ((index < ${#original_args[@]})); do
    arg="${original_args[index]}"
    next_arg="${original_args[index+1]-}"
    if [[ "${arg}" == "-C" && "${next_arg}" == extra-filename=* ]]; then
      index=$((index + 2))
      continue
    fi
    if [[ "${arg}" == -Cextra-filename=* ]]; then
      index=$((index + 1))
      continue
    fi
    filtered_args+=("${arg}")
    index=$((index + 1))
  done
  set -- "${filtered_args[@]}"
fi

exec "${CODEX_RUSTC_CACHE_BIN:?CODEX_RUSTC_CACHE_BIN must be set}" "$@"
