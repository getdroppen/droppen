//! The one way this server writes a file only its own user may read.
//!
//! Key material, password hashes, session tokens and the setup code all live in
//! files nobody else on the machine may read, and each of them is read back by
//! the next run — so the write has to be atomic as well as private:
//!
//! 1. write to a fresh temp file and `rename`, so a crash cannot leave half a
//!    store, and a reader never sees a partial one;
//! 2. create that temp file `create_new` with mode `0600`, so the bytes are
//!    never world-readable — not even for the instant between `write` and a
//!    `chmod` — and a temp file left by an earlier crash is never reused;
//! 3. set `0600` once more before moving it into place, so the mode does not
//!    depend on the umask or on how the inode came to exist;
//! 4. optionally create a missing parent directory `0700`, for the writers that
//!    own the directory they write into (the agent's key/state paths).
//!
//! The rule was written out at each of the five sites that needed it, which is
//! how one of the steps goes missing from one of them; this is the one copy.
//!
//! [`check_private`] is the reading side: it fails for a file that others can
//! read, which a key store refuses and a cache starts again.

use std::io::Write;
use std::path::Path;

#[cfg(unix)]
use std::os::unix::fs::PermissionsExt;

/// Write `data` to `path` as a new `0600` file, atomically.
///
/// The parent directory must already exist; a missing one is `NotFound`, which
/// is what every caller except the agent's own directories reported before the
/// rule was shared.
pub fn write_private(path: &Path, data: &[u8]) -> std::io::Result<()> {
    write(path, data, false)
}

/// [`write_private`] for a caller whose directory may not exist yet: creates the
/// whole parent chain `0700` first. The agent's key, state and rotation paths
/// have always done this; a missing `plugin export --out` directory has not.
pub(crate) fn write_private_creating_parent(path: &Path, data: &[u8]) -> std::io::Result<()> {
    write(path, data, true)
}

/// Write `data` to `path` as a new 0600 file in a 0700 directory, atomically:
/// a half-written key file must never be what the next run finds.
///
/// [`write_private_creating_parent`], with the path added to the error: the
/// shape the agent's key and state stores, and the stores built like them,
/// report.
pub fn write_private_reporting_path(path: &Path, data: &[u8]) -> Result<(), String> {
    write_private_creating_parent(path, data).map_err(|error| format!("{}: {error}", path.display()))
}

/// Create `dir` (and any missing parents) with mode `0700` on Unix, and
/// tighten `dir`'s own mode to `0700` even if it already existed with looser
/// permissions.
pub fn ensure_private_dir(dir: &Path) -> std::io::Result<()> {
    let mut builder = std::fs::DirBuilder::new();
    builder.recursive(true);
    #[cfg(unix)]
    std::os::unix::fs::DirBuilderExt::mode(&mut builder, 0o700);
    builder.create(dir)?;
    #[cfg(unix)]
    std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o700))?;
    Ok(())
}

/// Fails for a file that others can read, naming it and its mode: a key store
/// refuses such a file, a cache starts again.
#[cfg(unix)]
pub fn check_private(path: &Path) -> Result<(), String> {
    use std::os::unix::fs::PermissionsExt;
    let mode = std::fs::metadata(path)
        .map_err(|e| format!("{}: {e}", path.display()))?
        .permissions()
        .mode();
    if mode & 0o077 != 0 {
        return Err(format!(
            "{} is readable by others (mode {:o}); chmod 600 it, or delete it to make a new identity",
            path.display(),
            mode & 0o777
        ));
    }
    Ok(())
}

/// No file modes to check off Unix, so every file passes.
#[cfg(not(unix))]
pub fn check_private(_: &Path) -> Result<(), String> {
    Ok(())
}

/// Fails for an already-open file descriptor that is not a regular file, is
/// not owned by the current effective UID, or that others can read (mode bits
/// `0o077`), without naming its host path.
///
/// Inspects the opened file directly (`fstat`) so callers avoid TOCTOU races
/// between a path-based permission check and reading the file contents.
pub fn check_private_file(file: &std::fs::File) -> Result<(), String> {
    let meta = file
        .metadata()
        .map_err(|error| format!("cannot inspect file permissions: {error}"))?;
    if !meta.is_file() {
        return Err("not a regular file".to_string());
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        // SAFETY: `geteuid` is an infallible POSIX syscall with no preconditions.
        let expected_uid = unsafe { libc::geteuid() };
        let actual_uid = meta.uid();
        if actual_uid != expected_uid {
            return Err(format!("file is owned by uid {actual_uid}; expected {expected_uid}"));
        }
        let mode = meta.permissions().mode();
        if mode & 0o077 != 0 {
            return Err(format!("file is readable by others (mode {:o}); expected 0600", mode & 0o777));
        }
    }
    Ok(())
}

/// Open `path` without following symlinks (`O_NOFOLLOW` on Unix), verify it is
/// a private regular file owned by the current user (`0600`), and read at most
/// `max_bytes` bytes.
pub fn read_private_file_bounded(path: &Path, max_bytes: u64) -> Result<Vec<u8>, String> {
    use std::io::Read;

    let mut options = std::fs::OpenOptions::new();
    options.read(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::custom_flags(&mut options, libc::O_NOFOLLOW);
    let file = options
        .open(path)
        .map_err(|error| format!("cannot open private file: {error}"))?;
    check_private_file(&file)?;
    let mut buf = Vec::new();
    file.take(max_bytes.saturating_add(1))
        .read_to_end(&mut buf)
        .map_err(|error| format!("cannot read private file: {error}"))?;
    if buf.len() as u64 > max_bytes {
        return Err(format!("private file exceeds {max_bytes} byte limit"));
    }
    Ok(buf)
}

fn write(path: &Path, data: &[u8], create_parent: bool) -> std::io::Result<()> {
    let dir = path.parent().filter(|dir| !dir.as_os_str().is_empty()).unwrap_or(Path::new("."));
    if create_parent {
        let mut builder = std::fs::DirBuilder::new();
        builder.recursive(true);
        #[cfg(unix)]
        std::os::unix::fs::DirBuilderExt::mode(&mut builder, 0o700);
        builder.create(dir)?;
    }
    let name = path.file_name().and_then(|name| name.to_str()).unwrap_or("file");
    // Unique, so two writers of the same path (or a temp left by a crash) can
    // never collide, and `create_new` can never reopen an inode with a mode
    // somebody else gave it.
    let tmp = dir.join(format!(".{name}.{}.tmp", uuid::Uuid::new_v4()));
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
    let written = options.open(&tmp).and_then(|mut file| {
        file.write_all(data)?;
        file.sync_all()?;
        #[cfg(unix)]
        file.set_permissions(std::fs::Permissions::from_mode(0o600))?;
        std::fs::rename(&tmp, path)
    });
    if let Err(error) = written {
        let _ = std::fs::remove_file(&tmp);
        return Err(error);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(unix)]
    #[test]
    fn the_file_is_0600_and_the_directory_it_created_is_0700() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("made/up").join("secret.json");
        write_private_creating_parent(&path, b"{\"token\":\"x\"}").expect("write");
        assert_eq!(std::fs::read(&path).expect("read back"), b"{\"token\":\"x\"}");
        assert_eq!(std::fs::metadata(&path).expect("metadata").permissions().mode() & 0o777, 0o600);
        assert_eq!(
            std::fs::metadata(path.parent().expect("parent")).expect("metadata").permissions().mode() & 0o777,
            0o700
        );
    }

    #[test]
    fn a_missing_parent_directory_is_still_not_found() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("missing").join("secret.json");
        let error = write_private(&path, b"x").expect_err("no directory to write into");
        assert_eq!(error.kind(), std::io::ErrorKind::NotFound);
        assert!(!path.parent().expect("parent").exists(), "and nothing was created");
    }

    #[test]
    fn a_write_replaces_what_was_there_and_leaves_no_temp_behind() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("state.json");
        write_private(&path, b"first").expect("first write");
        write_private(&path, b"second").expect("second write");
        assert_eq!(std::fs::read(&path).expect("read back"), b"second");
        let leftovers = std::fs::read_dir(dir.path())
            .expect("read_dir")
            .filter_map(Result::ok)
            .filter(|entry| entry.file_name().to_string_lossy().ends_with(".tmp"))
            .count();
        assert_eq!(leftovers, 0, "the temp file is renamed, never left behind");
    }

    #[cfg(unix)]
    #[test]
    fn ensure_private_dir_tightens_preexisting_loose_directory_to_0700() {
        let dir = tempfile::tempdir().expect("tempdir");
        let target = dir.path().join("mcp-configs");
        std::fs::create_dir(&target).expect("create dir");
        std::fs::set_permissions(&target, std::fs::Permissions::from_mode(0o755)).expect("chmod 755");
        assert_eq!(std::fs::metadata(&target).unwrap().permissions().mode() & 0o777, 0o755);

        ensure_private_dir(&target).expect("tighten dir");
        assert_eq!(std::fs::metadata(&target).unwrap().permissions().mode() & 0o777, 0o700);
    }

    #[cfg(unix)]
    #[test]
    fn check_private_file_accepts_0600_and_rejects_loose_modes_and_dirs() {
        let dir = tempfile::tempdir().expect("tempdir");
        let private_path = dir.path().join("private.json");
        write_private(&private_path, b"{}").expect("write private");
        let private_file = std::fs::File::open(&private_path).expect("open private");
        assert!(check_private_file(&private_file).is_ok());

        std::fs::set_permissions(&private_path, std::fs::Permissions::from_mode(0o644)).expect("chmod 644");
        let loose_file = std::fs::File::open(&private_path).expect("open loose");
        let err = check_private_file(&loose_file).expect_err("must reject 0644");
        assert!(err.contains("644"), "{err}");
        assert!(!err.contains(&private_path.display().to_string()), "must not expose path: {err}");

        let dir_handle = std::fs::File::open(dir.path()).expect("open dir");
        assert!(check_private_file(&dir_handle).is_err(), "directory must be rejected");
    }
}
