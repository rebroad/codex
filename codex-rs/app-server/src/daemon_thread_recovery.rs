//! Saves persistent root thread IDs and restores them through the shared internal resume path.
//! Recovery uses normal cold-resume semantics without delaying readiness for runtime loading.
//! Already-loaded runtimes remain owned by their current clients.

use std::io;
use std::path::PathBuf;
use std::time::Duration;

use codex_app_server_transport::daemon_recovery;
use codex_app_server_transport::daemon_recovery::RecoverySnapshot;

pub(crate) async fn snapshot(
    path: PathBuf,
    saved: daemon_recovery::RecoverySnapshot,
) -> io::Result<()> {
    // A forced exit must not wait for file I/O in Tokio's blocking pool.
    let (result_tx, result_rx) = tokio::sync::oneshot::channel();
    std::thread::Builder::new()
        .name("daemon-snapshot".into())
        .spawn(move || {
            let result = daemon_recovery::write_snapshot(&path, &saved);
            let _ = result_tx.send(result);
        })?;
    result_rx.await.map_err(io::Error::other)?
}

/// Restore a handoff in the background and consume it only after all candidates load.
pub(crate) async fn start_recovery(
    path: PathBuf,
    processor: std::sync::Arc<crate::message_processor::MessageProcessor>,
) -> io::Result<tokio::task::JoinHandle<()>> {
    let candidates = tokio::task::spawn_blocking({
        let path = path.clone();
        move || daemon_recovery::read_snapshot(&path)
    })
    .await
    .map_err(io::Error::other)?;
    let candidates = match candidates {
        Ok(candidates) => {
            tracing::info!(path = %path.display(), loaded_threads = candidates.loaded.len(), interrupted_turns = candidates.interrupted.len(), background_processes = candidates.background_processes.values().map(Vec::len).sum::<usize>(), "loaded daemon handoff snapshot");
            candidates
        }
        Err(err) if err.kind() == io::ErrorKind::InvalidData => {
            tracing::warn!(path = %path.display(), %err, "discarding invalid daemon recovery snapshot");
            match tokio::fs::remove_file(&path).await {
                Ok(()) => {}
                Err(remove_err) if remove_err.kind() == io::ErrorKind::NotFound => {}
                Err(remove_err) => return Err(remove_err),
            }
            RecoverySnapshot::default()
        }
        Err(err) => {
            tracing::error!(path = %path.display(), %err, "failed to read daemon handoff snapshot");
            return Err(err);
        }
    };
    Ok(tokio::spawn(async move {
        tracing::info!("starting daemon handoff recovery");
        let mut candidates = candidates;
        loop {
            let remaining = processor.restore_daemon_threads(candidates).await;
            if remaining.loaded.is_empty() {
                break;
            }
            tracing::warn!(
                path = %path.display(),
                retrying_threads = remaining.loaded.len(),
                retrying_interrupted_turns = remaining.interrupted.len(),
                "daemon handoff recovery is incomplete; retrying unresolved threads"
            );
            if let Err(err) = snapshot(path.clone(), remaining.clone()).await {
                tracing::error!(path = %path.display(), %err, "failed to persist unresolved daemon handoff candidates");
                return;
            }
            candidates = remaining;
            tokio::time::sleep(Duration::from_secs(1)).await;
        }
        if let Err(err) = snapshot(path.clone(), RecoverySnapshot::default()).await {
            tracing::error!(path = %path.display(), %err, "failed to mark daemon handoff recovery complete");
            return;
        }
        if let Err(err) = std::fs::remove_file(&path)
            && err.kind() != io::ErrorKind::NotFound
        {
            tracing::warn!(path = %path.display(), %err, "failed to clear restored daemon recovery snapshot");
        } else {
            tracing::info!(path = %path.display(), "consumed daemon handoff snapshot after recovery pass");
        }
    }))
}
