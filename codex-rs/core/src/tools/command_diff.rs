use std::collections::BTreeMap;
use std::collections::HashMap;
use std::collections::HashSet;
use std::collections::VecDeque;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use codex_file_system::ExecutorFileSystem;
use codex_file_system::FileSystemSandboxContext;
use codex_file_system::GetMetadataOptions;
use codex_file_system::MAX_WALK_DEPTH;
use codex_file_system::MAX_WALK_DIRECTORIES;
use codex_file_system::MAX_WALK_ENTRIES;
use codex_file_system::ReadFileOptions;
use codex_protocol::permissions::FileSystemAccessMode;
use codex_protocol::permissions::FileSystemPath;
use codex_protocol::permissions::FileSystemSpecialPath;
use codex_protocol::protocol::FileChange;
use codex_utils_path_uri::PathUri;

const MAX_SNAPSHOT_FILE_BYTES: usize = 1024 * 1024;
const MAX_SNAPSHOT_BYTES: usize = 8 * 1024 * 1024;
const POST_EXIT_STABILITY_WINDOW: Duration = Duration::from_millis(150);
const PROTECTED_METADATA_DIRECTORIES: &[&str] = &[".git", ".agents", ".codex", ".aws"];

pub(crate) type FileSnapshot = BTreeMap<PathBuf, Option<Vec<u8>>>;

/// Keeps the command's starting state until the command is known to have exited.
/// The executor is shared with the environment so this also works for remote filesystems.
pub(crate) struct CommandDiffCapture {
    file_system: Arc<dyn ExecutorFileSystem>,
    sandbox: FileSystemSandboxContext,
    cwd: PathUri,
    before: FileSnapshot,
}

impl std::fmt::Debug for CommandDiffCapture {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("CommandDiffCapture")
            .field("cwd", &self.cwd)
            .field("files", &self.before.len())
            .finish()
    }
}

impl CommandDiffCapture {
    pub(crate) fn new(
        file_system: Arc<dyn ExecutorFileSystem>,
        sandbox: FileSystemSandboxContext,
        cwd: PathUri,
        before: FileSnapshot,
    ) -> Self {
        Self {
            file_system,
            sandbox,
            cwd,
            before,
        }
    }

    pub(crate) async fn changes_after_exit(self) -> Option<HashMap<PathBuf, FileChange>> {
        let observed =
            snapshot_command_files(self.file_system.as_ref(), &self.sandbox, &self.cwd).await?;
        tokio::time::sleep(POST_EXIT_STABILITY_WINDOW).await;
        let stable =
            snapshot_command_files(self.file_system.as_ref(), &self.sandbox, &self.cwd).await?;
        Some(file_changes_between_stable(
            &self.before,
            &observed,
            &stable,
        ))
    }
}

fn file_changes_between_stable(
    before: &FileSnapshot,
    observed: &FileSnapshot,
    stable: &FileSnapshot,
) -> HashMap<PathBuf, FileChange> {
    let mut changes = file_changes_between(before, observed);
    changes.retain(|path, _| observed.get(path) == stable.get(path));
    changes
}

/// Capture bounded text-file state in the command's working directory and writable roots.
///
/// A failed or truncated walk invalidates the whole snapshot. Comparing a partial snapshot
/// could otherwise turn an unobserved file into a false deletion or addition.
/// Oversized and unreadable files remain present with unknown content, so they cannot be
/// misreported as additions or deletions.
pub(crate) async fn snapshot_command_files(
    file_system: &dyn ExecutorFileSystem,
    sandbox: &FileSystemSandboxContext,
    cwd: &PathUri,
) -> Option<FileSnapshot> {
    let roots = snapshot_roots(sandbox, cwd);
    if roots.is_empty() {
        return None;
    }

    let mut files = BTreeMap::new();
    let mut visited = HashSet::new();
    let mut total_bytes = 0usize;
    let mut entry_count = 0usize;
    let mut directory_count = 0usize;

    for root in roots {
        let mut pending = VecDeque::from([(root, 0usize)]);
        while let Some((directory, depth)) = pending.pop_front() {
            if !visited.insert(directory.clone()) {
                continue;
            }
            directory_count += 1;
            if directory_count > MAX_WALK_DIRECTORIES {
                return None;
            }
            let mut entries = file_system
                .read_directory(&directory, Some(sandbox))
                .await
                .ok()?;
            entries.sort_by(|left, right| left.file_name.cmp(&right.file_name));
            for entry in entries {
                entry_count += 1;
                if entry_count > MAX_WALK_ENTRIES {
                    return None;
                }
                let path = directory.join(&entry.file_name).ok()?;
                if entry.is_directory {
                    if PROTECTED_METADATA_DIRECTORIES.contains(&entry.file_name.as_str()) {
                        continue;
                    }
                    if depth >= MAX_WALK_DEPTH {
                        return None;
                    }
                    pending.push_back((path, depth + 1));
                    continue;
                }
                if !entry.is_file {
                    continue;
                }

                let metadata = file_system
                    .get_metadata(&path, GetMetadataOptions::default(), Some(sandbox))
                    .await
                    .ok()?;
                let file_size = usize::try_from(metadata.size).ok()?;
                if file_size > MAX_SNAPSHOT_FILE_BYTES {
                    files.insert(path.to_path_buf(), None);
                    continue;
                }
                let contents = if file_size > MAX_SNAPSHOT_BYTES.saturating_sub(total_bytes) {
                    None
                } else {
                    let Ok(contents) = file_system
                        .read_file(&path, ReadFileOptions::default(), Some(sandbox))
                        .await
                    else {
                        files.insert(path.to_path_buf(), None);
                        continue;
                    };
                    if contents.len() > MAX_SNAPSHOT_FILE_BYTES
                        || contents.len() > MAX_SNAPSHOT_BYTES.saturating_sub(total_bytes)
                    {
                        None
                    } else {
                        total_bytes += contents.len();
                        Some(contents)
                    }
                };
                files.insert(path.to_path_buf(), contents);
            }
        }
    }
    Some(files)
}

pub(crate) fn file_changes_between(
    before: &FileSnapshot,
    after: &FileSnapshot,
) -> HashMap<PathBuf, FileChange> {
    let mut paths = before
        .keys()
        .chain(after.keys())
        .cloned()
        .collect::<Vec<_>>();
    paths.sort();
    paths.dedup();

    let mut changes = HashMap::new();
    for path in paths {
        let old = before.get(&path);
        let new = after.get(&path);
        if old == new {
            continue;
        }
        let change = match (old, new) {
            (None, Some(Some(contents))) => {
                let Some(content) = text_file(contents) else {
                    continue;
                };
                FileChange::Add { content }
            }
            (Some(Some(contents)), None) => {
                let Some(content) = text_file(contents) else {
                    continue;
                };
                FileChange::Delete { content }
            }
            (Some(Some(old)), Some(Some(new))) => {
                let (Some(old), Some(new)) = (text_file(old), text_file(new)) else {
                    continue;
                };
                FileChange::Update {
                    unified_diff: similar::TextDiff::from_lines(&old, &new)
                        .unified_diff()
                        .header(
                            &format!("a/{}", path.display()),
                            &format!("b/{}", path.display()),
                        )
                        .to_string(),
                    move_path: None,
                }
            }
            _ => continue,
        };
        changes.insert(path, change);
    }
    changes
}

fn text_file(contents: &[u8]) -> Option<String> {
    if contents.contains(&0) {
        return None;
    }
    String::from_utf8(contents.to_vec()).ok()
}

fn snapshot_roots(sandbox: &FileSystemSandboxContext, cwd: &PathUri) -> Vec<PathUri> {
    let mut policy_context = sandbox.policy_context();
    policy_context.cwd = cwd;
    let policy = sandbox.permissions.file_system_sandbox_policy();
    let mut candidates = vec![cwd.clone()];
    candidates.extend(sandbox.workspace_roots.iter().cloned());

    for entry in &policy.entries {
        if entry.access != FileSystemAccessMode::Write {
            continue;
        }
        match &entry.path {
            FileSystemPath::Path { path } => candidates.push(path.clone()),
            FileSystemPath::Special {
                value: FileSystemSpecialPath::ProjectRoots { subpath },
            } => {
                for root in &sandbox.workspace_roots {
                    if let Some(subpath) = subpath {
                        if let Ok(path) = root.join(subpath) {
                            candidates.push(path);
                        }
                    } else {
                        candidates.push(root.clone());
                    }
                }
            }
            FileSystemPath::Special {
                value: FileSystemSpecialPath::Tmpdir,
            } => candidates.extend(
                sandbox
                    .temporary_directories
                    .as_deref()
                    .unwrap_or_default()
                    .iter()
                    .cloned(),
            ),
            FileSystemPath::Special { .. } | FileSystemPath::GlobPattern { .. } => {}
        }
    }

    candidates.retain(|path| policy.can_write_path(path, &policy_context));
    candidates.sort_by_key(|path| path.to_string());
    candidates.dedup();

    let mut roots = Vec::new();
    for candidate in candidates {
        if roots
            .iter()
            .any(|root: &PathUri| candidate.starts_with(root))
        {
            continue;
        }
        roots.retain(|root| !root.starts_with(&candidate));
        roots.push(candidate);
    }
    roots
}

#[cfg(test)]
#[path = "command_diff_tests.rs"]
mod tests;
