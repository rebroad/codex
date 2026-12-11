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

# Each rustc wrapper receives its own copy of zccache's progress heartbeat.
# Share the last reported in-flight count across the private session so Cargo
# does not print the same count once per concurrent rustc process.
report_compile_progress_on_change() {
  local line="$1" in_flight session_key state_file lock_dir lock_pid previous
  if [[ ! "${line}" =~ ([0-9]+)[[:space:]]+(compiles[[:space:]]+in[[:space:]]+flight|in[[:space:]]+flight)$ ]]; then
    printf '%s\n' "${line}" >&2
    return
  fi
  in_flight="${BASH_REMATCH[1]}"
  session_key="${ZCCACHE_SESSION_ID:-shared}"
  session_key="${session_key//[^[:alnum:]_-]/_}"
  state_file="${ZCCACHE_CACHE_DIR:?ZCCACHE_CACHE_DIR must be set}/.codex-progress-${session_key}.state"
  lock_dir="${state_file}.lock"

  while ! mkdir -- "${lock_dir}" 2>/dev/null; do
    if [[ -r "${lock_dir}/pid" ]]; then
      read -r lock_pid < "${lock_dir}/pid" || lock_pid=""
      if [[ "${lock_pid}" =~ ^[0-9]+$ ]] && ! kill -0 "${lock_pid}" 2>/dev/null; then
        rm -f -- "${lock_dir}/pid"
        rmdir -- "${lock_dir}" 2>/dev/null || true
        continue
      fi
    fi
    sleep 0.01
  done
  printf '%s\n' "$$" > "${lock_dir}/pid"

  previous=""
  [[ -r "${state_file}" ]] && read -r previous < "${state_file}" || true
  if [[ "${previous}" != "${in_flight}" ]]; then
    printf '%s\n' "${in_flight}" > "${state_file}"
    printf '%s\n' "${line}" >&2
  fi
  rm -f -- "${lock_dir}/pid"
  rmdir -- "${lock_dir}" 2>/dev/null || true
}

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

stderr_fd=""
exec {stderr_fd}> >(while IFS= read -r line || [[ -n "${line}" ]]; do
  case "${line}" in
    'zccache[info][Q]: daemon under load:'*) report_compile_progress_on_change "${line}" ;;
    *) printf '%s\n' "${line}" >&2 ;;
  esac
done)
stderr_filter_pid="$!"
if "${CODEX_RUSTC_CACHE_BIN:?CODEX_RUSTC_CACHE_BIN must be set}" "$@" 2>&"${stderr_fd}"; then
  status=0
else
  status=$?
fi
exec {stderr_fd}>&-
wait "${stderr_filter_pid}" || true
exit "${status}"
