//! The fence around every path a client names, and the file work behind
//! each route that goes through it.
//!
//! [`resolve_safe`] keeps a path under the home directory, and
//! [`FileRoots::fence`] keeps a device reaching this computer through
//! Droppen out of the server's own directories. [`FileRoots`] lists, reads,
//! stats and saves only what both let through, so the routes never touch a
//! path a client named themselves.

use std::path::{Component, Path, PathBuf};

use gotcha::axum::http::StatusCode;
use gotcha::Multipart;
use tokio::io::AsyncReadExt;

use droppen_base::time::iso8601;
use droppen_http::error::ApiError;
use droppen_instance::paths::Paths;

use super::models::{Access, Attachment, FsEntry, FsError, FsKind, FsList, FsRead, FsUpload, Reach};

/// How much of a file `GET /api/fs/read` will return.
const READ_LIMIT: u64 = 256 * 1024;
/// Ceiling on `POST /api/fs/upload`.
pub(super) const UPLOAD_LIMIT: u64 = 200 * 1024 * 1024;
/// Ceiling on `POST /api/uploads`, lower because attachments ride along with a message.
pub(super) const ATTACHMENT_LIMIT: u64 = 100 * 1024 * 1024;

/// The message every containment failure carries.
pub(super) const OUTSIDE_HOME: &str = "path is outside the home directory";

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
pub struct FileRoots(pub(super) Paths);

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
    pub(super) async fn list_dir(&self, reach: Reach, requested: Option<&str>) -> Result<FsList, FsError> {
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
    pub(super) async fn read_file_safe(&self, reach: Reach, requested: &str) -> Result<FsRead, FsError> {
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
    pub(super) async fn stat_for_download(&self, reach: Reach, requested: &str) -> Result<(PathBuf, String), FsError> {
        let path = resolve_safe(&self.0, Some(requested))?;
        self.fence(reach, Access::Read, &path)?;
        let metadata = tokio::fs::metadata(&path).await.map_err(|_| FsError::Other)?;
        if !metadata.is_file() {
            return Err(FsError::Access("not a regular file"));
        }
        let name = path.file_name().map(|name| name.to_string_lossy().into_owned()).unwrap_or_default();
        Ok((path, name))
    }
    pub(super) async fn save_upload(&self, reach: Reach, dir_requested: &str, file: &UploadedFile) -> Result<FsUpload, FsError> {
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
    pub(super) async fn save_attachment(&self, file: &UploadedFile) -> Result<Attachment, FsError> {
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
pub(super) fn file_id(path: &Path) -> Option<FileId> {
    use std::os::unix::fs::MetadataExt;
    std::fs::metadata(path).ok().map(|m| (m.dev(), m.ino()))
}

#[cfg(not(unix))]
pub(super) fn file_id(path: &Path) -> Option<FileId> {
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
/// `crates/droppen-server/tests/integration/files.rs` pins it.
pub(super) fn resolve(requested: &Path) -> PathBuf {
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

/// The lowercased text after a name's last `.`, or empty when it has no dot.
pub(super) fn extension(name: &str) -> String {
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
pub(super) struct UploadedFile {
    /// The client-supplied filename, unsanitised.
    pub(super) name: String,
    /// The field's bytes.
    pub(super) bytes: Vec<u8>,
}

/// Taking the `file` field out of a multipart body.
pub(super) trait FileFieldExt {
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
pub(super) fn sanitize_name(raw: &str) -> String {
    base_name(raw).chars().filter(|c| *c != '/' && *c != '\\').collect()
}
