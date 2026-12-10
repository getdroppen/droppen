//! Staging-upload lifecycle: marking sent attachments and sweeping abandoned ones.
//!
//! Each attachment saved by [`FileRoots::save_attachment`] lands in its own
//! `<uploads>/<uuid>/` directory. Once a message referencing it is accepted,
//! [`FileRoots::mark_uploads_sent`] plants [`SENT_UPLOAD_MARKER`] without
//! following symlinks; [`FileRoots::sweep_uploads`] reclaims unmarked staging
//! directories past [`UNSENT_UPLOAD_TTL`].

use std::path::Path;
use std::time::{Duration, SystemTime};

use super::FileRoots;

/// How long an uploaded-but-never-sent staging attachment survives before
/// [`FileRoots::sweep_uploads`] reclaims it. Sent attachments are marked with
/// [`SENT_UPLOAD_MARKER`] and stay with their sessions until session purge.
pub(super) const UNSENT_UPLOAD_TTL: Duration = Duration::from_secs(24 * 60 * 60);

/// Marker file placed inside `<uploads>/<id>/` once an upload is referenced by
/// an accepted session start, chat start, or message send.
pub(super) const SENT_UPLOAD_MARKER: &str = ".sent";

impl FileRoots {
    /// Mark uploaded attachment directories as referenced by a sent message so
    /// [`FileRoots::sweep_uploads`] preserves them with their session.
    ///
    /// The marker only matters in a directory [`FileRoots::save_attachment`]
    /// created: the sweep leaves every other entry of the uploads directory
    /// alone, marked or not. Paths outside the uploads root are ignored, and
    /// symlinks at the uploads root, upload directory, or marker path are never
    /// followed. Marker write failures are best-effort because the message
    /// itself has already been accepted.
    pub async fn mark_uploads_sent(&self, paths: &[String]) {
        if paths.is_empty() {
            return;
        }
        let uploads_root = self.0.uploads_dir();
        let Ok(root_meta) = tokio::fs::symlink_metadata(&uploads_root).await else {
            return;
        };
        if !root_meta.file_type().is_dir() {
            return;
        }
        for raw in paths {
            let path = Path::new(raw);
            let Ok(resolved) = self.assert_under_uploads(path) else {
                continue;
            };
            // Each upload sits in `<uploads>/<uuid>/<filename>`; only mark the
            // direct `<uuid>` directory under `uploads_dir()`.
            let Some(dir) = resolved.parent() else { continue };
            if dir.parent() != Some(uploads_root.as_path()) {
                continue;
            }
            let _ = write_sent_marker(dir).await;
        }
    }

    /// Delete the unreferenced staging directories [`FileRoots::save_attachment`]
    /// created that have not been touched for [`UNSENT_UPLOAD_TTL`] (24 hours).
    ///
    /// Attachments uploaded before a message is sent and never attached to an
    /// accepted message leave their staging directories behind; sent uploads
    /// carry [`SENT_UPLOAD_MARKER`] and are kept intact with their sessions.
    ///
    /// Nothing else in the uploads directory is touched, whatever its age. The
    /// CLIs are pointed at it with `--add-dir`, so users and agents keep their
    /// own entries there, and a directory whose files are edited in place keeps
    /// an old modification time. Only a real directory (a symlink is never
    /// followed) named as `save_attachment` names one is a staging directory.
    /// Failures are ignored throughout — a sweep that cannot run is not a reason
    /// to refuse to serve, and the next tick will try again.
    pub async fn sweep_uploads(&self) {
        let Ok(mut reader) = tokio::fs::read_dir(self.0.uploads_dir()).await else {
            // No uploads directory yet: nothing to sweep.
            return;
        };

        let now = SystemTime::now();
        while let Ok(Some(entry)) = reader.next_entry().await {
            if !entry.file_name().to_str().is_some_and(is_upload_dir_name) {
                continue;
            }
            let target = entry.path();
            // An unreadable entry is skipped, not a reason to abandon the sweep.
            let Ok(metadata) = tokio::fs::symlink_metadata(&target).await else {
                continue;
            };
            if !metadata.file_type().is_dir() {
                continue;
            }
            // Sent attachments stay with their sessions until session purge.
            // Any entry of the marker's name counts, a symlink unfollowed, and
            // so does a lookup that fails: only a marker known to be absent
            // lets the directory go.
            match tokio::fs::symlink_metadata(target.join(SENT_UPLOAD_MARKER)).await {
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
                _ => continue,
            }
            let Ok(modified) = metadata.modified() else { continue };
            if now.duration_since(modified).unwrap_or_default() > UNSENT_UPLOAD_TTL {
                let _ = tokio::fs::remove_dir_all(&target).await;
            }
        }
    }
}

/// Create `<dir>/.sent` without following symlinks at either `dir` or the
/// marker itself, treating an already-existing regular marker file as
/// idempotent success.
pub(super) async fn write_sent_marker(dir: &Path) -> std::io::Result<()> {
    let dir_meta = tokio::fs::symlink_metadata(dir).await?;
    if !dir_meta.file_type().is_dir() {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            "upload directory is not a regular directory",
        ));
    }

    let marker = dir.join(SENT_UPLOAD_MARKER);
    let mut options = tokio::fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        // `O_CREAT | O_EXCL` already refuses existing symlinks (including
        // dangling ones) atomically in the kernel; `O_NOFOLLOW` reinforces
        // the refusal at the syscall flag level.
        options.custom_flags(libc::O_NOFOLLOW);
    }

    match options.open(&marker).await {
        Ok(_file) => Ok(()),
        Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {
            let meta = tokio::fs::symlink_metadata(&marker).await?;
            if meta.file_type().is_file() {
                Ok(())
            } else {
                Err(std::io::Error::new(
                    std::io::ErrorKind::InvalidInput,
                    "upload marker is not a regular file",
                ))
            }
        }
        Err(error) => Err(error),
    }
}

/// Whether `name` is one [`FileRoots::save_attachment`] gives an upload's
/// directory: a UUID spelled as `Uuid::to_string` spells it, lower-case and
/// hyphenated. Another spelling of a UUID is someone else's name.
fn is_upload_dir_name(name: &str) -> bool {
    uuid::Uuid::parse_str(name).is_ok_and(|id| id.to_string() == name)
}
