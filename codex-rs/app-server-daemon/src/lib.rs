//! Managed app-server lifecycle, serialized across CLI invocations and the updater.

mod backend;
mod background_command;
#[cfg(windows)]
pub use backend::windows::DetachedLaunchRestricted;
#[cfg(windows)]
pub use backend::windows::is_elevated;
#[cfg(windows)]
use backend::windows::try_lock_file;
mod client;
mod diagnostics;
mod install_lock;
mod launch;
pub use launch::restart_with_features;
pub use launch::start_with_features;
mod managed_install;
mod prepare_install;
pub use prepare_install::InstallRequest;
pub use prepare_install::update_from_cli;
mod remote_control_client;
mod settings;
#[cfg(target_os = "linux")]
mod systemd;
pub mod telemetry;
mod thread_recovery;
mod update_loop;

use std::collections::BTreeMap;
use std::io::Write;
use std::path::Path;
use std::path::PathBuf;
use std::process::Stdio;
use std::time::Duration;

use anyhow::Context;
use anyhow::Result;
use anyhow::anyhow;
pub use backend::BackendKind;
use backend::BackendPaths;
use codex_app_server_protocol::RemoteControlConnectionStatus;
use codex_app_server_protocol::RemoteControlPairingStartResponse;
use codex_app_server_transport::APP_SERVER_PROFILE_ENV_VAR;
use codex_app_server_transport::app_server_control_socket_path;
use codex_utils_home_dir::find_codex_home;
use managed_install::managed_codex_bin;
#[cfg(any(unix, windows))]
use managed_install::managed_codex_version;
use serde::Serialize;
use settings::DaemonSettings;
use settings::MAX_SHUTDOWN_GRACE_SECONDS;
use tokio::process::Command;
use tokio::time::sleep;

const START_POLL_INTERVAL: Duration = Duration::from_millis(50);
const START_TIMEOUT: Duration = Duration::from_secs(10);
// Leave room for the longest graceful stop, forced-exit check, and restart.
const OPERATION_LOCK_TIMEOUT: Duration =
    Duration::from_secs(MAX_SHUTDOWN_GRACE_SECONDS as u64 + 75);
const LEGACY_PID_FILE_NAME: &str = "app-server.pid";
const LEGACY_UPDATE_PID_FILE_NAME: &str = "app-server-updater.pid";
const DAEMON_PID_FILE_NAME: &str = "daemon.pid";
const DAEMON_UPDATE_PID_FILE_NAME: &str = "daemon-updater.pid";
const OPERATION_LOCK_FILE_NAME: &str = "daemon.lock";
const SETTINGS_FILE_NAME: &str = "settings.json";
const STATE_DIR_NAME: &str = "app-server-daemon";

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LifecycleCommand {
    Start,
    Restart {
        feature_overrides: BTreeMap<String, bool>,
    },
    #[cfg(unix)]
    RestartIfIdle,
    Stop,
    Version,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum LifecycleStatus {
    AlreadyRunning,
    Started,
    Restarted,
    Stopped,
    NotRunning,
    Running,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct LifecycleOutput {
    pub status: LifecycleStatus,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub backend: Option<BackendKind>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub pid: Option<u32>,
    pub managed_codex_path: PathBuf,
    pub managed_codex_version: Option<String>,
    pub socket_path: PathBuf,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cli_version: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub app_server_version: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct BootstrapOptions {
    pub remote_control_enabled: bool,
}

/// Passively probes an existing app-server socket and returns its reported
/// app-server version.
pub async fn probe_app_server_version(socket_path: &Path) -> Result<String> {
    Ok(client::probe(socket_path).await?.app_server_version)
}

/// Reload mutable configuration on an already-running app-server.
pub async fn reload_config_at_socket(socket_path: &Path) -> Result<()> {
    ensure_supported_platform()?;
    remote_control_client::reload_config(socket_path).await
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum BootstrapStatus {
    Bootstrapped,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct BootstrapOutput {
    pub status: BootstrapStatus,
    pub backend: BackendKind,
    pub auto_update_enabled: bool,
    pub remote_control_enabled: bool,
    pub managed_codex_path: PathBuf,
    pub managed_codex_version: Option<String>,
    pub socket_path: PathBuf,
    pub cli_version: String,
    pub app_server_version: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum UpdateStatus {
    Updated,
    NoUpdate,
    Unsupported,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UpdateOutput {
    pub status: UpdateStatus,
    pub managed_codex_path: PathBuf,
    pub installed_version: Option<String>,
    pub running_version: Option<String>,
    pub message: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(untagged)]
pub enum RemoteControlStartOutput {
    Bootstrap(BootstrapOutput),
    Start(LifecycleOutput),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RemoteControlReadyStatus {
    pub status: RemoteControlConnectionStatus,
    pub server_name: String,
    pub environment_id: Option<String>,
    pub timed_out: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RemoteControlReadyOutput {
    pub daemon: RemoteControlStartOutput,
    pub remote_control: RemoteControlReadyStatus,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RemoteControlMode {
    Enabled,
    Disabled,
}

impl RemoteControlMode {
    fn is_enabled(self) -> bool {
        matches!(self, Self::Enabled)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum RemoteControlStatus {
    Enabled,
    Disabled,
    AlreadyEnabled,
    AlreadyDisabled,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RemoteControlOutput {
    pub status: RemoteControlStatus,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub backend: Option<BackendKind>,
    pub remote_control_enabled: bool,
    pub socket_path: PathBuf,
    pub cli_version: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub app_server_version: Option<String>,
}

#[cfg(any(unix, windows))]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum RestartIfRunningOutcome {
    Busy,
    NotRunning,
    NotReady,
    AlreadyCurrent,
    Restarted,
}

#[cfg(any(unix, windows))]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum RestartMode {
    IfVersionChanged,
    IfBinaryOrVersionChanged,
    Always,
}

#[cfg(any(unix, windows))]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum UpdaterRefreshMode {
    None,
    ReexecIfManagedBinaryChanged,
}

#[cfg(any(unix, windows))]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum RestartDecision {
    NotReady,
    AlreadyCurrent,
    Restart,
}

pub async fn run(command: LifecycleCommand) -> Result<LifecycleOutput> {
    ensure_supported_platform()?;
    #[cfg(windows)]
    if matches!(
        command,
        LifecycleCommand::Start | LifecycleCommand::Restart { .. }
    ) {
        backend::windows::ensure_not_elevated()?;
    }
    // Keep daemon package preparation off callers' async stack frames.
    Box::pin(Daemon::from_environment()?.run(command)).await
}

/// Restarts the managed app-server in a detached lifecycle worker.
///
/// The worker owns shutdown and replacement startup, so a TUI disconnect or
/// exit cannot strand the daemon after the old server has stopped.
pub async fn restart_detached(
    feature_overrides: BTreeMap<String, bool>,
) -> Result<LifecycleOutput> {
    ensure_supported_platform()?;
    #[cfg(windows)]
    backend::windows::ensure_not_elevated()?;
    let daemon = Daemon::from_environment()?;
    daemon.spawn_restart_worker(&feature_overrides).await?;
    let mut output = daemon.version().await?;
    let pid_record = tokio::fs::read(&daemon.pid_file)
        .await
        .context("failed to read replacement app-server PID record")?;
    let pid_record: serde_json::Value = serde_json::from_slice(&pid_record)
        .context("failed to parse replacement app-server PID record")?;
    output.pid = pid_record["pid"]
        .as_u64()
        .and_then(|pid| u32::try_from(pid).ok());
    anyhow::ensure!(
        output.pid.is_some(),
        "replacement app-server PID is missing"
    );
    output.status = LifecycleStatus::Restarted;
    Ok(output)
}

/// Keeps the detached restart worker alive while legacy exec-server generations retire.
#[cfg(unix)]
pub async fn wait_for_legacy_exec_server_retirement() -> Result<()> {
    ensure_supported_platform()?;
    let daemon = Daemon::from_environment()?;
    backend::ExecutorSupervisor::new(
        daemon.backend_codex_bin().to_path_buf(),
        daemon.pid_file.with_file_name("exec-server.json"),
    )
    .wait_for_legacy_retirements()
    .await
}

#[cfg(not(unix))]
pub async fn wait_for_legacy_exec_server_retirement() -> Result<()> {
    Ok(())
}

pub async fn bootstrap(options: BootstrapOptions) -> Result<BootstrapOutput> {
    ensure_supported_platform()?;
    #[cfg(windows)]
    backend::windows::ensure_not_elevated()?;
    Box::pin(Daemon::from_environment()?.bootstrap(options)).await
}

pub async fn ensure_remote_control_ready() -> Result<RemoteControlReadyOutput> {
    ensure_supported_platform()?;
    #[cfg(windows)]
    backend::windows::ensure_not_elevated()?;
    Box::pin(Daemon::from_environment()?.ensure_remote_control_ready()).await
}

pub async fn enable_remote_control_on_socket(
    socket_path: &Path,
    connect_timeout: Duration,
    connect_retry_delay: Duration,
) -> Result<RemoteControlReadyStatus> {
    ensure_supported_platform()?;
    remote_control_client::enable_remote_control_with_connect_retry(
        socket_path,
        connect_timeout,
        connect_retry_delay,
    )
    .await
}

/// Starts a manual pairing session through an already-running daemon app-server.
pub async fn start_remote_control_pairing() -> Result<RemoteControlPairingStartResponse> {
    ensure_supported_platform()?;
    let daemon = Daemon::from_environment()?;
    remote_control_client::start_pairing(&daemon.socket_path).await
}

pub async fn set_remote_control(mode: RemoteControlMode) -> Result<RemoteControlOutput> {
    ensure_supported_platform()?;
    #[cfg(windows)]
    backend::windows::ensure_not_elevated()?;
    Box::pin(Daemon::from_environment()?.set_remote_control(mode)).await
}

pub async fn run_pid_update_loop() -> Result<()> {
    ensure_supported_platform()?;
    #[cfg(windows)]
    backend::windows::ensure_not_elevated()?;
    update_loop::run().await
}

pub async fn update() -> Result<UpdateOutput> {
    ensure_supported_platform()?;
    #[cfg(windows)]
    backend::windows::ensure_not_elevated()?;
    anyhow::bail!(
        "daemon-managed updates are disabled; update the @reb.ai/codex package explicitly"
    )
}

#[cfg(any(unix, windows))]
fn ensure_supported_platform() -> Result<()> {
    Ok(())
}

#[cfg(not(any(unix, windows)))]
fn ensure_supported_platform() -> Result<()> {
    Err(anyhow!(
        "codex app-server daemon lifecycle is only supported on Unix and Windows platforms"
    ))
}

#[derive(Clone)]
struct Daemon {
    // Feature-aware TUI startup owns a live terminal. Direct lifecycle commands
    // must still report their diagnostics to stderr.
    log_diagnostics: bool,
    socket_path: PathBuf,
    pid_file: PathBuf,
    update_pid_file: PathBuf,
    operation_lock_file: PathBuf,
    settings_file: PathBuf,
    managed_codex_bin: PathBuf,
    invoking_codex_bin: Option<PathBuf>,
}

impl Daemon {
    fn from_environment() -> Result<Self> {
        let codex_home = find_codex_home().context("failed to resolve CODEX_HOME")?;
        let socket_path = app_server_control_socket_path(codex_home.as_path())?
            .as_path()
            .to_path_buf();
        let mut state_dir = codex_home.as_path().join(STATE_DIR_NAME);
        if let Ok(profile) = std::env::var(APP_SERVER_PROFILE_ENV_VAR)
            && !profile.is_empty()
        {
            state_dir = state_dir.join(profile);
        }
        let managed_codex_bin = managed_codex_bin(codex_home.as_path());
        // Old CLIs must not mistake a daemon-owned installation for their backend.
        let (pid_file, update_pid_file) =
            if managed_codex_bin.starts_with(codex_home.as_path().join("packages/standalone")) {
                (LEGACY_PID_FILE_NAME, LEGACY_UPDATE_PID_FILE_NAME)
            } else {
                (DAEMON_PID_FILE_NAME, DAEMON_UPDATE_PID_FILE_NAME)
            };
        Ok(Self {
            log_diagnostics: false,
            socket_path,
            pid_file: state_dir.join(pid_file),
            update_pid_file: state_dir.join(update_pid_file),
            operation_lock_file: state_dir.join(OPERATION_LOCK_FILE_NAME),
            settings_file: state_dir.join(SETTINGS_FILE_NAME),
            managed_codex_bin,
            invoking_codex_bin: std::env::current_exe().ok(),
        })
    }

    fn diagnostic(&self, message: std::fmt::Arguments<'_>) {
        if self.log_diagnostics {
            tracing::info!("{message}");
        } else {
            eprintln!("{message}");
        }
    }

    async fn spawn_restart_worker(&self, feature_overrides: &BTreeMap<String, bool>) -> Result<()> {
        let state_dir = self
            .pid_file
            .parent()
            .context("daemon pid path has no parent")?;
        codex_uds::prepare_private_socket_directory(state_dir)
            .await
            .with_context(|| {
                format!(
                    "failed to prepare daemon state directory {}",
                    state_dir.display()
                )
            })?;
        let log_path = state_dir.join("restart-worker.log");
        let mut log_options = std::fs::OpenOptions::new();
        log_options.create(true).append(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            log_options.mode(0o600);
        }
        let mut log = log_options
            .open(&log_path)
            .with_context(|| format!("failed to open restart worker log {}", log_path.display()))?;
        let log_for_child = log.try_clone().with_context(|| {
            format!("failed to clone restart worker log {}", log_path.display())
        })?;
        let executable = self
            .invoking_codex_bin
            .as_ref()
            .context("failed to resolve the current Codex executable")?;
        let mut command = Command::new(executable);
        command
            .args(["app-server", "daemon", "restart-worker"])
            .arg(serde_json::to_string(feature_overrides)?)
            .env_remove(crate::telemetry::HANDOFF_ENV)
            .stdin(Stdio::null())
            .stdout(Stdio::from(log_for_child.try_clone()?))
            .stderr(Stdio::from(log_for_child));
        crate::background_command::set_working_directory(command.as_std_mut(), state_dir)?;

        #[cfg(unix)]
        unsafe {
            command.pre_exec(|| {
                if libc::setsid() == -1 {
                    return Err(std::io::Error::last_os_error());
                }
                Ok(())
            });
        }

        #[cfg(windows)]
        {
            use windows_sys::Win32::System::Threading::CREATE_BREAKAWAY_FROM_JOB;
            use windows_sys::Win32::System::Threading::DETACHED_PROCESS;
            let workdir = state_dir.join("workdir");
            std::fs::create_dir_all(&workdir).with_context(|| {
                format!(
                    "failed to create restart worker working directory {}",
                    workdir.display()
                )
            })?;
            command.current_dir(workdir);
            command.creation_flags(DETACHED_PROCESS | CREATE_BREAKAWAY_FROM_JOB);
        }

        writeln!(log, "restart worker launch requested")?;
        log.flush()?;
        let mut child = match command.spawn() {
            Ok(child) => child,
            Err(err) => {
                writeln!(log, "restart worker spawn failed: {err:#}")?;
                log.flush()?;
                return Err(err).with_context(|| {
                    format!(
                        "failed to spawn detached restart worker using {}",
                        executable.display()
                    )
                });
            }
        };
        let worker_pid = child
            .id()
            .context("restart worker did not report a process ID")?;
        writeln!(log, "restart worker launched pid={worker_pid}")?;
        log.flush()?;

        let status = child
            .wait()
            .await
            .context("failed while waiting for detached restart worker")?;
        if !status.success() {
            anyhow::bail!(
                "detached restart worker pid {worker_pid} failed with {status}; see {}",
                log_path.display()
            );
        }
        Ok(())
    }

    fn recovery_file(&self) -> Result<PathBuf> {
        Ok(codex_app_server_transport::daemon_recovery_file_path(
            self.settings_file
                .parent()
                .and_then(Path::parent)
                .context("daemon settings path has no Codex home")?,
        ))
    }

    fn codex_home(&self) -> Result<PathBuf> {
        self.settings_file
            .parent()
            .and_then(Path::parent)
            .map(Path::to_path_buf)
            .context("daemon settings path has no Codex home")
    }

    // Call only after taking the operation lock: an explicit update may have
    // migrated the package and PID namespace while this command was waiting.
    fn current_installation(&self) -> Result<Self> {
        let managed_codex_bin = self.current_managed_codex_bin()?;
        let home = self
            .settings_file
            .parent()
            .and_then(Path::parent)
            .context("daemon settings path has no Codex home")?;
        let (pid, updater) = if managed_codex_bin.starts_with(home.join("packages/standalone")) {
            (LEGACY_PID_FILE_NAME, LEGACY_UPDATE_PID_FILE_NAME)
        } else {
            (DAEMON_PID_FILE_NAME, DAEMON_UPDATE_PID_FILE_NAME)
        };
        Ok(Self {
            managed_codex_bin,
            pid_file: self.pid_file.with_file_name(pid),
            update_pid_file: self.update_pid_file.with_file_name(updater),
            ..self.clone()
        })
    }

    async fn run(&self, command: LifecycleCommand) -> Result<LifecycleOutput> {
        if command == LifecycleCommand::Version {
            return self.version().await;
        }
        let _operation_lock = self.acquire_operation_lock().await?;
        let selected = self.current_installation()?;
        match command {
            LifecycleCommand::Start => selected.start(&BTreeMap::new()).await,
            LifecycleCommand::Restart { feature_overrides } => {
                selected.restart(&feature_overrides).await
            }
            #[cfg(unix)]
            LifecycleCommand::RestartIfIdle => selected.restart_if_idle().await,
            LifecycleCommand::Stop => {
                let output = selected.stop().await?;
                if let Err(err) = thread_recovery::discard_pending(&selected) {
                    eprintln!("warning: failed to clear saved threads after daemon stop: {err}");
                }
                Ok(output)
            }
            LifecycleCommand::Version => unreachable!(),
        }
    }

    async fn start(&self, feature_overrides: &BTreeMap<String, bool>) -> Result<LifecycleOutput> {
        let mut managed = self.clone();
        let mut settings = self.load_settings().await?;
        let (status, backend, pid, info) = if let Ok(info) = client::probe(&self.socket_path).await
        {
            (
                LifecycleStatus::AlreadyRunning,
                self.running_backend(&settings).await?,
                None,
                info,
            )
        } else if self.running_backend_instance(&settings).await?.is_some() {
            (
                LifecycleStatus::AlreadyRunning,
                Some(BackendKind::Pid),
                None,
                self.wait_until_ready().await?,
            )
        } else {
            // A fresh start must ignore snapshots left by older stop clients.
            if let Err(err) = thread_recovery::discard_pending(self) {
                self.diagnostic(format_args!(
                    "warning: failed to clear stale daemon recovery before start: {err}"
                ));
            }
            prepare_install::prepare(self, &settings).await?;
            managed.managed_codex_bin = self.current_managed_codex_bin()?;
            managed.ensure_managed_codex_bin()?;
            // Only a fresh launch may replace these settings. Keep them for restarts
            // and updates, without changing the user's config or a running daemon.
            if settings.feature_overrides != *feature_overrides {
                settings.feature_overrides = feature_overrides.clone();
                settings.save(&self.settings_file).await?;
            }
            let pid = managed.start_managed_backend(&settings).await?;
            (
                LifecycleStatus::Started,
                Some(BackendKind::Pid),
                pid,
                self.wait_until_ready().await?,
            )
        };
        if backend.is_some()
            && let Err(err) = managed.ensure_managed_updater(&settings).await
        {
            self.diagnostic(format_args!(
                "warning: failed to ensure managed updater after app-server start: {err:#}"
            ));
        }
        Ok(managed
            .output(status, backend, pid, Some(info.app_server_version))
            .await)
    }

    async fn restart_with_settings(&self, settings: DaemonSettings) -> Result<LifecycleOutput> {
        self.diagnostic(format_args!("restart phase=prepare_install"));
        if client::probe(&self.socket_path).await.is_ok()
            && self.running_backend(&settings).await?.is_none()
        {
            return Err(anyhow!(
                "app server is running but is not managed by codex app-server daemon"
            ));
        }
        prepare_install::prepare(self, &settings).await?;
        let mut managed = self.clone();
        managed.managed_codex_bin = self.current_managed_codex_bin()?;
        if !settings.auto_update_enabled {
            self.diagnostic(format_args!("restart phase=stop_updater"));
            backend::pid_update_loop_backend(self.backend_paths(&settings))
                .stop()
                .await?;
        }

        managed.ensure_managed_codex_bin()?;
        if let Some(backend) = self.running_backend_instance(&settings).await? {
            self.diagnostic(format_args!("restart phase=stop_app_server"));
            if let Err(err) = thread_recovery::discard_pending(self) {
                eprintln!("warning: failed to clear stale daemon recovery before restart: {err}");
            }
            backend
                .stop_with_grace(settings.shutdown_grace_seconds)
                .await?;
            self.diagnostic(format_args!("restart phase=app_server_stopped"));
            #[cfg(unix)]
            managed.rotate_managed_executor().await?;
        }

        // Persist changed launch settings only after the old process has stopped.
        // A failed or interrupted drain must not make an unapplied change look current.
        if self.load_settings().await? != settings {
            self.diagnostic(format_args!("restart phase=persist_settings"));
            settings.save(&self.settings_file).await?;
        }
        self.diagnostic(format_args!("restart phase=launch_replacement"));
        let pid = managed.start_managed_backend(&settings).await?;
        self.diagnostic(format_args!("restart phase=wait_until_ready"));
        let info = self.wait_until_ready().await?;
        self.diagnostic(format_args!("restart phase=replacement_ready"));
        if let Err(err) = managed.ensure_managed_updater(&settings).await {
            eprintln!(
                "warning: failed to ensure managed updater after app-server restart: {err:#}"
            );
        }
        Ok(managed
            .output(
                LifecycleStatus::Restarted,
                Some(BackendKind::Pid),
                pid,
                Some(info.app_server_version),
            )
            .await)
    }

    #[cfg(unix)]
    async fn restart_if_idle(&self) -> Result<LifecycleOutput> {
        let settings = self.load_settings().await?;
        if client::probe(&self.socket_path).await.is_ok()
            && self.running_backend(&settings).await?.is_none()
        {
            return Err(anyhow!(
                "app server is running but is not managed by codex app-server daemon"
            ));
        }

        let Some(backend) = self.running_backend_instance(&settings).await? else {
            return Ok(self
                .output(LifecycleStatus::NotRunning, None, None, None)
                .await);
        };

        prepare_install::prepare(self, &settings).await?;
        let mut managed = self.clone();
        managed.managed_codex_bin = self
            .invoking_codex_bin
            .as_deref()
            .filter(|codex_bin| codex_bin.is_file())
            .map(Path::to_path_buf)
            .unwrap_or(self.current_managed_codex_bin()?);
        managed.ensure_managed_codex_bin()?;

        if let Err(err) = thread_recovery::discard_pending(self) {
            eprintln!("warning: failed to clear stale daemon recovery before restart: {err}");
        }
        backend.stop_gracefully().await?;
        managed.rotate_managed_executor().await?;
        let pid = managed.start_managed_backend(&settings).await?;
        let info = managed.wait_until_ready().await?;
        if let Err(err) = managed.ensure_managed_updater(&settings).await {
            eprintln!(
                "warning: failed to ensure managed updater after app-server restart: {err:#}"
            );
        }
        Ok(managed
            .output(
                LifecycleStatus::Restarted,
                Some(BackendKind::Pid),
                pid,
                Some(info.app_server_version),
            )
            .await)
    }

    #[cfg(not(unix))]
    async fn restart_if_idle(&self) -> Result<LifecycleOutput> {
        Err(anyhow!(
            "restart-if-idle is only supported on Unix platforms"
        ))
    }

    #[cfg(any(unix, windows))]
    pub(crate) async fn try_restart_if_running(
        &self,
        mode: RestartMode,
        _updater_refresh_mode: UpdaterRefreshMode,
        managed_codex_bin: &Path,
    ) -> Result<RestartIfRunningOutcome> {
        let operation_lock = self.open_operation_lock_file().await?;
        if !try_lock_file(&operation_lock)? {
            return Ok(RestartIfRunningOutcome::Busy);
        }
        let settings = self.load_settings().await?;
        let outcome = if let Some(backend) = self.running_backend_instance(&settings).await? {
            let info = client::probe(&self.socket_path).await.ok();
            let managed_version = if info.is_some() {
                Some(managed_codex_version(managed_codex_bin).await?)
            } else {
                None
            };
            // The installer can retarget `current` while the updater waits for
            // this lock or probes the running server. Never restart from a
            // release that is no longer the selected latest-channel binary.
            if !self.is_stable_standalone_release()?
                || managed_install::resolved_managed_codex_bin(&self.current_managed_codex_bin()?)
                    .await
                    .ok()
                    .as_deref()
                    != Some(managed_codex_bin)
            {
                return Ok(RestartIfRunningOutcome::AlreadyCurrent);
            }
            let mode = if mode == RestartMode::IfBinaryOrVersionChanged {
                let managed_identity =
                    managed_install::executable_identity(managed_codex_bin).await?;
                if backend.running_executable_identity().await?.as_ref() == Some(&managed_identity)
                {
                    RestartMode::IfVersionChanged
                } else {
                    RestartMode::Always
                }
            } else {
                mode
            };
            match restart_decision(mode, info.as_ref(), managed_version.as_deref()) {
                RestartDecision::NotReady => {
                    diagnostics::event("daemon_not_ready", ());
                    return Ok(RestartIfRunningOutcome::NotReady);
                }
                RestartDecision::AlreadyCurrent => RestartIfRunningOutcome::AlreadyCurrent,
                RestartDecision::Restart => {
                    #[cfg(windows)]
                    backend::windows::ensure_detached_launch(managed_codex_bin)?;
                    if let Err(err) = thread_recovery::discard_pending(self) {
                        eprintln!(
                            "warning: failed to clear stale daemon recovery before update: {err}"
                        );
                    }
                    diagnostics::event(
                        "restart_requested",
                        serde_json::json!({
                                "shutdownGraceSeconds": settings.shutdown_grace_seconds,
                        }),
                    );
                    let started = std::time::Instant::now();
                    diagnostics::result(
                        "shutdown",
                        started,
                        backend
                            .stop_with_grace(settings.shutdown_grace_seconds)
                            .await,
                    )?;
                    let started = std::time::Instant::now();
                    diagnostics::result(
                        "replacement_launch",
                        started,
                        self.start_managed_backend_with_bin(&settings, managed_codex_bin)
                            .await,
                    )?;
                    let started = std::time::Instant::now();
                    diagnostics::result("readiness", started, self.wait_until_ready().await)?;
                    self.wait_until_remote_control_ready(&settings).await?;
                    RestartIfRunningOutcome::Restarted
                }
            }
        } else if client::probe(&self.socket_path).await.is_ok() {
            return Err(anyhow!(
                "app server is running but is not managed by codex app-server daemon"
            ));
        } else {
            diagnostics::event("daemon_not_running", ());
            RestartIfRunningOutcome::NotRunning
        };

        Ok(outcome)
    }

    async fn stop(&self) -> Result<LifecycleOutput> {
        let settings = DaemonSettings::load_for_stop(&self.settings_file).await;
        if let Some(backend) = self.running_backend_instance(&settings).await? {
            backend
                .stop_with_grace(settings.shutdown_grace_seconds)
                .await?;
            #[cfg(unix)]
            self.stop_managed_executor().await?;
            return Ok(self
                .output(
                    LifecycleStatus::Stopped,
                    Some(BackendKind::Pid),
                    /*pid*/ None,
                    /*app_server_version*/ None,
                )
                .await);
        }

        if client::probe(&self.socket_path).await.is_ok() {
            return Err(anyhow!(
                "app server is running but is not managed by codex app-server daemon"
            ));
        }

        #[cfg(unix)]
        self.stop_managed_executor().await?;

        Ok(self
            .output(
                LifecycleStatus::NotRunning,
                /*backend*/ None,
                /*pid*/ None,
                /*app_server_version*/ None,
            )
            .await)
    }

    async fn version(&self) -> Result<LifecycleOutput> {
        let settings = self.load_settings().await?;
        let info = client::probe(&self.socket_path).await?;
        Ok(self
            .output(
                LifecycleStatus::Running,
                self.running_backend(&settings).await?,
                /*pid*/ None,
                Some(info.app_server_version),
            )
            .await)
    }

    async fn wait_until_ready(&self) -> Result<client::ProbeInfo> {
        let deadline = tokio::time::Instant::now() + START_TIMEOUT;
        loop {
            match client::probe(&self.socket_path).await {
                Ok(info) => return Ok(info),
                Err(err) if tokio::time::Instant::now() < deadline => {
                    let _ = err;
                    sleep(START_POLL_INTERVAL).await;
                }
                Err(err) => {
                    let context = self.app_server_not_ready_context().await;
                    return Err(err).context(context);
                }
            }
        }
    }

    async fn wait_until_remote_control_ready(&self, settings: &DaemonSettings) -> Result<()> {
        if !settings.remote_control_enabled {
            return Ok(());
        }

        let status = remote_control_client::enable_remote_control_with_connect_retry(
            &self.socket_path,
            START_TIMEOUT,
            START_POLL_INTERVAL,
        )
        .await?;
        if remote_control_status_is_terminal_failure(&status) {
            let mut context = format!(
                "remote control did not become connected after app-server restart (status: {:?}, timed_out: {})",
                status.status, status.timed_out
            );
            self.append_daemon_app_server_context(&mut context).await;
            backend::append_stderr_log_tail_context(&self.pid_file, &mut context).await;
            return Err(anyhow!(context));
        }
        Ok(())
    }

    async fn app_server_not_ready_context(&self) -> String {
        let mut context = format!(
            "app server did not become ready on {}",
            self.socket_path.display()
        );
        self.append_daemon_app_server_context(&mut context).await;
        backend::append_stderr_log_tail_context(&self.pid_file, &mut context).await;
        context
    }

    async fn append_daemon_app_server_context(&self, context: &mut String) {
        let managed_codex_version = self
            .managed_codex_version_best_effort()
            .await
            .unwrap_or_else(|| "unknown".to_string());
        context.push_str(&format!(
            "\n\nDaemon used app-server:\n  path: {}\n  version: {managed_codex_version}",
            self.managed_codex_bin.display()
        ));
    }

    async fn bootstrap(&self, options: BootstrapOptions) -> Result<BootstrapOutput> {
        let output = {
            let _operation_lock = self.acquire_operation_lock().await?;
            self.current_installation()?
                .bootstrap_locked(options)
                .await?
        };
        #[cfg(target_os = "linux")]
        systemd::start_service().await?;
        Ok(output)
    }

    async fn ensure_remote_control_started(&self) -> Result<RemoteControlStartOutput> {
        let output = {
            let _operation_lock = self.acquire_operation_lock().await?;
            let selected = self.current_installation()?;
            let settings = selected.load_settings().await?;
            if selected.is_bootstrapped(&settings).await? {
                #[cfg(target_os = "linux")]
                systemd::install_and_enable(
                    &selected.managed_codex_bin,
                    &selected.codex_home()?,
                    std::env::var(APP_SERVER_PROFILE_ENV_VAR).ok(),
                )
                .await?;
                let _ = selected
                    .set_remote_control_locked(RemoteControlMode::Enabled)
                    .await?;
                RemoteControlStartOutput::Start(selected.start(&BTreeMap::new()).await?)
            } else {
                RemoteControlStartOutput::Bootstrap(
                    selected
                        .bootstrap_locked(BootstrapOptions {
                            remote_control_enabled: true,
                        })
                        .await?,
                )
            }
        };
        #[cfg(target_os = "linux")]
        systemd::start_service().await?;
        Ok(output)
    }

    async fn ensure_remote_control_ready(&self) -> Result<RemoteControlReadyOutput> {
        let daemon = self.ensure_remote_control_started().await?;
        let remote_control =
            remote_control_client::enable_remote_control(&self.socket_path).await?;
        Ok(RemoteControlReadyOutput {
            daemon,
            remote_control,
        })
    }

    async fn set_remote_control(&self, mode: RemoteControlMode) -> Result<RemoteControlOutput> {
        let _operation_lock = self.acquire_operation_lock().await?;
        self.current_installation()?
            .set_remote_control_locked(mode)
            .await
    }

    async fn set_remote_control_locked(
        &self,
        mode: RemoteControlMode,
    ) -> Result<RemoteControlOutput> {
        let previous_settings = self.load_settings().await?;
        let mut settings = previous_settings.clone();
        let remote_control_enabled = mode.is_enabled();
        let backend = self.running_backend_instance(&previous_settings).await?;

        if backend.is_none() && client::probe(&self.socket_path).await.is_ok() {
            return Err(anyhow!(
                "app server is running but is not managed by codex app-server daemon"
            ));
        }

        if settings.remote_control_enabled == remote_control_enabled {
            let info = if backend.is_some() {
                Some(self.wait_until_ready().await?)
            } else {
                None
            };
            if info.is_some() {
                match mode {
                    RemoteControlMode::Enabled => {
                        remote_control_client::enable_remote_control(&self.socket_path).await?;
                    }
                    RemoteControlMode::Disabled => {
                        remote_control_client::disable_remote_control(&self.socket_path).await?;
                    }
                }
            }
            return Ok(self.remote_control_output(
                already_remote_control_status(mode),
                backend.map(|_| BackendKind::Pid),
                remote_control_enabled,
                info.map(|info| info.app_server_version),
            ));
        }

        if backend.is_some() {
            self.ensure_managed_codex_bin()?;
        }
        settings.remote_control_enabled = remote_control_enabled;
        settings.save(&self.settings_file).await?;

        let app_server_version = if let Some(backend) = backend {
            if let Err(err) = thread_recovery::discard_pending(self) {
                eprintln!(
                    "warning: failed to clear stale recovery before remote-control restart: {err}"
                );
            }
            backend
                .stop_with_grace(settings.shutdown_grace_seconds)
                .await?;
            let _ = self.start_managed_backend(&settings).await?;
            let info = self.wait_until_ready().await?;
            if let Err(err) = self.ensure_managed_updater(&settings).await {
                eprintln!(
                    "warning: failed to ensure managed updater after remote-control change: {err:#}"
                );
            }
            Some(info.app_server_version)
        } else {
            None
        };

        Ok(self.remote_control_output(
            remote_control_status(mode),
            app_server_version.as_ref().map(|_| BackendKind::Pid),
            remote_control_enabled,
            app_server_version,
        ))
    }

    async fn bootstrap_locked(&self, options: BootstrapOptions) -> Result<BootstrapOutput> {
        let mut settings = self.load_settings().await?;
        settings.remote_control_enabled = options.remote_control_enabled;
        if client::probe(&self.socket_path).await.is_ok()
            && self.running_backend(&settings).await?.is_none()
        {
            return Err(anyhow!(
                "app server is running but is not managed by codex app-server daemon"
            ));
        }
        prepare_install::prepare(self, &settings).await?;
        let mut managed = self.clone();
        managed.managed_codex_bin = self.current_managed_codex_bin()?;
        managed.ensure_managed_codex_bin()?;
        settings.save(&self.settings_file).await?;

        backend::pid_update_loop_backend(self.backend_paths(&settings))
            .stop()
            .await?;
        if let Some(backend) = self.running_backend_instance(&settings).await? {
            if let Err(err) = thread_recovery::discard_pending(self) {
                eprintln!("warning: failed to clear stale daemon recovery before bootstrap: {err}");
            }
            backend
                .stop_with_grace(settings.shutdown_grace_seconds)
                .await?;
        }

        #[cfg(target_os = "linux")]
        systemd::install_and_enable(
            &managed.managed_codex_bin,
            &managed.codex_home()?,
            std::env::var(APP_SERVER_PROFILE_ENV_VAR).ok(),
        )
        .await?;
        let backend = backend::pid_backend(managed.backend_paths(&settings));
        backend.start().await?;
        let info = self.wait_until_ready().await?;
        let _ = managed.ensure_managed_updater(&settings).await?;
        self.wait_until_remote_control_ready(&settings).await?;
        let managed_codex_version = managed.managed_codex_version_best_effort().await;
        Ok(BootstrapOutput {
            status: BootstrapStatus::Bootstrapped,
            backend: BackendKind::Pid,
            auto_update_enabled: false,
            remote_control_enabled: settings.remote_control_enabled,
            managed_codex_path: managed.managed_codex_bin,
            managed_codex_version,
            socket_path: self.socket_path.clone(),
            cli_version: env!("CARGO_PKG_VERSION").to_string(),
            app_server_version: info.app_server_version,
        })
    }

    async fn running_backend(&self, settings: &DaemonSettings) -> Result<Option<BackendKind>> {
        Ok(self
            .running_backend_instance(settings)
            .await?
            .map(|_| BackendKind::Pid))
    }

    async fn running_backend_instance(
        &self,
        settings: &DaemonSettings,
    ) -> Result<Option<backend::PidBackend>> {
        let backend = backend::pid_backend(self.backend_paths(settings));
        if backend.is_starting_or_running().await? {
            return Ok(Some(backend));
        }
        Ok(None)
    }

    async fn start_managed_backend(&self, settings: &DaemonSettings) -> Result<Option<u32>> {
        self.start_managed_backend_with_bin(settings, self.backend_codex_bin())
            .await
    }

    async fn start_managed_backend_with_bin(
        &self,
        settings: &DaemonSettings,
        managed_codex_bin: &Path,
    ) -> Result<Option<u32>> {
        #[cfg(unix)]
        self.ensure_managed_executor(managed_codex_bin).await?;
        let backend =
            backend::pid_backend(self.backend_paths_with_bin(settings, managed_codex_bin));
        backend.start().await
    }

    async fn ensure_managed_updater(&self, settings: &DaemonSettings) -> Result<bool> {
        let updater = backend::pid_update_loop_backend(self.backend_paths(settings));
        updater.stop().await?;
        Ok(false)
    }

    fn is_stable_standalone_release(&self) -> Result<bool> {
        let codex_home = self
            .settings_file
            .parent()
            .and_then(Path::parent)
            .context("daemon settings path has no Codex home")?;
        Ok(managed_install::is_stable_standalone_release(
            codex_home,
            &self.current_managed_codex_bin()?,
        ))
    }

    fn current_managed_codex_bin(&self) -> Result<PathBuf> {
        // An installer can move a legacy binary into bin/ while this updater runs.
        let home = self
            .settings_file
            .parent()
            .and_then(Path::parent)
            .context("daemon settings path has no Codex home")?;
        Ok(managed_install::managed_codex_bin(home))
    }

    async fn is_bootstrapped(&self, settings: &DaemonSettings) -> Result<bool> {
        Ok(self.running_backend_instance(settings).await?.is_some())
    }

    fn ensure_managed_codex_bin(&self) -> Result<()> {
        let codex_bin = self.backend_codex_bin();
        if codex_bin.is_file() {
            #[cfg(windows)]
            backend::windows::ensure_detached_launch(codex_bin)?;
            return Ok(());
        }

        let managed_codex_path = self.managed_codex_bin.display();
        Err(anyhow!(
            "managed Codex install not found at {managed_codex_path}\n\n\
             This command requires the install managed by the package manager, because \
             the daemon starts app-server from that fixed path.\n\n\
             Install it with:\n  npm install -g @reb.ai/codex\n\n\
             Then rerun the command you just tried."
        ))
    }

    /// Prefer the CLI binary that invoked this daemon lifecycle command. A
    /// managed install is the fallback for callers that are not a CLI binary.
    fn backend_codex_bin(&self) -> &Path {
        if let Some(codex_bin) = self.invoking_codex_bin.as_deref().filter(|codex_bin| {
            let file_stem = codex_bin.file_stem().and_then(std::ffi::OsStr::to_str);
            codex_bin.is_file()
                && file_stem.is_some_and(|file_stem| {
                    file_stem == "codex"
                        || file_stem == "codex.chatgpt"
                        || file_stem
                            .strip_prefix("codex-")
                            .and_then(|suffix| suffix.chars().next())
                            .is_some_and(|first| first.is_ascii_digit())
                })
        }) {
            return codex_bin;
        }
        &self.managed_codex_bin
    }

    #[cfg(any(unix, windows))]
    async fn managed_codex_version_best_effort(&self) -> Option<String> {
        managed_codex_version(self.backend_codex_bin()).await.ok()
    }

    #[cfg(not(any(unix, windows)))]
    async fn managed_codex_version_best_effort(&self) -> Option<String> {
        None
    }

    fn backend_paths(&self, settings: &DaemonSettings) -> BackendPaths {
        self.backend_paths_with_bin(settings, self.backend_codex_bin())
    }

    fn backend_paths_with_bin(
        &self,
        settings: &DaemonSettings,
        managed_codex_bin: &Path,
    ) -> BackendPaths {
        BackendPaths {
            codex_bin: managed_codex_bin.to_path_buf(),
            pid_file: self.pid_file.clone(),
            update_pid_file: self.update_pid_file.clone(),
            remote_control_enabled: settings.remote_control_enabled,
            feature_overrides: settings.feature_overrides.clone(),
            executor_state_file: self.pid_file.with_file_name("exec-server.json"),
        }
    }

    #[cfg(unix)]
    async fn ensure_managed_executor(&self, codex_bin: &Path) -> Result<()> {
        backend::ExecutorSupervisor::new(
            codex_bin.to_path_buf(),
            self.pid_file.with_file_name("exec-server.json"),
        )
        .ensure_running()
        .await
        .map(|_| ())
    }

    #[cfg(unix)]
    async fn rotate_managed_executor(&self) -> Result<()> {
        backend::ExecutorSupervisor::new(
            self.backend_codex_bin().to_path_buf(),
            self.pid_file.with_file_name("exec-server.json"),
        )
        .rotate()
        .await
        .map(|_| ())
    }

    #[cfg(unix)]
    async fn stop_managed_executor(&self) -> Result<()> {
        backend::ExecutorSupervisor::new(
            self.backend_codex_bin().to_path_buf(),
            self.pid_file.with_file_name("exec-server.json"),
        )
        .stop()
        .await
    }

    async fn load_settings(&self) -> Result<DaemonSettings> {
        DaemonSettings::load(&self.settings_file).await
    }

    async fn acquire_operation_lock(&self) -> Result<tokio::fs::File> {
        let operation_lock = self.open_operation_lock_file().await?;
        let deadline = tokio::time::Instant::now() + OPERATION_LOCK_TIMEOUT;
        while !try_lock_file(&operation_lock)? {
            if tokio::time::Instant::now() >= deadline {
                return Err(anyhow!(
                    "timed out waiting for daemon operation lock {}",
                    self.operation_lock_file.display()
                ));
            }
            sleep(START_POLL_INTERVAL).await;
        }
        Ok(operation_lock)
    }

    async fn open_operation_lock_file(&self) -> Result<tokio::fs::File> {
        if let Some(parent) = self.operation_lock_file.parent() {
            #[cfg(unix)]
            if let Some(home) = parent.parent() {
                tokio::fs::create_dir_all(home).await?;
            }
            codex_uds::prepare_private_socket_directory(parent)
                .await
                .with_context(|| {
                    format!(
                        "failed to create daemon state directory {}",
                        parent.display()
                    )
                })?;
        }
        tokio::fs::OpenOptions::new()
            .create(true)
            .truncate(false)
            .write(true)
            .open(&self.operation_lock_file)
            .await
            .with_context(|| {
                format!(
                    "failed to open daemon operation lock {}",
                    self.operation_lock_file.display()
                )
            })
    }

    async fn output(
        &self,
        status: LifecycleStatus,
        backend: Option<BackendKind>,
        pid: Option<u32>,
        app_server_version: Option<String>,
    ) -> LifecycleOutput {
        let managed_codex_version = self.managed_codex_version_best_effort().await;
        LifecycleOutput {
            status,
            backend,
            pid,
            managed_codex_path: self.backend_codex_bin().to_path_buf(),
            managed_codex_version,
            socket_path: self.socket_path.clone(),
            cli_version: Some(env!("CARGO_PKG_VERSION").to_string()),
            app_server_version,
        }
    }

    fn remote_control_output(
        &self,
        status: RemoteControlStatus,
        backend: Option<BackendKind>,
        remote_control_enabled: bool,
        app_server_version: Option<String>,
    ) -> RemoteControlOutput {
        RemoteControlOutput {
            status,
            backend,
            remote_control_enabled,
            socket_path: self.socket_path.clone(),
            cli_version: env!("CARGO_PKG_VERSION").to_string(),
            app_server_version,
        }
    }
}

fn remote_control_status_is_terminal_failure(status: &RemoteControlReadyStatus) -> bool {
    matches!(
        status.status,
        RemoteControlConnectionStatus::Errored | RemoteControlConnectionStatus::Disabled
    )
}

fn remote_control_status(mode: RemoteControlMode) -> RemoteControlStatus {
    match mode {
        RemoteControlMode::Enabled => RemoteControlStatus::Enabled,
        RemoteControlMode::Disabled => RemoteControlStatus::Disabled,
    }
}

fn already_remote_control_status(mode: RemoteControlMode) -> RemoteControlStatus {
    match mode {
        RemoteControlMode::Enabled => RemoteControlStatus::AlreadyEnabled,
        RemoteControlMode::Disabled => RemoteControlStatus::AlreadyDisabled,
    }
}

#[cfg(any(unix, windows))]
fn restart_decision(
    mode: RestartMode,
    info: Option<&client::ProbeInfo>,
    managed_version: Option<&str>,
) -> RestartDecision {
    match (mode, info, managed_version) {
        (RestartMode::IfBinaryOrVersionChanged, _, _) => {
            unreachable!("binary comparison is resolved before restart decision")
        }
        (RestartMode::IfVersionChanged, None, _) => RestartDecision::NotReady,
        (RestartMode::IfVersionChanged, Some(info), Some(managed_version))
            if info.app_server_version == managed_version =>
        {
            RestartDecision::AlreadyCurrent
        }
        _ => RestartDecision::Restart,
    }
}

#[cfg(unix)]
fn try_lock_file(file: &tokio::fs::File) -> Result<bool> {
    use std::os::fd::AsRawFd;

    let result = unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) };
    if result == 0 {
        return Ok(true);
    }

    let err = std::io::Error::last_os_error();
    if err.raw_os_error() == Some(libc::EWOULDBLOCK) {
        return Ok(false);
    }
    if err.kind() == std::io::ErrorKind::Unsupported
        || err.raw_os_error() == Some(libc::ENOTSUP)
        || err.raw_os_error() == Some(libc::EOPNOTSUPP)
    {
        return Ok(true);
    }
    Err(err).context("failed to lock daemon operation")
}

#[cfg(not(any(unix, windows)))]
fn try_lock_file(_file: &tokio::fs::File) -> Result<bool> {
    Ok(true)
}

#[cfg(all(test, any(unix, windows)))]
mod tests {
    use pretty_assertions::assert_eq;
    use tempfile::TempDir;

    use super::BackendKind;
    use super::BootstrapOutput;
    use super::BootstrapStatus;
    use super::Daemon;
    use super::LifecycleOutput;
    use super::LifecycleStatus;
    use super::RemoteControlConnectionStatus;
    use super::RemoteControlReadyStatus;
    use super::RemoteControlStartOutput;
    use super::RemoteControlStatus;
    use super::RestartDecision;
    use super::RestartMode;
    use super::remote_control_status_is_terminal_failure;
    use super::restart_decision;
    use crate::client::ProbeInfo;
    #[cfg(unix)]
    use crate::settings::DaemonSettings;

    #[test]
    fn remote_control_status_uses_camel_case_json() {
        assert_eq!(
            serde_json::to_string(&RemoteControlStatus::AlreadyEnabled).expect("serialize"),
            "\"alreadyEnabled\""
        );
    }

    #[test]
    fn remote_control_start_accepts_connecting_status() {
        assert!(!remote_control_status_is_terminal_failure(
            &RemoteControlReadyStatus {
                status: RemoteControlConnectionStatus::Connecting,
                server_name: String::new(),
                environment_id: None,
                timed_out: true,
            }
        ));
        assert!(remote_control_status_is_terminal_failure(
            &RemoteControlReadyStatus {
                status: RemoteControlConnectionStatus::Errored,
                server_name: String::new(),
                environment_id: None,
                timed_out: true,
            }
        ));
        assert!(remote_control_status_is_terminal_failure(
            &RemoteControlReadyStatus {
                status: RemoteControlConnectionStatus::Disabled,
                server_name: String::new(),
                environment_id: None,
                timed_out: false,
            }
        ));
    }

    #[test]
    fn restart_decision_preserves_forced_refreshes() {
        let current_info = ProbeInfo {
            app_server_version: "0.1.0".to_string(),
        };

        assert_eq!(
            [
                restart_decision(
                    RestartMode::IfVersionChanged,
                    Some(&current_info),
                    Some("0.1.0"),
                ),
                restart_decision(
                    RestartMode::IfVersionChanged,
                    /*info*/ None,
                    /*managed_version*/ None,
                ),
                restart_decision(RestartMode::Always, Some(&current_info), Some("0.1.0")),
                restart_decision(
                    RestartMode::Always,
                    /*info*/ None,
                    /*managed_version*/ None,
                ),
            ],
            [
                RestartDecision::AlreadyCurrent,
                RestartDecision::NotReady,
                RestartDecision::Restart,
                RestartDecision::Restart,
            ]
        );
    }

    #[test]
    fn remote_control_start_output_serializes_inner_output_without_tag() {
        let lifecycle_output = LifecycleOutput {
            status: LifecycleStatus::AlreadyRunning,
            backend: Some(BackendKind::Pid),
            pid: None,
            managed_codex_path: "codex".into(),
            managed_codex_version: Some("1.2.3".to_string()),
            socket_path: "codex.sock".into(),
            cli_version: Some("1.2.3".to_string()),
            app_server_version: Some("1.2.4".to_string()),
        };
        let output = RemoteControlStartOutput::Start(lifecycle_output.clone());

        assert_eq!(
            serde_json::to_value(&lifecycle_output).expect("serialize"),
            serde_json::json!({
                "status": "alreadyRunning",
                "backend": "pid",
                "managedCodexPath": "codex",
                "managedCodexVersion": "1.2.3",
                "socketPath": "codex.sock",
                "cliVersion": "1.2.3",
                "appServerVersion": "1.2.4",
            })
        );
        assert_eq!(
            serde_json::to_value(output).expect("serialize"),
            serde_json::to_value(lifecycle_output).expect("serialize")
        );

        let bootstrap_output = BootstrapOutput {
            status: BootstrapStatus::Bootstrapped,
            backend: BackendKind::Pid,
            auto_update_enabled: false,
            remote_control_enabled: true,
            managed_codex_path: "codex".into(),
            managed_codex_version: Some("1.2.3".to_string()),
            socket_path: "codex.sock".into(),
            cli_version: "1.2.3".to_string(),
            app_server_version: "1.2.4".to_string(),
        };
        let output = RemoteControlStartOutput::Bootstrap(bootstrap_output.clone());

        assert_eq!(
            serde_json::to_value(&bootstrap_output).expect("serialize"),
            serde_json::json!({
                "status": "bootstrapped",
                "backend": "pid",
                "autoUpdateEnabled": false,
                "remoteControlEnabled": true,
                "managedCodexPath": "codex",
                "managedCodexVersion": "1.2.3",
                "socketPath": "codex.sock",
                "cliVersion": "1.2.3",
                "appServerVersion": "1.2.4",
            })
        );
        assert_eq!(
            serde_json::to_value(output).expect("serialize"),
            serde_json::to_value(bootstrap_output).expect("serialize")
        );
    }

    #[test]
    fn backend_prefers_invoking_cli_and_falls_back_for_non_cli_callers() {
        let home = TempDir::new().expect("home");
        let state = home.path().join("app-server-daemon");
        let invoking_codex_bin = home.path().join(".cargo/bin/codex");
        std::fs::create_dir_all(invoking_codex_bin.parent().expect("invoking bin parent"))
            .expect("invoking bin directory");
        std::fs::write(&invoking_codex_bin, b"local codex binary").expect("invoking binary");
        let managed_codex_bin = home.path().join("packages/standalone/current/codex");
        let mut daemon = Daemon {
            log_diagnostics: false,
            socket_path: home.path().join("server.sock"),
            pid_file: state.join(super::LEGACY_PID_FILE_NAME),
            update_pid_file: state.join(super::LEGACY_UPDATE_PID_FILE_NAME),
            operation_lock_file: state.join("daemon.lock"),
            settings_file: state.join("settings.json"),
            managed_codex_bin: managed_codex_bin.clone(),
            invoking_codex_bin: Some(invoking_codex_bin.clone()),
        };

        assert_eq!(daemon.backend_codex_bin(), invoking_codex_bin);
        assert!(daemon.ensure_managed_codex_bin().is_ok());
        assert_eq!(
            daemon.backend_paths(&DaemonSettings::default()).codex_bin,
            invoking_codex_bin
        );

        let versioned_codex_bin = home.path().join(".cargo/bin/codex-0.161.0-alpha.10-build");
        std::fs::write(&versioned_codex_bin, b"versioned local codex binary")
            .expect("versioned invoking binary");
        daemon.invoking_codex_bin = Some(versioned_codex_bin.clone());
        assert_eq!(daemon.backend_codex_bin(), versioned_codex_bin);

        let invoking_tui_bin = home.path().join("target/debug/codex-tui");
        std::fs::create_dir_all(invoking_tui_bin.parent().expect("invoking TUI parent"))
            .expect("invoking TUI directory");
        std::fs::write(&invoking_tui_bin, b"TUI-only binary").expect("invoking TUI binary");
        daemon.invoking_codex_bin = Some(invoking_tui_bin);
        assert_eq!(daemon.backend_codex_bin(), managed_codex_bin);
        let error = daemon
            .ensure_managed_codex_bin()
            .expect_err("a TUI-only executable cannot own an app server");
        assert!(
            error
                .to_string()
                .contains("managed Codex install not found")
        );

        std::fs::create_dir_all(managed_codex_bin.parent().expect("managed bin parent"))
            .expect("managed bin directory");
        std::fs::write(&managed_codex_bin, b"managed codex binary").expect("managed binary");
        assert_eq!(daemon.backend_codex_bin(), managed_codex_bin);

        let invoking_chatgpt_bin = home.path().join("chatgpt/resources/codex.chatgpt");
        std::fs::create_dir_all(invoking_chatgpt_bin.parent().expect("ChatGPT bin parent"))
            .expect("ChatGPT bin directory");
        std::fs::write(&invoking_chatgpt_bin, b"ChatGPT Codex CLI binary")
            .expect("ChatGPT invoking binary");
        daemon.invoking_codex_bin = Some(invoking_chatgpt_bin.clone());
        assert_eq!(daemon.backend_codex_bin(), invoking_chatgpt_bin);
    }

    #[tokio::test]
    async fn waiting_lifecycle_command_uses_migrated_installation() {
        let home = TempDir::new().expect("home");
        let state = home.path().join("app-server-daemon");
        let legacy = home.path().join("packages/standalone/current");
        std::fs::create_dir_all(&legacy).expect("legacy selection");
        let daemon = Daemon {
            log_diagnostics: false,
            socket_path: home.path().join("server.sock"),
            pid_file: state.join(super::LEGACY_PID_FILE_NAME),
            update_pid_file: state.join(super::LEGACY_UPDATE_PID_FILE_NAME),
            operation_lock_file: state.join("daemon.lock"),
            settings_file: state.join("settings.json"),
            managed_codex_bin: super::managed_codex_bin(home.path()),
            invoking_codex_bin: None,
        };
        let lock = daemon.acquire_operation_lock().await.expect("lock");
        let stop = daemon.run(super::LifecycleCommand::Stop);
        tokio::pin!(stop);
        assert!(
            tokio::time::timeout(std::time::Duration::from_millis(20), &mut stop)
                .await
                .is_err()
        );
        std::fs::create_dir_all(home.path().join("packages/app-server-daemon/current"))
            .expect("migrate selection");
        drop(lock);
        let output = stop.await.expect("stop");
        assert_eq!(
            (output.status, output.managed_codex_path),
            (
                LifecycleStatus::NotRunning,
                super::managed_codex_bin(home.path())
            )
        );
    }

    #[tokio::test]
    async fn stop_creates_missing_home_parent() {
        let temp = TempDir::new().expect("temp dir");
        let state = temp.path().join("missing-home").join("daemon-state");
        let daemon = Daemon {
            log_diagnostics: false,
            socket_path: state.join("server.sock"),
            pid_file: state.join("server.pid"),
            update_pid_file: state.join("updater.pid"),
            operation_lock_file: state.join("daemon.lock"),
            settings_file: state.join("settings.json"),
            managed_codex_bin: state.join("missing-codex"),
            invoking_codex_bin: None,
        };
        assert_eq!(
            daemon
                .run(super::LifecycleCommand::Stop)
                .await
                .expect("stop on fresh home")
                .status,
            LifecycleStatus::NotRunning,
        );
    }

    #[tokio::test]
    async fn stop_and_fresh_start_discard_pending_thread_restore() {
        let home = TempDir::new().expect("home");
        let state = home.path().join("app-server-daemon");
        codex_uds::prepare_private_socket_directory(&state)
            .await
            .expect("private state directory");
        let daemon = Daemon {
            log_diagnostics: false,
            socket_path: home.path().join("server.sock"),
            pid_file: state.join("server.pid"),
            update_pid_file: state.join("updater.pid"),
            operation_lock_file: state.join("daemon.lock"),
            settings_file: state.join("settings.json"),
            managed_codex_bin: home.path().join("codex"),
            invoking_codex_bin: None,
        };
        codex_app_server_transport::daemon_recovery::write_candidates(
            &daemon.recovery_file().expect("recovery path"),
            &["thread".to_string()].into_iter().collect(),
        )
        .expect("saved threads");
        assert_eq!(
            daemon
                .run(super::LifecycleCommand::Stop)
                .await
                .expect("stop")
                .status,
            LifecycleStatus::NotRunning
        );
        assert!(!daemon.recovery_file().expect("recovery path").exists());
        // Simulate an older stop client leaving a snapshot behind.
        std::fs::write(
            daemon.recovery_file().expect("recovery path"),
            r#"["thread"]"#,
        )
        .expect("legacy saved threads");
        daemon
            .run(super::LifecycleCommand::Start)
            .await
            .expect_err("missing backend binary");
        assert!(!daemon.recovery_file().expect("recovery path").exists());
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn managed_local_backend_counts_as_bootstrapped_without_updater() {
        let home = TempDir::new().expect("home");
        let standalone = home.path().join("packages/standalone");
        let local_bin = standalone.join("local-main/bin/codex");
        tokio::fs::create_dir_all(local_bin.parent().expect("bin parent"))
            .await
            .expect("local bin directory");
        codex_utils_cargo_bin::write_executable(&local_bin, "#!/bin/sh\nexec sleep 30\n")
            .expect("local bin");
        std::os::unix::fs::symlink("local-main", standalone.join("current"))
            .expect("current local build");
        let state = home.path().join("app-server-daemon");
        let daemon = Daemon {
            log_diagnostics: false,
            socket_path: home
                .path()
                .join("app-server-control/app-server-control.sock"),
            pid_file: state.join("app-server.pid"),
            update_pid_file: state.join("app-server-updater.pid"),
            operation_lock_file: state.join("daemon.lock"),
            settings_file: state.join("settings.json"),
            managed_codex_bin: standalone.join("current/bin/codex"),
            invoking_codex_bin: None,
        };
        let settings = DaemonSettings::default();
        assert!(
            !daemon
                .is_bootstrapped(&settings)
                .await
                .expect("not running")
        );
        let backend = crate::backend::pid_backend(daemon.backend_paths(&settings));
        backend.start().await.expect("start local backend");
        let bootstrapped = daemon.is_bootstrapped(&settings).await;
        backend.stop().await.expect("stop local backend");
        assert!(bootstrapped.expect("managed local backend"));
    }

    #[tokio::test]
    async fn not_ready_context_reports_daemon_app_server_before_stderr() {
        let temp_dir = TempDir::new().expect("temp dir");
        let daemon = Daemon {
            log_diagnostics: false,
            socket_path: temp_dir.path().join("app-server-control.sock"),
            pid_file: temp_dir.path().join("app-server.pid"),
            update_pid_file: temp_dir.path().join("app-server-updater.pid"),
            operation_lock_file: temp_dir.path().join("daemon.lock"),
            settings_file: temp_dir.path().join("settings.json"),
            managed_codex_bin: temp_dir.path().join("missing-codex"),
            invoking_codex_bin: None,
        };
        let stderr_log = daemon.pid_file.with_extension("stderr.log");
        tokio::fs::write(&stderr_log, "unexpected argument")
            .await
            .expect("write stderr log");

        assert_eq!(
            daemon.app_server_not_ready_context().await,
            format!(
                "app server did not become ready on {}\n\n\
                 Daemon used app-server:\n  path: {}\n  version: unknown\n\n\
                 Managed app-server stderr ({}):\n  unexpected argument",
                daemon.socket_path.display(),
                daemon.managed_codex_bin.display(),
                stderr_log.display()
            )
        );
    }
}
