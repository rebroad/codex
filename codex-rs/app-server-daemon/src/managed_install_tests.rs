use pretty_assertions::assert_eq;

use super::ExecutableIdentity;
use super::executable_content_digest;
use super::parse_codex_version;
use std::io::Write;
use std::path::Path;

#[test]
fn parses_codex_cli_version_output() {
    assert_eq!(
        parse_codex_version("codex 1.2.3\n").expect("version"),
        "1.2.3"
    );
}

#[test]
fn rejects_malformed_codex_cli_version_output() {
    assert!(parse_codex_version("codex\n").is_err());
}

#[test]
fn executable_identity_uses_version_and_path() {
    let identity = ExecutableIdentity::new("1.2.3".to_string(), Path::new("/first/codex"));
    let same_version = ExecutableIdentity::new("1.2.3".to_string(), Path::new("/second/codex"));
    let different_version = ExecutableIdentity::new("1.2.4".to_string(), Path::new("/first/codex"));

    assert_ne!(identity, same_version);
    assert!(identity.same_version(&same_version));
    assert!(!identity.same_version(&different_version));
}

#[tokio::test]
async fn app_server_pid_identity_includes_legacy_content_digest() {
    let mut executable = tempfile::NamedTempFile::new().expect("temporary executable");
    executable
        .write_all(b"codex app-server")
        .expect("write executable");
    let expected_digest = *blake3::hash(b"codex app-server").as_bytes();
    let mut identity = ExecutableIdentity::new("1.2.3".to_string(), Path::new("/codex"));
    identity.digest = Some(
        executable_content_digest(executable.path())
            .await
            .expect("digest"),
    );

    assert_eq!(identity.digest, Some(expected_digest));
    assert_eq!(
        serde_json::to_value(identity).expect("serialize identity")["digest"],
        serde_json::to_value(expected_digest).expect("serialize digest")
    );
}
