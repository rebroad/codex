`codeburn watch` shows estimated token counts alongside provider-reported usage, but some estimates differ wildly. Calibrate Codex's per-query estimates against real usage first, including its image estimation, and use estimates for context accounting and auto-compaction when a provider omits usage.

Then port the same calibrated algorithm to the `chatgpt-window` bridge. The bridge should emit estimates with its usage so Codex and other harnesses can use them without depending on Codex to estimate.

When Codex compacts context, the bridge should start a new ChatGPT conversation while keeping the same Codex rollout session. Seed it with Codex's personality, tools, applicable `AGENTS.md` instructions, and compaction handover. The bridge may archive, prune, or delete the previous ChatGPT conversation.
