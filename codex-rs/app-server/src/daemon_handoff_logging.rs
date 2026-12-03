use tracing_subscriber::EnvFilter;

/// Keeps handoff lifecycle records in the managed daemon's stderr log even
/// when the default stderr filter suppresses normal info-level app-server logs.
pub(crate) fn stderr_filter(filter: EnvFilter) -> EnvFilter {
    filter
        .add_directive(
            "codex_app_server::daemon_thread_recovery=info"
                .parse()
                .expect("valid daemon recovery log directive"),
        )
        .add_directive(
            "codex_app_server::request_processors::daemon_snapshot=info"
                .parse()
                .expect("valid daemon snapshot log directive"),
        )
        .add_directive(
            "codex_app_server::request_processors::daemon_continuation=info"
                .parse()
                .expect("valid daemon continuation log directive"),
        )
}
