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
//! The routes live here. The fence and the file work behind them
//! ([`FileRoots`], [`resolve_safe`]) are in `fence`, and what the routes send
//! and take is in `models`.
//!
//! [`media`] serves the pictures an agent links to in private GitHub
//! repositories, under the same inline image rules ([`INLINE_CSP`]).
//!
//! A name in backticks such as `sessions` in these docs is a module of the
//! server, which this crate cannot link to.

mod fence;
pub mod media;
mod models;
mod uploads;

use std::sync::Arc;

use gotcha::axum::body::Body;
use gotcha::axum::extract::FromRef;
use gotcha::axum::http::header::{CONTENT_DISPOSITION, CONTENT_SECURITY_POLICY, CONTENT_TYPE, X_CONTENT_TYPE_OPTIONS};
use gotcha::axum::response::Response;
use gotcha::{api, GotchaRouter, Json, Multipart, State};
use tokio::io::AsyncReadExt;

use droppen_auth::MaybeIdentity;
use droppen_http::error::ApiError;
use droppen_http::extract::ApiQuery;
use droppen_instance::paths::Paths;

use fence::{extension, FileFieldExt, ATTACHMENT_LIMIT, UPLOAD_LIMIT};
pub use fence::{resolve_safe, FileRoots};
pub use models::{
    Access, Attachment, FileUpload, FsDownloadQuery, FsEntry, FsError, FsKind, FsList, FsListQuery, FsRead, FsReadQuery, FsUpload, FsUploadQuery,
    Reach,
};

// What `tests` reaches through `use super::*`.
#[cfg(test)]
use fence::{file_id, resolve, sanitize_name, UploadedFile, OUTSIDE_HOME};
#[cfg(test)]
use std::path::{Path, PathBuf};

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
/// How much of a download is read per stream poll.
const DOWNLOAD_CHUNK: usize = 64 * 1024;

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
    FileRoots::of(&state.paths)
        .list_dir(Reach::of(&who), query.path.as_deref())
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
    FileRoots::of(&state.paths)
        .read_file_safe(Reach::of(&who), &query.path)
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
        response(
            status = 200,
            content_type = "application/octet-stream",
            body = "droppen_http::openapi_ext::BinaryBody",
            description = "Raw file bytes as an attachment"
        ),
        response(status = 400, body = "droppen_http::error::Error", description = "Invalid path")
    )
)]
pub async fn fs_download(
    State(state): State<FilesState>,
    #[api(skip)] who: MaybeIdentity,
    ApiQuery(query): ApiQuery<FsDownloadQuery>,
) -> Result<Response, ApiError> {
    let fallback = "cannot download file";
    let (path, name) = FileRoots::of(&state.paths)
        .stat_for_download(Reach::of(&who), &query.path)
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
    FileRoots::of(&state.paths)
        .save_upload(Reach::of(&who), &query.dir, &file)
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
    FileRoots::of(&state.paths)
        .save_attachment(&file)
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
                gotcha::post(upload_attachment).layer(gotcha::axum::extract::DefaultBodyLimit::max(
                    (ATTACHMENT_LIMIT + MULTIPART_OVERHEAD) as usize,
                )),
            )
    }
}

#[cfg(test)]
mod tests;
