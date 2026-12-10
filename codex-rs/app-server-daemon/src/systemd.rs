//! Installs the Linux user service that starts the managed daemon before login.

use std::os::unix::ffi::OsStrExt;
use std::path::Path;
use std::path::PathBuf;
use std::process::Stdio;

use anyhow::Context;
use anyhow::Result;
use anyhow::anyhow;
use codex_app_server_transport::APP_SERVER_PROFILE_ENV_VAR;
use tokio::process::Command;

pub(crate) async fn install_and_enable(
    codex_bin: &Path,
    codex_home: &Path,
    profile: Option<String>,
) -> Result<()> {
    let uid = unsafe { libc::geteuid() };
    let service_name = service_name(codex_home, profile.as_deref());
    let config_dir = user_config_dir()?;
    let service_dir = config_dir.join("systemd/user");
    tokio::fs::create_dir_all(&service_dir)
        .await
        .with_context(|| {
            format!(
                "failed to create systemd user unit directory {}",
                service_dir.display()
            )
        })?;
    let service_path = service_dir.join(&service_name);
    let contents = render_unit(codex_bin, codex_home, profile.as_deref())?;
    tokio::fs::write(&service_path, contents)
        .await
        .with_context(|| {
            format!(
                "failed to write systemd user unit {}",
                service_path.display()
            )
        })?;

    run("loginctl", &["enable-linger", &uid.to_string()])
        .await
        .context(
            "failed to enable systemd user lingering; before-login daemon startup requires this",
        )?;
    run("systemctl", &["--user", "daemon-reload"]).await?;
    run("systemctl", &["--user", "enable", &service_name])
        .await
        .context("failed to enable the Codex systemd user service")?;
    Ok(())
}

pub(crate) async fn start_service() -> Result<()> {
    let codex_home =
        codex_utils_home_dir::find_codex_home().context("failed to resolve CODEX_HOME")?;
    let profile = std::env::var(APP_SERVER_PROFILE_ENV_VAR).ok();
    let service_name = service_name(codex_home.as_path(), profile.as_deref());
    run("systemctl", &["--user", "start", &service_name])
        .await
        .context("failed to start the Codex systemd user service")
}

fn service_name(codex_home: &Path, profile: Option<&str>) -> String {
    let mut identity = blake3::Hasher::new();
    identity.update(codex_home.as_os_str().as_bytes());
    identity.update(&[0]);
    identity.update(profile.unwrap_or_default().as_bytes());
    let digest = identity.finalize().to_hex();
    format!("codex-app-server@{}.service", &digest[..16])
}

fn user_config_dir() -> Result<PathBuf> {
    if let Some(path) = std::env::var_os("XDG_CONFIG_HOME") {
        return Ok(PathBuf::from(path));
    }
    let home = std::env::var_os("HOME").context("HOME is not set")?;
    Ok(PathBuf::from(home).join(".config"))
}

fn render_unit(codex_bin: &Path, codex_home: &Path, profile: Option<&str>) -> Result<String> {
    let codex_bin = quote_systemd(
        codex_bin
            .to_str()
            .context("managed Codex path must be UTF-8 for systemd")?,
    )?;
    let codex_home = codex_home
        .to_str()
        .context("CODEX_HOME must be UTF-8 for systemd")?;
    let codex_home = quote_systemd(&format!("CODEX_HOME={codex_home}"))?;
    let profile = profile
        .filter(|profile| !profile.is_empty())
        .map(|profile| quote_systemd(&format!("CODEX_PROFILE={profile}")))
        .transpose()?;
    let mut unit = format!(
        "[Unit]\nDescription=Codex managed app server\n\n\
         [Service]\nType=oneshot\nRemainAfterExit=yes\nTimeoutStartSec=45s\nTimeoutStopSec=7min\n\
         ExecStart={codex_bin} app-server daemon start\nExecStop={codex_bin} app-server daemon stop\n\
         Environment={codex_home}\n"
    );
    if let Some(profile) = profile {
        unit.push_str(&format!("Environment={profile}\n"));
    }
    unit.push_str("\n[Install]\nWantedBy=default.target\n");
    Ok(unit)
}

fn quote_systemd(value: &str) -> Result<String> {
    if value.contains(['\n', '\r', '\0']) {
        return Err(anyhow!(
            "systemd unit values cannot contain line breaks or NUL bytes"
        ));
    }
    let escaped = value
        .replace('%', "%%")
        .replace('\\', "\\\\")
        .replace('"', "\\\"");
    Ok(format!("\"{escaped}\""))
}

async fn run(program: &str, args: &[&str]) -> Result<()> {
    let output = Command::new(program)
        .args(args)
        .stdin(Stdio::inherit())
        .output()
        .await
        .with_context(|| format!("failed to run {program} {}", args.join(" ")))?;
    if output.status.success() {
        return Ok(());
    }
    Err(anyhow!(
        "{program} {} failed with {}: {}",
        args.join(" "),
        output.status,
        String::from_utf8_lossy(&output.stderr).trim()
    ))
}

#[cfg(test)]
#[path = "systemd_tests.rs"]
mod tests;
