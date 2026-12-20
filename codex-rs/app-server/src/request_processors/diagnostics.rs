use codex_app_server_protocol::ServerDiagnosticsGauge;
use codex_app_server_protocol::ServerDiagnosticsProcess;
use codex_app_server_protocol::ServerDiagnosticsResponse;

pub(crate) fn read_server_diagnostics() -> ServerDiagnosticsResponse {
    let diagnostics = codex_diagnostics::snapshot();
    let mut gauges = diagnostics
        .gauges
        .into_iter()
        .map(|gauge| ServerDiagnosticsGauge {
            name: gauge.name.to_string(),
            value: gauge.value,
        })
        .collect::<Vec<_>>();
    gauges.extend(read_allocator_gauges());

    ServerDiagnosticsResponse {
        process: ServerDiagnosticsProcess {
            id: diagnostics.process.id,
            resident_memory_bytes: diagnostics.process.resident_memory_bytes,
            physical_footprint_bytes: diagnostics.process.physical_footprint_bytes,
        },
        gauges,
    }
}

#[cfg(all(
    target_os = "linux",
    target_env = "musl",
    any(target_arch = "x86_64", target_arch = "aarch64")
))]
fn read_allocator_gauges() -> Vec<ServerDiagnosticsGauge> {
    use tikv_jemalloc_ctl::{epoch, stats};

    let Ok(epoch) = epoch::mib() else {
        return Vec::new();
    };
    if epoch.advance().is_err() {
        return Vec::new();
    }

    [
        ("jemalloc.allocated_bytes", stats::allocated::read()),
        ("jemalloc.active_bytes", stats::active::read()),
        ("jemalloc.resident_bytes", stats::resident::read()),
        ("jemalloc.retained_bytes", stats::retained::read()),
        ("jemalloc.metadata_bytes", stats::metadata::read()),
    ]
    .into_iter()
    .filter_map(|(name, value)| {
        value.ok().map(|value| ServerDiagnosticsGauge {
            name: name.to_string(),
            value: value as u64,
        })
    })
    .collect()
}

#[cfg(not(all(
    target_os = "linux",
    target_env = "musl",
    any(target_arch = "x86_64", target_arch = "aarch64")
)))]
fn read_allocator_gauges() -> Vec<ServerDiagnosticsGauge> {
    Vec::new()
}
