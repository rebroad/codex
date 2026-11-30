# Known bugs

## Source lockfile restoration failure can leave a successful build with a modified checkout

In `scripts/build_codex.sh`, `cleanup_build_process` is registered as an `EXIT` trap. When restoring `${SOURCE_REPO}/codex-rs/Cargo.lock` from `${SOURCE_LOCK_BACKUP}`, a failed `cp -p` only emits a warning. Cleanup then continues without explicitly failing an otherwise successful build. Consequently, a source-tree build may report success while leaving its original lockfile unrestored. The backup is retained on this failure path.

This failure path was established by source inspection and is also described in `POTENTIAL-ISSUES.md`. It has not been reproduced through execution. A subsequent fix should propagate restoration failure without losing the original build failure status or recovery backup. No source changes, tests, or builds were performed during the rearrangement.

## ChatGPT login status can imply validation of unverified stored credentials

In `codex-rs/cli/src/login.rs`, `run_login_status` prints `Logged in using ChatGPT as {email}` (or an email-unavailable variant) and exits successfully when `auth_config.load_auth` returns ChatGPT credentials. In `codex-rs/login/src/auth/manager.rs`, the ChatGPT branches of `from_auth_dot_json` construct local authentication state from stored credentials without validating token usability against the service. `get_account_email` extracts the email from existing token data rather than verifying the current session. Consequently, locally stored credentials that are no longer accepted by the service may still produce a successful login-status message.

The historical clarification that token validity was not checked was superseded by the email-display change. Consider retaining the email while explicitly distinguishing credential presence from verified authentication. This is a source-inspection finding about misleading status wording, not a reproduced runtime failure; no tests or builds were run.

## Tracked Cargo target symlink prevents portable external build-tree selection

The tracked `codex-rs/target` symlink points to `/var/tmp/builds/rebroad/src/codex.build/codex-rs/target`. Despite the comment in `scripts/sync_build_tree.sh` describing this path as Git-ignored, it is present in the Git index with mode 120000. On Linux, synchronization rejects an existing source target symlink whose resolved destination differs from the selected build tree. Consequently, a fresh checkout using another user's directory layout or another external build-tree location can fail synchronization because of the repository's own machine-specific symlink. A missing destination may also cause `realpath` to fail before the intended diagnostic is emitted.

The portable approach would be to leave the target symlink untracked and create it locally from the selected build-tree configuration. This finding is based on source and Git-index inspection, not runtime reproduction. The rearrangement deliberately preserves the existing source tree.
