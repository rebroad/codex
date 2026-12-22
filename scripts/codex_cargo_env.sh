#!/usr/bin/env bash
set -euo pipefail

usage() {
  cat >&2 <<'EOF'
Usage: codex_cargo_env.sh --source-repo DIR --build-repo DIR
  --mode debug|release --target-mode auto|glibc|musl|armv7|android
  [--purpose NAME]
  [--emit|--print-target]

Relative --build-repo paths are resolved from the current working directory.

Each --emit invocation records the Cargo artifact operation in
BUILD_REPO/build/cargo-artifact-operations.jsonl.  The record's target_dir,
timestamp, and fingerprint can be used to identify artifacts produced by
that operation without relying on target-purpose symlinks.
EOF
}

SOURCE_REPO=''
BUILD_REPO=''
MODE=debug
TARGET_MODE="${CODEX_CARGO_TARGET_MODE:-auto}"
PURPOSE="${CODEX_CARGO_PURPOSE:-default}"
OUTPUT=emit
CARGO_INCREMENTAL="${CARGO_INCREMENTAL:-0}"
export CARGO_INCREMENTAL

while [[ $# -gt 0 ]]; do
  case "$1" in
    --source-repo) SOURCE_REPO="${2:?missing source repository}"; shift 2 ;;
    --build-repo) BUILD_REPO="${2:?missing build repository}"; shift 2 ;;
    --mode) MODE="${2:?missing build mode}"; shift 2 ;;
    --target-mode) TARGET_MODE="${2:?missing target mode}"; shift 2 ;;
    --purpose) PURPOSE="${2:?missing target purpose}"; shift 2 ;;
    --emit) OUTPUT=emit; shift ;;
    --print-target) OUTPUT=target; shift ;;
    -h|--help) usage; exit 0 ;;
    *) echo "unknown argument: $1" >&2; usage; exit 2 ;;
  esac
done

[[ -d "${SOURCE_REPO}/codex-rs" ]] || { echo "source repository not found: ${SOURCE_REPO}" >&2; exit 1; }
SOURCE_REPO_REAL="$(cd -- "${SOURCE_REPO}" && pwd -P)"
BUILD_REPO_INPUT="${BUILD_REPO}"
if [[ "${BUILD_REPO}" != /* ]]; then
  BUILD_REPO="$(cd -- "${BUILD_REPO}" && pwd -P)" || {
    echo "build repository not found: ${BUILD_REPO}" >&2
    exit 1
  }
fi
[[ -d "${BUILD_REPO}/codex-rs" ]] || { echo "build repository not found: ${BUILD_REPO}" >&2; exit 1; }
BUILD_REPO_REAL="$(cd -- "${BUILD_REPO}" && pwd -P)"
if [[ "${SOURCE_REPO_REAL}" == "${BUILD_REPO_REAL}" ]]; then
  [[ -L "${BUILD_REPO_INPUT}" ]] || {
    echo "source and build repositories must be different unless the build path is an explicit symlink" >&2
    exit 1
  }
else
  case "${BUILD_REPO_REAL}/" in
    "${SOURCE_REPO_REAL}/"*)
      echo "build repository must be outside the source checkout: ${BUILD_REPO_REAL}" >&2
      exit 1
      ;;
  esac
fi
SOURCE_REPO="${SOURCE_REPO_REAL}"
BUILD_REPO="${BUILD_REPO_REAL}"
[[ "${MODE}" == debug || "${MODE}" == release ]] || { echo "invalid mode: ${MODE}" >&2; exit 2; }
[[ "${PURPOSE}" =~ ^[[:alnum:]_.-]+$ ]] || { echo "invalid target purpose: ${PURPOSE}" >&2; exit 2; }

source_lock_fingerprint() {
  python3 "${SOURCE_REPO}/scripts/normalize_cargo_lock.py" \
    --manifest "${BUILD_REPO}/codex-rs/Cargo.toml" \
    --source-lock "${SOURCE_REPO}/codex-rs/Cargo.lock" \
    --fingerprint
}

ensure_build_lockfile() {
  local source_fingerprint marker stored_fingerprint build_lock
  marker="${BUILD_REPO}/build/.cargo-source-lock-fingerprint"
  build_lock="${BUILD_REPO}/codex-rs/Cargo.lock"
  source_fingerprint="$(source_lock_fingerprint)"
  stored_fingerprint=''
  [[ -f "${marker}" ]] && read -r stored_fingerprint <"${marker}"
  if [[ -f "${build_lock}" ]] \
    && [[ "${source_fingerprint}" == "${stored_fingerprint}" ]] \
    && python3 "${SOURCE_REPO}/scripts/normalize_cargo_lock.py" \
      --manifest "${BUILD_REPO}/codex-rs/Cargo.toml" \
      --source-lock "${SOURCE_REPO}/codex-rs/Cargo.lock" \
      --build-lock "${build_lock}" \
    && cargo metadata --locked --offline --no-deps \
      --manifest-path "${BUILD_REPO}/codex-rs/Cargo.toml" >/dev/null 2>&1; then
    return
  fi

  mkdir -p "$(dirname "${marker}")"
  if [[ "${SOURCE_REPO}" == "${BUILD_REPO}" ]]; then
    python3 "${SOURCE_REPO}/scripts/normalize_cargo_lock.py" \
      --manifest "${BUILD_REPO}/codex-rs/Cargo.toml" \
      --source-lock "${SOURCE_REPO}/codex-rs/Cargo.lock" \
      --build-lock "${build_lock}"
    echo "Synchronizing workspace package versions in the source Cargo.lock." >&2
  else
    cp "${SOURCE_REPO}/codex-rs/Cargo.lock" "${build_lock}"
    python3 "${SOURCE_REPO}/scripts/normalize_cargo_lock.py" \
      --manifest "${BUILD_REPO}/codex-rs/Cargo.toml" \
      --source-lock "${SOURCE_REPO}/codex-rs/Cargo.lock" \
      --build-lock "${build_lock}"
    echo "Synchronizing workspace package versions in the build-tree Cargo.lock." >&2
  fi
  if ! cargo metadata --locked --offline --no-deps \
    --manifest-path "${BUILD_REPO}/codex-rs/Cargo.toml" >/dev/null 2>&1; then
    echo "The source Cargo.lock is not valid for this workspace." >&2
    return 1
  fi
  printf '%s\n' "${source_fingerprint}" >"${marker}"
}

ensure_build_lockfile

RUSTC_BIN="${RUSTC:-rustc}"
HOST_TARGET="$(${RUSTC_BIN} -vV | sed -n 's/^host: //p')"
if [[ "${TARGET_MODE}" == auto ]]; then
  if [[ "${HOST_TARGET}" == *-linux-gnu* ]]; then
    TARGET_MODE=musl
  else
    TARGET_MODE=native
  fi
elif [[ "${TARGET_MODE}" == glibc ]]; then
  TARGET_MODE=native
fi
# Release jemalloc's unused pages promptly in musl builds. This is embedded
# into the allocator so daemon restarts do not depend on the caller's shell
# environment; an explicit build-time override remains available.
if [[ "${TARGET_MODE}" == musl ]]; then
  export JEMALLOC_SYS_WITH_MALLOC_CONF="${JEMALLOC_SYS_WITH_MALLOC_CONF:-background_thread:true,dirty_decay_ms:1000,muzzy_decay_ms:1000}"
fi
# Keep the native Android dev profile consistent for builds and tests. One
# codegen unit reduces link-time memory pressure; retain full debug info so
# test and development executables remain inspectable with a debugger.
if [[ "${HOST_TARGET}" == aarch64-linux-android ]]; then
  export CODEX_RUSTC_OOM_SCORE_ADJ=800
  export CODEX_ANDROID_RUSTC_MEMORY_GUARD=1
  export CODEX_ANDROID_RUSTC_SWAP_HEADROOM_PERCENT="${CODEX_ANDROID_RUSTC_SWAP_HEADROOM_PERCENT:-50}"
  export CODEX_ANDROID_LMK_PSI_MEDIUM_MS="${CODEX_ANDROID_LMK_PSI_MEDIUM_MS:-70}"
  export CODEX_ANDROID_RUSTC_PSI_SOME_GUARD_MS="${CODEX_ANDROID_RUSTC_PSI_SOME_GUARD_MS:-$((CODEX_ANDROID_LMK_PSI_MEDIUM_MS / 2))}"
  export CODEX_ANDROID_LMK_PSI_CRITICAL_MS="${CODEX_ANDROID_LMK_PSI_CRITICAL_MS:-120}"
  export CODEX_ANDROID_RUSTC_PSI_FULL_GUARD_MS="${CODEX_ANDROID_RUSTC_PSI_FULL_GUARD_MS:-$((CODEX_ANDROID_LMK_PSI_CRITICAL_MS / 2))}"
  # Combine RAM and swap headroom so low free RAM alone does not repeatedly
  # discard large Rust compiles. Keep a small RAM floor for non-swappable pressure.
  export CODEX_ANDROID_RUSTC_MEMAVAILABLE_CRITICAL_PERCENT="${CODEX_ANDROID_RUSTC_MEMAVAILABLE_CRITICAL_PERCENT:-5}"
  export CARGO_PROFILE_DEV_DEBUG="${CARGO_PROFILE_DEV_DEBUG:-full}"
  export CARGO_PROFILE_DEV_CODEGEN_UNITS="${CARGO_PROFILE_DEV_CODEGEN_UNITS:-1}"
  if [[ -z "${TMPDIR:-}" ]]; then
    export TMPDIR="${PREFIX:-/data/data/com.termux/files/usr}/tmp"
    mkdir -p "${TMPDIR}"
    chmod 700 "${TMPDIR}"
  fi
fi
# Use zccache by default for non-incremental builds. It can be disabled
# explicitly for troubleshooting or toolchain-specific incompatibilities.
if [[ "${CODEX_CARGO_ENABLE_ZCCACHE:-1}" == "1" \
  && "${CODEX_CARGO_DISABLE_ZCCACHE:-0}" != "1" \
  && "${CARGO_INCREMENTAL:-0}" != "1" ]]; then
  ZCCACHE_BIN="${CODEX_ZCCACHE_BIN:-$(command -v zccache || true)}"
else
  ZCCACHE_BIN=""
fi
if [[ -n "${ZCCACHE_BIN}" ]]; then
  default_zccache_crash_spool="${HOME}/.cache/zccache-crash-spool"
  if [[ "$(uname -s)" == Linux ]]; then
    default_zccache_crash_spool="${HOME}/.cache/codex/zccache-crash-spool"
    if [[ -n "${PREFIX:-}" ]]; then
      default_zccache_crash_spool="${PREFIX}/tmp/zccache-crash-spool"
    fi
  fi
  export KERNAL_API_CRASH_SPOOL_DIR="${KERNAL_API_CRASH_SPOOL_DIR:-${default_zccache_crash_spool}}"

  zccache_version="$(${ZCCACHE_BIN} --version | sed -n 's/^zccache \([0-9][0-9]*\)\.\([0-9][0-9]*\)\.\([0-9][0-9]*\).*$/\1.\2.\3/p')"
  if [[ ! "${zccache_version}" =~ ^([0-9]+)\.([0-9]+)\.([0-9]+)$ ]] \
    || ((BASH_REMATCH[1] < 1)) \
    || ((BASH_REMATCH[1] == 1 && BASH_REMATCH[2] < 15)) \
    || ((BASH_REMATCH[1] == 1 && BASH_REMATCH[2] == 15 && BASH_REMATCH[3] < 29)); then
    echo "Builds require zccache 1.15.29 or newer for private sessions" >&2
    exit 1
  fi
fi
ZCCACHE_WRAPPER="${BUILD_REPO}/scripts/codex_zccache_wrapper.sh"
case "${TARGET_MODE}" in
  native) TARGET="${HOST_TARGET}"; TARGET_ROOT="${BUILD_REPO}/codex-rs/target" ;;
  musl) TARGET=x86_64-unknown-linux-musl; BASE_TARGET_DIR="${BUILD_REPO}/build/musl-${MODE}" ;;
  armv7) TARGET="${ARMV7_TARGET:-armv7-unknown-linux-musleabihf}"; BASE_TARGET_DIR="${BUILD_REPO}/build/armv7-${MODE}" ;;
  android)
    TARGET=aarch64-linux-android
    if [[ "${HOST_TARGET}" == "${TARGET}" ]]; then
      TARGET_ROOT="${BUILD_REPO}/codex-rs/target"
    else
      BASE_TARGET_DIR="${BUILD_REPO}/build/android-${MODE}"
    fi
    ;;
  *) echo "invalid target mode: ${TARGET_MODE}" >&2; exit 2 ;;
esac
TARGET_ROOT="${TARGET_ROOT:-${BASE_TARGET_DIR}}"
RECIPE_TARGET_MODE="${TARGET_MODE}"
if [[ "${TARGET_MODE}" == android && "${HOST_TARGET}" == "${TARGET}" ]]; then
  RECIPE_TARGET_MODE=native
fi

LOCK_FILE="${BUILD_REPO}/codex-rs/Cargo.lock"
RUSTFLAGS_VALUE="${CARGO_TARGET_AARCH64_LINUX_ANDROID_RUSTFLAGS:-}"
MOLD_BIN="$(command -v mold || true)"
NATIVE_LINUX_MOLD_RUSTFLAGS=''
DENY_WARNINGS_VALUE="${CODEX_DENY_WARNINGS:-1}"

if [[ "${TARGET}" == aarch64-linux-android && "${HOST_TARGET}" == aarch64-linux-android ]]; then
  ANDROID_CLANG="$(command -v aarch64-linux-android-clang || true)"
  [[ -x "${ANDROID_CLANG}" ]] || { echo "Android linker not found" >&2; exit 1; }
  ANDROID_BUILTINS="$(${ANDROID_CLANG} -print-file-name=libclang_rt.builtins-aarch64-android.a)"
  [[ -s "${ANDROID_BUILTINS}" ]] || { echo "Android compiler builtins archive not found" >&2; exit 1; }
  ANDROID_TLS_ALIGNMENT_SOURCE="${SOURCE_REPO}/scripts/android_tls_alignment.S"
  [[ -f "${ANDROID_TLS_ALIGNMENT_SOURCE}" ]] || {
    echo "Android TLS alignment source not found" >&2
    exit 1
  }
  ANDROID_TLS_ALIGNMENT_FINGERPRINT="$({
    sha256sum "${ANDROID_TLS_ALIGNMENT_SOURCE}"
    "${ANDROID_CLANG}" --version
  } | sha256sum | awk '{print $1}')"
  ANDROID_TLS_ALIGNMENT_DIR="${BUILD_REPO}/build/android-tls-alignment"
  ANDROID_TLS_ALIGNMENT_OBJECT="${ANDROID_TLS_ALIGNMENT_DIR}/${ANDROID_TLS_ALIGNMENT_FINGERPRINT}.o"
  if [[ ! -s "${ANDROID_TLS_ALIGNMENT_OBJECT}" ]]; then
    mkdir -p "${ANDROID_TLS_ALIGNMENT_DIR}"
    "${ANDROID_CLANG}" -c "${ANDROID_TLS_ALIGNMENT_SOURCE}" \
      -o "${ANDROID_TLS_ALIGNMENT_OBJECT}.tmp"
    mv "${ANDROID_TLS_ALIGNMENT_OBJECT}.tmp" "${ANDROID_TLS_ALIGNMENT_OBJECT}"
  fi
  # V8 references __clear_cache. Force extraction of that object from the
  # builtins archive, but leave the rest of the archive selective because Rust
  # supplies overlapping compiler-builtins symbols.
  RUSTFLAGS_VALUE="-Clink-arg=-Wl,-u,__clear_cache"
  RUSTFLAGS_VALUE+=" -Clink-arg=${ANDROID_BUILTINS}"
  RUSTFLAGS_VALUE+=" -Clink-arg=${ANDROID_TLS_ALIGNMENT_OBJECT}"
  RUSTFLAGS_VALUE+=" -Clink-arg=-Wl,-u,codex_android_tls_alignment"
fi

if [[ "${TARGET}" == aarch64-linux-android && "${HOST_TARGET}" == aarch64-linux-android ]]; then
  MOLD_AVAILABLE=false
  if [[ -n "${MOLD_BIN}" ]]; then
    mold_probe_dir="${TMPDIR:-${RUNNER_TEMP:-/var/tmp}}/codex-mold-probe"
    mkdir -p "${mold_probe_dir}"
    mold_probe_src="${mold_probe_dir}/probe.c"
    mold_probe_bin="${mold_probe_dir}/probe"
    printf '%s\n' 'int main(void) { return 0; }' >"${mold_probe_src}"
    if "${ANDROID_CLANG}" -fuse-ld=mold "${mold_probe_src}" -o "${mold_probe_bin}" >/dev/null 2>&1; then
      RUSTFLAGS_VALUE+=" -Clink-arg=-fuse-ld=mold"
      MOLD_AVAILABLE=true
    fi
    rm -f "${mold_probe_src}" "${mold_probe_bin}"
  fi
  if [[ "${MOLD_AVAILABLE}" != true ]]; then
    lld_bin="$(command -v ld.lld || true)"
    [[ -n "${lld_bin}" ]] || { echo "Neither Mold nor LLD is available for Android linking" >&2; exit 1; }
    mold_probe_dir="${TMPDIR:-${RUNNER_TEMP:-/var/tmp}}/codex-lld-probe"
    mkdir -p "${mold_probe_dir}"
    mold_probe_src="${mold_probe_dir}/probe.c"
    mold_probe_bin="${mold_probe_dir}/probe"
    printf '%s\n' 'int main(void) { return 0; }' >"${mold_probe_src}"
    if ! "${ANDROID_CLANG}" -fuse-ld=lld "${mold_probe_src}" -o "${mold_probe_bin}" >/dev/null 2>&1; then
      rm -f "${mold_probe_src}" "${mold_probe_bin}"
      echo "Neither Mold nor LLD can link the native Android target" >&2
      exit 1
    fi
    rm -f "${mold_probe_src}" "${mold_probe_bin}"
    RUSTFLAGS_VALUE+=" -Clink-arg=-fuse-ld=lld"
  fi
elif [[ "${TARGET}" == aarch64-linux-android ]]; then
  # Cross-builds also need the compiler-builtins archive for V8's
  # __clear_cache reference; preserve the target-specific flags emitted by
  # build_android and make the archive extraction independent of link order.
  RUSTFLAGS_VALUE="-Clink-arg=-Wl,-u,__clear_cache ${RUSTFLAGS_VALUE}"
fi

if [[ "${TARGET}" == "${HOST_TARGET}" && "${TARGET}" == *-linux-* \
  && "${TARGET}" != aarch64-linux-android && -n "${MOLD_BIN}" ]]; then
  mold_result_cached=false
  mold_result_cache="${BUILD_REPO}/build/.native-mold-result-${CODEX_BUILD_PID:-standalone}"
  if [[ -n "${CODEX_BUILD_PID:-}" && -f "${mold_result_cache}" ]]; then
    IFS= read -r mold_result <"${mold_result_cache}"
    mold_result_cached=true
  else
    mold_probe_dir="$(mktemp -d "${TMPDIR:-${RUNNER_TEMP:-/var/tmp}}/codex-native-mold-probe.XXXXXX")"
    mold_probe_src="${mold_probe_dir}/probe.c"
    mold_probe_bin="${mold_probe_dir}/probe"
    printf '%s\n' 'int main(void) { return 0; }' >"${mold_probe_src}"
    if cc -fuse-ld=mold "${mold_probe_src}" -o "${mold_probe_bin}" >/dev/null 2>&1; then
      mold_result=available
    else
      mold_result=unavailable
    fi
    rm -f "${mold_probe_src}" "${mold_probe_bin}"
    rmdir "${mold_probe_dir}"
    if [[ -n "${CODEX_BUILD_PID:-}" ]]; then
      printf '%s\n' "${mold_result}" >"${mold_result_cache}"
    fi
  fi
  if [[ "${mold_result}" == available ]]; then
    NATIVE_LINUX_MOLD_RUSTFLAGS=' -Clink-arg=-fuse-ld=mold'
    RUSTFLAGS_VALUE+="${NATIVE_LINUX_MOLD_RUSTFLAGS}"
    if [[ "${FINGERPRINT_RUSTFLAGS_VALUE+x}" == x ]]; then
      FINGERPRINT_RUSTFLAGS_VALUE+="${NATIVE_LINUX_MOLD_RUSTFLAGS}"
    fi
    [[ "${mold_result_cached}" == true ]] || echo "Using Mold for native Linux linking." >&2
  else
    [[ "${mold_result_cached}" == true ]] \
      || echo "Mold is installed but the native C linker driver cannot use it; retaining the configured linker." >&2
  fi
fi

if [[ "${DENY_WARNINGS_VALUE}" == 1 ]]; then
  RUSTFLAGS_VALUE+=" -D warnings"
fi

record_artifact_operation() {
  local ledger lock_file timestamp source_revision source_state_fingerprint
  local rustc_fingerprint operation fingerprint
  ledger="${BUILD_REPO}/build/cargo-artifact-operations.jsonl"
  lock_file="${ledger}.lock"
  timestamp="$(date -u +%Y-%m-%dT%H:%M:%SZ)"
  source_revision="$(git -C "${SOURCE_REPO}" rev-parse HEAD 2>/dev/null || printf '%s' unknown)"
  source_state_fingerprint="$({
    git -C "${SOURCE_REPO}" diff --no-ext-diff --binary HEAD
    git -C "${SOURCE_REPO}" status --porcelain=v1 --untracked-files=all
  } | sha256sum | awk '{print $1}')"
  rustc_fingerprint="$("${RUSTC_BIN}" -vV | sha256sum | awk '{print $1}')"
  operation="${CODEX_CARGO_OPERATION:-${PURPOSE}}"
  fingerprint="$({
    printf '%s\0' \
      "${source_revision}" "${MODE}" "${TARGET_MODE}" "${RECIPE_TARGET_MODE}" \
      "${PURPOSE}" "${operation}" "${TARGET}" "${TARGET_DIR}" \
      "${RUSTFLAGS_VALUE}" "${rustc_fingerprint}" "${source_state_fingerprint}" \
      "${OPENSSL_VERSION}" "${RUSTY_V8_VERSION}"
  } | sha256sum | awk '{print $1}')"

  export CODEX_ARTIFACT_TIMESTAMP="${timestamp}"
  export CODEX_ARTIFACT_OPERATION="${operation}"
  export CODEX_ARTIFACT_PURPOSE="${PURPOSE}"
  export CODEX_ARTIFACT_MODE="${MODE}"
  export CODEX_ARTIFACT_TARGET_MODE="${TARGET_MODE}"
  export CODEX_ARTIFACT_TARGET="${TARGET}"
  export CODEX_ARTIFACT_TARGET_DIR="${TARGET_DIR}"
  export CODEX_ARTIFACT_SOURCE_REVISION="${source_revision}"
  export CODEX_ARTIFACT_SOURCE_STATE_FINGERPRINT="${source_state_fingerprint}"
  export CODEX_ARTIFACT_FINGERPRINT="${fingerprint}"

  mkdir -p "$(dirname "${ledger}")"
  python3 - "${ledger}" "${lock_file}" <<'PY'
import fcntl
import json
import os
import pathlib
import shutil
import subprocess
import sys
import time

ledger, lock_path = sys.argv[1:]
record = {
    "timestamp": os.environ["CODEX_ARTIFACT_TIMESTAMP"],
    "operation": os.environ["CODEX_ARTIFACT_OPERATION"],
    "purpose": os.environ["CODEX_ARTIFACT_PURPOSE"],
    "mode": os.environ["CODEX_ARTIFACT_MODE"],
    "target_mode": os.environ["CODEX_ARTIFACT_TARGET_MODE"],
    "target": os.environ["CODEX_ARTIFACT_TARGET"],
    "target_dir": os.environ["CODEX_ARTIFACT_TARGET_DIR"],
    "source_revision": os.environ["CODEX_ARTIFACT_SOURCE_REVISION"],
    "source_state_fingerprint": os.environ["CODEX_ARTIFACT_SOURCE_STATE_FINGERPRINT"],
    "fingerprint": os.environ["CODEX_ARTIFACT_FINGERPRINT"],
}
with open(lock_path, "a", encoding="utf-8") as lock:
    try:
        fcntl.flock(lock, fcntl.LOCK_EX | fcntl.LOCK_NB)
    except BlockingIOError:
        print(f"Waiting for artifact operation ledger lock: {lock_path}", file=sys.stderr)
        registry = pathlib.Path(os.path.dirname(lock_path)) / "codex-build-processes"
        for record_path in sorted(registry.glob("*")):
            try:
                fields = dict(
                    line.split("=", 1)
                    for line in record_path.read_text(encoding="utf-8").splitlines()
                    if "=" in line
                )
                pid = int(fields["pid"])
                os.kill(pid, 0)
            except (FileNotFoundError, KeyError, OSError, ValueError):
                continue
            print(
                f"  pid={pid} started={fields.get('started', 'unknown')} "
                f"command={fields.get('command', 'unknown')}",
                file=sys.stderr,
            )
        holder_pids = []
        if shutil.which("fuser"):
            holder_pids = subprocess.run(
                ["fuser", lock_path], capture_output=True, text=True, check=False
            ).stdout.split()
        if holder_pids:
            subprocess.run(
                ["ps", "-ww", "-o", "pid,ppid,etime,args", "-p", ",".join(holder_pids)],
                stdout=sys.stderr,
                check=False,
            )
        else:
            print("No current ledger lock holder was reported.", file=sys.stderr)
        while True:
            try:
                fcntl.flock(lock, fcntl.LOCK_EX | fcntl.LOCK_NB)
                break
            except BlockingIOError:
                time.sleep(1)
    with open(ledger, "a", encoding="utf-8") as output:
        output.write(json.dumps(record, sort_keys=True) + "\n")
        output.flush()
PY
}

OPENSSL_VERSION="$(bash "${SOURCE_REPO}/scripts/openssl_artifacts.sh" version "${LOCK_FILE}")"
OPENSSL_DIR_VALUE=''
if OPENSSL_ENV="$(bash "${SOURCE_REPO}/scripts/openssl_artifacts.sh" env "${BUILD_REPO}" "${TARGET}" "${OPENSSL_VERSION}" 2>/dev/null)"; then
  eval "${OPENSSL_ENV}"
  OPENSSL_DIR_VALUE="${OPENSSL_DIR}"
fi

RUSTY_V8_VERSION="$(python3 "${SOURCE_REPO}/scripts/rusty_v8_version.py" "${LOCK_FILE}")"
RUSTY_V8_DIR="${BUILD_REPO}/build/rusty-v8-artifacts/${RUSTY_V8_VERSION}/${TARGET}"
RUSTY_V8_ARCHIVE=''
RUSTY_V8_SRC_BINDING_PATH=''
if RUSTY_V8_ENV="$(bash "${SOURCE_REPO}/scripts/resolve_rusty_v8_artifacts.sh" \
  --target="${TARGET}" --output-dir="${RUSTY_V8_DIR}" \
  --cargo-build-dir="${TARGET_ROOT}" 2>/dev/null)"; then
  eval "${RUSTY_V8_ENV}"
elif [[ "${TARGET_MODE}" == native ]]; then
  echo "Rusty V8 artifacts are unavailable for the native target" >&2
  exit 1
fi

TARGET_DIR="${TARGET_ROOT}"
# The explicit override below intentionally permits concurrent writes to the
# shared target directory. The build script still records the process in its
# registry so later invocations can show all active and waiting builds.
# Keep the shared Cargo lock outside the target directory so `cargo clean`
# cannot unlink it, and inside the ignored build directory so source-to-build
# synchronization cannot unlink it while another process still holds it.
TARGET_LOCK_FILE="${BUILD_REPO}/build/codex-cargo.lock"
mkdir -p "$(dirname "${TARGET_LOCK_FILE}")"

mkdir -p "${TARGET_DIR}"

if [[ -n "${ZCCACHE_BIN}" ]]; then
  default_zccache_dir="${HOME}/.cache/zccache"
  if [[ "$(uname -s)" == Linux ]]; then
    default_zccache_dir="/var/tmp/zccache"
    if [[ -n "${PREFIX:-}" ]]; then
      default_zccache_dir="${PREFIX}/tmp/zccache"
    fi
  fi
  export ZCCACHE_CACHE_DIR="${ZCCACHE_CACHE_DIR:-${default_zccache_dir}}"
  if [[ -n "${ZCCACHE_CACHE_SIZE_PERCENT:-}" ]]; then
    if [[ -n "${ZCCACHE_CACHE_SIZE_BYTES:-}" ]]; then
      echo "Set only one of ZCCACHE_CACHE_SIZE_BYTES or ZCCACHE_CACHE_SIZE_PERCENT" >&2
      exit 1
    fi
    [[ "${ZCCACHE_CACHE_SIZE_PERCENT}" =~ ^[0-9]+$ ]] \
      && ((ZCCACHE_CACHE_SIZE_PERCENT >= 1 && ZCCACHE_CACHE_SIZE_PERCENT <= 100)) || {
        echo "ZCCACHE_CACHE_SIZE_PERCENT must be from 1 through 100" >&2
        exit 1
      }
    unset ZCCACHE_CACHE_SIZE_BYTES
  else
    export ZCCACHE_CACHE_SIZE_BYTES="${ZCCACHE_CACHE_SIZE_BYTES:-53687091200}"
    [[ "${ZCCACHE_CACHE_SIZE_BYTES}" =~ ^[0-9]+$ ]] \
      && ((ZCCACHE_CACHE_SIZE_BYTES > 0)) || {
        echo "ZCCACHE_CACHE_SIZE_BYTES must be a positive integer" >&2
        exit 1
      }
    unset ZCCACHE_CACHE_SIZE_PERCENT
  fi
  if [[ "$(uname -s)" == Linux ]]; then
    if [[ -n "${CODEX_ZCCACHE_ENDPOINT:-}" ]]; then
      ZCCACHE_ENDPOINT="${CODEX_ZCCACHE_ENDPOINT}"
      CODEX_ZCCACHE_ENDPOINT_OWNED=0
    elif [[ "${CODEX_ZCCACHE_ENDPOINT_OWNED:-0}" == 1 && -n "${ZCCACHE_ENDPOINT:-}" ]]; then
      CODEX_ZCCACHE_ENDPOINT_OWNED=1
    else
      # Do not inherit ZCCACHE_ENDPOINT from the caller: it may refer to a
      # dead daemon or another build's cache. CODEX_ZCCACHE_ENDPOINT is the
      # explicit override; otherwise keep the endpoint paired with this cache.
      ZCCACHE_ENDPOINT="${ZCCACHE_CACHE_DIR%/}/daemon.sock"
      CODEX_ZCCACHE_ENDPOINT_OWNED=0
    fi
    export ZCCACHE_ENDPOINT CODEX_ZCCACHE_ENDPOINT_OWNED
    if ((${#ZCCACHE_ENDPOINT} >= 104)); then
      echo "zccache socket path is too long (${#ZCCACHE_ENDPOINT} bytes): ${ZCCACHE_ENDPOINT}; set CODEX_ZCCACHE_ENDPOINT to a shorter writable path" >&2
      exit 1
    fi
  fi
  if ! env ZCCACHE_CACHE_DIR="${ZCCACHE_CACHE_DIR}" \
    KERNAL_API_CRASH_SPOOL_DIR="${KERNAL_API_CRASH_SPOOL_DIR}" \
    "${ZCCACHE_BIN}" --version >/dev/null 2>&1; then
    echo "Unable to run zccache; refusing to run without the configured cache" >&2
    exit 1
  fi
fi

if [[ "${OUTPUT}" == target ]]; then
  printf '%s\n' "${TARGET_DIR}"
  exit 0
fi

if [[ "${SOURCE_REPO_REAL}" == "${BUILD_REPO_REAL}" ]]; then
  printf 'export CODEX_CARGO_SOURCE_LOCK=%q CODEX_CARGO_LOCK_MANIFEST=%q CODEX_CARGO_LOCK_NORMALIZER=%q\n' \
    "${SOURCE_REPO}/codex-rs/Cargo.lock" \
    "${SOURCE_REPO}/codex-rs/Cargo.toml" \
    "${SOURCE_REPO}/scripts/normalize_cargo_lock.py"
else
  printf '%s\n' 'unset CODEX_CARGO_SOURCE_LOCK CODEX_CARGO_LOCK_MANIFEST CODEX_CARGO_LOCK_NORMALIZER'
fi

record_artifact_operation

printf '%s\n' 'unset CC CXX AR RANLIB CFLAGS CXXFLAGS TARGET_CC TARGET_CXX TARGET_AR TARGET_RANLIB PKG_CONFIG_ALLOW_CROSS PKG_CONFIG_ALL_STATIC PKG_CONFIG_PATH PKG_CONFIG_LIBDIR PKG_CONFIG_SYSROOT_DIR CMAKE_C_COMPILER CMAKE_CXX_COMPILER CMAKE_ARGS'
printf 'export RUSTUP_DISABLE_SELF_UPDATE=1 CARGO_TARGET_DIR=%q CODEX_BUILD_TIMESTAMP=0000000000-000000000000\n' "${TARGET_DIR}"
if [[ "${TARGET_MODE}" == musl ]]; then
  printf 'export JEMALLOC_SYS_WITH_MALLOC_CONF=%q\n' "${JEMALLOC_SYS_WITH_MALLOC_CONF}"
fi
printf 'export CARGO_INCREMENTAL=%q\n' "${CARGO_INCREMENTAL}"
if [[ "${HOST_TARGET}" == aarch64-linux-android ]]; then
  printf 'export CARGO_PROFILE_DEV_DEBUG=%q CARGO_PROFILE_DEV_CODEGEN_UNITS=%q\n' \
    "${CARGO_PROFILE_DEV_DEBUG}" "${CARGO_PROFILE_DEV_CODEGEN_UNITS}"
fi
if ! command -v rustup >/dev/null 2>&1; then
  rustc_path="$(command -v "${RUSTC_BIN}")"
  standalone_toolchain_bin="$(dirname "${rustc_path}")"
  standalone_clippy="${standalone_toolchain_bin}/cargo-clippy"
  if [[ ! -x "${standalone_clippy}" ]]; then
    echo "rustup is unavailable and matching cargo-clippy was not found beside ${rustc_path}" >&2
    exit 1
  fi
  printf 'export RUSTC=%q CODEX_CARGO_CLIPPY=%q\n' "${rustc_path}" "${standalone_clippy}"
else
  printf 'export CODEX_CARGO_CLIPPY=\n'
fi
if [[ "${CODEX_ALLOW_CONCURRENT_BUILD:-false}" == true ]]; then
  printf 'echo %q >&2\n' "Concurrent build override enabled; sharing Cargo target directory ${TARGET_DIR}."
elif command -v flock >/dev/null 2>&1; then
  printf 'TARGET_LOCK_FILE=%q\n' "${TARGET_LOCK_FILE}"
  printf 'exec 9>>%q\n' "${TARGET_LOCK_FILE}"
  printf '%s\n' 'if ! flock -n 9; then'
  printf '  if [[ "${CODEX_CARGO_HELD_TARGET_LOCK_FILE:-}" == "${TARGET_LOCK_FILE}" ]] && [[ -n "${CODEX_CARGO_HELD_TARGET_LOCK_PID:-}" ]] && kill -0 "${CODEX_CARGO_HELD_TARGET_LOCK_PID}" 2>/dev/null; then\n'
  printf '    echo %q "${CODEX_CARGO_HELD_TARGET_LOCK_PID}" >&2\n' 'Refusing nested Cargo operation: this shell inherited the target lock held by PID'
  printf '    exit 75\n'
  printf '  fi\n'
  printf '  echo %q >&2\n' "Waiting for Cargo target lock: ${TARGET_LOCK_FILE}"
  printf '  echo %q >&2\n' 'Cargo build processes currently registered:'
  printf '  registry=%q\n' "${BUILD_REPO}/build/codex-build-processes"
  printf '  if [[ -d "${registry}" ]]; then\n'
  printf '    for record in "${registry}"/*; do\n'
  printf '      [[ -f "${record}" ]] || continue\n'
  printf '      pid="$(sed -n '\''s/^pid=//p'\'' "${record}")"\n'
  printf '      if [[ -n "${pid}" ]] && kill -0 "${pid}" 2>/dev/null; then\n'
  printf '        command="$(sed -n '\''s/^command=//p'\'' "${record}")"\n'
  printf '        started="$(sed -n '\''s/^started=//p'\'' "${record}")"\n'
  printf '        printf '\''  pid=%%s started=%%s command=%%s\\n'\'' "${pid}" "${started}" "${command}" >&2\n'
  printf '      else\n'
  printf '        rm -f "${record}"\n'
  printf '      fi\n'
  printf '    done\n'
  printf '  fi\n'
  printf '  holder_pids="$(fuser "${TARGET_LOCK_FILE}" 2>/dev/null | awk -v self_pid="$$" '\''{ for (i = 1; i <= NF; i++) if ($i ~ /^[0-9]+$/ && $i != self_pid) { if (n++) printf ","; printf "%%s", $i } }'\'' || true)"\n'
  printf '  if [[ -n "${holder_pids}" ]]; then\n'
  printf '    top_level_holder_pids=()\n'
  printf '    for holder_pid in ${holder_pids//,/ }; do\n'
  printf '      holder_parent="$(ps -p "${holder_pid}" -o ppid= 2>/dev/null | tr -d '\''[:space:]'\'')"\n'
  printf '      is_descendant=false\n'
  printf '      is_self_descendant=false\n'
  printf '      while [[ -n "${holder_parent}" && "${holder_parent}" != 1 ]]; do\n'
  printf '        if [[ "${holder_parent}" == "$$" ]]; then is_self_descendant=true; break; fi\n'
  printf '        case " ${holder_pids//,/ } " in\n'
  printf '          *" ${holder_parent} "*) is_descendant=true; break ;;\n'
  printf '        esac\n'
  printf '        next_parent="$(ps -p "${holder_parent}" -o ppid= 2>/dev/null | tr -d '\''[:space:]'\'')"\n'
  printf '        [[ -n "${next_parent}" && "${next_parent}" != "${holder_parent}" ]] || break\n'
  printf '        holder_parent="${next_parent}"\n'
  printf '      done\n'
  printf '      [[ "${is_self_descendant}" == true || "${is_descendant}" == true ]] || top_level_holder_pids+=("${holder_pid}")\n'
  printf '    done\n'
  printf '    echo %q >&2\n' 'Top-level processes with the lock file open (inherited descriptors may not own the flock):'
  printf '    if ((${#top_level_holder_pids[@]} > 0)); then\n'
  printf '      ps --cols 120 -o pid,ppid,tty,etime,args -p "$(IFS=,; echo "${top_level_holder_pids[*]}")" >&2 || true\n'
  printf '    fi\n'
  printf '    if [[ "${CODEX_CLEAN_STALE_BUILD_LOCKS:-true}" == true ]]; then\n'
  printf '      stale_pids=()\n'
  printf '      for holder_pid in ${holder_pids//,/ }; do\n'
  printf '        holder_ppid="$(ps -p "${holder_pid}" -o ppid= 2>/dev/null | tr -d '\''[:space:]'\'')"\n'
  printf '        holder_comm="$(ps -p "${holder_pid}" -o comm= 2>/dev/null | tr -d '\''[:space:]'\'')"\n'
  printf '        holder_args="$(ps -ww -p "${holder_pid}" -o args= 2>/dev/null || true)"\n'
  printf '        holder_cwd="$(readlink "/proc/${holder_pid}/cwd" 2>/dev/null || true)"\n'
  printf '        if [[ "${holder_ppid}" == 1 \\\n'
  printf '          && ( "${holder_comm}" == git || "${holder_comm}" == git-* ) ]]; then\n'
  printf '          stale_pids+=("${holder_pid}")\n'
  printf '        elif [[ "${holder_ppid}" == 1 && "${holder_args}" == *bwrap* \\\n'
  printf '          && "${holder_args}" == *--die-with-parent* \\\n'
  printf '          && "${holder_args}" == *--codex-run-as-fs-helper* ]]; then\n'
  printf '          stale_pids+=("${holder_pid}")\n'
  printf '        elif [[ "${holder_ppid}" == 1 && "${holder_args}" == *exec-out* \\\n'
  printf '          && "${holder_args}" == *"/proc/pressure/memory"* ]]; then\n'
  printf '          stale_pids+=("${holder_pid}")\n'
  printf '        elif [[ "${holder_ppid}" == 1 && "${holder_args}" == *exec-server* \\\n'
  printf '          && "${holder_cwd}" == *" (deleted)" ]]; then\n'
  printf '          stale_pids+=("${holder_pid}")\n'
  printf '        fi\n'
  printf '      done\n'
  printf '      if ((${#stale_pids[@]} > 0)); then\n'
  printf '        echo %q >&2\n' 'Cleaning orphaned Git, Codex sandbox, deleted-worktree exec-server, or Android PSI monitor lock holder(s):'
  printf '        for stale_pid in "${stale_pids[@]}"; do\n'
  printf '          ps --cols 120 -o pid,ppid,etime,args -p "${stale_pid}" >&2 || true\n'
  printf '          kill -TERM "${stale_pid}" 2>/dev/null || true\n'
  printf '          for cleanup_attempt in {1..10}; do\n'
  printf '            kill -0 "${stale_pid}" 2>/dev/null || break\n'
  printf '            sleep 0.2\n'
  printf '          done\n'
  printf '          if kill -0 "${stale_pid}" 2>/dev/null; then\n'
  printf '            echo %q >&2\n' 'TERM did not release the orphaned holder; sending KILL.'
  printf '            kill -KILL "${stale_pid}" 2>/dev/null || true\n'
  printf '          fi\n'
  printf '          for cleanup_attempt in {1..10}; do\n'
  printf '            kill -0 "${stale_pid}" 2>/dev/null || break\n'
  printf '            sleep 0.2\n'
  printf '          done\n'
  printf '        done\n'
  printf '      fi\n'
  printf '    fi\n'
  printf '  else\n'
  printf '    echo %q >&2\n' 'No current lock holder was reported; the lock may be transitioning or held by a process outside the current PID namespace.'
  printf '  fi\n'
  printf '  echo %q >&2\n' 'Waiting for the lock to be released...'
  printf 'fi\nflock -x 9\n'
  printf 'export CODEX_CARGO_HELD_TARGET_LOCK_FILE=%q\n' "${TARGET_LOCK_FILE}"
  printf '%s\n' 'export CODEX_CARGO_HELD_TARGET_LOCK_PID=$$'
else
  echo "warning: flock unavailable; Cargo target writes will not be serialized" >&2
fi
if [[ "${HOST_TARGET}" == aarch64-linux-android ]]; then
  if [[ -n "${ZCCACHE_BIN}" ]]; then
    printf 'export RUSTC_WRAPPER=%q CODEX_RUSTC_CACHE_WRAPPER=%q CODEX_RUSTC_CACHE_BIN=%q CODEX_RUSTC_OOM_SCORE_ADJ=800 ZCCACHE_CACHE_DIR=%q KERNAL_API_CRASH_SPOOL_DIR=%q\n' \
      "${BUILD_REPO}/scripts/codex_rustc_oom_wrapper.sh" "${ZCCACHE_WRAPPER}" "${ZCCACHE_BIN}" "${ZCCACHE_CACHE_DIR}" "${KERNAL_API_CRASH_SPOOL_DIR}"
    if [[ -n "${ZCCACHE_CACHE_SIZE_PERCENT:-}" ]]; then
      printf 'export ZCCACHE_CACHE_SIZE_PERCENT=%q; unset ZCCACHE_CACHE_SIZE_BYTES\n' "${ZCCACHE_CACHE_SIZE_PERCENT}"
    else
      printf 'export ZCCACHE_CACHE_SIZE_BYTES=%q; unset ZCCACHE_CACHE_SIZE_PERCENT\n' "${ZCCACHE_CACHE_SIZE_BYTES}"
    fi
    if [[ -n "${ZCCACHE_ENDPOINT:-}" ]]; then
      printf 'export ZCCACHE_ENDPOINT=%q\n' "${ZCCACHE_ENDPOINT}"
      printf 'export CODEX_ZCCACHE_ENDPOINT_OWNED=%q\n' "${CODEX_ZCCACHE_ENDPOINT_OWNED:-0}"
    fi
  else
    printf 'export RUSTC_WRAPPER=%q CODEX_RUSTC_CACHE_WRAPPER= CODEX_RUSTC_CACHE_BIN= CODEX_RUSTC_OOM_SCORE_ADJ=800\n' \
      "${BUILD_REPO}/scripts/codex_rustc_oom_wrapper.sh"
  fi
  printf 'export CODEX_ANDROID_RUSTC_MEMORY_GUARD=1 CODEX_ANDROID_RUSTC_SWAP_HEADROOM_PERCENT=%q CODEX_ANDROID_LMK_PSI_MEDIUM_MS=%q CODEX_ANDROID_RUSTC_PSI_SOME_GUARD_MS=%q CODEX_ANDROID_LMK_PSI_CRITICAL_MS=%q CODEX_ANDROID_RUSTC_PSI_FULL_GUARD_MS=%q CODEX_ANDROID_RUSTC_MEMAVAILABLE_CRITICAL_PERCENT=%q\n' \
    "${CODEX_ANDROID_RUSTC_SWAP_HEADROOM_PERCENT}" \
    "${CODEX_ANDROID_LMK_PSI_MEDIUM_MS}" \
    "${CODEX_ANDROID_RUSTC_PSI_SOME_GUARD_MS}" \
    "${CODEX_ANDROID_LMK_PSI_CRITICAL_MS}" \
    "${CODEX_ANDROID_RUSTC_PSI_FULL_GUARD_MS}" \
    "${CODEX_ANDROID_RUSTC_MEMAVAILABLE_CRITICAL_PERCENT}"
elif [[ -n "${ZCCACHE_BIN}" ]]; then
  printf 'export RUSTC_WRAPPER=%q CODEX_RUSTC_CACHE_BIN=%q ZCCACHE_CACHE_DIR=%q KERNAL_API_CRASH_SPOOL_DIR=%q\n' \
    "${ZCCACHE_WRAPPER}" "${ZCCACHE_BIN}" "${ZCCACHE_CACHE_DIR}" "${KERNAL_API_CRASH_SPOOL_DIR}"
  if [[ -n "${ZCCACHE_CACHE_SIZE_PERCENT:-}" ]]; then
    printf 'export ZCCACHE_CACHE_SIZE_PERCENT=%q; unset ZCCACHE_CACHE_SIZE_BYTES\n' "${ZCCACHE_CACHE_SIZE_PERCENT}"
  else
    printf 'export ZCCACHE_CACHE_SIZE_BYTES=%q; unset ZCCACHE_CACHE_SIZE_PERCENT\n' "${ZCCACHE_CACHE_SIZE_BYTES}"
  fi
  if [[ -n "${ZCCACHE_ENDPOINT:-}" ]]; then
    printf 'export ZCCACHE_ENDPOINT=%q\n' "${ZCCACHE_ENDPOINT}"
    printf 'export CODEX_ZCCACHE_ENDPOINT_OWNED=%q\n' "${CODEX_ZCCACHE_ENDPOINT_OWNED:-0}"
  fi
else
  printf 'export RUSTC_WRAPPER= CODEX_RUSTC_CACHE_BIN=\n'
fi
if [[ -n "${TMPDIR:-}" && "${HOST_TARGET}" == aarch64-linux-android ]]; then
  printf 'export TMPDIR=%q\n' "${TMPDIR}"
fi
[[ -n "${CARGO_BUILD_JOBS:-}" ]] && printf 'export CARGO_BUILD_JOBS=%q\n' "${CARGO_BUILD_JOBS}"
if [[ -n "${OPENSSL_DIR_VALUE}" ]]; then
  printf 'export OPENSSL_DIR=%q OPENSSL_NO_VENDOR=1 OPENSSL_STATIC=1\n' "${OPENSSL_DIR_VALUE}"
fi
if [[ -n "${RUSTY_V8_ARCHIVE}" ]]; then
  printf 'export RUSTY_V8_ARCHIVE=%q RUSTY_V8_SRC_BINDING_PATH=%q\n' "${RUSTY_V8_ARCHIVE}" "${RUSTY_V8_SRC_BINDING_PATH}"
fi
if [[ "${TARGET}" == aarch64-linux-android && "${HOST_TARGET}" == aarch64-linux-android ]]; then
  printf 'export CARGO_BUILD_JOBS=${CARGO_BUILD_JOBS:-${CODEX_CARGO_BUILD_JOBS:-1}} CARGO_TARGET_AARCH64_LINUX_ANDROID_LINKER=%q CC_aarch64_linux_android=%q CXX_aarch64_linux_android=%q AR_aarch64_linux_android=llvm-ar RANLIB_aarch64_linux_android=llvm-ranlib CARGO_TARGET_AARCH64_LINUX_ANDROID_RUSTFLAGS=%q PROTOC=%q\n' \
    "${ANDROID_CLANG}" "${ANDROID_CLANG}" "${ANDROID_CLANG}++" "${RUSTFLAGS_VALUE}" "$(command -v protoc)"
elif [[ "${TARGET}" == aarch64-linux-android ]]; then
  printf 'export CARGO_TARGET_AARCH64_LINUX_ANDROID_RUSTFLAGS=%q\n' "${RUSTFLAGS_VALUE}"
elif [[ "${TARGET}" == "${HOST_TARGET}" && "${TARGET}" == *-linux-* ]]; then
  rustflags_suffix="${NATIVE_LINUX_MOLD_RUSTFLAGS}"
  if [[ "${DENY_WARNINGS_VALUE:-${CODEX_DENY_WARNINGS:-1}}" == 1 ]]; then
    rustflags_suffix+=' -D warnings'
  fi
  if [[ -n "${rustflags_suffix}" ]]; then
    printf 'export RUSTFLAGS=\"${RUSTFLAGS:-}%s\"\n' "${rustflags_suffix}"
  fi
elif [[ "${DENY_WARNINGS_VALUE}" == 1 ]]; then
  printf 'export RUSTFLAGS=\"${RUSTFLAGS:-} -D warnings\"\n'
fi

# Serialize linker driver invocations for every target built on Linux. Cross
# target builds can still launch the same expensive linker concurrently, so
# the lock is keyed by the source checkout rather than the target triple.
if [[ "${HOST_TARGET}" == *-linux-* ]]; then
  if command -v flock >/dev/null 2>&1; then
    target_env="${TARGET^^}"
    target_env="${target_env//-/_}"
    linker_env="CARGO_TARGET_${target_env}_LINKER"
    real_linker="${!linker_env:-}"
    if [[ "${real_linker}" == "${BUILD_REPO}/scripts/codex_linker_lock.sh" ]]; then
      real_linker="${CODEX_CARGO_REAL_LINKER:-}"
    fi
    if [[ -z "${real_linker}" ]]; then
      cc_env="CC_${TARGET//-/_}"
      real_linker="${!cc_env:-}"
    fi
    if [[ -z "${real_linker}" ]]; then
      case "${TARGET}" in
        x86_64-unknown-linux-musl) real_linker="$(command -v musl-gcc || true)" ;;
        armv7-unknown-linux-gnueabihf) real_linker="$(command -v arm-linux-gnueabihf-gcc || true)" ;;
        aarch64-linux-android) real_linker="$(command -v aarch64-linux-android-clang || true)" ;;
      esac
    fi
    if [[ -z "${real_linker}" ]]; then
      real_linker="$(command -v clang || command -v cc || true)"
    fi
    [[ -n "${real_linker}" ]] || { echo "no linker driver found for ${TARGET}" >&2; exit 1; }
    linker_lock_key="$(printf '%s' "${SOURCE_REPO_REAL}" | sha256sum | awk '{print $1}')"
    linker_lock_file="/var/tmp/codex-cargo-linker-${UID}-${linker_lock_key}.lock"
    printf 'export CODEX_CARGO_LINK_LOCK_FILE=%q CODEX_CARGO_REAL_LINKER=%q CODEX_CARGO_LINKER_TMPDIR=/var/tmp CARGO_TARGET_%s_LINKER=%q\n' \
      "${linker_lock_file}" "${real_linker}" "${target_env}" "${BUILD_REPO}/scripts/codex_linker_lock.sh"
    if [[ "${TARGET}" != "${HOST_TARGET}" ]]; then
      host_target_env="${HOST_TARGET^^}"
      host_target_env="${host_target_env//-/_}"
      host_linker_env="CARGO_TARGET_${host_target_env}_LINKER"
      host_real_linker="${!host_linker_env:-}"
      case "${host_real_linker}" in
        "${BUILD_REPO}/scripts/codex_linker_lock_host.sh") host_real_linker="${CODEX_CARGO_HOST_REAL_LINKER:-}" ;;
        "${BUILD_REPO}/scripts/codex_linker_lock.sh") host_real_linker="${CODEX_CARGO_REAL_LINKER:-}" ;;
      esac
      if [[ -z "${host_real_linker}" ]]; then
        host_cc_env="CC_${HOST_TARGET//-/_}"
        host_real_linker="${!host_cc_env:-}"
      fi
      if [[ -z "${host_real_linker}" ]]; then
        host_real_linker="$(command -v clang || command -v cc || true)"
      fi
      [[ -n "${host_real_linker}" ]] || { echo "no linker driver found for ${HOST_TARGET}" >&2; exit 1; }
      printf 'export CODEX_CARGO_HOST_REAL_LINKER=%q CARGO_TARGET_%s_LINKER=%q\n' \
        "${host_real_linker}" "${host_target_env}" "${BUILD_REPO}/scripts/codex_linker_lock_host.sh"
    fi
  else
    echo "flock is required to serialize Codex Cargo linker invocations on Linux hosts" >&2
    exit 1
  fi
fi
 
# Both just test and build_codex.sh evaluate this same Cargo setup output.
# Configure the same guarded wrapper and durable timer for both entrypoints.
if [[ "${HOST_TARGET}" == aarch64-linux-android ]]; then
  printf 'source %q && codex_rust_guard_setup %q\n' \
    "${SOURCE_REPO}/scripts/codex_rust_guard_env.sh" "${SOURCE_REPO_REAL}"
fi
