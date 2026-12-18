//! What the file routes send and take: the shapes of their answers and
//! queries, and the terms their fence decides in ([`FsError`], [`Reach`],
//! [`Access`]).
//!
//! Plain data: nothing here touches the filesystem. The fence that decides
//! in these terms is [`FileRoots`].

use gotcha::axum::http::StatusCode;
use gotcha::Schematic;
use serde::{Deserialize, Serialize};

use droppen_auth::MaybeIdentity;
use droppen_http::error::ApiError;
use droppen_http::openapi_ext::Nullable;

// Targets of the doc links here.
#[cfg(doc)]
use super::fence::FileRoots;
#[cfg(doc)]
use droppen_instance::paths::Paths;

/// What a device reaching this computer through Droppen is told about the
/// server's own directories ([`FileRoots::fence`]).
const PRIVATE_TO_THIS_COMPUTER: &str = "this device's Droppen data and settings directories are not reachable from another device";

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

/// The `multipart/form-data` body both upload routes read.
// gotcha derives nothing from a `Multipart` extractor — the generated
// `requestBody` names the media type and stops — so each handler declares the
// one part it reads with `request_body(...)`.
#[derive(Debug, Clone, Serialize, Deserialize, Schematic)]
pub struct FileUpload {
    /// The file part; the only one either route looks at.
    pub file: serde_json::Value,
}
