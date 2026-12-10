//! Reads the executor metadata written by older managed app-server versions.

use std::path::Path;

use anyhow::Context;
use anyhow::Result;
use serde::Deserialize;

use super::executor::ExecutorRecord;
use super::executor::read_process_identity;
use super::executor::tcp_connects;

#[derive(Deserialize)]
struct LegacyExecutorRecord {
    pid: u32,
    url: String,
}

pub(super) async fn read_record(state_file: &Path) -> Result<Option<ExecutorRecord>> {
    let legacy_state_file = state_file.with_file_name("local-executor.json");
    let bytes = match tokio::fs::read(&legacy_state_file).await {
        Ok(bytes) => bytes,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            crate::diagnostics::event("executor_legacy_state_missing", ());
            return Ok(None);
        }
        Err(error) => {
            return Err(error).with_context(|| {
                format!(
                    "failed to read legacy executor state {}",
                    legacy_state_file.display()
                )
            });
        }
    };
    let legacy: LegacyExecutorRecord = serde_json::from_slice(&bytes).with_context(|| {
        format!(
            "invalid legacy executor state {}",
            legacy_state_file.display()
        )
    })?;
    if !tcp_connects(&legacy.url).await || !super::executor::process_exists(legacy.pid) {
        crate::diagnostics::event(
            "executor_legacy_state_inactive",
            serde_json::json!({ "pid": legacy.pid }),
        );
        return Ok(None);
    }

    let session_id_file = state_file.with_file_name("local-executor-session-id");
    let session_id = match tokio::fs::read_to_string(session_id_file).await {
        Ok(session_id) => Some(session_id.trim().to_string()).filter(|id| !id.is_empty()),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => None,
        Err(error) => {
            crate::diagnostics::event(
                "executor_legacy_session_id_unavailable",
                serde_json::json!({ "kind": format!("{:?}", error.kind()) }),
            );
            None
        }
    };
    Ok(Some(ExecutorRecord {
        pid: legacy.pid,
        url: legacy.url,
        retirement_supported: false,
        session_id,
        process_identity: read_process_identity(legacy.pid).await,
    }))
}

pub(super) async fn remove_state(state_file: &Path) {
    for path in [
        state_file.with_file_name("local-executor.json"),
        state_file.with_file_name("local-executor-session-id"),
    ] {
        if let Err(error) = tokio::fs::remove_file(&path).await
            && error.kind() != std::io::ErrorKind::NotFound
        {
            crate::diagnostics::event(
                "executor_legacy_state_cleanup_failed",
                serde_json::json!({ "kind": format!("{:?}", error.kind()) }),
            );
        }
    }
}
