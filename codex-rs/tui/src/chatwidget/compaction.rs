//! Live compaction status. Its wall clock is separate from the turn's running time,
//! and only a matching live completion contributes a duration to the transcript.

use super::*;

pub(super) const COMPACTION_HEADER: &str = "Compacting context";
pub(super) const COMPACTION_DETAILS: &str = "Making room to continue.";

#[derive(Debug)]
pub(super) struct ActiveCompaction {
    pub(super) id: String,
    pub(super) started_at: Instant,
    pub(super) context_used_percent_before: Option<i64>,
}

impl ChatWidget {
    pub(super) fn on_context_compaction_started(&mut self, id: String, elapsed: Duration) {
        if self
            .status_state
            .compaction
            .as_ref()
            .is_some_and(|active| active.id == id)
        {
            return;
        }
        self.flush_answer_stream_with_separator();
        let now = Instant::now();
        let started_at = now.checked_sub(elapsed).unwrap_or(now);
        let context_used_percent_before = self.context_used_percent();
        self.status_state.compaction = Some(ActiveCompaction {
            id,
            started_at,
            context_used_percent_before,
        });
        self.bottom_pane.set_status_timer_origin(Some(started_at));
        self.bottom_pane.ensure_status_indicator();
        self.set_status_header(COMPACTION_HEADER.to_string());
    }

    pub(super) fn clear_context_compaction(&mut self) {
        if self.status_state.compaction.take().is_some() {
            self.bottom_pane
                .set_status_timer_origin(/*started_at*/ None);
            self.set_awaiting_model_response();
        }
    }

    pub(super) fn on_context_compaction_completed(&mut self, id: &str, from_replay: bool) {
        let mut message = "Context compacted".to_string();
        if let Some(active) = self.status_state.compaction.as_ref()
            && active.id == id
        {
            if let (Some(before), Some(after)) = (
                active.context_used_percent_before,
                self.context_used_percent(),
            ) {
                message = format!("Context compacted ({before}% -> {after}%)");
            }
            if !from_replay {
                let elapsed = crate::status_indicator_widget::fmt_elapsed_compact(
                    active.started_at.elapsed().as_secs(),
                );
                message = format!("{message} · {elapsed}");
            }
            self.clear_context_compaction();
        }
        self.add_to_history(history_cell::new_context_compaction_event(message));
    }

    fn context_used_percent(&self) -> Option<i64> {
        let info = self.token_info.as_ref()?;
        let context_window = info.model_context_window?;
        Some(
            100 - info
                .last_token_usage
                .percent_of_context_window_remaining(context_window)
                .clamp(0, 100),
        )
    }
}
