//! Non-overwriting archive and unarchive transcript file moves, pre-move
//! mtime stamping, and hard-link identity checks.

use std::path::Path;
use std::time::{Duration, SystemTime};

pub(super) const ARCHIVE_EXISTS_MSG: &str = "an archived transcript for this session already exists";
pub(super) const UNARCHIVE_EXISTS_MSG: &str = "an active transcript for this session already exists";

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
pub(super) enum MoveFailure {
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
    pub(super) fn uncertain(kind: std::io::ErrorKind, message: &'static str) -> Self {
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
pub(super) struct InodeId {
    dev: u64,
    ino: u64,
}

#[cfg(not(unix))]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct InodeId;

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
pub(super) enum PathInodeState {
    SameFile,
    Missing,
    DifferentFile,
    Unknown,
}

pub(super) fn inspect_path_inode(path: &Path, expected: Option<InodeId>) -> PathInodeState {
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
pub(super) fn move_error_proves_unmoved(err: &std::io::Error) -> bool {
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

pub(super) fn mtime_matches(actual: SystemTime, target: SystemTime) -> bool {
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

pub(super) trait ArchiveFs {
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

pub(super) fn archive_file_sync_with(from: &Path, to: &Path, fs: &mut dyn ArchiveFs) -> std::io::Result<()> {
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

pub(super) fn rename_no_replace_outcome(from: &Path, to: &Path, exists_message: &'static str) -> Result<(), MoveFailure> {
    #[cfg(any(test, feature = "test-support"))]
    if let Some(hold) = crate::testing::take_hold(from) {
        return link_and_unlink_no_replace_outcome(from, to, exists_message, |path| {
            hold.wait();
            std::fs::remove_file(path)
        });
    }
    rename_no_replace_outcome_with(from, to, exists_message, |path| std::fs::remove_file(path))
}

pub(super) fn rename_no_replace_outcome_with(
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
pub(super) fn is_noreplace_unsupported(err: &std::io::Error) -> bool {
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
pub(super) struct FileIdentity {
    pub(super) dev: u64,
    pub(super) ino: u64,
    pub(super) nlink: u64,
    pub(super) size: u64,
    pub(super) modified: SystemTime,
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

    pub(super) fn same_hard_linked(self, other: Self) -> bool {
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

pub(super) fn same_hard_linked_file(from: &Path, to: &Path) -> bool {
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
pub(super) fn link_and_unlink_no_replace_outcome(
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
