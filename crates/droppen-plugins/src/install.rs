//! Installing and reading back a plugin package.
//!
//! A plugin package is a `pnpm pack` / `npm pack` tarball: a gzip'd tar whose
//! every entry sits under `package/`, whose `package/package.json` carries a
//! `droppen` manifest, and whose entry module is a relative `.js`/`.mjs` file
//! inside it (`docs/plugins/runtime.md` §1). An install unpacks and checks one
//! into `<instance>/plugin-packages/<id>/`; the directory is the installed
//! package, with its `package.json` at the top.
//!
//! # Refusing rather than repairing
//!
//! Every rule in §1 is a refusal here, and the message says which: an entry
//! that is not a regular file or a directory (symlinks and hard links above
//! all), an absolute path, a `..` segment, more than 2,000 files or 64 MiB
//! unpacked, a tarball over 32 MiB, a missing or `droppen`-less
//! `package.json`, a manifest the SDK refuses, an engine range this host does
//! not satisfy, and an entry outside the package or not a `.js`/`.mjs` file.
//! Nothing is unpacked with the tar's own modes or timestamps: files are
//! created afresh as regular files, so a mode bit or a link cannot survive
//! the trip.
//!
//! # Bounds a malicious tarball cannot argue with
//!
//! The tar crate reads GNU long-name and PAX header bodies whole, before this
//! module ever sees an entry, so the *decompressed stream itself* is held to
//! [`MAX_DECOMPRESSED_BYTES`] — the unpacked limit plus header headroom — by
//! a [`Read::take`] around the gzip decoder. A header that claims gigabytes
//! can therefore cost at most that much memory, and an entry whose path comes
//! out of one is refused before the path is ever copied into a message
//! ([`MAX_ENTRY_PATH`], and every echoed path is shortened). An entry that is
//! not a regular file may not carry a size at all: a directory header with a
//! 33 GiB size field is refused at the header, not skipped through.
//!
//! # The swap
//!
//! One version per plugin per instance. An install unpacks into a temporary
//! directory beside the final one and checks everything there. The swap
//! itself is one `renameatx_np(RENAME_SWAP)` (macOS) or
//! `renameat2(RENAME_EXCHANGE)` (Linux) where the filesystem takes it, so the
//! package directory names a complete package at every instant and a crash has
//! nothing to put back; elsewhere, and where the kernel refuses the exchange,
//! the old directory is moved aside first and a sweep restores it. A refusal
//! anywhere before the swap removes the temporary directory and leaves the
//! previous install exactly as it was.
//!
//! Installs and uninstalls take a per-instance `flock` on
//! `plugin-packages/.lock`, so two processes — the server and the CLI, or two
//! requests — serialize rather than race over the same id. The same lock
//! guards a sweep of `.tmp-*`, `.del-*` and `.old-*` leftovers: temporary and
//! deleted directories are removed, and an `.old-<id>.<uuid>` whose `<id>` is
//! missing is put back (the fallback swap's crash window), or removed when the
//! id is there again.
//!
//! # The install record
//!
//! The build id (`<version>-<first 12 hex of the tarball's sha256>`) names the
//! exact bytes that were installed, and no file inside the package records
//! it, so each install writes `.droppen-install.json` beside the package's
//! `package.json`. Reading an installed package back — for `GET /api/plugins`,
//! the feed, or the asset route — needs that record as well as
//! `package.json`; a directory without one is not an install, and is left
//! out with a warning rather than served. The file is the host's, not the
//! package's: a package that ships one (in any case; APFS would treat
//! `.DROPPEN-INSTALL.JSON` as the same name) is refused, and the asset route
//! never serves it.

use std::fs;
use std::io;
#[cfg(doc)]
use std::io::Read;
use std::path::{Path, PathBuf};

use droppen_plugin_sdk::{valid_id, Manifest};
use serde::{Deserialize, Serialize};

mod unpack;

pub use unpack::is_record_path;
use unpack::{resolve_entry, unpack, PackageJson};

/// The most one `POST /api/plugins` (or one `plugin install`) may carry.
pub const MAX_TARBALL_BYTES: usize = 32 * 1024 * 1024;
/// The most a package may unpack to, across its regular files.
pub const MAX_UNPACKED_BYTES: u64 = 64 * 1024 * 1024;
/// The most the *decompressed tar stream* may be, headers and padding
/// included. The unpacked limit plus headroom for 2,000 headers, their
/// padding and the long-name/PAX bodies tar reads before yielding an entry.
pub const MAX_DECOMPRESSED_BYTES: u64 = MAX_UNPACKED_BYTES + 16 * 1024 * 1024;
/// The most regular files a package may hold.
pub const MAX_FILES: usize = 2_000;
/// The longest tar entry path this host will even look at. A path over the
/// platform's `PATH_MAX` could not be created anyway, and a GNU long-name
/// header can otherwise hand this module megabytes of "path".
const MAX_ENTRY_PATH: usize = 4_096;
/// The longest refusal message a package's own text may stretch to. Every
/// `Refused` message goes back in a `400` body, and a package can put a
/// megabyte-long name in its `package.json` as readily as in a tar header.
const MAX_MESSAGE_CHARS: usize = 512;
/// Where an install writes its own record, inside the package directory.
pub const RECORD_FILE: &str = ".droppen-install.json";
/// The record's format tag.
const RECORD_FORMAT: &str = "droppen.plugin-install.v1";
/// The lock serializing installs and uninstalls of one instance's packages.
const LOCK_FILE: &str = ".lock";

/// Why an install or a removal was refused.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum InstallError {
    /// The package is not one this host may install; the message says why.
    Refused(String),
    /// The tarball (or the package it carries) is over a limit.
    TooLarge {
        /// Human-readable.
        message: String,
        /// The limit that was passed, in bytes.
        limit: u64,
    },
    /// The instance directory could not be read or written.
    Failed(String),
    /// There is no installed package of that id.
    NotFound(String),
}

impl std::fmt::Display for InstallError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Refused(message) | Self::Failed(message) | Self::NotFound(message) => f.write_str(message),
            Self::TooLarge { message, .. } => f.write_str(message),
        }
    }
}

impl std::error::Error for InstallError {}

/// One plugin package as it sits unpacked on disk.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Installed {
    /// The manifest its `package.json` declares.
    pub manifest: Manifest,
    /// `<version>-<first 12 hex of the tarball's sha256>`.
    pub build: String,
    /// The entry module, relative to the package directory and `/`-separated
    /// (`dist/index.js`).
    pub entry: String,
}

/// The record an install leaves in the package directory.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct Record {
    format: String,
    id: String,
    version: String,
    build: String,
    sha256: String,
    entry: String,
    installed_at: String,
}

/// `<instance>/plugin-packages`.
pub fn packages_dir(instance_dir: &Path) -> PathBuf {
    instance_dir.join("plugin-packages")
}

/// `<instance>/plugin-packages/<id>`.
pub fn package_dir(instance_dir: &Path, id: &str) -> PathBuf {
    packages_dir(instance_dir).join(id)
}

/// Unpack, check and swap in `tarball` as the instance's copy of its plugin.
///
/// Returns what was installed, on the id the package names. The previous
/// install of that id, if any, is replaced; the plugin's documents
/// (`plugins/<id>/store.db`) are not touched.
pub fn install(instance_dir: &Path, tarball: &[u8]) -> Result<Installed, InstallError> {
    if tarball.len() > MAX_TARBALL_BYTES {
        return Err(too_large(
            format!("the tarball is over {MAX_TARBALL_BYTES} bytes"),
            MAX_TARBALL_BYTES as u64,
        ));
    }
    let sha256 = droppen_base::text::sha256_hex(tarball);
    let parent = packages_dir(instance_dir);
    fs::create_dir_all(&parent).map_err(|error| failed(format!("cannot make {}: {error}", parent.display())))?;
    // Held for the whole install: the sweep, the unpack and the swap. The CLI
    // takes the same lock, so it serializes with a running server.
    let _lock = lock_packages(&parent)?;
    sweep_stale(&parent);

    let temp = parent.join(format!(".tmp-{}", uuid::Uuid::new_v4()));
    let guard = TempDir::new(&temp);
    fs::create_dir(&temp).map_err(|error| failed(format!("cannot make {}: {error}", temp.display())))?;

    let (manifest, entry) = unpack(tarball, &temp)?;
    let id = manifest.id.as_str().to_string();
    let build = format!("{}-{}", manifest.version, &sha256[..12]);
    let record = Record {
        format: RECORD_FORMAT.to_string(),
        id: id.clone(),
        version: manifest.version.to_string(),
        build: build.clone(),
        sha256,
        entry: entry.clone(),
        installed_at: super::store::now(),
    };
    let encoded = serde_json::to_vec_pretty(&record).expect("an install record serialises");
    fs::write(temp.join(RECORD_FILE), encoded)
        .map_err(|error| failed(format!("cannot write the install record: {error}")))?;

    swap_into_place(&temp, &package_dir(instance_dir, &id), &id, &parent)?;
    guard.keep();

    Ok(Installed {
        manifest,
        build,
        entry,
    })
}

/// Remove an installed package. Its documents and its on/off decision stay.
///
/// The directory is renamed aside under the lock first, so the id stops naming
/// a package even if removing the bytes fails. The aside name is a `.del-`
/// one, which the sweep always deletes: an uninstall must never come back,
/// unlike the `.old-<id>.*` a fallback swap leaves for the sweep to restore.
pub fn uninstall(instance_dir: &Path, id: &str) -> Result<(), InstallError> {
    if !valid_id(id) {
        return Err(InstallError::NotFound(format!("no plugin {id:?} is installed")));
    }
    let parent = packages_dir(instance_dir);
    if !parent.exists() {
        return Err(InstallError::NotFound(format!("no plugin {id:?} is installed")));
    }
    let _lock = lock_packages(&parent)?;
    sweep_stale(&parent);
    let dir = package_dir(instance_dir, id);
    match fs::symlink_metadata(&dir) {
        Ok(meta) if meta.is_dir() => {}
        _ => return Err(InstallError::NotFound(format!("no plugin {id:?} is installed"))),
    }
    let aside = parent.join(format!(".del-{}", uuid::Uuid::new_v4()));
    fs::rename(&dir, &aside).map_err(|error| {
        if error.kind() == io::ErrorKind::NotFound {
            InstallError::NotFound(format!("no plugin {id:?} is installed"))
        } else {
            failed(format!("cannot move {} aside: {error}", dir.display()))
        }
    })?;
    if let Err(error) = fs::remove_dir_all(&aside) {
        tracing::warn!(path = %aside.display(), %error, "cannot remove an uninstalled plugin package; it is swept later");
    }
    Ok(())
}

/// The build an installed package records right now, if the record reads.
///
/// The asset route asks again after reading a file: a swap that lands between
/// its first look and its read must not let the new build's bytes go out under
/// the old (immutable) URL.
pub fn recorded_build(dir: &Path) -> Option<String> {
    let text = fs::read_to_string(dir.join(RECORD_FILE)).ok()?;
    serde_json::from_str::<Record>(&text).ok().map(|record| record.build)
}

/// Read one installed package back. `Err` means the directory is not an
/// install — a record or a `package.json` that cannot be read, an id that
/// does not match its directory, an entry that has gone.
pub fn read_package(dir: &Path) -> Result<Installed, String> {
    let id = dir
        .file_name()
        .and_then(|name| name.to_str())
        .filter(|id| valid_id(id))
        .ok_or_else(|| format!("{} is not a plugin directory", dir.display()))?;
    let text = fs::read_to_string(dir.join(RECORD_FILE)).map_err(|error| format!("{}: {error}", dir.join(RECORD_FILE).display()))?;
    let record: Record = serde_json::from_str(&text).map_err(|error| format!("{}: {error}", dir.join(RECORD_FILE).display()))?;
    if record.format != RECORD_FORMAT {
        return Err(format!("{} is in format {:?}, not {RECORD_FORMAT}", dir.join(RECORD_FILE).display(), record.format));
    }
    if record.id != id {
        return Err(format!("{} records plugin {:?}, not {id}", dir.join(RECORD_FILE).display(), record.id));
    }
    let package = serde_json::from_slice::<serde_json::Value>(&fs::read(dir.join("package.json")).map_err(|error| format!("{}: {error}", dir.join("package.json").display()))?)
        .map_err(|error| format!("{}: {error}", dir.join("package.json").display()))?;
    let manifest = package.manifest_of()?;
    if manifest.id.as_str() != id {
        return Err(format!("{} declares plugin {}, not {id}", dir.join("package.json").display(), manifest.id));
    }
    let version = manifest.version.to_string();
    let build_ok = record
        .build
        .strip_prefix(&format!("{version}-"))
        .is_some_and(|hex| hex.len() == 12 && hex.bytes().all(|b| b.is_ascii_hexdigit()));
    if !build_ok || record.version != version {
        return Err(format!(
            "{} records build {:?} for version {}, but package.json says {version}",
            dir.join(RECORD_FILE).display(),
            record.build,
            record.version
        ));
    }
    let entry = resolve_entry(dir, &record.entry)?;
    Ok(Installed {
        manifest,
        build: record.build,
        entry,
    })
}

/// Move `temp` to `final_dir`, replacing what is there in one step where the
/// filesystem can, and by a move-aside + sweep elsewhere.
fn swap_into_place(temp: &Path, final_dir: &Path, id: &str, parent: &Path) -> Result<(), InstallError> {
    if fs::symlink_metadata(final_dir).is_err() {
        return fs::rename(temp, final_dir)
            .map_err(|error| failed(format!("cannot move the new package into {}: {error}", final_dir.display())));
    }
    match exchange(temp, final_dir) {
        Ok(()) => {
            // `temp` now holds the previous package; removing it is cleanup,
            // not part of the swap.
            if let Err(error) = fs::remove_dir_all(temp) {
                tracing::warn!(path = %temp.display(), %error, "cannot remove the replaced plugin package; it is swept later");
            }
            Ok(())
        }
        Err(error) => {
            tracing::warn!(path = %final_dir.display(), %error, "the filesystem will not exchange directories; moving the old one aside instead");
            // `.old-<id>.<uuid>`: the id is what the sweep needs to put it
            // back if a crash lands between the two renames.
            let old = parent.join(format!(".old-{id}.{}", uuid::Uuid::new_v4()));
            fs::rename(final_dir, &old)
                .map_err(|error| failed(format!("cannot move the old package aside: {error}")))?;
            match fs::rename(temp, final_dir) {
                Ok(()) => {
                    if let Err(error) = fs::remove_dir_all(&old) {
                        tracing::warn!(path = %old.display(), %error, "cannot remove the replaced plugin package; it is swept later");
                    }
                    Ok(())
                }
                Err(error) => {
                    if let Err(restore) = fs::rename(&old, final_dir) {
                        tracing::error!(path = %final_dir.display(), %restore, "cannot put the previous plugin package back; the sweep will");
                    }
                    Err(failed(format!("cannot move the new package into {}: {error}", final_dir.display())))
                }
            }
        }
    }
}

/// Exchange two directory names in one operation, or fail if this platform or
/// filesystem cannot. Linux and macOS both can; the fallback in
/// [`swap_into_place`] covers the rest.
#[cfg(target_os = "linux")]
fn exchange(left: &Path, right: &Path) -> io::Result<()> {
    let left = c_path(left)?;
    let right = c_path(right)?;
    // SAFETY: both pointers are NUL-terminated strings owned for the call.
    let result = unsafe { libc::renameat2(libc::AT_FDCWD, left.as_ptr(), libc::AT_FDCWD, right.as_ptr(), libc::RENAME_EXCHANGE) };
    if result == 0 {
        Ok(())
    } else {
        Err(io::Error::last_os_error())
    }
}

#[cfg(target_os = "macos")]
fn exchange(left: &Path, right: &Path) -> io::Result<()> {
    let left = c_path(left)?;
    let right = c_path(right)?;
    // SAFETY: both pointers are NUL-terminated strings owned for the call.
    let result = unsafe { libc::renameatx_np(libc::AT_FDCWD, left.as_ptr(), libc::AT_FDCWD, right.as_ptr(), libc::RENAME_SWAP) };
    if result == 0 {
        Ok(())
    } else {
        Err(io::Error::last_os_error())
    }
}

#[cfg(not(any(target_os = "linux", target_os = "macos")))]
fn exchange(_left: &Path, _right: &Path) -> io::Result<()> {
    Err(io::Error::new(io::ErrorKind::Unsupported, "no atomic directory exchange on this platform"))
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
fn c_path(path: &Path) -> io::Result<std::ffi::CString> {
    use std::os::unix::ffi::OsStrExt;
    std::ffi::CString::new(path.as_os_str().as_bytes()).map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "a path with a NUL"))
}

/// One instance's packages are installed and removed one at a time: a `flock`
/// on `plugin-packages/.lock`, which the CLI takes too, so a running server
/// and `plugin install` cannot both be unpacking into the same id.
struct PackagesLock {
    #[allow(dead_code)]
    file: fs::File,
}

fn lock_packages(parent: &Path) -> Result<PackagesLock, InstallError> {
    let path = parent.join(LOCK_FILE);
    let file = fs::OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(&path)
        .map_err(|error| failed(format!("cannot open {}: {error}", path.display())))?;
    loop {
        match file.lock() {
            Ok(()) => return Ok(PackagesLock { file }),
            Err(error) if error.kind() == io::ErrorKind::Interrupted => {}
            Err(error) => return Err(failed(format!("cannot lock {}: {error}", path.display()))),
        }
    }
}

/// Clean up what a crash or an interrupted install left beside the packages:
/// temporary and `.del-` directories go, and an `.old-<id>.<uuid>` whose id is
/// missing is put back (a fallback swap that died between its two renames).
///
/// A `.del-` is an uninstall's renamed-aside copy and is never restored, even
/// if removing it failed halfway: an uninstall that came back would be worse
/// than a few bytes left on disk.
///
/// Called with the packages lock held, so nothing is moving underneath it.
fn sweep_stale(parent: &Path) {
    let Ok(entries) = fs::read_dir(parent) else {
        return;
    };
    for entry in entries.filter_map(Result::ok) {
        let name = entry.file_name().to_string_lossy().into_owned();
        let path = entry.path();
        if name.starts_with(".tmp-") || name.starts_with(".del-") {
            remove_tree(&path);
            continue;
        }
        let Some(rest) = name.strip_prefix(".old-") else {
            continue;
        };
        if let Some((id, _uuid)) = rest.split_once('.') {
            if valid_id(id) {
                let target = parent.join(id);
                if !target.exists() && fs::rename(&path, &target).is_ok() {
                    tracing::info!(plugin = id, "put back a plugin package an interrupted install had moved aside");
                    continue;
                }
            }
        }
        remove_tree(&path);
    }
}

fn remove_tree(path: &Path) {
    match fs::symlink_metadata(path) {
        Ok(meta) if meta.is_dir() => {
            let _ = fs::remove_dir_all(path);
        }
        Ok(_) => {
            let _ = fs::remove_file(path);
        }
        Err(_) => {}
    }
}

/// Removes a temporary directory unless the install took it over.
struct TempDir {
    path: PathBuf,
    keep: bool,
}

impl TempDir {
    fn new(path: &Path) -> Self {
        Self {
            path: path.to_path_buf(),
            keep: false,
        }
    }

    fn keep(mut self) {
        self.keep = true;
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        if !self.keep {
            let _ = fs::remove_dir_all(&self.path);
        }
    }
}

fn refused(message: impl Into<String>) -> InstallError {
    let mut message = message.into();
    if message.chars().count() > MAX_MESSAGE_CHARS {
        let cut = message.char_indices().nth(MAX_MESSAGE_CHARS).map_or(message.len(), |(index, _)| index);
        message.truncate(cut);
        message.push('…');
    }
    InstallError::Refused(message)
}

fn failed(message: impl Into<String>) -> InstallError {
    InstallError::Failed(message.into())
}

fn too_large(message: impl Into<String>, limit: u64) -> InstallError {
    InstallError::TooLarge {
        message: message.into(),
        limit,
    }
}

#[cfg(test)]
mod tests;
