use std::sync::Mutex;

/// Records why a turn's cancellation token was triggered for tool-result reporting.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum TurnCancellationReason {
    UserRequested,
    AppServerHandoff,
}

#[derive(Debug, Default)]
pub(crate) struct TurnCancellationState(Mutex<Option<TurnCancellationReason>>);

impl TurnCancellationState {
    pub(crate) fn record(&self, reason: TurnCancellationReason) {
        let mut current = self
            .0
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        current.get_or_insert(reason);
    }

    pub(crate) fn reason(&self) -> Option<TurnCancellationReason> {
        *self
            .0
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }
}
