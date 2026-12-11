//! Recovers an interrupted turn after daemon thread restoration.
//! Completed or superseded work is discarded; interaction requests wait for a
//! subscriber so the resumed wait site can issue a fresh client request.
//! Permissions and the saved local executor selection must match the resumed runtime.

use super::ThreadRequestProcessor;
use crate::thread_state::ThreadStateManager;
use codex_app_server_protocol::ThreadEnvironment;
use codex_app_server_transport::daemon_recovery::InterruptedTurn;
use codex_core::TurnInput;
use codex_core::TurnInputRequest;
use codex_core::TurnInputSubmission;
use codex_core::TurnStartOptions;
use codex_core::context::ContextualUserFragment;
use codex_core::context::InternalContextSource;
use codex_core::context::InternalModelContextFragment;
use codex_protocol::ThreadId;
use codex_protocol::protocol::EnvironmentConfigState;
use codex_protocol::protocol::EventMsg;
use codex_protocol::protocol::TurnAbortReason;
use codex_protocol::protocol::TurnAbortedEvent;
use codex_protocol::turn_input::RecoverTurnRequest;
use codex_protocol::turn_input::StartIfIdleSubmission;
use codex_rollout::RolloutItem;
use codex_thread_store::LoadThreadHistoryParams;

impl ThreadRequestProcessor {
    pub(crate) async fn continue_daemon_turn(
        &self,
        thread_id: &str,
        saved: InterruptedTurn,
    ) -> bool {
        let Ok(thread_id) = ThreadId::from_string(thread_id) else {
            tracing::debug!(
                thread_id,
                "skipping interrupted turn recovery with an invalid thread id"
            );
            return false;
        };
        let Ok(thread) = self.thread_manager.get_thread(thread_id).await else {
            tracing::warn!(%thread_id, "skipping interrupted turn recovery because the thread was not restored");
            return false;
        };
        let Some(path) = thread.rollout_path() else {
            tracing::warn!(%thread_id, "skipping interrupted turn recovery because the thread has no rollout");
            return false;
        };
        let mut full_history_loaded = false;
        let mut history = match self
            .thread_store
            .load_latest_model_context(LoadThreadHistoryParams {
                thread_id,
                include_archived: true,
            })
            .await
        {
            Ok(context) => context.items,
            Err(err) => {
                tracing::debug!(%thread_id, %err, "failed to load bounded interrupted turn context; falling back to full history");
                full_history_loaded = true;
                match codex_rollout::RolloutRecorder::load_rollout_items(&path).await {
                    Ok((history, _, _)) => history,
                    Err(err) => {
                        tracing::warn!(%thread_id, %err, "failed to read interrupted turn history");
                        return true;
                    }
                }
            }
        };
        let latest_started_turn = history.iter().rev().find_map(|item| match item {
            RolloutItem::EventMsg(EventMsg::TurnStarted(event)) => Some(&event.turn_id),
            _ => None,
        });
        let bounded_context_is_ambiguous = latest_started_turn.is_none()
            || (latest_started_turn == Some(&saved.turn_id)
                && !history.iter().any(|item| {
                    matches!(item, RolloutItem::TurnContext(context)
                        if context.turn_id.as_ref() == Some(&saved.turn_id))
                }));
        if bounded_context_is_ambiguous && !full_history_loaded {
            history = match codex_rollout::RolloutRecorder::load_rollout_items(&path).await {
                Ok((history, _, _)) => history,
                Err(err) => {
                    tracing::warn!(%thread_id, %err, "failed to read interrupted turn history");
                    return true;
                }
            };
        }
        // The snapshot has complete recorded input, but the old process may have
        // completed or replaced its turn during the shutdown grace period.
        let Some(history_start) = interrupted_turn_history_start(&history, &saved.turn_id) else {
            tracing::warn!(%thread_id, saved_turn_id = %saved.turn_id, "skipping interrupted turn recovery because history has no started turn");
            return false;
        };
        let start = history_start.index;
        let started_turn_matches = history_start.matches_saved_turn;
        if history_start.used_turn_context {
            tracing::info!(%thread_id, saved_turn_id = %saved.turn_id, "recovering interrupted turn from matching saved turn context");
        }
        let has_handoff_suspension = history[start..].iter().any(|item| {
            matches!(item, RolloutItem::EventMsg(EventMsg::TurnComplete(event))
            if event.turn_id == saved.turn_id
                && event.error.as_ref().is_some_and(|error| {
                    error.message == "turn suspended for handoff"
                }))
        });
        let has_terminal_event = history[start..].iter().any(|item| match item {
            RolloutItem::EventMsg(EventMsg::TurnComplete(event)) => {
                event.turn_id == saved.turn_id
                    && !event
                        .error
                        .as_ref()
                        .is_some_and(|error| error.message == "turn suspended for handoff")
            }
            RolloutItem::EventMsg(EventMsg::TurnAborted(event)) => {
                event.reason != TurnAbortReason::Interrupted
                    && event
                        .turn_id
                        .as_ref()
                        .is_none_or(|turn_id| turn_id == &saved.turn_id)
            }
            _ => false,
        });
        if !started_turn_matches || has_terminal_event {
            tracing::info!(%thread_id, saved_turn_id = %saved.turn_id, started_turn_matches, has_terminal_event, "skipping interrupted turn recovery because saved turn history is no longer active");
            return false;
        }
        if has_handoff_suspension {
            tracing::info!(%thread_id, saved_turn_id = %saved.turn_id, "recovering turn after handoff suspension event");
        }
        let previous_context = history.iter().rev().find_map(|item| match item {
            RolloutItem::TurnContext(context)
                if context.turn_id.as_ref() == Some(&saved.turn_id) =>
            {
                Some(context)
            }
            _ => None,
        });
        let Some(previous_context) = previous_context else {
            tracing::warn!(%thread_id, saved_turn_id = %saved.turn_id, "skipping interrupted turn recovery because its turn context is missing");
            return false;
        };
        let config = thread.config_snapshot().await;
        let [environment] = config.environment_selections() else {
            tracing::warn!(%thread_id, saved_turn_id = %saved.turn_id, "skipping interrupted turn recovery because the thread has an ambiguous environment");
            return false;
        };
        if environment.environment_id != codex_exec_server::LOCAL_ENVIRONMENT_ID
            || environment.config != EnvironmentConfigState::FromThread
            || saved.local_environment.as_ref() != Some(&ThreadEnvironment::from(environment))
        {
            tracing::warn!(%thread_id, saved_turn_id = %saved.turn_id, environment_id = %environment.environment_id, environment_config = ?environment.config, "skipping interrupted turn recovery because the saved local environment does not match");
            return false;
        }
        // Recovery must not override a stricter saved or newly configured policy.
        if previous_context.permission_profile() != config.permission_profile {
            tracing::warn!(%thread_id, saved_turn_id = %saved.turn_id, "skipping interrupted turn recovery because the permission profile changed");
            return false;
        }
        if let Some(suspended) = saved.suspended.as_ref() {
            tracing::debug!(
                %thread_id,
                saved_turn_id = %saved.turn_id,
                pending_interaction_count = suspended.pending_interactions.len(),
                pending_input_count = suspended.pending_input.len(),
                executor_process_count = suspended.executor_processes.len(),
                "restoring suspended turn checkpoint"
            );
            if let Err(error) = thread
                .reattach_suspended_executor_processes(&suspended.executor_processes)
                .await
            {
                tracing::warn!(%thread_id, %error, "failed to reattach suspended executor processes");
                return true;
            }
            if !suspended.pending_interactions.is_empty() {
                tracing::info!(
                    %thread_id,
                    saved_turn_id = %saved.turn_id,
                    pending_interaction_ids = ?suspended
                        .pending_interactions
                        .iter()
                        .map(|interaction| &interaction.correlation_id)
                        .collect::<Vec<_>>(),
                    "waiting for a client before replaying suspended interactions"
                );
                wait_for_pending_interaction_client(&self.thread_state_manager, thread_id).await;
            }
            tracing::debug!(%thread_id, saved_turn_id = %saved.turn_id, "submitting suspended turn recovery");
            let result = thread
                .recover_turn_if_idle_with_handoff(
                    RecoverTurnRequest {
                        turn_id: saved.turn_id.clone(),
                        thread_settings: Default::default(),
                        trace: None,
                        final_output_json_schema: saved.output_schema.clone(),
                        cyber_access_program: saved.cyber_access_program,
                    },
                    suspended.pending_input.clone(),
                    suspended.pending_interactions.clone(),
                )
                .await;
            match result {
                Ok(StartIfIdleSubmission::Started { .. }) => {
                    tracing::info!(%thread_id, saved_turn_id = %saved.turn_id, "resumed suspended daemon turn");
                    crate::extensions::send_thread_warning(
                        &self.outgoing,
                        &self.thread_state_manager,
                        thread_id,
                        "Resuming interrupted work".to_string(),
                    )
                    .await;
                    return false;
                }
                Ok(StartIfIdleSubmission::NotSubmitted { reason }) => {
                    tracing::warn!(%thread_id, saved_turn_id = %saved.turn_id, ?reason, "suspended daemon turn was not resumed");
                    return matches!(
                        reason,
                        codex_protocol::turn_input::NotSubmittedReason::ServerDraining
                            | codex_protocol::turn_input::NotSubmittedReason::PendingTriggerTurn
                    );
                }
                Err(err) => {
                    tracing::warn!(%thread_id, %err, "recovery continuation failed");
                    return true;
                }
            }
        }
        let continuation = ContextualUserFragment::into(InternalModelContextFragment::new(
            InternalContextSource::from_static("daemon_recovery"),
            "The server restarted and interrupted the previous turn. Continue the unfinished work from the saved conversation. Check the current state before repeating actions that may already have completed.",
        ));
        let request = TurnInputRequest::new(TurnInput::ResponseItem(continuation)).on_start(
            TurnStartOptions {
                turn_trigger: Some("daemon_recovery".to_string()),
                final_output_json_schema: saved.output_schema,
                service_tier: saved.service_tier,
                cyber_access_program: saved.cyber_access_program,
                root_turn_id: previous_context.root_turn_id.clone(),
                ..Default::default()
            },
        );
        // Close the old turn in persisted history before exposing a new running turn.
        let already_closed = history[start..].iter().any(|item| {
            matches!(item, RolloutItem::EventMsg(EventMsg::TurnAborted(event))
                if event.turn_id.as_ref() == Some(&saved.turn_id)
                    && event.reason == TurnAbortReason::Interrupted)
        });
        if !already_closed
            && let Err(err) = thread
                .append_rollout_items(&[RolloutItem::EventMsg(EventMsg::TurnAborted(
                    TurnAbortedEvent {
                        root_turn_id: None,
                        turn_id: Some(saved.turn_id.clone()),
                        reason: TurnAbortReason::Interrupted,
                        error: None,
                        started_at: None,
                        completed_at: None,
                        duration_ms: None,
                    },
                ))])
                .await
        {
            tracing::warn!(%thread_id, %err, "failed to close interrupted turn history");
            return true;
        }
        match thread
            .continue_turn_if_idle(request, saved.turn_id.clone())
            .await
        {
            Ok(TurnInputSubmission::Started { .. }) => {
                tracing::info!(%thread_id, saved_turn_id = %saved.turn_id, "resumed interrupted daemon turn");
                crate::extensions::send_thread_warning(
                    &self.outgoing,
                    &self.thread_state_manager,
                    thread_id,
                    "Resuming interrupted work".to_string(),
                )
                .await;
                false
            }
            Ok(TurnInputSubmission::NotSubmitted { reason }) => {
                tracing::warn!(%thread_id, ?reason, "recovery continuation was not started");
                matches!(
                    reason,
                    codex_protocol::turn_input::NotSubmittedReason::ServerDraining
                        | codex_protocol::turn_input::NotSubmittedReason::PendingTriggerTurn
                )
            }
            Ok(TurnInputSubmission::Steered { .. }) => unreachable!("continuation cannot steer"),
            Err(err) => {
                tracing::warn!(%thread_id, %err, "recovery continuation failed");
                true
            }
        }
    }
}

#[derive(Debug, PartialEq, Eq)]
struct InterruptedTurnHistoryStart {
    index: usize,
    matches_saved_turn: bool,
    used_turn_context: bool,
}

fn interrupted_turn_history_start(
    history: &[RolloutItem],
    saved_turn_id: &str,
) -> Option<InterruptedTurnHistoryStart> {
    if let Some(index) = history
        .iter()
        .rposition(|item| matches!(item, RolloutItem::EventMsg(EventMsg::TurnStarted(_))))
    {
        return Some(InterruptedTurnHistoryStart {
            index,
            matches_saved_turn: matches!(&history[index], RolloutItem::EventMsg(EventMsg::TurnStarted(event)) if event.turn_id == saved_turn_id),
            used_turn_context: false,
        });
    }
    history
        .iter()
        .rposition(|item| {
            matches!(item, RolloutItem::TurnContext(context)
                if context.turn_id.as_deref() == Some(saved_turn_id))
        })
        .map(|index| InterruptedTurnHistoryStart {
            index,
            matches_saved_turn: true,
            used_turn_context: true,
        })
}

async fn wait_for_pending_interaction_client(
    thread_state_manager: &ThreadStateManager,
    thread_id: ThreadId,
) {
    thread_state_manager
        .wait_for_thread_subscriber(thread_id)
        .await;
}

#[cfg(test)]
#[path = "daemon_continuation_tests.rs"]
mod tests;
