//! Plugin capability keys, asset serving, and cloud package bundles.

use std::path::{Path, PathBuf};

use droppen_instance::db::scope;
use droppen_plugin_sdk::valid_id;

use super::install::{self, InstallError};
use super::{LockRecoverExt, PluginError, Plugins};

/// The `state.db` row holding the capability key, in scope `plugins`.
///
/// A key no plugin id can name: ids are lower-case, and this one is not.
const ASSET_KEY_ROW: &str = "assetKey";

/// A file of an installed plugin's, as the asset route serves it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Asset {
    /// The file's bytes.
    pub bytes: Vec<u8>,
    /// Its media type, by extension.
    pub content_type: &'static str,
}

/// The largest serialized package bundle answered by `GET /api/plugins/{id}/package`
/// (kept comfortably under the bridge's 64 MiB frame budget).
pub const MAX_PACKAGE_BUNDLE_BYTES: usize = 48 * 1024 * 1024;

/// How one file in a [`PackageBundle`] is encoded.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PackageEncoding {
    /// Plain UTF-8 text (JavaScript, CSS, JSON, SVG).
    Utf8,
    /// Standard base64 (binary assets such as images and fonts).
    Base64,
}

impl PackageEncoding {
    /// Wire string representation.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Utf8 => "utf8",
            Self::Base64 => "base64",
        }
    }
}

/// One file inside a [`PackageBundle`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PackageFile {
    /// Relative `/`-separated path inside the package directory.
    pub path: String,
    /// Media type by extension.
    pub content_type: &'static str,
    /// Encoding of [`Self::data`].
    pub encoding: PackageEncoding,
    /// UTF-8 source or base64 bytes.
    pub data: String,
}

/// An installed plugin package's files at its current build, delivered over
/// the end-to-end channel to a cloud sandbox frame (`docs/plugins/cloud.md` §3).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PackageBundle {
    /// Plugin id.
    pub id: String,
    /// Current build id (`<version>-<12 hex>`).
    pub build: String,
    /// Entry module path relative to the package root.
    pub entry: String,
    /// All regular files inside the package (excluding `.droppen-install.json`).
    pub files: Vec<PackageFile>,
}

impl Plugins {
    /// All regular files of an installed plugin's current build, for
    /// `GET /api/plugins/{id}/package`.
    pub fn package_bundle(&self, id: &str, require_cloud: bool) -> Result<PackageBundle, PluginError> {
        use base64::Engine as _;

        if !valid_id(id) {
            return Err(PluginError::NotFound(id.to_string()));
        }
        let package = self.installed_package(id).ok_or_else(|| PluginError::NotFound(id.to_string()))?;
        let status = self.evaluate(&package, None);
        if require_cloud {
            if !status.enabled || !status.cloud {
                return Err(PluginError::NotFound(id.to_string()));
            }
        } else if !status.enabled {
            return Err(PluginError::Disabled {
                id: id.to_string(),
                reason: status.reason,
            });
        }

        let dir = self.package_dir(id);
        let root = std::fs::canonicalize(&dir).map_err(|_| PluginError::NotFound(id.to_string()))?;
        let record_path = root.join(install::RECORD_FILE);
        let mut rel_paths = Vec::new();
        let mut stack = vec![(root.clone(), String::new())];
        while let Some((current, prefix)) = stack.pop() {
            let Ok(entries) = std::fs::read_dir(&current) else {
                continue;
            };
            for entry in entries.filter_map(Result::ok) {
                let file_name = entry.file_name();
                let Some(name) = file_name.to_str() else {
                    continue;
                };
                let rel = if prefix.is_empty() {
                    name.to_string()
                } else {
                    format!("{prefix}/{name}")
                };
                if install::is_record_path(&rel) {
                    continue;
                }
                let path = entry.path();
                let Ok(meta) = std::fs::symlink_metadata(&path) else {
                    continue;
                };
                if meta.file_type().is_symlink() {
                    continue;
                }
                if meta.is_dir() {
                    stack.push((path, rel));
                } else if meta.is_file() {
                    rel_paths.push((rel, path));
                }
            }
        }
        rel_paths.sort_by(|a, b| a.0.cmp(&b.0));

        let mut files = Vec::with_capacity(rel_paths.len());
        let mut total_bytes: usize = 0;
        for (rel, path) in rel_paths {
            let Ok(canon) = std::fs::canonicalize(&path) else {
                continue;
            };
            if !canon.starts_with(&root) || same_file(&canon, &record_path) {
                continue;
            }
            let bytes = std::fs::read(&canon).map_err(|error| {
                PluginError::Install(InstallError::Failed(format!("cannot read package file {rel}: {error}")))
            })?;
            let ct = content_type(&rel);
            let is_text = matches!(
                ct,
                "text/javascript" | "text/css" | "application/json" | "image/svg+xml"
            ) || rel.ends_with(".map")
                || rel.ends_with(".txt");
            let (encoding, data) = if is_text {
                match String::from_utf8(bytes) {
                    Ok(text) => (PackageEncoding::Utf8, text),
                    Err(err) => (
                        PackageEncoding::Base64,
                        base64::engine::general_purpose::STANDARD.encode(err.into_bytes()),
                    ),
                }
            } else {
                (
                    PackageEncoding::Base64,
                    base64::engine::general_purpose::STANDARD.encode(&bytes),
                )
            };
            total_bytes = total_bytes.saturating_add(data.len() + rel.len());
            if total_bytes > MAX_PACKAGE_BUNDLE_BYTES {
                return Err(PluginError::Install(InstallError::TooLarge {
                    message: format!("plugin {id:?} package exceeds {MAX_PACKAGE_BUNDLE_BYTES} bytes"),
                    limit: MAX_PACKAGE_BUNDLE_BYTES as u64,
                }));
            }
            files.push(PackageFile {
                path: rel,
                content_type: ct,
                encoding,
                data,
            });
        }
        // Guard against a concurrent package swap mixing files from two builds.
        if install::recorded_build(&root).as_deref() != Some(package.build.as_str()) {
            return Err(PluginError::NotFound(id.to_string()));
        }
        Ok(PackageBundle {
            id: id.to_string(),
            build: package.build,
            entry: package.entry,
            files,
        })
    }

    /// The instance's capability key, made on first need and remembered for
    /// the life of the process.
    pub(super) fn asset_key(&self) -> String {
        {
            let cached = self.asset_key.lock_or_recover();
            if let Some(key) = cached.as_ref() {
                return key.clone();
            }
        }
        let db = droppen_instance::db::at(&self.instance_db);
        let key = match db.kv_get(scope::PLUGINS, ASSET_KEY_ROW).filter(|key| valid_key(key)) {
            Some(key) => key,
            None => {
                // Two first asks may both make a key; only one row can win.
                // `INSERT OR IGNORE` then read back makes both answers agree,
                // so every URL any client holds names the same secret.
                let generated = random_key();
                db.kv_set_if_absent(scope::PLUGINS, ASSET_KEY_ROW, &generated);
                match db.kv_get(scope::PLUGINS, ASSET_KEY_ROW).filter(|key| valid_key(key)) {
                    Some(key) => key,
                    None => {
                        // An unreadable row, or a read-only database: use what
                        // this process made and try to leave it behind.
                        db.kv_set(scope::PLUGINS, ASSET_KEY_ROW, &generated);
                        generated
                    }
                }
            }
        };
        *self.asset_key.lock_or_recover() = Some(key.clone());
        key
    }

    /// The key if one has already been made — never makes one. The asset route
    /// asks with this: a request cannot bring a key into existence.
    fn stored_asset_key(&self) -> Option<String> {
        {
            let cached = self.asset_key.lock_or_recover();
            if let Some(key) = cached.as_ref() {
                return Some(key.clone());
            }
        }
        if !self.instance_db.exists() {
            // No database, so no key was ever made; do not make one now.
            return None;
        }
        let key = droppen_instance::db::at(&self.instance_db).kv_get(scope::PLUGINS, ASSET_KEY_ROW).filter(|key| valid_key(key))?;
        *self.asset_key.lock_or_recover() = Some(key.clone());
        Some(key)
    }

    /// One file of an installed, enabled plugin at its current build, for the
    /// asset route — or `None` for every case that route answers `404`: a
    /// wrong key, an unknown id, an old build, a plugin that is off or
    /// incompatible, a path outside the package, a directory.
    pub fn asset(&self, key: &str, id: &str, build: &str, path: &str) -> Option<Asset> {
        let expected = self.stored_asset_key()?;
        if key.len() != expected.len() || !bool::from(subtle::ConstantTimeEq::ct_eq(key.as_bytes(), expected.as_bytes())) {
            return None;
        }
        if !valid_id(id) {
            return None;
        }
        let package = self.installed_package(id)?;
        if package.build != build {
            return None;
        }
        if !self.evaluate(&package, None).enabled {
            return None;
        }
        if install::is_record_path(path) {
            return None;
        }
        let dir = self.package_dir(id);
        let file = resolve_inside(&dir, path)?;
        // Resolve both through the filesystem, not just the last component: a
        // symlink in the middle of the path (installs never make one, but the
        // directory may have been changed by hand) must not reach outside the
        // package. `starts_with` is component-wise, so `/a/bc` is not under
        // `/a/b`.
        let dir = std::fs::canonicalize(&dir).ok()?;
        let file = std::fs::canonicalize(&file).ok()?;
        if !file.starts_with(&dir) || !std::fs::metadata(&file).is_ok_and(|meta| meta.is_file()) {
            return None;
        }
        // `is_record_path` compared ASCII case, but APFS folds Unicode case:
        // `.droppen-inſtall.json` (U+017F) names the record without matching
        // it. Comparing the file's identity with the record's catches that,
        // and every other alias of the file — a hard link included.
        if same_file(&file, &dir.join(install::RECORD_FILE)) {
            return None;
        }
        let bytes = std::fs::read(&file).ok()?;
        // The URL names one build's bytes and is cached immutable: if a swap
        // landed between the first look and this read, the record no longer
        // says `build`, and these bytes must not go out under that URL.
        if install::recorded_build(&dir).as_deref() != Some(build) {
            return None;
        }
        Some(Asset {
            bytes,
            content_type: content_type(path),
        })
    }
}

/// Where a page imports an enabled plugin from: its entry's path inside the
/// package, percent-encoded segment by segment, under the capability key and
/// the build.
pub fn entry_url(key: &str, id: &str, build: &str, entry: &str) -> String {
    let path: Vec<String> = entry.split('/').map(percent_encode).collect();
    format!("/plugins/{key}/{id}/{build}/{}", path.join("/"))
}

/// The unreserved characters as RFC 3986 has them; everything else is
/// `%XX`. Package paths are normally plain, so this only matters for the few
/// a plugin could ship with a space or a `#`.
fn percent_encode(segment: &str) -> String {
    let mut encoded = String::with_capacity(segment.len());
    for byte in segment.bytes() {
        match byte {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'.' | b'_' | b'~' => encoded.push(byte as char),
            _ => encoded.push_str(&format!("%{byte:02X}")),
        }
    }
    encoded
}

/// A file path inside a package, or `None` for anything that is not one:
/// absolute, `.` or `..` segments, an empty segment, a backslash (a separator
/// on Windows), a NUL.
fn resolve_inside(dir: &Path, path: &str) -> Option<PathBuf> {
    if path.is_empty() || path.starts_with('/') || path.contains('\\') || path.contains('\0') {
        return None;
    }
    let mut target = dir.to_path_buf();
    for part in path.split('/') {
        if part.is_empty() || part == "." || part == ".." {
            return None;
        }
        target.push(part);
    }
    Some(target)
}

/// Whether two paths name the same file, by `(device, inode)` — so a Unicode
/// case alias on a case-folded filesystem, or a hard link under another name,
/// is the same file however different its path looks.
fn same_file(left: &Path, right: &Path) -> bool {
    use std::os::unix::fs::MetadataExt;
    match (std::fs::metadata(left), std::fs::metadata(right)) {
        (Ok(left), Ok(right)) => left.dev() == right.dev() && left.ino() == right.ino(),
        _ => false,
    }
}

/// The media type of a file inside a package, by extension, as §2 lists them.
pub(super) fn content_type(path: &str) -> &'static str {
    let extension = path.rsplit_once('.').map(|(_, extension)| extension.to_ascii_lowercase());
    match extension.as_deref() {
        Some("js" | "mjs") => "text/javascript",
        Some("css") => "text/css",
        Some("json") => "application/json",
        Some("svg") => "image/svg+xml",
        Some("png") => "image/png",
        Some("jpg" | "jpeg") => "image/jpeg",
        Some("gif") => "image/gif",
        Some("webp") => "image/webp",
        Some("ico") => "image/x-icon",
        Some("woff2") => "font/woff2",
        Some("woff") => "font/woff",
        Some("ttf") => "font/ttf",
        Some("otf") => "font/otf",
        Some("wasm") => "application/wasm",
        _ => "application/octet-stream",
    }
}

/// 128 bits as 32 lower-case hex digits.
fn random_key() -> String {
    use rand::RngCore;
    let mut bytes = [0u8; 16];
    rand::rngs::OsRng.fill_bytes(&mut bytes);
    droppen_base::text::hex(&bytes)
}

/// Whether `key` is one this host could have made.
fn valid_key(key: &str) -> bool {
    key.len() == 32 && key.bytes().all(|byte| matches!(byte, b'0'..=b'9' | b'a'..=b'f'))
}
