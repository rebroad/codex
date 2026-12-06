# Token usage estimates for compatible providers

## Problem

`codeburn watch` shows estimated input and output token counts alongside provider-reported counts. Some estimates differ substantially from reported usage, so the estimation algorithm needs to be checked and calibrated. Providers such as `~/src/chatgpt-window` may not report usage at all.

## Desired outcome

The `chatgpt-window` bridge estimates input and output tokens for each request it forwards and makes those estimates available through its provider usage interface. This lets Codex and other harnesses use the bridge with estimates out of the box.

Estimates remain distinguishable from provider-reported counts. When a provider reports actual usage, Codex should retain and display that actual usage separately. When actual usage is absent, Codex may use the estimate for context accounting and auto-compaction.

## Work in order

### Stage 1: Calibrate Codex's estimator

Investigate large differences between Codex's per-response estimates and provider-reported counts. Fix the algorithm using real request and usage data, including the existing image estimation rules. Verify that estimates are recorded in rollouts and that CodeBurn displays them separately from actual counts. Confirm that estimated context usage supports auto-compaction when the provider omits usage.

### Stage 2: Add matching estimates to the bridge

Port the calibrated estimation algorithm to `chatgpt-window` so it generates the same input and output estimates for forwarded requests. Expose those estimates to harnesses through the bridge's usage interface. Verify parity with Codex on the same request fixtures and verify that a non-Codex harness can consume the estimates.

As part of this stage, after Codex compacts its context, start a new ChatGPT conversation while keeping the same Codex rollout session. Seed the new conversation with the current Codex context, including its personality and tool instructions, applicable `AGENTS.md` instructions, and the compaction handover. The bridge may archive, prune, or delete the previous ChatGPT conversation to avoid clutter.

## Completion criteria

- Stage 1's Codex estimates are calibrated against real provider usage and do not count encoded image payloads as ordinary text.
- Stage 2's bridge estimates match Codex's calibrated algorithm and are consumable by Codex and other harnesses without a Codex-specific dependency.
- Missing provider usage can be handled with estimates for Codex context accounting and auto-compaction, while actual and estimated counts remain distinguishable.
- A compaction handover starts a fresh ChatGPT conversation seeded with the current Codex context, without changing the Codex rollout session; old ChatGPT conversations can be cleaned up.
