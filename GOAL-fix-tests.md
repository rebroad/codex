# Goal: Resolve the remaining TUI test failures

Decision key: **A** keep current behavior and align the test; **B** restore the
test's expected behavior; **C** gather test history/context before deciding;
**D** match the behavior in the `merge-base` branch.

| # | Test / observed difference | Decision and next step |
|---|---|---|
| 1 | `accepted_permissions_survive_directory_change_before_notification`: current thread ID stays the same; test expects a different ID. | **A** Keep behavior; update the test to expect the same thread ID. |
| 2 | `projectless_permissions_survive_session_transitions_without_trust`: current session changes to a new temporary directory and triggers a trust prompt; test expects the old directory and no prompt. | **A** Keep behavior, but account for the fixture environment: `/var/tmp` resolves inside a Git worktree here, and project-trust resolution can fall back to that enclosing root. Inspect the test and use the shared trust-root resolver when setting expectations; do not encode a machine-specific temp path. |
| 3 | `question_navigation_resets_history_recall`: current recalled text is empty; test expects `newer`. | **D** Compare with `merge-base` and match its behavior. |
| 4 | `selected_other_renders_as_a_dim_placeholder`: current text is `saved22`; test expects `saved`. | **D** Compare with `merge-base` and match its behavior. |
| 5 | `question_wrapped_options_and_other_share_the_text_indent`: current indent is 32 columns; test expects 33. | **C** Inspect when this test was introduced and the surrounding layout intent before choosing behavior or expectation. |
| 6 | `question_other_remains_visible_at_nine_columns_and_distinguishes_named_other`: current selection is on `Other (write an answer)`; snapshot expects `Other`. | **A** Keep behavior; update the snapshot. |
| 7 | `question_history_search_uses_updated_bindings`: Up shows `Queued follow-up inputs`; test expects the newest answer. | **A** Keep behavior; update the test expectation. |
| 8 | `queued_unknown_slash_reports_error_when_dequeued`: queue processing currently continues; test expects `Stop`. | **A** Keep behavior; update the test to expect `QueueDrain::Continue`. |
| 9 | `slash_init_does_not_depend_on_loaded_instruction_sources`: current submitted text is the generated AGENTS.md prompt; test expects recalled `/init` text. | **D** Compare with `merge-base` and match its behavior. |
| 10 | `terminal_draw_omits_cursor_style_without_an_owned_glyph`: current output omits `39m0m`; test expects that reset sequence. | **D** Compare with `merge-base` and match its behavior. |
| 11 | `terminal_draw_repairs_styled_anchor_on_cursor_only_frames`: current foreground is `Default`; test expects RGB `(80, 80, 80)`. | **D** Compare with `merge-base` and match its behavior. |
| 12 | `terminal_draw_repairs_owned_wide_hyperlink_after_skipped_glyphs`: current output uses `0m`; snapshot expects separate `39m` and `49m` resets before `0m`. | **C** Inspect test provenance and terminal-style intent before deciding. |
| 13 | `terminal_draw_repairs_single_column_without_scrolling`: current output uses `0m`; snapshot expects separate `39m` and `49m` resets before `0m`. | **C** Inspect test provenance and terminal-style intent before deciding. |

The two isolated timeout tests passed when rerun alone. Earlier clear snapshot and
status fixes are already committed and pushed; this list is the remaining
decision work.
