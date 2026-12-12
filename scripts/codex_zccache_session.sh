codex_zccache_session_start() {
  [[ -n "${CODEX_RUSTC_CACHE_BIN:-}" ]] || return 0
  [[ -z "${ZCCACHE_SESSION_ID:-}" ]] || return 0
  mkdir -p "${ZCCACHE_CACHE_DIR:?ZCCACHE_CACHE_DIR must be set}" \
    || { echo "Unable to create zccache cache directory: ${ZCCACHE_CACHE_DIR}" >&2; return 1; }

  local daemon_name session_result
  daemon_name="codex-${UID:-$(id -u)}-$$"
  local -a session_args=(
    session-start
    --private-daemon
    --daemon-name "${daemon_name}"
    --owner-pid "$$"
    --cache-dir "${ZCCACHE_CACHE_DIR:?ZCCACHE_CACHE_DIR must be set}"
    --cwd "${PWD}"
    --private-env "KERNAL_API_CRASH_SPOOL_DIR=${KERNAL_API_CRASH_SPOOL_DIR:?KERNAL_API_CRASH_SPOOL_DIR must be set}"
    --stats
  )
  if [[ -n "${ZCCACHE_ENDPOINT:-}" ]]; then
    session_args+=(--endpoint "${ZCCACHE_ENDPOINT}")
  fi

  if [[ -n "${CODEX_RUSTC_OOM_SCORE_ADJ:-}" && -w /proc/self/oom_score_adj ]]; then
    session_result="$(bash -c 'printf "%s\\n" "$1" >/proc/self/oom_score_adj; shift; exec "$@"' \
      codex-zccache-session "${CODEX_RUSTC_OOM_SCORE_ADJ}" \
      "${CODEX_RUSTC_CACHE_BIN}" "${session_args[@]}")" || return $?
  else
    session_result="$("${CODEX_RUSTC_CACHE_BIN}" "${session_args[@]}")" || return $?
  fi

  ZCCACHE_SESSION_ID="$(python3 -c '
import json
import sys

result = sys.stdin.read().strip()
try:
    value = json.loads(result)
except json.JSONDecodeError:
    value = result
if isinstance(value, dict):
    session_id = value.get("session_id")
else:
    session_id = value
if not isinstance(session_id, str) or not session_id:
    raise SystemExit("zccache session-start did not return a session id")
print(session_id)
' <<<"${session_result}")" || return $?
  export ZCCACHE_SESSION_ID
  CODEX_ZCCACHE_SESSION_OWNED=1
  export CODEX_ZCCACHE_SESSION_OWNED
  echo "Started private zccache session ${ZCCACHE_SESSION_ID}." >&2
}

codex_zccache_session_stop() {
  [[ "${CODEX_ZCCACHE_SESSION_OWNED:-0}" == 1 \
    && -n "${CODEX_RUSTC_CACHE_BIN:-}" \
    && -n "${ZCCACHE_SESSION_ID:-}" ]] || return 0

  local -a session_args=(session-end --json)
  if [[ -n "${ZCCACHE_ENDPOINT:-}" ]]; then
    session_args+=(--endpoint "${ZCCACHE_ENDPOINT}")
  fi
  local session_result
  if session_result="$("${CODEX_RUSTC_CACHE_BIN}" "${session_args[@]}" \
    "${ZCCACHE_SESSION_ID}")"; then
    python3 -c '
import json
import sys

try:
    stats = json.load(sys.stdin)
except json.JSONDecodeError:
    raise SystemExit(0)
hits = stats.get("hits")
misses = stats.get("misses")
if hits is not None and misses is not None:
    print(f"zccache session: {hits} hits, {misses} misses.", file=sys.stderr)
' <<<"${session_result}"
  else
    echo "Unable to end private zccache session ${ZCCACHE_SESSION_ID}." >&2
  fi
  local progress_session_key="${ZCCACHE_SESSION_ID//[^[:alnum:]_-]/_}"
  rm -f -- "${ZCCACHE_CACHE_DIR}/.codex-progress-${progress_session_key}.state" \
    "${ZCCACHE_CACHE_DIR}/.codex-progress-${progress_session_key}.state.lock/pid"
  rmdir -- "${ZCCACHE_CACHE_DIR}/.codex-progress-${progress_session_key}.state.lock" \
    2>/dev/null || true
  unset ZCCACHE_SESSION_ID
  unset CODEX_ZCCACHE_SESSION_OWNED
  if [[ "${CODEX_ZCCACHE_ENDPOINT_OWNED:-0}" == 1 && -n "${ZCCACHE_ENDPOINT:-}" ]]; then
    rm -f -- "${ZCCACHE_ENDPOINT}"
    unset CODEX_ZCCACHE_ENDPOINT_OWNED
  fi
}
