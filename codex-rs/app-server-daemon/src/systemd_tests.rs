use std::path::Path;

use super::render_unit;
use super::service_name;

#[test]
fn unit_starts_and_stops_managed_daemon_with_reboot_handoff_time() {
    let unit = render_unit(
        Path::new("/home/example/.codex/packages/current/codex"),
        Path::new("/home/example/.codex"),
        Some("work"),
    )
    .expect("render unit");

    assert!(unit.contains("Type=oneshot\nRemainAfterExit=yes"));
    assert!(unit.contains("TimeoutStopSec=7min"));
    assert!(unit.contains("app-server daemon start"));
    assert!(unit.contains("app-server daemon stop"));
    assert!(unit.contains("Environment=\"CODEX_PROFILE=work\""));
    assert!(unit.contains("WantedBy=default.target"));
}

#[test]
fn unit_values_escape_systemd_specifiers_and_quotes() {
    let unit = render_unit(
        Path::new("/home/example/codex%"),
        Path::new("/home/example/with\"quote"),
        None,
    )
    .expect("render unit");

    assert!(unit.contains("codex%%\" app-server daemon start"));
    assert!(unit.contains("Environment=\"CODEX_HOME=/home/example/with\\\"quote\""));
}

#[test]
fn unit_rejects_line_breaks_in_environment_values() {
    let err = render_unit(
        Path::new("/home/example/codex"),
        Path::new("/home/example/.codex\n[Service]"),
        None,
    )
    .expect_err("line break must not inject unit directives");

    assert!(err.to_string().contains("line breaks"));
}

#[test]
fn service_names_are_profile_scoped() {
    let home = Path::new("/home/example/.codex");
    assert_eq!(service_name(home, None), service_name(home, Some("")));
    assert_eq!(
        service_name(home, Some("work")),
        service_name(home, Some("work"))
    );
    assert_ne!(
        service_name(home, Some("work")),
        service_name(home, Some("personal"))
    );
    assert_ne!(
        service_name(home, None),
        service_name(Path::new("/home/example/other-codex"), None)
    );
}
