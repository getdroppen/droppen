//! Browsing, reading, downloading and uploading files under the home directory.
//!
//! Every path the client names is resolved and then proven to sit under the home
//! directory before a syscall touches it, and the two upload routes are the only
//! writes the API performs outside its own config directory. A device reaching
//! this computer through Droppen is fenced out of the server's own data and
//! config directories on top of that, save what the transcript links to in
//! there ([`FileRoots::fence`]).
//!
//! Every entry point takes the request's [`Paths`], and nothing here may read
//! `$HOME` or `dirs::home_dir()` directly: the integration tests point a whole
//! server at a temporary home, and a direct read would step out of it.
//!
//! [`media`] serves the pictures an agent links to in private GitHub
//! repositories, under the same inline image rules ([`INLINE_CSP`]).
//!
//! A name in backticks such as `sessions` in these docs is a module of the
//! server, which this crate cannot link to.

pub mod media;

use std::path::{Component, Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, SystemTime};

use gotcha::axum::body::Body;
use gotcha::axum::http::header::{CONTENT_DISPOSITION, CONTENT_SECURITY_POLICY, CONTENT_TYPE, X_CONTENT_TYPE_OPTIONS};
use gotcha::axum::http::StatusCode;
use gotcha::axum::response::Response;
use gotcha::axum::extract::FromRef;
use gotcha::{api, GotchaRouter, Json, Multipart, Schematic, State};
use serde::{Deserialize, Serialize};
use tokio::io::AsyncReadExt;

use droppen_auth::MaybeIdentity;
use droppen_http::error::ApiError;
use droppen_http::extract::ApiQuery;
use droppen_http::openapi_ext::Nullable;
use droppen_instance::paths::Paths;
use droppen_base::time::iso8601;

/// How much of a file `GET /api/fs/read` will return.
const READ_LIMIT: u64 = 256 * 1024;
/// Ceiling on `POST /api/fs/upload`.
const UPLOAD_LIMIT: u64 = 200 * 1024 * 1024;
/// Ceiling on `POST /api/uploads`, lower because attachments ride along with a message.
const ATTACHMENT_LIMIT: u64 = 100 * 1024 * 1024;
/// Headroom over the file-size ceiling for the multipart framing that carries it.
///
/// axum caps every request body at 2 MiB unless a route says otherwise
/// (`DefaultBodyLimit`); a route that keeps the cap refuses a larger body with
/// a bare `413` before the handler runs. Each upload route raises its cap to
/// its ceiling plus this, so a file *at* the ceiling still arrives, and one
/// just over it is refused by the handler's own check, with its message. A body
/// past even the raised cap fails while the multipart body is being read, which
/// the handler reports as its fallback text (a `400`), not a bare `413`.
const MULTIPART_OVERHEAD: u64 = 64 * 1024;
/// How long an uploaded-but-never-sent staging attachment survives before
/// [`FileRoots::sweep_uploads`] reclaims it. Sent attachments are marked with
/// [`SENT_UPLOAD_MARKER`] and stay with their sessions until session purge.
const UNSENT_UPLOAD_TTL: Duration = Duration::from_secs(24 * 60 * 60);
/// Marker file placed inside `<uploads>/<id>/` once an upload is referenced by
/// an accepted session start, chat start, or message send.
const SENT_UPLOAD_MARKER: &str = ".sent";
/// How much of a download is read per stream poll.
const DOWNLOAD_CHUNK: usize = 64 * 1024;

/// The message every containment failure carries.
const OUTSIDE_HOME: &str = "path is outside the home directory";
/// What a device reaching this computer through Droppen is told about the
/// server's own directories ([`FileRoots::fence`]).
const PRIVATE_TO_THIS_COMPUTER: &str = "this device's Droppen data and settings directories are not reachable from another device";

/// Extensions the download route is willing to serve inline, and their mime types.
///
/// Narrower than the allowlist behind
/// [`is_image_ext`](droppen_base::text::is_image_ext) — this list decides
/// what the browser is invited to render in place rather than save — but note
/// what it still contains: an
/// `svg` served as `image/svg+xml` with `Content-Disposition: inline` is a
/// *document*, and a script inside it would otherwise run on this server's
/// origin — where the page keeps its bearer token in the origin's own storage,
/// and an agent that can write a file can write an SVG.
///
/// [`INLINE_CSP`] defuses it rather than dropping `svg` from this list: an
/// avatar or a diagram in a repository is exactly the thing the file browser
/// exists to preview, and the sandbox costs nothing to display it.
const INLINE_IMAGE_MIME: &[(&str, &str)] = &[
    ("png", "image/png"),
    ("jpg", "image/jpeg"),
    ("jpeg", "image/jpeg"),
    ("gif", "image/gif"),
    ("webp", "image/webp"),
    ("svg", "image/svg+xml"),
];

/// What every inline response carries, so that "render this in place" cannot
/// mean "run this in place".
///
/// `sandbox` with no allow-list is the whole of it: the browser gives the
/// resource a unique opaque origin and switches scripting off, which is exactly
/// the two capabilities a malicious SVG needs — reaching this origin's storage
/// for a session token, and calling the API with it. An `<img>` renders
/// identically either way, because an image was never going to use them.
///
/// `default-src 'none'` goes with it so a sandboxed document cannot phone home
/// with what it can still see (an external `<image href>` inside the SVG is a
/// beacon for "this person previewed this file").
pub(crate) const INLINE_CSP: &str = "sandbox; default-src 'none'; style-src 'unsafe-inline'; img-src data:";

// ---------------------------------------------------------------------------
// Wire shapes
// ---------------------------------------------------------------------------

/// What a directory entry is.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum FsKind {
    /// A regular file.
    File,
    /// A directory.
    Dir,
    /// A symbolic link, reported as itself rather than followed.
    Symlink,
    /// A socket, fifo, device — anything with no browsing meaning.
    Other,
}

// Inline in `FsEntry`: the contract spells `kind` as an inline string enum,
// not a named component.
droppen_http::inline_string_enum!(FsKind, ["file", "dir", "symlink", "other"]);

/// One row of a directory listing.
#[derive(Debug, Clone, Serialize, Deserialize, Schematic)]
#[serde(rename_all = "camelCase")]
pub struct FsEntry {
    /// The entry's own name, not a path.
    pub name: String,
    /// What the entry is.
    pub kind: FsKind,
    /// Size in bytes; only regular files carry one, and it is null when the stat failed.
    pub size_bytes: Nullable<i64>,
    /// Modification time, ISO-8601; filled on the same terms as `sizeBytes`.
    pub mtime: Nullable<String>,
}

/// A directory listing.
#[derive(Debug, Clone, Serialize, Deserialize, Schematic)]
#[serde(rename_all = "camelCase")]
pub struct FsList {
    /// The resolved absolute path that was listed.
    pub path: String,
    /// The parent directory, or null at the home directory — the browser's ceiling.
    pub parent: Nullable<String>,
    /// Directories first, then names in ascending order.
    pub entries: Vec<FsEntry>,
}

/// A file's text, up to the read cap.
#[derive(Debug, Clone, Serialize, Deserialize, Schematic)]
#[serde(rename_all = "camelCase")]
pub struct FsRead {
    /// The resolved absolute path that was read.
    pub path: String,
    /// The file's full size, which may exceed the returned slice.
    pub size_bytes: i64,
    /// Modification time, ISO-8601.
    pub mtime: Nullable<String>,
    /// True when the slice held a NUL byte, in which case `content` is empty.
    pub binary: bool,
    /// True when the file is larger than the 256 KiB read cap.
    pub truncated: bool,
    /// The decoded slice, or an empty string for a binary file.
    pub content: String,
}

/// Where a file landed after `POST /api/fs/upload`.
#[derive(Debug, Clone, Serialize, Deserialize, Schematic)]
#[serde(rename_all = "camelCase")]
pub struct FsUpload {
    /// Absolute path of the written file.
    pub path: String,
    /// How many bytes were written.
    pub size_bytes: i64,
}

/// A file parked in the uploads directory, ready to attach to a message.
#[derive(Debug, Clone, Serialize, Deserialize, Schematic)]
#[serde(rename_all = "camelCase")]
pub struct Attachment {
    /// Absolute path, always under [`Paths::uploads_dir`].
    pub path: String,
    /// How many bytes were written.
    pub size_bytes: i64,
    /// The original filename, preserved so the download name means something.
    pub name: String,
    /// Whether the composer should draw a thumbnail for it.
    pub is_image: bool,
}

/// Query for `GET /api/fs/list`.
#[derive(Debug, Clone, Serialize, Deserialize, Schematic)]
pub struct FsListQuery {
    /// Directory to list; the home directory when absent.
    pub path: Option<String>,
}

/// Query for `GET /api/fs/read`.
#[derive(Debug, Clone, Serialize, Deserialize, Schematic)]
pub struct FsReadQuery {
    /// File to read.
    pub path: String,
}

/// Query for `GET /api/fs/download`.
#[derive(Debug, Clone, Serialize, Deserialize, Schematic)]
pub struct FsDownloadQuery {
    /// File to download.
    pub path: String,
    /// Serve inline with an image content type, for `<img>` thumbnails.
    pub inline: Option<bool>,
}

/// Query for `POST /api/fs/upload`.
#[derive(Debug, Clone, Serialize, Deserialize, Schematic)]
pub struct FsUploadQuery {
    /// Directory to save into; it must already exist.
    pub dir: String,
}

// ---------------------------------------------------------------------------
// Containment
// ---------------------------------------------------------------------------

/// A filesystem failure, split by what the client is told.
///
/// A refusal the user can act on carries its own message; any other failure
/// (a failed syscall) is answered with the route's fallback text, never with
/// the OS error.
#[derive(Debug)]
pub enum FsError {
    /// A refusal the user should read: its message is what the client sees.
    Access(&'static str),
    /// A device reaching this computer through Droppen asked for the
    /// server's own data or settings directory ([`FileRoots::fence`]): a `403`.
    Private,
    /// Anything else, replaced by the route's fallback text.
    Other,
}

impl FsError {
    /// Render as a `400`, substituting `fallback` for [`FsError::Other`]
    /// (and a `403 not_from_cloud` for [`FsError::Private`]).
    pub fn into_api(self, fallback: &'static str) -> ApiError {
        match self {
            FsError::Access(message) => ApiError::bad_request(message),
            FsError::Private => ApiError::coded(StatusCode::FORBIDDEN, "not_from_cloud", PRIVATE_TO_THIS_COMPUTER),
            FsError::Other => ApiError::bad_request(fallback),
        }
    }
}

/// Who a file route serves: the people at this computer, or a device that
/// reaches it through Droppen (`cloud:<device>`, bridged by the agent).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Reach {
    /// A local user (or nobody signed in, with local authentication off).
    Local,
    /// A device of the Droppen account, over an end-to-end channel.
    Cloud,
}

impl Reach {
    /// The reach of a request's identity.
    pub fn of(who: &MaybeIdentity) -> Self {
        match &who.0 {
            Some(identity) if identity.username.starts_with("cloud:") => Reach::Cloud,
            _ => Reach::Local,
        }
    }
}

/// What a file route does with the path it is fenced on ([`FileRoots::fence`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Access {
    /// List, read or download.
    Read,
    /// Upload into it.
    Write,
}

/// The managed Claude root's directories a device reaching this computer
/// through Droppen may read, though they sit in the server's data directory
/// ([`FileRoots::fence`]): what the transcript links to there.
///
/// * `plans` — a session in plan mode writes its plan to
///   `$CLAUDE_CONFIG_DIR/plans/<name>.md` and says so; the path becomes a
///   download chip on that reply (`sessions::mentions`) or a link
///   in its markdown.
/// * `image-cache` — where Claude Code keeps an image pasted into a session,
///   whose path it hands the model; a `Read` of it is offered as the tool
///   result's thumbnail (`droppen_provider_claude_code::sessions::transcript`).
///
/// Plus [`READABLE_IN_PROJECTS`]. Nothing else in the root is linked from
/// anywhere — its transcripts reach the page through the session routes,
/// never through these — and the rest of it is a login (`.credentials.json`,
/// `.claude.json` and its `backups/`), what was pasted (`paste-cache`), file
/// backups, shell snapshots and settings.
const READABLE_IN_CLAUDE_ROOT: [&str; 2] = ["plans", "image-cache"];

/// Directories under the managed root's `projects/` a device may read too,
/// by name and how many levels under `projects/` they sit:
///
/// * `<project>/memory` — the auto-memory: the notes a session saves and
///   names (`MEMORY.md` and one file per memory), which become chips on the
///   reply and links in its markdown.
/// * `<project>/<session>/tool-results` — a tool's output too large for the
///   transcript, which Claude Code saves there and names to the model, which
///   quotes the path (a chip) or reads it back (a thumbnail when it is an
///   image).
///
/// Read-only to devices, like [`READABLE_IN_CLAUDE_ROOT`].
const READABLE_IN_PROJECTS: [(&str, usize); 2] = [("memory", 2), ("tool-results", 3)];

/// The roots the file routes work within, and what the fence
/// ([`FileRoots::fence`]) makes of each for a device reaching this computer
/// through Droppen (local users are not fenced):
///
/// - the home directory: every path a client names must resolve under it
///   ([`resolve_safe`]);
/// - the server's data and config directories: closed, whichever path leads
///   there;
/// - the uploads directory: open again, to read and write;
/// - the managed Claude root's plans, pasted images, memory notes and saved
///   tool output: open again, to read only (`READABLE_IN_CLAUDE_ROOT`,
///   `READABLE_IN_PROJECTS`).
///
/// It keeps the whole [`Paths`] because the fence reads five of its locations
/// and [`resolve_safe`], which the schedule and the terminals call too, takes
/// one. Built from the request's [`Paths`] ([`FileRoots::of`]). Its own type
/// rather than methods on [`Paths`], so that judging and touching a path a
/// client named goes through this module and nowhere else.
#[derive(Debug, Clone)]
pub struct FileRoots(Paths);

impl FileRoots {
    /// The roots of the instance `paths` names.
    pub fn of(paths: &Paths) -> Self {
        Self(paths.clone())
    }
}

impl FileRoots {
    /// Defence in depth for devices that reach this computer through Droppen: the
    /// server's own data directory (the instance's machine key, chain state,
    /// accounts, the managed Claude root…) and its config directory are not theirs
    /// to list, read, download or write into —
    /// whichever path leads there, through `..` (gone by [`resolve_safe`]) or
    /// symlinks, dangling ones included, and whatever the case on a
    /// case-insensitive disk (directories are compared by identity, not by
    /// name).
    ///
    /// What the transcript shows from in there stays reachable: the uploads
    /// directory (composer attachments), and — to read only — this
    /// instance's managed Claude root's plans, pasted images, memory notes and
    /// saved tool output ([`READABLE_IN_CLAUDE_ROOT`], [`READABLE_IN_PROJECTS`]),
    /// judged on where
    /// the path really lands, so a symlink in one of them leads nowhere else.
    /// Another instance's root is not this instance's to open.
    ///
    /// A directory walk cannot see a hard link, so one in a reopened directory
    /// (the uploads directory included) is refused too: a regular file there
    /// with more than one name may be a login or a key from elsewhere in the
    /// fenced trees under a name the walk lets through. Claude Code and this
    /// server only ever write single-named files there. Elsewhere in the home
    /// directory a hard-linked file reads like any other — a build's outputs
    /// (cargo links every one), a local `git clone`'s objects, a pnpm store on a
    /// disk without clones — because no name there is in the fenced trees, and a
    /// second name made for a fenced file outside them is a copy that no
    /// path-based fence can tell apart from any other.
    ///
    /// Local users are not fenced. Not a boundary — a device that may control
    /// this computer can run a terminal on it — but no file route hands these
    /// out by itself.
    pub fn fence(&self, reach: Reach, access: Access, target: &Path) -> Result<(), FsError> {
        self.judge(reach, access, target).map(drop)
    }
    /// [`FileRoots::fence`], saying how the path got through.
    fn judge(&self, reach: Reach, access: Access, target: &Path) -> Result<Through, FsError> {
        if reach == Reach::Local {
            return Ok(Through::Open);
        }
        let real = real_path(target).ok_or(FsError::Private)?;
        let private: Vec<FileId> = [self.0.data_dir(), self.0.config_dir()].iter().filter_map(|d| file_id(d)).collect();
        let uploads = file_id(&self.0.uploads_dir());
        let claude = self.0.claude_root(droppen_instance::paths::ClaudeRoot::Managed);
        let readable: Vec<FileId> = READABLE_IN_CLAUDE_ROOT.iter().filter_map(|d| real_dir_id(&claude.join(d))).collect();
        let projects = real_dir_id(&claude.join("projects"));
        for dir in real.ancestors() {
            let Some(id) = file_id(dir) else { continue };
            if uploads.as_ref() == Some(&id) {
                return single_named(&real);
            }
            if readable.contains(&id) || projects.as_ref().is_some_and(|projects| readable_in_projects(dir, &id, projects)) {
                return match access {
                    Access::Read => single_named(&real),
                    Access::Write => Err(FsError::Private),
                };
            }
            if private.contains(&id) {
                return Err(FsError::Private);
            }
        }
        Ok(Through::Open)
    }
    async fn list_dir(&self, reach: Reach, requested: Option<&str>) -> Result<FsList, FsError> {
        let roots = Self(self.0.clone());
        let requested = requested.map(str::to_owned);
        tokio::task::spawn_blocking(move || {
            let path = resolve_safe(&roots.0, requested.as_deref())?;
            let through = roots.judge(reach, Access::Read, &path)?;

            let reader = std::fs::read_dir(&path).map_err(|_| FsError::Other)?;
            let mut entries: Vec<FsEntry> = Vec::new();
            for dirent in reader {
                let dirent = dirent.map_err(|_| FsError::Other)?;
                let name = dirent.file_name().to_string_lossy().into_owned();
                // `file_type` comes from the directory entry, so a symlink reports as a
                // symlink instead of as whatever it points at.
                let kind = match dirent.file_type() {
                    Ok(file_type) if file_type.is_dir() => FsKind::Dir,
                    Ok(file_type) if file_type.is_file() => FsKind::File,
                    Ok(file_type) if file_type.is_symlink() => FsKind::Symlink,
                    _ => FsKind::Other,
                };

                let mut size_bytes = None;
                let mut mtime = None;
                // Only regular files are stat'ed: a directory's size means nothing here,
                // and stat'ing a symlink would follow it off the listing's own tree.
                if kind == FsKind::File {
                    if let Ok(metadata) = std::fs::metadata(path.join(&name)) {
                        // A hard link in a reopened directory, which a device may not
                        // read, is not listed to it either — nor its size and mtime,
                        // which are the fenced file's ([`FileRoots::fence`]).
                        if through == Through::Reopened && metadata.hard_linked() {
                            continue;
                        }
                        size_bytes = Some(metadata.len() as i64);
                        mtime = metadata.modified().ok().map(iso8601);
                    }
                }

                entries.push(FsEntry {
                    name,
                    kind,
                    size_bytes: size_bytes.into(),
                    mtime: mtime.into(),
                });
            }

            // Directories first, then names in code-point order (`Ord` on `String`).
            entries.sort_by(|a, b| match ((a.kind == FsKind::Dir), (b.kind == FsKind::Dir)) {
                (true, false) => std::cmp::Ordering::Less,
                (false, true) => std::cmp::Ordering::Greater,
                _ => a.name.cmp(&b.name),
            });

            // The home directory is the browser's ceiling, so it reports no parent.
            let parent = if path == roots.0.home {
                None
            } else {
                Some(path.parent().unwrap_or(path.as_path()).to_string_lossy().into_owned())
            };

            Ok(FsList {
                path: path.to_string_lossy().into_owned(),
                parent: parent.into(),
                entries,
            })
        })
        .await
        .map_err(|_| FsError::Other)?
    }
    async fn read_file_safe(&self, reach: Reach, requested: &str) -> Result<FsRead, FsError> {
        let roots = Self(self.0.clone());
        let requested = requested.to_owned();
        let path = tokio::task::spawn_blocking(move || {
            let path = resolve_safe(&roots.0, Some(&requested))?;
            roots.fence(reach, Access::Read, &path)?;
            Ok::<PathBuf, FsError>(path)
        })
        .await
        .map_err(|_| FsError::Other)??;
        let metadata = tokio::fs::metadata(&path).await.map_err(|_| FsError::Other)?;
        if !metadata.is_file() {
            return Err(FsError::Access("not a regular file"));
        }

        let size = metadata.len();
        let mut buffer = vec![0u8; size.min(READ_LIMIT) as usize];
        let mut file = tokio::fs::File::open(&path).await.map_err(|_| FsError::Other)?;
        // A short read is not an error: the file may have been truncated between the
        // stat and the read, which is exactly why the size is taken from the stat.
        let mut filled = 0;
        while filled < buffer.len() {
            match file.read(&mut buffer[filled..]).await {
                Ok(0) => break,
                Ok(read) => filled += read,
                Err(_) => return Err(FsError::Other),
            }
        }
        buffer.truncate(filled);

        // A NUL byte anywhere in the slice is the sniff for "do not try to show this
        // as text" — the same heuristic `git` uses.
        let binary = buffer.contains(&0);
        Ok(FsRead {
            path: path.to_string_lossy().into_owned(),
            size_bytes: size as i64,
            mtime: metadata.modified().ok().map(iso8601).into(),
            binary,
            truncated: size > READ_LIMIT,
            content: if binary {
                String::new()
            } else {
                String::from_utf8_lossy(&buffer).into_owned()
            },
        })
    }
    /// The resolved path of a file to download, and its base name.
    async fn stat_for_download(&self, reach: Reach, requested: &str) -> Result<(PathBuf, String), FsError> {
        let path = resolve_safe(&self.0, Some(requested))?;
        self.fence(reach, Access::Read, &path)?;
        let metadata = tokio::fs::metadata(&path).await.map_err(|_| FsError::Other)?;
        if !metadata.is_file() {
            return Err(FsError::Access("not a regular file"));
        }
        let name = path.file_name().map(|name| name.to_string_lossy().into_owned()).unwrap_or_default();
        Ok((path, name))
    }
    async fn save_upload(&self, reach: Reach, dir_requested: &str, file: &UploadedFile) -> Result<FsUpload, FsError> {
        let dir = resolve_safe(&self.0, Some(dir_requested))?;
        self.fence(reach, Access::Write, &dir)?;
        let metadata = tokio::fs::metadata(&dir).await.map_err(|_| FsError::Other)?;
        if !metadata.is_dir() {
            return Err(FsError::Access("not a directory"));
        }
        let size = file.bytes.len() as u64;
        if size > UPLOAD_LIMIT {
            return Err(FsError::Access("file exceeds the 200 MiB upload limit"));
        }

        let name = sanitize_name(&file.name);
        if name.is_empty() || name == "." || name == ".." {
            return Err(FsError::Access("invalid file name"));
        }
        let target = dir.join(&name);
        // The file itself too: a dangling symlink of that name would carry the
        // write wherever it points.
        self.fence(reach, Access::Write, &target)?;

        // Refuse rather than overwrite: this writes into the user's own tree, where
        // a clobbered file has no undo. The client renames and retries.
        if tokio::fs::metadata(&target).await.is_ok() {
            return Err(FsError::Access("file already exists"));
        }

        tokio::fs::write(&target, &file.bytes).await.map_err(|_| FsError::Other)?;
        Ok(FsUpload {
            path: target.to_string_lossy().into_owned(),
            size_bytes: size as i64,
        })
    }
    /// Each upload lands in its own uuid directory under the original filename, so
    /// the download name stays meaningful and same-named files never collide, while
    /// the path still resolves under the uploads directory — which is what
    /// [`FileRoots::assert_under_uploads`] later relies on.
    async fn save_attachment(&self, file: &UploadedFile) -> Result<Attachment, FsError> {
        let size = file.bytes.len() as u64;
        if size > ATTACHMENT_LIMIT {
            return Err(FsError::Access("file exceeds the 100 MiB upload limit"));
        }

        let trimmed = sanitize_name(&file.name).trim().to_string();
        // An attachment with no usable name still has usable bytes, so it gets one.
        let name = if trimmed.is_empty() { "file".to_string() } else { trimmed };
        if name == "." || name == ".." {
            return Err(FsError::Access("invalid file name"));
        }

        let dir = self.0.uploads_dir().join(uuid::Uuid::new_v4().to_string());
        tokio::fs::create_dir_all(&dir).await.map_err(|_| FsError::Other)?;
        let target = dir.join(&name);
        tokio::fs::write(&target, &file.bytes).await.map_err(|_| FsError::Other)?;

        // Require an actual dot before the extension (matching
        // `droppen_sessions::util::is_image_name`), so a dotless file literally
        // named `png` is not classified as an image.
        let extension = extension(&name);
        Ok(Attachment {
            path: target.to_string_lossy().into_owned(),
            size_bytes: size as i64,
            is_image: droppen_base::text::is_image_ext(&extension),
            name,
        })
    }
    /// Mark uploaded attachment directories as referenced by a sent message so
    /// [`FileRoots::sweep_uploads`] preserves them with their session.
    ///
    /// The marker only matters in a directory [`FileRoots::save_attachment`]
    /// created: the sweep leaves every other entry of the uploads directory
    /// alone, marked or not. Paths outside the uploads root are ignored; marker
    /// write failures are best-effort because the message itself has already
    /// been accepted.
    pub async fn mark_uploads_sent(&self, paths: &[String]) {
        let uploads_root = self.0.uploads_dir();
        let canonical_root = std::fs::canonicalize(&uploads_root).unwrap_or(uploads_root);
        for raw in paths {
            let path = Path::new(raw);
            let Ok(resolved) = self.assert_under_uploads(path) else {
                continue;
            };
            // Each upload sits in `<uploads>/<uuid>/<filename>`; only mark the
            // direct `<uuid>` directory under `uploads_dir()`.
            let Some(dir) = resolved.parent() else { continue };
            if dir.parent() != Some(canonical_root.as_path()) {
                continue;
            }
            let marker = dir.join(SENT_UPLOAD_MARKER);
            let _ = tokio::fs::write(&marker, b"").await;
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
            let Ok(metadata) = tokio::fs::symlink_metadata(&target).await else { continue };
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

/// Whether `name` is one [`FileRoots::save_attachment`] gives an upload's
/// directory: a UUID spelled as `Uuid::to_string` spells it, lower-case and
/// hyphenated. Another spelling of a UUID is someone else's name.
fn is_upload_dir_name(name: &str) -> bool {
    uuid::Uuid::parse_str(name).is_ok_and(|id| id.to_string() == name)
}

/// How a path the fence let through got through ([`FileRoots::fence`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Through {
    /// None of the server's own directories was in its way (or the request
    /// is local, and nothing is fenced).
    Open,
    /// It is in one of them, and goes through only because a directory there
    /// is reopened: the uploads directory, or one of
    /// [`READABLE_IN_CLAUDE_ROOT`] and [`READABLE_IN_PROJECTS`]. A listing
    /// of such a directory leaves out what a read of it would refuse.
    Reopened,
}


/// `real`, in a reopened directory, is let through unless it is a regular
/// file with another name — a hard link — which may be anything in the
/// fenced trees ([`FileRoots::fence`]). What is not there yet (an upload's target) is
/// for the route to find missing.
fn single_named(real: &Path) -> Result<Through, FsError> {
    match std::fs::metadata(real) {
        Ok(meta) if meta.hard_linked() => Err(FsError::Private),
        _ => Ok(Through::Reopened),
    }
}

/// Whether a `Metadata` describes a regular file with more than one name.
trait HardLinked {
    /// Whether this file has another name somewhere.
    fn hard_linked(&self) -> bool;
}

#[cfg(unix)]
impl HardLinked for std::fs::Metadata {
    fn hard_linked(&self) -> bool {
        use std::os::unix::fs::MetadataExt;
        self.is_file() && self.nlink() > 1
    }
}

#[cfg(not(unix))]
impl HardLinked for std::fs::Metadata {
    fn hard_linked(&self) -> bool {
        false
    }
}

/// Whether `dir` (identity `id`) is one of [`READABLE_IN_PROJECTS`]: the
/// entry of that name — by identity, so in whatever case the disk takes it —
/// exactly that many levels under the projects directory `projects`.
fn readable_in_projects(dir: &Path, id: &FileId, projects: &FileId) -> bool {
    let Some(parent) = dir.parent() else { return false };
    READABLE_IN_PROJECTS.iter().any(|(name, depth)| {
        real_dir_id(&parent.join(name)).as_ref() == Some(id) && dir.ancestors().nth(*depth).and_then(file_id).as_ref() == Some(projects)
    })
}

/// The identity of `path` when it is a directory itself, not a symlink to
/// one: a directory the fence opens is one Claude Code made, and a link in
/// its place does not move the opening somewhere else.
fn real_dir_id(path: &Path) -> Option<FileId> {
    std::fs::symlink_metadata(path).ok().filter(|m| m.is_dir()).and_then(|_| file_id(path))
}

/// What a directory is, whatever path names it: device and inode.
#[cfg(unix)]
type FileId = (u64, u64);
#[cfg(not(unix))]
type FileId = PathBuf;

#[cfg(unix)]
fn file_id(path: &Path) -> Option<FileId> {
    use std::os::unix::fs::MetadataExt;
    std::fs::metadata(path).ok().map(|m| (m.dev(), m.ino()))
}

#[cfg(not(unix))]
fn file_id(path: &Path) -> Option<FileId> {
    std::fs::canonicalize(path).ok()
}

/// `path` (absolute) with every symlink in it resolved — dangling ones too,
/// so a write through one is judged where it would land — and `..` after a
/// link taken as the kernel takes it. `None` past 40 links (the kernel's
/// own limit), or for a link that cannot be read.
fn real_path(path: &Path) -> Option<PathBuf> {
    enum Part {
        Root,
        Up,
        Name(std::ffi::OsString),
    }
    fn push(stack: &mut Vec<Part>, path: &Path) {
        for component in path.components().rev() {
            match component {
                Component::Prefix(_) | Component::CurDir => {}
                Component::RootDir => stack.push(Part::Root),
                Component::ParentDir => stack.push(Part::Up),
                Component::Normal(name) => stack.push(Part::Name(name.to_os_string())),
            }
        }
    }
    let mut stack = Vec::new();
    push(&mut stack, path);
    let mut resolved = PathBuf::from(std::path::MAIN_SEPARATOR_STR);
    let mut links = 0;
    while let Some(part) = stack.pop() {
        match part {
            Part::Root => resolved = PathBuf::from(std::path::MAIN_SEPARATOR_STR),
            Part::Up => {
                resolved.pop();
            }
            Part::Name(name) => {
                let next = resolved.join(&name);
                match std::fs::symlink_metadata(&next) {
                    Ok(meta) if meta.file_type().is_symlink() => {
                        links += 1;
                        if links > 40 {
                            return None;
                        }
                        let target = std::fs::read_link(&next).ok()?;
                        push(&mut stack, &target);
                    }
                    _ => resolved = next,
                }
            }
        }
    }
    Some(resolved)
}

/// `requested` made absolute against the process working directory, with `.`
/// and `..` collapsed **textually**.
///
/// It does *not* consult the filesystem, so it does not resolve symlinks: a
/// symlink inside the home directory that points outside it passes the
/// containment check in [`resolve_safe`] and its target is served. That is
/// deliberate (no [`std::fs::canonicalize`]): the check guards against *typed*
/// paths, not against a home directory whose owner has linked something in.
/// A device reaching this computer through Droppen is judged on the real path
/// too, but only against the server's own directories ([`FileRoots::fence`]).
/// `tests/files.rs` pins it.
fn resolve(requested: &Path) -> PathBuf {
    let absolute = if requested.is_absolute() {
        requested.to_path_buf()
    } else {
        std::env::current_dir()
            .unwrap_or_else(|_| PathBuf::from(std::path::MAIN_SEPARATOR_STR))
            .join(requested)
    };

    let mut out = PathBuf::new();
    for component in absolute.components() {
        match component {
            Component::Prefix(_) | Component::RootDir => out.push(component.as_os_str()),
            Component::CurDir => {}
            // `..` at the root is the root, as the kernel resolves it.
            Component::ParentDir => {
                if out.parent().is_some() {
                    out.pop();
                }
            }
            Component::Normal(part) => out.push(part),
        }
    }
    out
}

/// Expand a leading `~` and prove the result stays inside the home directory.
///
/// `Path::starts_with` compares whole components, so the home directory itself
/// passes and a sibling such as `/home/alice2` does not start with `/home/alice`.
pub fn resolve_safe(paths: &Paths, requested: Option<&str>) -> Result<PathBuf, FsError> {
    let home = paths.home.as_path();
    let raw = requested.unwrap_or_default().trim();

    let expanded = if raw == "~" {
        home.to_path_buf()
    } else if let Some(rest) = raw.strip_prefix("~/") {
        // String concatenation, not `Path::join`: `join` treats an absolute
        // right-hand side as a replacement, so `~//etc` would become `/etc` and
        // be refused, where a shell reads it as `$HOME/etc`.
        let mut joined = home.as_os_str().to_os_string();
        joined.push(std::path::MAIN_SEPARATOR_STR);
        joined.push(rest);
        PathBuf::from(joined)
    } else if raw.is_empty() {
        home.to_path_buf()
    } else {
        PathBuf::from(raw)
    };

    let target = resolve(&expanded);
    if !target.starts_with(home) {
        return Err(FsError::Access(OUTSIDE_HOME));
    }
    Ok(target)
}

impl FileRoots {
    /// Prove that `requested` sits **under** the uploads directory, or fail.
    ///
    /// This is a security gate rather than a convenience: the paths a client
    /// attaches to a message are handed to the CLI as arguments (`--add-dir`,
    /// image arguments), so a path that escaped the uploads directory would hand
    /// the CLI read access to anything the user can read. Callers must therefore
    /// use the returned, resolved path rather than the one they passed in.
    ///
    /// The failure is the send routes' `409`; they are its only callers.
    ///
    /// Resolution is lexical, as in [`resolve`]: a symlink inside the uploads
    /// directory is accepted on the strength of its path. Only this server
    /// writes into that directory, so nothing can plant one without already
    /// having filesystem access.
    pub fn assert_under_uploads(&self, requested: &Path) -> Result<PathBuf, ApiError> {
        let uploads = self.0.uploads_dir();
        let target = resolve(requested);
        // `starts_with` is true for the directory itself, which is no
        // attachment.
        if target == uploads || !target.starts_with(&uploads) {
            return Err(ApiError::new(StatusCode::CONFLICT, "attachment paths must come from /api/uploads"));
        }
        Ok(target)
    }
}

// ---------------------------------------------------------------------------
// Listing and reading
// ---------------------------------------------------------------------------




/// A file's bytes as a stream, so the response is chunked.
///
/// `unfold` rather than `tokio_util::io::ReaderStream` only because
/// `Cargo.toml` does not ask for `tokio-util`'s `io` feature.
trait FileStream {
    /// The file's bytes, chunked.
    fn file_stream(self) -> impl futures_util::Stream<Item = std::io::Result<Vec<u8>>>;
}

impl FileStream for tokio::fs::File {
    fn file_stream(self) -> impl futures_util::Stream<Item = std::io::Result<Vec<u8>>> {
        futures_util::stream::unfold(Some(self), |state| async move {
            let mut file = state?;
            let mut chunk = vec![0u8; DOWNLOAD_CHUNK];
            match file.read(&mut chunk).await {
                Ok(0) => None,
                Ok(read) => {
                    chunk.truncate(read);
                    Some((Ok(chunk), Some(file)))
                }
                // Surface the failure in the body and stop; the status line is long gone.
                Err(error) => Some((Err(error), None)),
            }
        })
    }
}

/// `encodeURIComponent`: percent-escape every byte outside the unreserved set.
fn encode_uri_component(value: &str) -> String {
    /// The punctuation `encodeURIComponent` leaves alone, alongside `A-Za-z0-9`.
    const KEPT: &[u8] = b"-_.!~*'()";
    let mut out = String::with_capacity(value.len());
    for byte in value.as_bytes() {
        if byte.is_ascii_alphanumeric() || KEPT.contains(byte) {
            out.push(*byte as char);
        } else {
            out.push_str(&format!("%{byte:02X}"));
        }
    }
    out
}

/// The lowercased text after a name's last `.`, or empty when it has no dot.
fn extension(name: &str) -> String {
    name.rsplit_once('.').map(|(_, ext)| ext.to_lowercase()).unwrap_or_default()
}

// ---------------------------------------------------------------------------
// Uploads
// ---------------------------------------------------------------------------

/// One multipart `file` field, read into memory.
///
/// Buffered rather than streamed to disk because both limits are checked against
/// the complete size before anything is written; a streamed write would have to
/// be undone on overrun.
struct UploadedFile {
    /// The client-supplied filename, unsanitised.
    name: String,
    /// The field's bytes.
    bytes: Vec<u8>,
}

/// Taking the `file` field out of a multipart body.
trait FileFieldExt {
    /// Take the `file` field out, buffered.
    ///
    /// A missing field is [`FsError::Other`], so the route answers with its
    /// fallback text.
    async fn take_file_field(self) -> Result<UploadedFile, FsError>;
}

impl FileFieldExt for Multipart {
    async fn take_file_field(mut self) -> Result<UploadedFile, FsError> {
        while let Some(field) = self.next_field().await.map_err(|_| FsError::Other)? {
            if field.name() != Some("file") {
                continue;
            }
            // The name has to be copied out before `bytes` consumes the field.
            let name = field.file_name().unwrap_or_default().to_string();
            let bytes = field.bytes().await.map_err(|_| FsError::Other)?;
            return Ok(UploadedFile { name, bytes: bytes.to_vec() });
        }
        Err(FsError::Other)
    }
}

/// The last `/`-separated segment of a name, trailing slashes ignored.
fn base_name(raw: &str) -> &str {
    let trimmed = raw.trim_end_matches('/');
    match trimmed.rsplit_once('/') {
        Some((_, last)) => last,
        None => trimmed,
    }
}

/// [`base_name`] with every separator stripped.
///
/// The backslash pass matters: [`base_name`] splits on `/` only, so a Windows
/// client's `C:\Users\me\x.txt` would otherwise survive whole into a filename.
fn sanitize_name(raw: &str) -> String {
    base_name(raw).chars().filter(|c| *c != '/' && *c != '\\').collect()
}




// ---------------------------------------------------------------------------
// Handlers
// ---------------------------------------------------------------------------

/// What the file routes use of the server's state: the paths every
/// [`FileRoots`] is made from.
#[derive(Clone)]
pub struct FilesState {
    /// The instance's paths: the home directory the routes may reach and the
    /// attachment store.
    pub paths: Arc<Paths>,
}
droppen_http::substate!(FilesState);

/// List a directory under the home directory.
#[api(
    id = "fs_list",
    group = "files",
    summary = "List a directory",
    responses(200 = "List a directory under the home directory"),
    errors(400 = "Invalid path")
)]
pub async fn fs_list(
    State(state): State<FilesState>,
    #[api(skip)] who: MaybeIdentity,
    ApiQuery(query): ApiQuery<FsListQuery>,
) -> Result<Json<FsList>, ApiError> {
    FileRoots::of(&state.paths).list_dir(Reach::of(&who), query.path.as_deref())
        .await
        .map(Json)
        .map_err(|error| error.into_api("cannot list directory"))
}

/// Read a text file under the home directory (capped at 256 KiB).
#[api(
    id = "fs_read",
    group = "files",
    summary = "Read a file",
    responses(200 = "Read a text file under the home directory (capped at 256 KiB)"),
    errors(400 = "Invalid path")
)]
pub async fn fs_read(
    State(state): State<FilesState>,
    #[api(skip)] who: MaybeIdentity,
    ApiQuery(query): ApiQuery<FsReadQuery>,
) -> Result<Json<FsRead>, ApiError> {
    FileRoots::of(&state.paths).read_file_safe(Reach::of(&who), &query.path)
        .await
        .map(Json)
        .map_err(|error| error.into_api("cannot read file"))
}

/// Raw file bytes, as an attachment or inline for an image.
#[api(
    id = "fs_download",
    group = "files",
    summary = "Download a file",
    skip_response,
    responses(
        response(status = 200, content_type = "application/octet-stream",
                 body = "droppen_http::openapi_ext::BinaryBody", description = "Raw file bytes as an attachment"),
        response(status = 400, body = "droppen_http::error::Error", description = "Invalid path")
    )
)]
pub async fn fs_download(
    State(state): State<FilesState>,
    #[api(skip)] who: MaybeIdentity,
    ApiQuery(query): ApiQuery<FsDownloadQuery>,
) -> Result<Response, ApiError> {
    let fallback = "cannot download file";
    let (path, name) = FileRoots::of(&state.paths).stat_for_download(Reach::of(&who), &query.path)
        .await
        .map_err(|error| error.into_api(fallback))?;

    // Opened before the status line is committed: a file that disappears after
    // the stat is a `400` with the route's fallback text, not a `200` that
    // breaks mid-body.
    let file = tokio::fs::File::open(&path).await.map_err(|_| ApiError::bad_request(fallback))?;

    let inline = query.inline.unwrap_or(false);
    let image_mime = INLINE_IMAGE_MIME
        .iter()
        .find(|(ext, _)| *ext == extension(&name))
        .map(|(_, mime)| *mime)
        .filter(|_| inline);
    let disposition = if image_mime.is_some() { "inline" } else { "attachment" };

    let response = Response::builder()
        .header(CONTENT_TYPE, image_mime.unwrap_or("application/octet-stream"))
        // RFC 5987 encoding, so a non-ASCII filename survives the header.
        .header(
            CONTENT_DISPOSITION,
            format!("{disposition}; filename*=UTF-8''{}", encode_uri_component(&name)),
        )
        // The declared type is the only type. Without this a browser is free to
        // sniff an `application/octet-stream` attachment as HTML and run it, which
        // turns "download this file" back into "execute this file on my origin".
        .header(X_CONTENT_TYPE_OPTIONS, "nosniff")
        // Inline means the browser renders it; the sandbox means rendering it is
        // all it can do. See `INLINE_CSP`.
        .header(CONTENT_SECURITY_POLICY, INLINE_CSP)
        // No `Content-Length`: the file can change between the stat and the read,
        // and a chunked body that ends early beats a truncated one that lies.
        .body(Body::from_stream(file.file_stream()))
        .map_err(|_| ApiError::bad_request(fallback))?;
    Ok(response)
}

/// Save an uploaded file into a directory under the home directory.
#[api(
    id = "fs_upload",
    group = "files",
    summary = "Upload a file",
    responses(200 = "File saved into the target directory (never overwrites)"),
    errors(400 = "Invalid upload"),
    request_body(content_type = "multipart/form-data", body = "FileUpload", description = "The file to save")
)]
pub async fn fs_upload(
    State(state): State<FilesState>,
    #[api(skip)] who: MaybeIdentity,
    ApiQuery(query): ApiQuery<FsUploadQuery>,
    multipart: Multipart,
) -> Result<Json<FsUpload>, ApiError> {
    let fallback = "cannot save file";
    let file = multipart.take_file_field().await.map_err(|error| error.into_api(fallback))?;
    FileRoots::of(&state.paths).save_upload(Reach::of(&who), &query.dir, &file)
        .await
        .map(Json)
        .map_err(|error| error.into_api(fallback))
}

/// Store a file for attaching to a message.
#[api(
    id = "upload_attachment",
    group = "files",
    summary = "Upload an attachment",
    responses(200 = "File stored for attaching to a message"),
    errors(400 = "Invalid attachment"),
    request_body(content_type = "multipart/form-data", body = "FileUpload", description = "The file to store")
)]
pub async fn upload_attachment(State(state): State<FilesState>, multipart: Multipart) -> Result<Json<Attachment>, ApiError> {
    let fallback = "cannot save image";
    let file = multipart.take_file_field().await.map_err(|error| error.into_api(fallback))?;
    FileRoots::of(&state.paths).save_attachment(&file)
        .await
        .map(Json)
        .map_err(|error| error.into_api(fallback))
}

impl FilesState {
    /// Register this subsystem's routes.
    ///
    /// The two uploads carry body limits of their own, layered onto their method
    /// routers: each accepts a different size, and every *other* route keeps
    /// axum's 2 MiB default rather than inheriting 200 MiB.
    pub fn routes<S>(router: GotchaRouter<S>) -> GotchaRouter<S>
    where
        S: Clone + Send + Sync + 'static,
        FilesState: FromRef<S>,
    {
        router
            .get("/api/fs/list", fs_list)
            .get("/api/fs/read", fs_read)
            .get("/api/fs/download", fs_download)
            .route(
                "/api/fs/upload",
                gotcha::post(fs_upload).layer(gotcha::axum::extract::DefaultBodyLimit::max((UPLOAD_LIMIT + MULTIPART_OVERHEAD) as usize)),
            )
            .route(
                "/api/uploads",
                gotcha::post(upload_attachment).layer(gotcha::axum::extract::DefaultBodyLimit::max((ATTACHMENT_LIMIT + MULTIPART_OVERHEAD) as usize)),
            )
    }
}

/// The `multipart/form-data` body both upload routes read.
// gotcha derives nothing from a `Multipart` extractor — the generated
// `requestBody` names the media type and stops — so each handler declares the
// one part it reads with `request_body(...)`.
#[derive(Debug, Clone, Serialize, Deserialize, Schematic)]
pub struct FileUpload {
    /// The file part; the only one either route looks at.
    pub file: serde_json::Value,
}

#[cfg(test)]
mod tests;
