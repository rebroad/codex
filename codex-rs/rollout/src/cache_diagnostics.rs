use std::fs;
use std::io;
use std::io::Write;
use std::path::Path;
use std::path::PathBuf;
use std::sync::Mutex;
use std::sync::atomic::AtomicU64;
use std::sync::atomic::Ordering;
use std::time::SystemTime;
use std::time::UNIX_EPOCH;

use serde::Serialize;

use crate::rollout_file_name::RolloutFileName;

static NEXT_TEMPORARY_FILE_ID: AtomicU64 = AtomicU64::new(0);
static CACHE_DIAGNOSTICS_LOCK: Mutex<()> = Mutex::new(());

/// Writes cache metadata beside its rollout without recording request text.
pub fn write_cache_diagnostics<T: Serialize>(
    rollout_path: &Path,
    diagnostics: &T,
) -> io::Result<()> {
    let (directory, _) = cache_diagnostics_paths(rollout_path)?;
    let _guard = CACHE_DIAGNOSTICS_LOCK
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let bytes = serde_json::to_vec(diagnostics).map_err(io::Error::other)?;
    let timestamp = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_nanos();
    let record_name = format!(
        "record-{timestamp:032x}-{}-{:016x}.json",
        std::process::id(),
        NEXT_TEMPORARY_FILE_ID.fetch_add(1, Ordering::Relaxed),
    );
    let temporary_path = directory.join(format!(".{record_name}.tmp"));
    let record_path = directory.join(record_name);
    let result = (|| {
        fs::create_dir_all(&directory)?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(&directory, fs::Permissions::from_mode(0o700))?;
        }

        let mut options = fs::OpenOptions::new();
        options.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(0o600);
        }
        let mut file = options.open(&temporary_path)?;
        file.write_all(&bytes)?;
        drop(file);
        fs::rename(&temporary_path, &record_path)
    })();
    if result.is_err() {
        let _ = fs::remove_file(&temporary_path);
    }
    result
}

/// Removes cache metadata paired with a rollout, tolerating missing sidecars.
pub fn remove_cache_diagnostics_for_rollout(rollout_path: &Path) -> io::Result<()> {
    let (directory, legacy_file) = cache_diagnostics_paths(rollout_path)?;
    remove_if_exists(&directory)?;
    remove_if_exists(&legacy_file)
}

/// Moves cache metadata when its rollout is archived or restored.
pub fn move_cache_diagnostics_for_rollout(from: &Path, to: &Path) -> io::Result<()> {
    let (from_directory, from_legacy_file) = cache_diagnostics_paths(from)?;
    let (to_directory, to_legacy_file) = cache_diagnostics_paths(to)?;
    let moved_directory = move_if_exists(&from_directory, &to_directory)?;
    if let Err(error) = move_if_exists(&from_legacy_file, &to_legacy_file) {
        if moved_directory {
            let _ = fs::rename(&to_directory, &from_directory);
        }
        return Err(error);
    }
    Ok(())
}

fn remove_if_exists(path: &Path) -> io::Result<()> {
    match fs::symlink_metadata(path) {
        Ok(metadata) if metadata.file_type().is_dir() => fs::remove_dir_all(path),
        Ok(_) => fs::remove_file(path),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(error),
    }
}

fn move_if_exists(from: &Path, to: &Path) -> io::Result<bool> {
    match fs::symlink_metadata(from) {
        Ok(_) => {
            fs::rename(from, to)?;
            Ok(true)
        }
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(false),
        Err(error) => Err(error),
    }
}

fn cache_diagnostics_paths(rollout_path: &Path) -> io::Result<(PathBuf, PathBuf)> {
    let name = rollout_path
        .file_name()
        .and_then(|name| name.to_str())
        .ok_or_else(|| {
            io::Error::new(
                io::ErrorKind::InvalidInput,
                "rollout path has no UTF-8 filename",
            )
        })?;
    if RolloutFileName::parse(name).is_none() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "invalid rollout filename",
        ));
    }
    let directory = rollout_path.with_file_name(format!("{name}.cache-diagnostics"));
    let legacy_file = rollout_path.with_file_name(format!("{name}.cache-diagnostics.json"));
    Ok((directory, legacy_file))
}

#[cfg(test)]
#[path = "cache_diagnostics_tests.rs"]
mod tests;
