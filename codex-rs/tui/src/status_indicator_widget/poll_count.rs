use std::cell::Cell;
use std::time::Duration;

#[derive(Default)]
pub(super) struct ToolWaitPollCounter {
    waiting_on_tool: bool,
    counted_current_wait: Cell<bool>,
    count: Cell<usize>,
}

impl ToolWaitPollCounter {
    pub(super) fn set_waiting_header(&mut self, header: &str) {
        let waiting_on_tool = header == "Waiting for tool" || header.starts_with("Wait for ");
        if !waiting_on_tool || !self.waiting_on_tool {
            self.counted_current_wait.set(false);
        }
        self.waiting_on_tool = waiting_on_tool;
    }

    pub(super) fn clear_waiting(&mut self) {
        self.waiting_on_tool = false;
        self.counted_current_wait.set(false);
    }

    pub(super) fn record_expiration(&self, remaining: Option<Duration>) {
        if self.waiting_on_tool
            && remaining == Some(Duration::ZERO)
            && !self.counted_current_wait.replace(true)
        {
            self.count.set(self.count.get().saturating_add(1));
        }
    }

    pub(super) fn count(&self) -> usize {
        self.count.get()
    }
}

#[cfg(test)]
#[path = "poll_count_tests.rs"]
mod tests;
