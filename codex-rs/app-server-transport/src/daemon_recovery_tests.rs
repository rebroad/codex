use super::RecoverySnapshot;
use super::read_snapshot;
use super::write_snapshot;
use codex_protocol::turn_input::SuspendedExecutorProcess;
use pretty_assertions::assert_eq;
use std::collections::BTreeMap;
use std::collections::BTreeSet;

#[test]
fn snapshot_round_trips_background_processes_for_loaded_threads() -> std::io::Result<()> {
    let temp_dir = tempfile::tempdir()?;
    let path = temp_dir.path().join("recovery.json");
    let thread_id = "019c6e27-e55b-73d1-87d8-4e01f1f75043";
    let process = SuspendedExecutorProcess {
        unified_process_id: 17,
        call_id: "call-17".to_string(),
        environment_id: "local".to_string(),
        executor_url: Some("ws://127.0.0.1:1234".to_string()),
        exec_server_process_id: "process-17".to_string(),
        exec_server_session_id: "session-17".to_string(),
        after_seq: 42,
        command: "tail -f build.log".to_string(),
        cwd: "/workspace".to_string(),
        tty: false,
        terminal_permissions: None,
    };
    let snapshot = RecoverySnapshot {
        loaded: BTreeSet::from([thread_id.to_string()]),
        background_processes: BTreeMap::from([(thread_id.to_string(), vec![process.clone()])]),
        ..Default::default()
    };

    write_snapshot(&path, &snapshot)?;

    assert_eq!(
        read_snapshot(&path)?.background_processes[thread_id],
        [process]
    );
    Ok(())
}
