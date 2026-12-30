//! Shared filesystem store and [`Transcripts`] implementation for ACP-backed
//! providers (`droppen-provider-acp` and `droppen-provider-agy`).

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

use droppen_instance::paths::Paths;
use droppen_sessions::context::ContextUsage;
use droppen_sessions::resume::Resumable;
use droppen_sessions::util::TranscriptItem;
use droppen_sessions::{CliChoice, DiskPresence, Purged, SessionSummary, Source, Transcripts};
use futures_util::future::BoxFuture;
use serde_json::{Map, Value};

use crate::transcript::{
    parse_transcript, purge_archived_dir, read_acp_context, read_cli_choice, spoken_texts, summary_of_file, valid_id, AcpResumable,
};

/// Maximum length of an ACP agent id slug.
pub const MAX_AGENT_ID: usize = 64;

/// Whether `id` is a valid ACP agent slug (ASCII lowercase letters, digits, and
/// `-`, starting with a letter or digit).
pub fn valid_agent_id(id: &str) -> bool {
    id.len() <= MAX_AGENT_ID
        && id.bytes().next().is_some_and(|first| first.is_ascii_lowercase() || first.is_ascii_digit())
        && id.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
}

/// Directory layout for an ACP transcript store.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Layout {
    /// `<root>/<id>.jsonl` and `<root>/archived/<id>.jsonl` (used by `agy`).
    Flat,
    /// `<root>/<agent>/<id>.jsonl` and `<root>/<agent>/archived/<id>.jsonl` (used by generic `acp`).
    PerAgent,
}

/// On-disk JSONL transcript store for one ACP-backed [`Source`].
#[derive(Debug, Clone)]
pub struct TranscriptStore {
    root: PathBuf,
    layout: Layout,
}

impl TranscriptStore {
    /// Construct a store rooted at `<instance-dir>/<subdir>` with `layout`.
    pub fn of(paths: &Paths, subdir: &str, layout: Layout) -> Self {
        Self {
            root: paths.instance_dir().join(subdir),
            layout,
        }
    }

    /// Root directory of this store.
    pub fn dir(&self) -> PathBuf {
        self.root.clone()
    }

    /// Per-agent subdirectory (only meaningful for [`Layout::PerAgent`]).
    pub fn agent_dir(&self, agent: &str) -> Option<PathBuf> {
        valid_agent_id(agent).then(|| self.root.join(agent))
    }

    /// Active transcript path for a flat store.
    pub fn flat_file(&self, id: &str) -> Option<PathBuf> {
        valid_id(id).then(|| self.root.join(format!("{id}.jsonl")))
    }

    /// Archived transcript path for a flat store.
    pub fn flat_archived_file(&self, id: &str) -> Option<PathBuf> {
        valid_id(id).then(|| self.root.join("archived").join(format!("{id}.jsonl")))
    }

    /// Every valid agent subdirectory in sorted order (empty for flat stores).
    pub async fn agent_dirs(&self) -> Vec<String> {
        let Ok(mut entries) = tokio::fs::read_dir(&self.root).await else {
            return Vec::new();
        };
        let mut agents = Vec::new();
        while let Ok(Some(entry)) = entries.next_entry().await {
            let name = entry.file_name().to_string_lossy().into_owned();
            if valid_agent_id(&name) && entry.file_type().await.is_ok_and(|kind| kind.is_dir()) {
                agents.push(name);
            }
        }
        agents.sort();
        agents
    }

    /// Locate an active transcript for a [`Layout::PerAgent`] store.
    pub async fn locate_agent(&self, id: &str) -> Option<(String, PathBuf)> {
        self.locate(id).await.and_then(|(agent, path)| Some((agent?, path)))
    }

    /// Locate an archived transcript for a [`Layout::PerAgent`] store.
    pub async fn locate_agent_archived(&self, id: &str) -> Option<(String, PathBuf)> {
        self.locate_archived(id).await.and_then(|(agent, path)| Some((agent?, path)))
    }

    /// Locate an active transcript for a [`Layout::Flat`] store.
    pub async fn locate_flat(&self, id: &str) -> Option<PathBuf> {
        self.locate(id).await.map(|(_, path)| path)
    }

    /// Locate an archived transcript for a [`Layout::Flat`] store.
    pub async fn locate_flat_archived(&self, id: &str) -> Option<PathBuf> {
        self.locate_archived(id).await.map(|(_, path)| path)
    }

    /// Locate an active transcript, returning `(optional_agent_id, path)`.
    pub async fn locate(&self, id: &str) -> Option<(Option<String>, PathBuf)> {
        if !valid_id(id) {
            return None;
        }
        match self.layout {
            Layout::Flat => {
                let path = self.root.join(format!("{id}.jsonl"));
                tokio::fs::metadata(&path)
                    .await
                    .ok()
                    .filter(|m| m.is_file())
                    .map(|_| (None, path))
            }
            Layout::PerAgent => {
                for agent in self.agent_dirs().await {
                    let path = self.root.join(&agent).join(format!("{id}.jsonl"));
                    if tokio::fs::metadata(&path).await.is_ok_and(|m| m.is_file()) {
                        return Some((Some(agent), path));
                    }
                }
                None
            }
        }
    }

    /// Locate an archived transcript, returning `(optional_agent_id, path)`.
    pub async fn locate_archived(&self, id: &str) -> Option<(Option<String>, PathBuf)> {
        if !valid_id(id) {
            return None;
        }
        match self.layout {
            Layout::Flat => {
                let path = self.root.join("archived").join(format!("{id}.jsonl"));
                tokio::fs::metadata(&path)
                    .await
                    .ok()
                    .filter(|m| m.is_file())
                    .map(|_| (None, path))
            }
            Layout::PerAgent => {
                for agent in self.agent_dirs().await {
                    let path = self.root.join(&agent).join("archived").join(format!("{id}.jsonl"));
                    if tokio::fs::metadata(&path).await.is_ok_and(|m| m.is_file()) {
                        return Some((Some(agent), path));
                    }
                }
                None
            }
        }
    }

    /// Three-state disk presence probe across active and archived transcripts.
    pub async fn disk_presence(&self, id: &str) -> DiskPresence {
        if !valid_id(id) {
            return DiskPresence::Missing;
        }
        match self.layout {
            Layout::Flat => {
                let candidates = [
                    self.root.join(format!("{id}.jsonl")),
                    self.root.join("archived").join(format!("{id}.jsonl")),
                ];
                probe_candidates(&candidates, id).await
            }
            Layout::PerAgent => {
                let mut entries = match tokio::fs::read_dir(&self.root).await {
                    Ok(entries) => entries,
                    Err(error) if error.kind() == std::io::ErrorKind::NotFound => return DiskPresence::Missing,
                    Err(error) => {
                        tracing::warn!(
                            path = %self.root.display(),
                            session = %id,
                            %error,
                            "failed to read ACP transcripts directory; treating transcript as present"
                        );
                        return DiskPresence::Error;
                    }
                };
                let mut had_error = false;
                loop {
                    match entries.next_entry().await {
                        Ok(Some(entry)) => {
                            let name = entry.file_name().to_string_lossy().into_owned();
                            if !valid_agent_id(&name) {
                                continue;
                            }
                            match entry.file_type().await {
                                Ok(kind) if !kind.is_dir() && !kind.is_symlink() => continue,
                                Ok(_) => {}
                                Err(error) => {
                                    tracing::warn!(
                                        path = %entry.path().display(),
                                        session = %id,
                                        %error,
                                        "failed to inspect ACP agent directory; treating transcript as present"
                                    );
                                    had_error = true;
                                    continue;
                                }
                            }
                            let candidates = [
                                self.root.join(&name).join(format!("{id}.jsonl")),
                                self.root.join(&name).join("archived").join(format!("{id}.jsonl")),
                            ];
                            match probe_candidates(&candidates, id).await {
                                DiskPresence::Present => return DiskPresence::Present,
                                DiskPresence::Error => had_error = true,
                                DiskPresence::Missing => {}
                            }
                        }
                        Ok(None) => break,
                        Err(error) => {
                            tracing::warn!(
                                path = %self.root.display(),
                                session = %id,
                                %error,
                                "failed while iterating ACP transcripts directory; treating transcript as present"
                            );
                            had_error = true;
                            break;
                        }
                    }
                }
                if had_error {
                    DiskPresence::Error
                } else {
                    DiskPresence::Missing
                }
            }
        }
    }

    /// Delete archived transcripts whose mtime is at or before `cutoff_ms`,
    /// calling `acquire_lock` once per candidate file before re-checking and
    /// deleting.
    pub async fn purge_archived<L, Fut>(&self, cutoff_ms: i64, skip: &(dyn Fn(&str) -> bool + Sync), acquire_lock: L) -> Purged
    where
        L: Fn() -> Fut,
        Fut: std::future::Future,
    {
        let mut purged = Purged::default();
        match self.layout {
            Layout::Flat => {
                purge_archived_dir(&self.root.join("archived"), cutoff_ms, skip, &acquire_lock, &mut purged).await;
            }
            Layout::PerAgent => {
                for agent in self.agent_dirs().await {
                    purge_archived_dir(&self.root.join(&agent).join("archived"), cutoff_ms, skip, &acquire_lock, &mut purged).await;
                }
            }
        }
        purged
    }

    /// List active or archived sessions in this store.
    pub async fn list_sessions(
        &self,
        paths: &Paths,
        source: Source,
        archived: bool,
        bindings: Option<&BTreeMap<String, String>>,
    ) -> Vec<SessionSummary> {
        let titles = droppen_sessions::custom_titles(paths, source).await;
        let mut out = Vec::new();
        match self.layout {
            Layout::Flat => {
                let dir = if archived { self.root.join("archived") } else { self.root.clone() };
                list_dir(paths, source, None, bindings, &dir, &titles, &mut out).await;
            }
            Layout::PerAgent => {
                for agent in self.agent_dirs().await {
                    let dir = if archived {
                        self.root.join(&agent).join("archived")
                    } else {
                        self.root.join(&agent)
                    };
                    list_dir(paths, source, Some(&agent), bindings, &dir, &titles, &mut out).await;
                }
            }
        }
        out
    }

    /// Find one active session summary by id.
    pub async fn find_session(&self, paths: &Paths, source: Source, id: &str) -> Option<SessionSummary> {
        let (agent, file_path) = self.locate(id).await?;
        let titles = droppen_sessions::custom_titles(paths, source).await;
        summary_of_file(paths, source, agent.as_deref(), None, &file_path, id, &titles).await
    }

    /// Whether the store contains at least one active transcript file.
    pub async fn has_any_active(&self) -> bool {
        let Ok(mut entries) = tokio::fs::read_dir(&self.root).await else {
            return false;
        };
        while let Ok(Some(entry)) = entries.next_entry().await {
            let name = entry.file_name().to_string_lossy().into_owned();
            if name.strip_suffix(".jsonl").is_some_and(valid_id) {
                return true;
            }
        }
        false
    }
}

const ARCHIVE_EXISTS_MSG: &str = "an archived transcript for this session already exists";
const UNARCHIVE_EXISTS_MSG: &str = "an active transcript for this session already exists";

/// Maximum tolerated difference between requested and read-back mtime after
/// stamping a transcript (accommodates FAT's 2-second timestamp granularity).
const MTIME_VERIFY_TOLERANCE: Duration = Duration::from_secs(3);

/// Move `from` into `to` without overwriting an existing destination
/// (creating `to`'s parent directory) and stamp `from`'s mtime to
/// `SystemTime::now()` **before** moving so `to` does not enter `archived/`
/// with a stale mtime.
///
/// Fails closed if stamping or verifying `from`'s mtime fails: attempts to
/// restore `from`'s original mtime and leaves `from` in the active directory
/// with an explanatory error rather than moving a stale file into `archived/`.
/// If the move returns an error whose on-disk outcome is uncertain, checks
/// `(dev, ino)` of both paths against the opened file: restores `from`'s
/// original mtime only when the error code itself proves the move was rejected
/// (such as `AlreadyExists`, `PermissionDenied`, `ReadOnlyFilesystem`,
/// `StorageFull`/`EDQUOT`, `CrossesDevices`, `ResourceBusy`/`EBUSY`,
/// `Unsupported`/`EOPNOTSUPP`/`ENOTSUP`/`ENOSYS`, `ENAMETOOLONG`, or
/// `InvalidInput`) **and** `from` is still the opened file while `to` is
/// missing or a different file; treats `from` missing + `to` matching as
/// success; otherwise (including `EIO`, `ETIMEDOUT`, `ESTALE`, `ENOENT`,
/// `EINTR`) preserves the fresh mtime and returns the error.
///
/// Fails with [`std::io::ErrorKind::AlreadyExists`] if `to` already exists and
/// refers to a different file, leaving both files untouched on disk. Whether
/// `from` and `to` are hard links to the same underlying file (`dev`, `ino`
/// equal with `ino != 0`, `nlink >= 2`, and matching size and mtime) is decided
/// once before stamping mtime so per-path attribute caches never reject the
/// subsequent source unlink; before unlinking `from`, `to`'s `(dev, ino)` is
/// re-checked alone so a concurrent removal or replacement of `to` during the
/// timestamp update cannot delete `from`.
pub async fn archive_file(from: &Path, to: &Path) -> std::io::Result<()> {
    if let Some(parent) = to.parent() {
        tokio::fs::create_dir_all(parent).await?;
    }
    let from = from.to_path_buf();
    let to = to.to_path_buf();
    tokio::task::spawn_blocking(move || archive_file_sync(&from, &to))
        .await
        .map_err(|error| std::io::Error::other(format!("archive task failed: {error}")))?
}

/// Failure of a non-overwriting move, distinguishing whether `to` is known to
/// share `from`'s inode or whether the on-disk outcome is uncertain.
enum MoveFailure {
    /// The move call failed without proving whether `from` remained in place or
    /// landed at `to` (for example, a lost network filesystem reply after
    /// `renameat2`). Callers must verify on-disk identity before restoring
    /// `from`'s mtime.
    Uncertain(std::io::Error),
    /// `to` already points to `from`'s inode (freshly hard-linked or previously
    /// hard-linked) and only unlinking `from` failed. Keep the fresh mtime so
    /// `to` cannot be prematurely purged if `from` is already gone.
    Linked(std::io::Error),
}

impl MoveFailure {
    fn uncertain(kind: std::io::ErrorKind, message: &'static str) -> Self {
        Self::Uncertain(std::io::Error::new(kind, message))
    }
}

impl From<MoveFailure> for std::io::Error {
    fn from(failure: MoveFailure) -> Self {
        match failure {
            MoveFailure::Uncertain(err) | MoveFailure::Linked(err) => err,
        }
    }
}

#[cfg(unix)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct InodeId {
    dev: u64,
    ino: u64,
}

#[cfg(not(unix))]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct InodeId;

impl InodeId {
    fn from_metadata(meta: &std::fs::Metadata) -> Option<Self> {
        #[cfg(unix)]
        {
            use std::os::unix::fs::MetadataExt;
            let ino = meta.ino();
            (ino != 0).then_some(Self { dev: meta.dev(), ino })
        }
        #[cfg(not(unix))]
        {
            let _ = meta;
            None
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum PathInodeState {
    SameFile,
    Missing,
    DifferentFile,
    Unknown,
}

fn inspect_path_inode(path: &Path, expected: Option<InodeId>) -> PathInodeState {
    match std::fs::symlink_metadata(path) {
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => PathInodeState::Missing,
        Err(_) => PathInodeState::Unknown,
        Ok(meta) => match (expected, InodeId::from_metadata(&meta)) {
            (Some(want), Some(got)) if want == got => PathInodeState::SameFile,
            (Some(_), Some(_)) => PathInodeState::DifferentFile,
            _ => PathInodeState::Unknown,
        },
    }
}

/// Whether a failed move error itself proves the filesystem rejected the
/// operation without moving `from` to `to`.
///
/// Only errors in this set allow restoring `from`'s original mtime (after also
/// confirming `(dev, ino)` on disk). Transport and ambiguous errors (`EIO`,
/// `ETIMEDOUT`, `ESTALE`, `ENOENT`, `EINTR`, etc.) can be returned after a
/// network server already committed the rename while the client's lookup or
/// attribute cache still answers the post-error `stat` with `from` present and
/// `to` absent; keeping the fresh mtime prevents early purge of the moved file.
fn move_error_proves_unmoved(err: &std::io::Error) -> bool {
    if matches!(
        err.kind(),
        std::io::ErrorKind::AlreadyExists
            | std::io::ErrorKind::PermissionDenied
            | std::io::ErrorKind::ReadOnlyFilesystem
            | std::io::ErrorKind::StorageFull
            | std::io::ErrorKind::CrossesDevices
            | std::io::ErrorKind::ResourceBusy
            | std::io::ErrorKind::Unsupported
            | std::io::ErrorKind::InvalidInput
            | std::io::ErrorKind::IsADirectory
            | std::io::ErrorKind::NotADirectory
    ) {
        return true;
    }
    #[cfg(unix)]
    if let Some(code) = err.raw_os_error() {
        // Check `ENOTSUP` outside `matches!` because it aliases `EOPNOTSUPP` on Linux.
        return code == libc::ENOTSUP
            || matches!(
                code,
                libc::EEXIST
                    | libc::EACCES
                    | libc::EPERM
                    | libc::EROFS
                    | libc::ENOSPC
                    | libc::EDQUOT
                    | libc::EXDEV
                    | libc::EBUSY
                    | libc::EOPNOTSUPP
                    | libc::ENOSYS
                    | libc::ENAMETOOLONG
                    | libc::EINVAL
                    | libc::EISDIR
                    | libc::ENOTDIR
                    | libc::ELOOP
                    | libc::EMLINK
                    | libc::ENOTEMPTY
            );
    }
    false
}

fn mtime_matches(actual: SystemTime, target: SystemTime) -> bool {
    let diff = actual
        .duration_since(target)
        .or_else(|_| target.duration_since(actual))
        .unwrap_or(Duration::MAX);
    diff <= MTIME_VERIFY_TOLERANCE
}

fn mtime_update_error(err: std::io::Error) -> std::io::Error {
    std::io::Error::new(
        err.kind(),
        format!("could not update transcript timestamp, so the session was not archived: {err}"),
    )
}

trait ArchiveFs {
    fn set_mtime(&mut self, file: &std::fs::File, time: SystemTime) -> std::io::Result<()> {
        file.set_modified(time)
    }

    fn read_mtime(&mut self, file: &std::fs::File) -> std::io::Result<SystemTime> {
        file.metadata()?.modified()
    }

    fn move_file(&mut self, from: &Path, to: &Path) -> Result<(), MoveFailure> {
        rename_no_replace_outcome(from, to, ARCHIVE_EXISTS_MSG)
    }

    fn remove_source(&mut self, path: &Path) -> std::io::Result<()> {
        std::fs::remove_file(path)
    }

    fn inspect_inode(&mut self, path: &Path, expected: Option<InodeId>) -> PathInodeState {
        inspect_path_inode(path, expected)
    }
}

struct OsArchiveFs;

impl ArchiveFs for OsArchiveFs {}

fn archive_file_sync(from: &Path, to: &Path) -> std::io::Result<()> {
    archive_file_sync_with(from, to, &mut OsArchiveFs)
}

fn stamp_and_verify_mtime(
    file: &std::fs::File,
    target_mtime: SystemTime,
    original_mtime: SystemTime,
    fs: &mut dyn ArchiveFs,
) -> std::io::Result<()> {
    if let Err(err) = fs.set_mtime(file, target_mtime) {
        let _ = fs.set_mtime(file, original_mtime);
        return Err(mtime_update_error(err));
    }
    match fs.read_mtime(file) {
        Ok(actual) if mtime_matches(actual, target_mtime) => Ok(()),
        Ok(_) => {
            let _ = fs.set_mtime(file, original_mtime);
            Err(std::io::Error::other(
                "could not update transcript timestamp, so the session was not archived: file modification time did not update",
            ))
        }
        Err(err) => {
            let _ = fs.set_mtime(file, original_mtime);
            Err(mtime_update_error(err))
        }
    }
}

fn archive_file_sync_with(from: &Path, to: &Path, fs: &mut dyn ArchiveFs) -> std::io::Result<()> {
    let file = match std::fs::OpenOptions::new().write(true).open(from) {
        Ok(file) => file,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Err(err),
        Err(err) => return Err(mtime_update_error(err)),
    };
    let open_meta = file.metadata().map_err(mtime_update_error)?;
    let original_mtime = open_meta.modified().map_err(mtime_update_error)?;
    let open_inode = InodeId::from_metadata(&open_meta);

    // Decide once before stamping mtime whether `from` and `to` already name
    // the same hard-linked file, so per-path attribute caches never reject the
    // follow-up unlink after `from`'s mtime advances.
    let already_hard_linked = match std::fs::symlink_metadata(to) {
        Ok(to_meta) => {
            if same_hard_linked_with_to_meta(from, &to_meta) {
                true
            } else {
                return Err(std::io::Error::new(std::io::ErrorKind::AlreadyExists, ARCHIVE_EXISTS_MSG));
            }
        }
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => false,
        Err(err) => return Err(err),
    };

    let target_mtime = SystemTime::now();
    stamp_and_verify_mtime(&file, target_mtime, original_mtime, fs)?;

    let move_result = if already_hard_linked {
        // Re-confirm `to` still names the same file by `(dev, ino)` alone
        // (without comparing mtime, which we just updated) before unlinking
        // `from`, so a concurrent removal or replacement of `to` during the
        // timestamp update cannot delete the only remaining copy.
        match fs.inspect_inode(to, open_inode) {
            PathInodeState::SameFile => unlink_source_after_link(from, |path| fs.remove_source(path)).map_err(MoveFailure::Linked),
            PathInodeState::DifferentFile => {
                return Err(std::io::Error::new(std::io::ErrorKind::AlreadyExists, ARCHIVE_EXISTS_MSG));
            }
            PathInodeState::Missing | PathInodeState::Unknown => {
                return Err(std::io::Error::other(
                    "archived transcript could not be confirmed before removing active copy",
                ));
            }
        }
    } else {
        fs.move_file(from, to)
    };

    match move_result {
        Ok(()) => Ok(()),
        Err(MoveFailure::Linked(err)) => Err(err),
        Err(MoveFailure::Uncertain(err)) => {
            let from_state = fs.inspect_inode(from, open_inode);
            let to_state = fs.inspect_inode(to, open_inode);
            match (from_state, to_state) {
                (PathInodeState::SameFile, PathInodeState::Missing | PathInodeState::DifferentFile)
                    if move_error_proves_unmoved(&err) =>
                {
                    if let Err(restore_err) = fs.set_mtime(&file, original_mtime) {
                        tracing::warn!(
                            path = %from.display(),
                            error = %restore_err,
                            "failed to restore original mtime after failed archive move"
                        );
                    }
                    Err(err)
                }
                (PathInodeState::Missing, PathInodeState::SameFile) => Ok(()),
                _ => Err(err),
            }
        }
    }
}

/// Move an archived transcript back to its active path without overwriting an
/// existing active file.
///
/// Fails with [`std::io::ErrorKind::AlreadyExists`] if `to` already exists and
/// refers to a different file, leaving both files untouched on disk. If `from`
/// and `to` are hard links to the same underlying file (`dev`, `ino` equal with
/// `ino != 0`, `nlink >= 2`, and matching size and mtime), unlinks `from` and
/// succeeds.
pub async fn unarchive_file(from: &Path, to: &Path) -> std::io::Result<()> {
    rename_no_replace(from, to, UNARCHIVE_EXISTS_MSG).await
}

/// Return whether `from` and `to` are two distinct hard links to the same
/// underlying file (`dev` and `ino` equal with `ino != 0`, `nlink >= 2`, and
/// matching size and modification time).
///
/// Returns `false` if any attribute cannot be read or on non-Unix platforms,
/// so callers fail closed and treat ambiguous pairs as distinct files.
pub async fn is_same_hard_linked_file(from: &Path, to: &Path) -> bool {
    let from = from.to_path_buf();
    let to = to.to_path_buf();
    tokio::task::spawn_blocking(move || same_hard_linked_file(&from, &to))
        .await
        .unwrap_or(false)
}

async fn rename_no_replace(from: &Path, to: &Path, exists_message: &'static str) -> std::io::Result<()> {
    let from = from.to_path_buf();
    let to = to.to_path_buf();
    tokio::task::spawn_blocking(move || rename_no_replace_outcome(&from, &to, exists_message).map_err(std::io::Error::from))
        .await
        .map_err(|error| std::io::Error::other(format!("rename task failed: {error}")))?
}

fn rename_no_replace_outcome(from: &Path, to: &Path, exists_message: &'static str) -> Result<(), MoveFailure> {
    #[cfg(any(test, feature = "test-support"))]
    if let Some(hold) = crate::testing::take_hold(from) {
        return link_and_unlink_no_replace_outcome(from, to, exists_message, |path| {
            hold.wait();
            std::fs::remove_file(path)
        });
    }
    rename_no_replace_outcome_with(from, to, exists_message, |path| std::fs::remove_file(path))
}

fn rename_no_replace_outcome_with(
    from: &Path,
    to: &Path,
    exists_message: &'static str,
    remove_source: impl FnOnce(&Path) -> std::io::Result<()>,
) -> Result<(), MoveFailure> {
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    {
        use std::ffi::CString;
        use std::os::unix::ffi::OsStrExt;

        let src = CString::new(from.as_os_str().as_bytes())
            .map_err(|_| MoveFailure::uncertain(std::io::ErrorKind::InvalidInput, "source path contains interior NUL"))?;
        let dst = CString::new(to.as_os_str().as_bytes())
            .map_err(|_| MoveFailure::uncertain(std::io::ErrorKind::InvalidInput, "destination path contains interior NUL"))?;
        if rename_noreplace_raw(&src, &dst) == 0 {
            return Ok(());
        }
        let err = std::io::Error::last_os_error();
        if err.kind() == std::io::ErrorKind::AlreadyExists {
            if same_hard_linked_file(from, to) {
                return unlink_source_after_link(from, remove_source).map_err(MoveFailure::Linked);
            }
            return Err(MoveFailure::uncertain(std::io::ErrorKind::AlreadyExists, exists_message));
        }
        if !is_noreplace_unsupported(&err) {
            return Err(MoveFailure::Uncertain(err));
        }
    }
    link_and_unlink_no_replace_outcome(from, to, exists_message, remove_source)
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
fn is_noreplace_unsupported(err: &std::io::Error) -> bool {
    err.raw_os_error()
        .is_some_and(|code| code == libc::ENOSYS || code == libc::EOPNOTSUPP || code == libc::ENOTSUP || code == libc::EINVAL)
}

#[cfg(target_os = "linux")]
fn rename_noreplace_raw(src: &std::ffi::CStr, dst: &std::ffi::CStr) -> libc::c_int {
    // SAFETY: `src` and `dst` are valid NUL-terminated C strings; `renameat2`
    // with `RENAME_NOREPLACE` atomically fails with `EEXIST` if `dst` exists.
    unsafe { libc::renameat2(libc::AT_FDCWD, src.as_ptr(), libc::AT_FDCWD, dst.as_ptr(), libc::RENAME_NOREPLACE) }
}

#[cfg(target_os = "macos")]
fn rename_noreplace_raw(src: &std::ffi::CStr, dst: &std::ffi::CStr) -> libc::c_int {
    // SAFETY: `src` and `dst` are valid NUL-terminated C strings; `renamex_np`
    // with `RENAME_EXCL` atomically fails with `EEXIST` if `dst` exists.
    unsafe { libc::renamex_np(src.as_ptr(), dst.as_ptr(), libc::RENAME_EXCL) }
}

#[cfg(unix)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct FileIdentity {
    dev: u64,
    ino: u64,
    nlink: u64,
    size: u64,
    modified: SystemTime,
}

#[cfg(unix)]
impl FileIdentity {
    fn from_metadata(meta: &std::fs::Metadata) -> Option<Self> {
        use std::os::unix::fs::MetadataExt;
        Some(Self {
            dev: meta.dev(),
            ino: meta.ino(),
            nlink: meta.nlink(),
            size: meta.len(),
            modified: meta.modified().ok()?,
        })
    }

    fn same_hard_linked(self, other: Self) -> bool {
        self.ino != 0
            && self.dev == other.dev
            && self.ino == other.ino
            && self.nlink >= 2
            && other.nlink >= 2
            && self.size == other.size
            && self.modified == other.modified
    }
}

#[cfg(unix)]
fn same_hard_linked_metadata(from_meta: &std::fs::Metadata, to_meta: &std::fs::Metadata) -> bool {
    let (Some(from_id), Some(to_id)) = (FileIdentity::from_metadata(from_meta), FileIdentity::from_metadata(to_meta)) else {
        return false;
    };
    from_id.same_hard_linked(to_id)
}

#[cfg(not(unix))]
fn same_hard_linked_metadata(_from_meta: &std::fs::Metadata, _to_meta: &std::fs::Metadata) -> bool {
    false
}

fn same_hard_linked_with_to_meta(from: &Path, to_meta: &std::fs::Metadata) -> bool {
    let Ok(from_meta) = std::fs::symlink_metadata(from) else {
        return false;
    };
    same_hard_linked_metadata(&from_meta, to_meta)
}

fn same_hard_linked_file(from: &Path, to: &Path) -> bool {
    let Ok(to_meta) = std::fs::symlink_metadata(to) else {
        return false;
    };
    same_hard_linked_with_to_meta(from, &to_meta)
}

/// Fallback non-overwriting move via `hard_link` + source unlink.
///
/// Never deletes `to` if unlinking `from` fails: on network filesystems a
/// failed unlink (`EIO`, `ESTALE`, or a retried `ENOENT`) may have already
/// removed `from`, so deleting `to` would destroy the only remaining copy.
/// When `from` is already gone (`NotFound`), the move succeeded; on any other
/// error both paths are left intact so a retry can finish by recognizing the
/// shared hard-linked inode.
fn link_and_unlink_no_replace_outcome(
    from: &Path,
    to: &Path,
    exists_message: &'static str,
    remove_source: impl FnOnce(&Path) -> std::io::Result<()>,
) -> Result<(), MoveFailure> {
    if let Err(err) = std::fs::hard_link(from, to) {
        if err.kind() == std::io::ErrorKind::AlreadyExists {
            if same_hard_linked_file(from, to) {
                return unlink_source_after_link(from, remove_source).map_err(MoveFailure::Linked);
            }
            return Err(MoveFailure::uncertain(std::io::ErrorKind::AlreadyExists, exists_message));
        }
        return Err(MoveFailure::Uncertain(err));
    }
    unlink_source_after_link(from, remove_source).map_err(MoveFailure::Linked)
}

fn unlink_source_after_link(from: &Path, remove_source: impl FnOnce(&Path) -> std::io::Result<()>) -> std::io::Result<()> {
    match remove_source(from) {
        Ok(()) => Ok(()),
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(err) => Err(err),
    }
}

async fn probe_candidates(candidates: &[PathBuf; 2], id: &str) -> DiskPresence {
    let mut had_error = false;
    for candidate in candidates {
        match tokio::fs::metadata(candidate).await {
            Ok(metadata) if metadata.is_file() => return DiskPresence::Present,
            Ok(_) => {}
            Err(error)
                if error.kind() == std::io::ErrorKind::NotFound || error.kind() == std::io::ErrorKind::NotADirectory => {}
            Err(error) => {
                tracing::warn!(
                    path = %candidate.display(),
                    session = %id,
                    %error,
                    "failed to stat transcript candidate; treating transcript as present"
                );
                had_error = true;
            }
        }
    }
    if had_error {
        DiskPresence::Error
    } else {
        DiskPresence::Missing
    }
}

async fn list_dir(
    paths: &Paths,
    source: Source,
    agent: Option<&str>,
    bindings: Option<&BTreeMap<String, String>>,
    dir: &Path,
    titles: &std::collections::HashMap<String, String>,
    out: &mut Vec<SessionSummary>,
) {
    let Ok(mut entries) = tokio::fs::read_dir(dir).await else {
        return;
    };
    while let Ok(Some(entry)) = entries.next_entry().await {
        let name = entry.file_name().to_string_lossy().into_owned();
        let Some(id) = name.strip_suffix(".jsonl").filter(|id| valid_id(id)) else {
            continue;
        };
        let account_id = bindings.and_then(|map| map.get(id).cloned());
        if let Some(summary) = summary_of_file(paths, source, agent, account_id, &dir.join(&name), id, titles).await {
            out.push(summary);
        }
    }
}

/// Reusable [`Transcripts`] implementation for an ACP-backed provider.
pub struct AcpTranscriptSource {
    /// Session source (`Source::Acp` or `Source::Agy`).
    pub source: Source,
    /// Instance subdirectory (`"acp-sessions"` or `"agy-sessions"`).
    pub subdir: &'static str,
    /// On-disk transcript layout.
    pub layout: Layout,
    /// Whether this source carries account bindings from `bindings`.
    pub use_bindings: bool,
    /// Whether sessions of this source count as "own sessions" for onboarding.
    pub count_own_sessions: bool,
    /// Error message when a session was not started by this server.
    pub external_reason: &'static str,
}

impl AcpTranscriptSource {
    /// Open this source's on-disk [`TranscriptStore`] for `paths`.
    pub fn store(&self, paths: &Paths) -> TranscriptStore {
        TranscriptStore::of(paths, self.subdir, self.layout)
    }
}

impl Transcripts for AcpTranscriptSource {
    fn source(&self) -> Source {
        self.source
    }

    fn has_own_sessions<'a>(&'a self, paths: &'a Paths) -> BoxFuture<'a, bool> {
        Box::pin(async move {
            if !self.count_own_sessions {
                return false;
            }
            self.store(paths).has_any_active().await
        })
    }

    fn list<'a>(&'a self, paths: &'a Paths, bindings: &'a BTreeMap<String, String>) -> BoxFuture<'a, Vec<SessionSummary>> {
        Box::pin(async move {
            let b = self.use_bindings.then_some(bindings);
            self.store(paths).list_sessions(paths, self.source, false, b).await
        })
    }

    fn list_archived<'a>(&'a self, paths: &'a Paths, bindings: &'a BTreeMap<String, String>) -> BoxFuture<'a, Vec<SessionSummary>> {
        Box::pin(async move {
            let b = self.use_bindings.then_some(bindings);
            self.store(paths).list_sessions(paths, self.source, true, b).await
        })
    }

    fn find<'a>(&'a self, paths: &'a Paths, id: &'a str) -> BoxFuture<'a, Option<SessionSummary>> {
        Box::pin(async move { self.store(paths).find_session(paths, self.source, id).await })
    }

    fn find_file<'a>(&'a self, paths: &'a Paths, id: &'a str) -> BoxFuture<'a, Option<PathBuf>> {
        Box::pin(async move { self.store(paths).locate(id).await.map(|(_, path)| path) })
    }

    fn find_file_including_archived<'a>(&'a self, paths: &'a Paths, id: &'a str) -> BoxFuture<'a, Option<PathBuf>> {
        Box::pin(async move {
            let store = self.store(paths);
            if let Some((_, path)) = store.locate(id).await {
                return Some(path);
            }
            store.locate_archived(id).await.map(|(_, path)| path)
        })
    }

    fn transcript_disk_presence<'a>(&'a self, paths: &'a Paths, id: &'a str) -> BoxFuture<'a, DiskPresence> {
        Box::pin(async move { self.store(paths).disk_presence(id).await })
    }

    fn is_archived<'a>(&'a self, paths: &'a Paths, id: &'a str) -> BoxFuture<'a, bool> {
        Box::pin(async move { self.store(paths).locate_archived(id).await.is_some() })
    }

    fn parse<'a>(&'a self, _paths: &'a Paths, file_path: &'a Path) -> BoxFuture<'a, std::io::Result<Vec<TranscriptItem>>> {
        Box::pin(parse_transcript(file_path))
    }

    fn resumable(&self) -> Option<&dyn Resumable> {
        Some(&AcpResumable)
    }

    fn cli_choice<'a>(&'a self, file_path: &'a Path) -> BoxFuture<'a, Option<CliChoice>> {
        Box::pin(read_cli_choice(file_path))
    }

    fn context<'a>(&'a self, file_path: &'a Path) -> BoxFuture<'a, Option<ContextUsage>> {
        Box::pin(read_acp_context(file_path))
    }

    fn spoken_texts(&self, entry: &Map<String, Value>) -> Vec<String> {
        spoken_texts(entry)
    }

    fn external_reason(&self) -> String {
        self.external_reason.to_string()
    }

    fn watch_dirs<'a>(&'a self, paths: &'a Paths) -> BoxFuture<'a, Vec<PathBuf>> {
        Box::pin(async move {
            let dir = self.store(paths).dir();
            if let Err(error) = tokio::fs::create_dir_all(&dir).await {
                tracing::warn!(path = %dir.display(), %error, "cannot create ACP transcripts directory");
            }
            vec![dir]
        })
    }
}

#[cfg(test)]
mod tests;
