#!/usr/bin/env bash
set -euo pipefail

rustc_bin="${RUSTC:-rustc}"
host_target="$("${rustc_bin}" -vV | sed -n 's/^host: //p')"

# The network proxy tests persist generated MITM certificates under CODEX_HOME.
# Give that test invocation a private home instead of writing to the developer's
# real Codex profile.
if [[ " $* " == *" codex-network-proxy "* ]]; then
  test_codex_home="$(mktemp -d "${TMPDIR:-/var/tmp}/codex-network-proxy-tests.XXXXXXXX")"
  export CODEX_HOME="$test_codex_home"
  trap 'rm -rf "$test_codex_home"' EXIT
fi

if [[ "${host_target}" == *-linux-android ]]; then
  # cargo-nextest waits for test children through Tokio's SIGCHLD waiter. On
  # Android that waiter can miss exited children, leaving them as zombies.
  # Keep tests serial on constrained Android devices, as codex-exec-server's
  # Bazel test targets already require with --test-threads=1.
  export RUST_TEST_THREADS="${RUST_TEST_THREADS:-1}"
  cargo test --locked --no-fail-fast "$@"
  exit $?
fi

export NEXTEST_PROFILE=local
cargo nextest run --locked --no-fail-fast "$@"
exit $?
