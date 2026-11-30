use std::collections::BTreeMap;
use std::path::PathBuf;

use codex_protocol::protocol::FileChange;
use pretty_assertions::assert_eq;

use super::file_changes_between;

#[test]
fn file_changes_between_reports_added_updated_and_deleted_text_files() {
    let before = BTreeMap::from([
        (PathBuf::from("deleted.txt"), Some(b"gone\n".to_vec())),
        (PathBuf::from("updated.txt"), Some(b"before\n".to_vec())),
    ]);
    let after = BTreeMap::from([
        (PathBuf::from("added.txt"), Some(b"new\n".to_vec())),
        (PathBuf::from("updated.txt"), Some(b"after\n".to_vec())),
    ]);

    let changes = file_changes_between(&before, &after);

    assert_eq!(
        changes,
        [
            (
                PathBuf::from("added.txt"),
                FileChange::Add {
                    content: "new\n".to_string(),
                },
            ),
            (
                PathBuf::from("deleted.txt"),
                FileChange::Delete {
                    content: "gone\n".to_string(),
                },
            ),
            (
                PathBuf::from("updated.txt"),
                FileChange::Update {
                    unified_diff:
                        "--- a/updated.txt\n+++ b/updated.txt\n@@ -1 +1 @@\n-before\n+after\n"
                            .to_string(),
                    move_path: None,
                },
            ),
        ]
        .into(),
    );
}

#[test]
fn file_changes_between_skips_identical_and_binary_files() {
    let before = BTreeMap::from([
        (PathBuf::from("same.txt"), Some(b"same\n".to_vec())),
        (PathBuf::from("binary.bin"), Some([0, 1, 2].to_vec())),
    ]);
    let after = BTreeMap::from([
        (PathBuf::from("same.txt"), Some(b"same\n".to_vec())),
        (PathBuf::from("binary.bin"), Some([0, 4, 5].to_vec())),
    ]);

    assert!(file_changes_between(&before, &after).is_empty());
}

#[test]
fn file_changes_between_does_not_infer_changes_for_unknown_file_contents() {
    let before = BTreeMap::from([
        (PathBuf::from("large.txt"), None),
        (PathBuf::from("gone.txt"), None),
    ]);
    let after = BTreeMap::from([(PathBuf::from("large.txt"), Some(b"now small\n".to_vec()))]);

    assert!(file_changes_between(&before, &after).is_empty());
}
