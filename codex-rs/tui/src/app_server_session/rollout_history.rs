//! Resume and read-only history loading across rollout formats.

use super::AppServerSession;
use super::AppServerStartedThread;
use super::HistoryHydrationScope;
use super::ResumeModelSettings;
use super::ThreadHistorySupport;
use super::bootstrap_request_error;
use super::is_active_writer_conflict;
use super::is_history_pagination_unsupported;
use super::started_thread_from_resume_response;
use super::thread_resume_params_from_config;
use super::thread_session_state_from_thread_response;
use crate::legacy_core::config::Config;
use codex_app_server_client::AppServerEvent;
use codex_app_server_client::TypedRequestError;
use codex_app_server_protocol::AskForApproval;
use codex_app_server_protocol::ClientRequest;
use codex_app_server_protocol::RequestId;
use codex_app_server_protocol::ServerNotification;
use codex_app_server_protocol::SortDirection;
use codex_app_server_protocol::ThreadHistoryMode;
use codex_app_server_protocol::ThreadResumeParams;
use codex_app_server_protocol::ThreadResumeResponse;
use codex_app_server_protocol::ThreadTurnsListParams;
use codex_app_server_protocol::ThreadTurnsListResponse;
use codex_app_server_protocol::TurnItemsView;
use codex_protocol::ThreadId;
use codex_utils_absolute_path::AbsolutePathBuf;
use color_eyre::eyre::Result;
use color_eyre::eyre::WrapErr;
use uuid::Uuid;

// Bound recovery to recent messages when item paging is unavailable.
const READ_ONLY_HISTORY_TURN_LIMIT: u32 = 100;

fn take_resume_progress(
    event: AppServerEvent,
    request_id: &RequestId,
) -> Result<(), AppServerEvent> {
    match event {
        AppServerEvent::ServerNotification(notification) => {
            if let ServerNotification::ThreadResumeProgress(progress) = notification.as_ref()
                && progress.request_id == *request_id
            {
                return Ok(());
            }
            Err(AppServerEvent::ServerNotification(notification))
        }
        event => Err(event),
    }
}

async fn request_thread_resume_with_progress(
    session: &mut AppServerSession,
    request_id: RequestId,
    params: ThreadResumeParams,
) -> Result<ThreadResumeResponse, TypedRequestError> {
    let request_id_for_progress = request_id.clone();
    let request_handle = session.client.request_handle();
    let request = request_handle.request_typed(ClientRequest::ThreadResume { request_id, params });
    tokio::pin!(request);
    let mut events_open = true;
    loop {
        tokio::select! {
            // Consume rollout progress before its response so it does not leak into the
            // regular app event stream. Yield so the startup screen can refresh elapsed time.
            biased;
            event = session.client.next_event(), if events_open => match event {
                Some(event) => match take_resume_progress(event, &request_id_for_progress) {
                    Ok(()) => {
                        // Let the startup event loop update its progress display during a scan.
                        tokio::task::yield_now().await;
                    }
                    Err(event) => session.buffered_events.push_back(event),
                },
                None => events_open = false,
            },
            result = &mut request => return result,
        }
    }
}

impl AppServerSession {
    /// Read a conflicting thread without taking its writer lease. This is a snapshot, not an
    /// attachment: the caller must not route turns through this session.
    pub(crate) async fn read_thread_for_viewing(
        &mut self,
        config: &Config,
        local_settings: &crate::local_settings::LocalSettings,
        thread_id: ThreadId,
    ) -> Result<(AppServerStartedThread, Option<&'static str>)> {
        let mut thread = self.thread_read(thread_id, /*include_turns*/ false).await?;
        let mut history_notice = None;
        if let Err(error) = self
            .hydrate_initial_thread_history(
                &mut thread,
                /*turn_cursor*/ None,
                /*item_cursor*/ None,
                Some(config),
                Some(local_settings),
                HistoryHydrationScope::Initial,
            )
            .await
        {
            if thread.history_mode == ThreadHistoryMode::Legacy {
                return Err(error);
            }
            // Summary pages retain user messages and final replies without scanning
            // every tool item when the item-paging endpoint is unavailable.
            tracing::warn!("Failed to page read-only thread history; trying summary pages");
            let request_id = self.next_request_id();
            let page: ThreadTurnsListResponse = self
                .client
                .request_typed(ClientRequest::ThreadTurnsList {
                    request_id,
                    params: ThreadTurnsListParams {
                        thread_id: thread_id.to_string(),
                        cursor: None,
                        limit: Some(READ_ONLY_HISTORY_TURN_LIMIT),
                        sort_direction: Some(SortDirection::Desc),
                        items_view: Some(TurnItemsView::Summary),
                    },
                })
                .await?;
            thread.turns = page.data.into_iter().rev().collect();
            self.history_pagination.remove(&thread_id);
            history_notice = Some(
                "Showing up to 100 recent prompts and final replies. Intermediate messages and tool activity are unavailable.",
            );
        }
        let session = thread_session_state_from_thread_response(
            &thread.id,
            crate::windows_sandbox::host_from_environments(thread.environments.as_deref()),
            thread.forked_from_id.clone(),
            thread.name.clone(),
            thread.path.clone(),
            thread.model.clone().unwrap_or_default(),
            thread.model_provider.clone(),
            config.service_tier.clone(),
            AskForApproval::from(config.permissions.approval_policy.value()),
            config.approvals_reviewer,
            config.permissions.permission_profile().clone(),
            config.permissions.active_permission_profile(),
            thread.cwd.clone(),
            config.workspace_roots.clone(),
            Vec::new(),
            thread.reasoning_effort,
            local_settings,
        )
        .await
        .map_err(color_eyre::eyre::Report::msg)?;
        Ok((
            AppServerStartedThread {
                session,
                turns: thread.turns,
                blocks_direct_input: false,
                task_tools_available: false,
            },
            history_notice,
        ))
    }

    pub(crate) async fn reattach_thread(
        &self,
        thread_id: ThreadId,
    ) -> Result<ThreadResumeResponse> {
        let request_id = RequestId::String(format!("reconnect-thread-{}", Uuid::new_v4()));
        let response: ThreadResumeResponse = self
            .client
            .request_typed(ClientRequest::ThreadResume {
                request_id,
                params: ThreadResumeParams {
                    thread_id: thread_id.to_string(),
                    ..ThreadResumeParams::default()
                },
            })
            .await
            .map_err(|err| bootstrap_request_error("thread/resume failed after reconnect", err))?;
        Ok(response)
    }

    pub(crate) fn with_local_codex_home(mut self, codex_home: &AbsolutePathBuf) -> Self {
        self.task_tool_capabilities_dir = (!self.uses_embedded_app_server())
            .then(|| codex_home.join("tui-thread-reference-capabilities"));
        self
    }

    /// Retains trusted embedded-server history metadata for a later resume.
    ///
    /// Remote hints are ignored because another process can migrate the thread before resume.
    pub(crate) fn remember_thread_history_mode(
        &mut self,
        thread_id: ThreadId,
        history_mode: ThreadHistoryMode,
    ) {
        if !self.uses_embedded_app_server() {
            return;
        }
        self.history_pagination
            .entry(thread_id)
            .or_default()
            .history_mode = history_mode;
    }

    pub(crate) async fn resume_thread(
        &mut self,
        local_settings: &crate::local_settings::LocalSettings,
        config: Config,
        thread_id: ThreadId,
        model_settings: ResumeModelSettings,
    ) -> Result<AppServerStartedThread> {
        Box::pin(self.resume_thread_with_permission_overrides(
            local_settings,
            config,
            thread_id,
            model_settings,
            crate::resume_permissions::ResumePermissions::default(),
        ))
        .await
    }

    pub(crate) async fn resume_thread_with_permission_overrides(
        &mut self,
        local_settings: &crate::local_settings::LocalSettings,
        config: Config,
        thread_id: ThreadId,
        model_settings: ResumeModelSettings,
        permission_overrides: crate::resume_permissions::ResumePermissions,
    ) -> Result<AppServerStartedThread> {
        self.resume_thread_with_options(
            local_settings,
            config,
            thread_id,
            model_settings,
            permission_overrides,
            false,
        )
        .await
    }

    pub(crate) async fn reload_thread_for_cwd(
        &mut self,
        local_settings: &crate::local_settings::LocalSettings,
        config: Config,
        thread_id: ThreadId,
    ) -> Result<AppServerStartedThread> {
        self.resume_thread_with_options(
            local_settings,
            config,
            thread_id,
            ResumeModelSettings::OverrideFromCurrentConfig,
            crate::resume_permissions::ResumePermissions {
                approval_policy: true,
                approvals_reviewer: true,
                profile: true,
                workspace_roots: true,
            },
            true,
        )
        .await
    }

    async fn resume_thread_with_options(
        &mut self,
        local_settings: &crate::local_settings::LocalSettings,
        config: Config,
        thread_id: ThreadId,
        model_settings: ResumeModelSettings,
        permission_overrides: crate::resume_permissions::ResumePermissions,
        reload_configuration: bool,
    ) -> Result<AppServerStartedThread> {
        self.thread_tool_transport().validate_config(&config)?;
        let session_config = if matches!(
            model_settings,
            ResumeModelSettings::RestoreFromThread | ResumeModelSettings::PreserveExistingThread
        ) {
            config.clone()
        } else {
            self.session_config_with_effective_service_tier(&config)
        };
        let mut params = thread_resume_params_from_config(
            session_config,
            thread_id,
            self.thread_params_mode(),
            self.remote_cwd_override.as_deref(),
            model_settings,
            permission_overrides,
        );
        if model_settings == ResumeModelSettings::OverrideFromCurrentConfig {
            params.model_provider = self.explicit_model_provider(&config);
        }
        params.reload_configuration = reload_configuration;
        if reload_configuration {
            params.developer_instructions = crate::terminal_visualization_instructions::with_terminal_visualization_instructions(&config, config.developer_instructions.clone());
        }
        self.thread_tool_transport()
            .configure_mcp(&mut params.config);
        let mut rollout_maintenance_guard = None;
        params.exclude_turns = if self.history_support == ThreadHistorySupport::Paginated {
            let known_legacy_history = self
                .history_pagination
                .get(&thread_id)
                .is_some_and(|state| state.history_mode == ThreadHistoryMode::Legacy)
                && if !self.uses_embedded_app_server() {
                    true
                } else {
                    rollout_maintenance_guard =
                        codex_rollout::try_acquire_rollout_maintenance_lock(
                            config.codex_home.as_path(),
                        )
                        .ok()
                        .flatten();
                    rollout_maintenance_guard.is_some()
                        && self
                            .thread_read(thread_id, /*include_turns*/ false)
                            .await
                            .is_ok_and(|thread| thread.history_mode == ThreadHistoryMode::Legacy)
                };
            !known_legacy_history
        } else {
            false
        };
        if params.exclude_turns {
            rollout_maintenance_guard = None;
        }
        let request_id = self.next_request_id();
        let resume_response =
            request_thread_resume_with_progress(self, request_id, params.clone()).await;
        drop(rollout_maintenance_guard);
        let mut response: ThreadResumeResponse = match resume_response {
            Ok(response) => response,
            Err(TypedRequestError::Server { source, .. })
                if params.exclude_turns && is_history_pagination_unsupported(&source) =>
            {
                self.history_support = ThreadHistorySupport::LegacyOnly;
                params.exclude_turns = false;
                let request_id = self.next_request_id();
                request_thread_resume_with_progress(self, request_id, params)
                    .await
                    .map_err(|err| {
                        bootstrap_request_error("thread/resume failed during TUI bootstrap", err)
                    })?
            }
            Err(TypedRequestError::Server { source, .. }) if is_active_writer_conflict(&source) => {
                let mut attach_failure = None;
                let attached_response = if !self.uses_remote_workspace() {
                    match crate::try_connect_default_local_app_server(
                        config.codex_home.as_path(),
                        thread_id,
                    )
                    .await
                    {
                        Ok(client) => {
                            tracing::info!(
                                thread_id = %thread_id,
                                "reattaching TUI to the default local app-server after writer conflict"
                            );
                            let original_client = std::mem::replace(&mut self.client, client);
                            let request_id = self.next_request_id();
                            match request_thread_resume_with_progress(
                                self,
                                request_id,
                                params.clone(),
                            )
                            .await
                            {
                                Ok(response) => Some(response),
                                Err(err) => {
                                    self.client = original_client;
                                    attach_failure = Some(format!(
                                        "the default app-server rejected the reattach request: {err}"
                                    ));
                                    None
                                }
                            }
                        }
                        Err(reason) => {
                            attach_failure = Some(reason);
                            None
                        }
                    }
                } else {
                    attach_failure = Some(
                        "the current TUI connection is a remote app-server and no local owner endpoint was selected"
                            .to_string(),
                    );
                    None
                };

                if let Some(response) = attached_response {
                    response
                } else {
                    let take_over = crate::thread_takeover::offer(
                        thread_id,
                        config.codex_home.as_path(),
                        attach_failure.as_deref(),
                    )
                    .await
                    .wrap_err("failed to take over the active session")?;
                    if !take_over {
                        return Err(color_eyre::eyre::eyre!(
                            "thread/resume cancelled because the session is already open elsewhere"
                        ));
                    }
                    let request_id = self.next_request_id();
                    request_thread_resume_with_progress(self, request_id, params)
                        .await
                        .map_err(|err| {
                            bootstrap_request_error(
                                "thread/resume failed during TUI bootstrap",
                                err,
                            )
                        })?
                }
            }
            Err(err) => {
                return Err(bootstrap_request_error(
                    "thread/resume failed during TUI bootstrap",
                    err,
                ));
            }
        };
        self.hydrate_initial_thread_history(
            &mut response.thread,
            response.turns_backwards_cursor.clone(),
            response.items_backwards_cursor.clone(),
            Some(&config),
            Some(local_settings),
            HistoryHydrationScope::Initial,
        )
        .await?;
        let fork_parent_title = self
            .fork_parent_title_from_app_server(response.thread.forked_from_id.as_deref())
            .await;
        let mut started = started_thread_from_resume_response(
            response,
            local_settings,
            self.thread_params_mode(),
        )
        .await?;
        started.session.fork_parent_title = fork_parent_title;
        if self.task_tools_available(thread_id) {
            self.remember_task_tool_thread(thread_id);
            started.task_tools_available = true;
        }
        Ok(started)
    }
}

#[cfg(test)]
#[path = "rollout_history_tests.rs"]
mod tests;
