use std::fs;
use std::path::Path;
use std::path::PathBuf;

use serde_json::json;

use super::move_cache_diagnostics_for_rollout;
use super::remove_cache_diagnostics_for_rollout;
use super::write_cache_diagnostics;

fn diagnostics_directory(rollout: &Path) -> PathBuf {
    let name = rollout.file_name().unwrap().to_string_lossy();
    rollout.with_file_name(format!("{name}.cache-diagnostics"))
}

fn legacy_sidecar(rollout: &Path) -> PathBuf {
    let name = rollout.file_name().unwrap().to_string_lossy();
    rollout.with_file_name(format!("{name}.cache-diagnostics.json"))
}

fn read_records(directory: &Path) -> Vec<serde_json::Value> {
    let mut paths = fs::read_dir(directory)
        .expect("read diagnostics directory")
        .map(|entry| entry.expect("read diagnostics entry").path())
        .collect::<Vec<_>>();
    paths.sort();
    paths
        .into_iter()
        .map(|path| {
            serde_json::from_slice(&fs::read(path).expect("read diagnostics record"))
                .expect("parse diagnostics record")
        })
        .collect()
}

#[test]
fn diagnostics_are_written_and_removed_beside_rollout() {
    let directory = tempfile::tempdir().expect("create temp directory");
    let rollout = directory
        .path()
        .join("rollout-2026-10-13T13-48-55-01a1354f-0dc5-7463-940b-c320980efc69.jsonl");
    let sidecar = diagnostics_directory(&rollout);

    write_cache_diagnostics(
        &rollout,
        &json!({ "cache_key": "key", "fingerprint": "abc" }),
    )
    .expect("write diagnostics");
    assert_eq!(
        read_records(&sidecar),
        vec![json!({ "cache_key": "key", "fingerprint": "abc" })]
    );

    remove_cache_diagnostics_for_rollout(&rollout).expect("remove sidecars");
    assert!(!sidecar.exists());
    remove_cache_diagnostics_for_rollout(&rollout).expect("missing sidecars are fine");
}

#[test]
fn diagnostics_move_with_rollout() {
    let directory = tempfile::tempdir().expect("create temp directory");
    let source_dir = directory.path().join("source");
    let destination_dir = directory.path().join("destination");
    fs::create_dir_all(&source_dir).expect("create source directory");
    fs::create_dir_all(&destination_dir).expect("create destination directory");
    let rollout_name = "rollout-2026-10-13T13-48-55-01a1354f-0dc5-7463-940b-c320980efc69.jsonl";
    let source = source_dir.join(rollout_name);
    let destination = destination_dir.join(rollout_name);
    write_cache_diagnostics(&source, &json!({ "cache_key": "key" })).expect("write diagnostics");
    fs::write(&source, "rollout").expect("create rollout");
    fs::rename(&source, &destination).expect("move rollout");

    move_cache_diagnostics_for_rollout(&source, &destination).expect("move diagnostics");

    let source_sidecar = diagnostics_directory(&source);
    let destination_sidecar = diagnostics_directory(&destination);
    assert!(!source_sidecar.exists());
    assert_eq!(
        read_records(&destination_sidecar),
        vec![json!({ "cache_key": "key" })]
    );
}

#[test]
fn diagnostics_preserve_legacy_sidecar_when_writing_new_records() {
    let directory = tempfile::tempdir().expect("create temp directory");
    let rollout = directory
        .path()
        .join("rollout-2026-10-13T13-48-55-01a1354f-0dc5-7463-940b-c320980efc69.jsonl");
    let legacy = legacy_sidecar(&rollout);
    fs::write(&legacy, r#"{"response_id":"older"}"#).expect("write legacy sidecar");

    write_cache_diagnostics(&rollout, &json!({ "response_id": "newer" }))
        .expect("write diagnostics");

    assert_eq!(
        fs::read_to_string(&legacy).expect("read legacy sidecar"),
        r#"{"response_id":"older"}"#
    );
    assert_eq!(
        read_records(&diagnostics_directory(&rollout)),
        vec![json!({ "response_id": "newer" })]
    );
}
