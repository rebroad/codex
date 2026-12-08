//! Bounds Guardian work by backend silence and cancellation.

use crate::GuardianReviewSessionOutcome;
use std::future::Future;
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::Mutex;
use tokio::sync::Notify;
use tokio::time::Instant;
use tokio_util::sync::CancellationToken;

/// A review deadline that is extended only when the reviewer receives backend activity.
#[derive(Clone)]
pub struct GuardianReviewDeadline {
    timeout: Duration,
    last_activity: Arc<Mutex<Instant>>,
    activity_changed: Arc<Notify>,
}

impl GuardianReviewDeadline {
    pub fn new(timeout: Duration) -> Self {
        Self {
            timeout,
            last_activity: Arc::new(Mutex::new(Instant::now())),
            activity_changed: Arc::new(Notify::new()),
        }
    }

    /// Marks backend activity and starts a fresh silence interval.
    pub async fn record_backend_activity(&self) {
        *self.last_activity.lock().await = Instant::now();
        self.activity_changed.notify_waiters();
    }

    pub async fn current(&self) -> Instant {
        *self.last_activity.lock().await + self.timeout
    }

    pub async fn is_expired(&self) -> bool {
        Instant::now() >= self.current().await
    }

    pub(crate) async fn expired(&self) {
        loop {
            let activity_changed = self.activity_changed.notified();
            tokio::pin!(activity_changed);
            activity_changed.as_mut().enable();
            let deadline = self.current().await;
            tokio::select! {
                biased;
                _ = &mut activity_changed => {}
                _ = tokio::time::sleep_until(deadline) => {
                    if self.is_expired().await {
                        return;
                    }
                }
            }
        }
    }
}

pub async fn run_before_review_deadline<T>(
    deadline: GuardianReviewDeadline,
    external_cancel: Option<&CancellationToken>,
    future: impl Future<Output = T>,
) -> Result<T, GuardianReviewSessionOutcome> {
    tokio::select! {
        _ = deadline.expired() => Err(GuardianReviewSessionOutcome::TimedOut),
        result = future => Ok(result),
        _ = async {
            if let Some(cancel_token) = external_cancel {
                cancel_token.cancelled().await;
            } else {
                std::future::pending::<()>().await;
            }
        } => Err(GuardianReviewSessionOutcome::Aborted),
    }
}

#[cfg(test)]
#[path = "deadline_tests.rs"]
mod tests;
