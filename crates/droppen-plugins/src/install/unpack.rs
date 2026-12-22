//! Bounded tarball unpacking, `package.json` manifest reading, and entry-path
//! validation for [`super::install`] and [`super::read_package`].
//!
//! Unpacking holds the decompressed stream to [`MAX_DECOMPRESSED_BYTES`], caps
//! total entries and regular files, refuses symlinks, hard links, absolute
//! paths, `..` traversal, duplicate entries, and the install record's own name
//! ([`RECORD_FILE`], in any case) at the package root, and validates the
//! package's `droppen` manifest, engine range, and relative `.js`/`.mjs` entry
//! module.

use std::fs;
use std::io::{self, Read, Write};
use std::path::{Component, Path};

use droppen_plugin_sdk::{sdk_version, valid_id, Manifest};

use super::{refused, too_large, InstallError, MAX_DECOMPRESSED_BYTES, MAX_ENTRY_PATH, MAX_FILES, MAX_UNPACKED_BYTES, RECORD_FILE};

/// How much of an echoed path a refusal message carries. The path is the
/// attacker's, and the message goes back in a `400` body.
const SHOWN_PATH_BYTES: usize = 200;
/// A bound on every entry, directories included. A 32 MiB tarball can hold at
/// most 65,536 headers; this only keeps a directory-heavy one from turning
/// into that many syscalls before the file count has a chance to refuse it.
const MAX_ENTRIES: usize = 10_000;
/// What every entry of a `pnpm pack` tarball starts with.
const PREFIX: &str = "package/";

/// Read, check and unpack the tarball into `into`, returning the manifest it
/// declares and its entry's relative path.
pub(super) fn unpack(tarball: &[u8], into: &Path) -> Result<(Manifest, String), InstallError> {
    // The bound has to sit under the tar reader: tar-rs reads a long-name or
    // PAX header body whole before it yields the entry it describes.
    let decoder = flate2::read::GzDecoder::new(tarball);
    let mut stream = decoder.take(MAX_DECOMPRESSED_BYTES);
    let result = unpack_entries(&mut stream, into);
    // An error caused by the bound ("unexpected EOF during skip") is a package
    // that is too large, not a truncated one; the limit is checked first for
    // that reason.
    if stream.limit() == 0 {
        return Err(too_large(
            format!("the package decompresses to more than {MAX_DECOMPRESSED_BYTES} bytes"),
            MAX_DECOMPRESSED_BYTES,
        ));
    }
    result
}

/// [`unpack`]'s body, with the bounded stream already made. Everything here
/// returns normally — dropping the tar reader with it — so the caller can tell
/// a bound hit from a malformed archive.
fn unpack_entries(stream: &mut impl Read, into: &Path) -> Result<(Manifest, String), InstallError> {
    let mut files = 0usize;
    let mut entries = 0usize;
    let mut unpacked = 0u64;
    let mut seen = std::collections::HashSet::new();
    {
        let mut archive = tar::Archive::new(stream);
        for entry in archive.entries().map_err(|error| refused(format!("not a gzip'd tar: {error}")))? {
            let mut entry = entry.map_err(|error| refused(format!("not a gzip'd tar: {error}")))?;
            entries += 1;
            if entries > MAX_ENTRIES {
                return Err(refused(format!("more than {MAX_ENTRIES} entries")));
            }
            let raw = entry.path_bytes();
            if raw.len() > MAX_ENTRY_PATH {
                return Err(refused(format!("an entry's path is over {MAX_ENTRY_PATH} bytes")));
            }
            // The whole path is used to name the file; only `shown` — the same
            // path, shortened — goes into messages.
            let name = String::from_utf8_lossy(&raw).into_owned();
            let shown = describe_path(&raw);
            let kind = entry.header().entry_type();
            if !(kind.is_file() || kind.is_dir()) {
                return Err(refused(format!("{shown} is not a regular file or a directory")));
            }
            let size = entry.size();
            if !kind.is_file() && size != 0 {
                // A directory or a link header with a size would have tar skip
                // that many bytes: the 33 GiB directory trick. A real one is 0.
                return Err(refused(format!("{shown} carries data but is not a regular file")));
            }
            let path = package_path(&name, &shown)?;
            if path.is_empty() {
                continue;
            }
            if is_record_name(&path) {
                return Err(refused(format!("{shown} is reserved for the install's own record")));
            }
            if !seen.insert(path.clone()) {
                return Err(refused(format!("{shown} appears twice")));
            }
            if kind.is_file() {
                files += 1;
                if files > MAX_FILES {
                    return Err(refused(format!("more than {MAX_FILES} files")));
                }
                unpacked = unpacked.saturating_add(size);
                if unpacked > MAX_UNPACKED_BYTES {
                    return Err(too_large(
                        format!("the package unpacks to more than {MAX_UNPACKED_BYTES} bytes"),
                        MAX_UNPACKED_BYTES,
                    ));
                }
                write_file(into, &path, &mut entry, size).map_err(|error| refused(format!("{shown}: {error}")))?;
            } else {
                fs::create_dir_all(into.join(Path::new(&path))).map_err(|error| refused(format!("{shown}: {error}")))?;
            }
        }
    }

    let package_file = into.join("package.json");
    let bytes = fs::read(&package_file).map_err(|_| refused("the package has no package/package.json".to_string()))?;
    let package: serde_json::Value = serde_json::from_slice(&bytes).map_err(|error| refused(format!("package/package.json: {error}")))?;
    let manifest = package.manifest_of().map_err(|message| refused(message))?;
    if !manifest.compatible_with(&sdk_version()) {
        return Err(refused(format!(
            "it needs Droppen plugin SDK {}; this host implements {}",
            manifest.engines.droppen,
            sdk_version()
        )));
    }
    let entry = package.entry_of(into).map_err(|message| refused(message))?;
    Ok((manifest, entry))
}

/// An entry path as a refusal may echo it: at most [`SHOWN_PATH_BYTES`], with
/// an ellipsis when it was longer. The path is the attacker's and the message
/// travels back in a `400` body.
fn describe_path(raw: &[u8]) -> String {
    let cut = raw.len().min(SHOWN_PATH_BYTES);
    let mut text = String::from_utf8_lossy(&raw[..cut]).into_owned();
    if raw.len() > cut {
        text.push('…');
    }
    text
}

/// Whether `path` is the install record's own name at the package root.
/// Case-insensitive because APFS and NTFS are: a package could otherwise ship
/// `.DROPPEN-INSTALL.JSON` and collide with the record this host writes.
fn is_record_name(path: &str) -> bool {
    !path.contains('/') && is_record_path(path)
}

/// Whether any segment of `path` is the install record's name, in any case.
/// The asset route refuses these: the record is the host's bookkeeping, not
/// the package's code.
pub fn is_record_path(path: &str) -> bool {
    path.split('/').any(|segment| segment.eq_ignore_ascii_case(RECORD_FILE))
}

/// One entry's path under the package directory, `/`-separated, or `""` for
/// the `package/` directory itself. `name` is the whole path; `shown` is the
/// same path shortened for the refusal messages.
fn package_path(name: &str, shown: &str) -> Result<String, InstallError> {
    // `/` is the only separator an npm tarball uses; a backslash would be one
    // on Windows, where the same name would mean a different path.
    if name.contains('\\') || name.contains('\0') {
        return Err(refused(format!("{shown:?} is not a path a package may carry")));
    }
    if name.starts_with('/') {
        return Err(refused(format!("{shown:?} is an absolute path")));
    }
    let stripped = name.strip_prefix(PREFIX).ok_or_else(|| refused(format!("{shown:?} is not under package/")))?;
    if stripped.is_empty() {
        return Ok(String::new());
    }
    let mut parts = Vec::new();
    for part in stripped.split('/') {
        match part {
            "" | "." => {}
            ".." => return Err(refused(format!("{shown:?} steps out of the package"))),
            part => parts.push(part),
        }
    }
    if parts.is_empty() {
        return Err(refused(format!("{shown:?} does not name a file inside the package")));
    }
    Ok(parts.join("/"))
}

/// Write one regular file, never following or replacing anything already there.
fn write_file(into: &Path, path: &str, data: &mut impl Read, size: u64) -> io::Result<()> {
    let target = into.join(Path::new(path));
    if let Some(parent) = target.parent() {
        fs::create_dir_all(parent)?;
    }
    let mut file = fs::OpenOptions::new().write(true).create_new(true).open(&target)?;
    let copied = io::copy(&mut data.take(size), &mut file)?;
    if copied != size {
        return Err(io::Error::new(io::ErrorKind::UnexpectedEof, "the entry ended before its size"));
    }
    file.flush()?;
    Ok(())
}

/// Reading a package's `package.json`.
pub(super) trait PackageJson {
    /// The manifest it declares: its `droppen` object, with the package's
    /// top-level `version` and, when the object gives no name, the id as one.
    fn manifest_of(&self) -> Result<Manifest, String>;

    /// The entry a package names, before it is checked: `exports`, `module`
    /// and `main`, nullish fallbacks and all. A name that is there but not a
    /// string is a refusal rather than a reason to fall through to `index.js`.
    fn entry_field(&self) -> Result<String, String>;

    /// The entry module's relative path: `exports["."]` (a string, or its
    /// `import`/`default`), else `module`, else `main`, else `index.js`; a
    /// relative `.js`/`.mjs` file that exists.
    fn entry_of(&self, dir: &Path) -> Result<String, String>;
}

impl PackageJson for serde_json::Value {
    fn manifest_of(&self) -> Result<Manifest, String> {
    let object = self.as_object().ok_or("package/package.json is not a JSON object")?;
    let droppen = object.get("droppen").ok_or("package/package.json has no \"droppen\" manifest")?;
    let mut fields = droppen
        .as_object()
        .cloned()
        .ok_or("package/package.json's \"droppen\" is not an object")?;
    let id = fields
        .get("id")
        .and_then(serde_json::Value::as_str)
        .ok_or("the droppen manifest has no id")?
        .to_string();
    if !valid_id(&id) {
        return Err(format!(
            "{id:?} is not a plugin id: 2-32 characters of a-z, 0-9 or '-', starting with a letter"
        ));
    }
    let version = object.get("version").ok_or("package/package.json has no version")?;
    fields.insert("version".to_string(), version.clone());
    if fields.get("name").is_none_or(serde_json::Value::is_null) {
        fields.insert("name".to_string(), serde_json::Value::String(id));
    }
    let manifest: Manifest = serde_json::from_value(serde_json::Value::Object(fields)).map_err(|error| format!("the droppen manifest is not one: {error}"))?;
    let problems = manifest.problems();
    if !problems.is_empty() {
        return Err(problems.join("; "));
    }
    Ok(manifest)
    }

    fn entry_of(&self, dir: &Path) -> Result<String, String> {
        let rel = self.entry_field()?;
        resolve_entry(dir, &rel)
    }

    fn entry_field(&self) -> Result<String, String> {
    let rel = match self.get("exports") {
        Some(serde_json::Value::String(rel)) => Some(serde_json::Value::String(rel.clone())),
        Some(exports @ serde_json::Value::Object(map)) => {
            // `exp["."] ?? exp`: an absent (or null) dot key means the object
            // itself is the dot entry.
            let dot = map.get(".").filter(|value| !value.is_null()).unwrap_or(exports);
            match dot {
                serde_json::Value::String(rel) => Some(serde_json::Value::String(rel.clone())),
                serde_json::Value::Object(dot) => dot
                    .get("import")
                    .filter(|value| !value.is_null())
                    .or_else(|| dot.get("default"))
                    .cloned(),
                _ => None,
            }
        }
        _ => None,
    };
    // `rel ??= module ?? main ?? "index.js"`.
    let rel = rel.filter(|value| !value.is_null()).unwrap_or_else(|| {
        serde_json::Value::String(
            ["module", "main"]
                .iter()
                .find_map(|key| self.get(*key).and_then(serde_json::Value::as_str))
                .unwrap_or("index.js")
                .to_string(),
        )
    });
    match rel {
        serde_json::Value::String(rel) => Ok(rel),
        _ => Err("cannot tell the entry module from \"exports\"".to_string()),
    }
    }
}

/// Check that `rel` is a relative `.js`/`.mjs` file inside `dir`, and return it
/// normalised (`./dist/index.js` → `dist/index.js`).
pub(super) fn resolve_entry(dir: &Path, rel: &str) -> Result<String, String> {
    if rel.contains('\\') || rel.contains('\0') {
        return Err(format!("the entry {rel:?} is not a path a package may carry"));
    }
    if rel.starts_with('/') || Path::new(rel).is_absolute() {
        return Err(format!("the entry {rel:?} is absolute; it must be inside the package"));
    }
    let mut parts = Vec::new();
    for part in rel.split('/') {
        match part {
            "" | "." => {}
            ".." => return Err(format!("the entry {rel:?} steps out of the package")),
            part => parts.push(part),
        }
    }
    let entry = parts.join("/");
    if entry.is_empty() {
        return Err(format!("the entry {rel:?} does not name a file"));
    }
    if !(entry.ends_with(".js") || entry.ends_with(".mjs")) {
        return Err(format!("the entry {entry:?} is not a .js or .mjs file"));
    }
    let target = dir.join(Path::new(&entry));
    let meta = fs::symlink_metadata(&target).map_err(|_| format!("the entry {entry:?} does not exist — is the plugin built?"))?;
    if !meta.file_type().is_file() {
        return Err(format!("the entry {entry:?} is not a regular file"));
    }
    // A path made only of ordinary components cannot leave `dir`, and the
    // extraction above never creates a symlink; this is the check that keeps
    // the two claims together should either ever change.
    debug_assert!(target.components().all(|part| !matches!(part, Component::ParentDir)));
    Ok(entry)
}
