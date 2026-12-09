//! Serving the embedded SPA.
//!
//! gotcha exposes no static-file support of its own beyond re-exporting
//! `tower_http`'s `ServeDir`/`ServeFile` behind the `static_files` feature, and
//! its router has no `nest_service` — only
//! [`fallback_service`](gotcha::GotchaRouter::fallback_service)
//! (`gotcha-0.4.1/src/router.rs:236`). That is enough: one tower `Service`
//! placed on the fallback answers every non-API path, resolving assets out of
//! the binary and falling back to `index.html` so client-side routing works on
//! a deep link.
//!
//! Its answers go out compressed to a browser that takes brotli or gzip
//! (tower-http's compression, around this service only). On a LAN, a tailnet
//! or localhost nothing between this server and the browser compresses them,
//! and the JavaScript a page boots from is about 3 MB as it is.

use std::convert::Infallible;
use std::task::{Context, Poll};

use gotcha::axum::body::{Body, Bytes, HttpBody};
use gotcha::axum::extract::Request;
use gotcha::axum::http::{header, HeaderMap, HeaderValue, Response, StatusCode};
use tower_http::compression::predicate::{NotForContentType, SizeAbove};
use tower_http::compression::{Compression, CompressionBody, CompressionLevel, Predicate};
use tower_http::map_response_body::MapResponseBody;
use tower_service::Service;

/// Serves the SPA out of the binary.
#[derive(Clone, Copy, Debug, Default)]
pub struct SpaService;

/// [`SpaService`], its answers compressed for a client that accepts it.
pub type Spa = Compressed<SpaService>;

/// The fallback service for every path the API did not claim.
pub fn service() -> Spa {
    compressed(SpaService)
}

/// `inner`, behind tower-http's compression: brotli or gzip, whichever the
/// request's `Accept-Encoding` weighs higher (every line of it; brotli on a
/// tie), for an answer [`Compressible`] lets through.
///
/// Only the web app's own files go through it, never `/api/*`, the feed and
/// terminal sockets or `/embed/*`: an answer that carries a secret next to
/// text a page can make the server reflect is what BREACH reads through
/// compression, and a stream would be held back by the compressor's buffer.
///
/// On the fly, so at a level a request can afford: 5, brotli and gzip alike.
/// On the app's 2 MB main chunk, brotli 5 takes about 80 ms of one core and
/// comes out 15% larger than brotli 11, which takes seconds; tower-http's
/// default, 4, takes half the time and comes out 25% larger, little better
/// than gzip on the vendor chunk. A file under `/assets/` costs that once per
/// browser, which then keeps it for a year.
pub type Compressed<S> = MapResponseBody<Compression<S, Compressible>, fn(CompressionBody<Body>) -> Body>;

fn compressed<S>(inner: S) -> Compressed<S> {
    // Never zstd, should another crate turn the feature on: it links a C
    // library the Linux and desktop builds do without. Nor deflate, which
    // every browser that sends it sends with gzip.
    let compression = Compression::new(inner)
        .no_zstd()
        .no_deflate()
        .quality(CompressionLevel::Precise(5))
        .compress_when(Compressible);
    MapResponseBody::new(compression, Body::new as fn(CompressionBody<Body>) -> Body)
}

/// Files smaller than this are sent as they are: compressing them saves about
/// what `Content-Encoding` and `Vary` cost. The feed socket's floor too
/// (`droppen_drive::feed::mux::COMPRESS_MIN`).
const COMPRESS_MIN: u16 = 1024;

/// Which answers go out compressed: those of [`COMPRESS_MIN`] bytes or more,
/// except images (svg is text) and fonts, which are compressed formats already,
/// and a server-sent event stream, which must reach the page event by event
/// whatever this service comes to answer.
#[derive(Clone, Copy, Debug, Default)]
pub struct Compressible;

impl Predicate for Compressible {
    fn should_compress<B: HttpBody>(&self, response: &Response<B>) -> bool {
        SizeAbove::new(COMPRESS_MIN)
            .and(NotForContentType::IMAGES)
            .and(NotForContentType::const_new("font/"))
            .and(NotForContentType::SSE)
            .and(NotForContentType::GRPC)
            .should_compress(response)
    }
}

impl<B> Service<Request<B>> for SpaService {
    type Response = Response<Body>;
    type Error = Infallible;
    type Future = std::future::Ready<Result<Self::Response, Self::Error>>;

    fn poll_ready(&mut self, _cx: &mut Context<'_>) -> Poll<Result<(), Self::Error>> {
        Poll::Ready(Ok(()))
    }

    fn call(&mut self, request: Request<B>) -> Self::Future {
        if foreign_worker(request.headers(), request.uri().path()) {
            return std::future::ready(Ok(retiring_worker()));
        }
        let if_none_match = request.headers().get(header::IF_NONE_MATCH).and_then(|value| value.to_str().ok());
        let accept_br = prefers_precompressed_br(request.headers());
        std::future::ready(Ok(respond_to(
            request.uri().path(),
            request.uri().query(),
            if_none_match,
            accept_br,
        )))
    }
}

/// Whether `Accept-Encoding` (across all header lines) selects `br` under the
/// same weighting rule as `tower_http::compression` (highest q-value > 0 wins;
/// `br` wins a tie with `gzip`).
fn prefers_precompressed_br(headers: &HeaderMap) -> bool {
    let mut br: Option<u16> = None;
    let mut gzip: Option<u16> = None;
    let mut star: Option<u16> = None;
    for value in headers.get_all(header::ACCEPT_ENCODING) {
        let Ok(text) = value.to_str() else { continue };
        for part in text.split(',') {
            let mut segs = part.split(';');
            let coding = segs.next().unwrap_or("").trim().to_ascii_lowercase();
            if coding.is_empty() {
                continue;
            }
            let mut q: u16 = 1000;
            for param in segs {
                if let Some((k, v)) = param.split_once('=') {
                    if k.trim().eq_ignore_ascii_case("q") {
                        if let Ok(parsed) = v.trim().parse::<f32>() {
                            if (0.0..=1.0).contains(&parsed) {
                                q = (parsed * 1000.0).round() as u16;
                            }
                        }
                    }
                }
            }
            match coding.as_str() {
                "br" => br = Some(br.map_or(q, |prev| prev.max(q))),
                "gzip" | "x-gzip" => gzip = Some(gzip.map_or(q, |prev| prev.max(q))),
                "*" => star = Some(star.map_or(q, |prev| prev.max(q))),
                _ => {}
            }
        }
    }
    let br_q = br.or(star).unwrap_or(0);
    let gzip_q = gzip.or(star).unwrap_or(0);
    br_q > 0 && br_q >= gzip_q
}

/// The page's own service worker: the one address a worker is registered from.
const WORKER_PATH: &str = "/sw.js";

/// What a browser gets when it fetches a service worker from any other
/// address: a worker that empties this origin's caches and unregisters itself.
///
/// One malicious page load can register a worker for the scope `/` from an
/// address of its choosing (`/x.js`). Answered with the shell, as any other
/// path is, the browser's update check fails on the MIME type and the old
/// worker stays — in control of every page, whatever is deployed later. This
/// answer is a valid worker instead, so the update replaces it, and the
/// replacement goes; the page registers `/sw.js` again as it next loads.
/// Droppen Hub answers the same (docs/web-integrity.md).
const RETIRING_WORKER: &str = r#"/* Droppen: no service worker lives at this address. One registered here
 * clears this origin's caches and unregisters itself; the page registers
 * /sw.js again as it next loads. */
self.addEventListener("install", () => self.skipWaiting());
self.addEventListener("activate", (event) => {
  event.waitUntil(
    (async () => {
      for (const name of await caches.keys()) await caches.delete(name);
      await self.registration.unregister();
    })(),
  );
});
"#;

/// Whether a request is a browser fetching a service worker script
/// (`Service-Worker: script`) from anywhere but [`WORKER_PATH`].
fn foreign_worker(headers: &gotcha::axum::http::HeaderMap, path: &str) -> bool {
    path != WORKER_PATH && headers.get("service-worker").is_some_and(|value| value.as_bytes() == b"script")
}

fn retiring_worker() -> Response<Body> {
    let mut response = Response::new(Body::from(RETIRING_WORKER));
    let headers = response.headers_mut();
    headers.insert(header::CONTENT_TYPE, HeaderValue::from_static("text/javascript; charset=utf-8"));
    headers.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    response
}

#[cfg(test)]
fn respond(path: &str) -> Response<Body> {
    respond_to(path, None, None, false)
}

fn respond_to(path: &str, query: Option<&str>, if_none_match: Option<&str>, accept_br: bool) -> Response<Body> {
    // An unmatched `/api/*` is a genuine 404, not a mis-typed SPA route: serving
    // `index.html` there would turn a wrong URL into a confusing HTML body.
    if path.starts_with("/api/") {
        return json_error(StatusCode::NOT_FOUND, "not found");
    }
    let trimmed = path.trim_start_matches('/');
    let version = query.and_then(|query| query.split('&').find_map(|pair| pair.strip_prefix("v=")));
    match assets::lookup(trimmed) {
        Some(asset) => {
            let versioned = version.is_some_and(|version| content_versioned_hash(trimmed, asset.sha256, version));
            embedded_response(trimmed, asset, versioned, if_none_match, accept_br)
        }
        // A hashed asset this build does not have belongs to another build — a
        // tab still running the previous one, asking for a lazy chunk. The
        // shell in its place would be cached by the service worker under the
        // script's name and fed to the module loader as JavaScript; a 404 is
        // what makes the loader say "missing module" and the page reload.
        None if trimmed.starts_with("assets/") => {
            let mut response = Response::new(Body::from("not found"));
            *response.status_mut() = StatusCode::NOT_FOUND;
            response.headers_mut().insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
            response
        }
        // A `/plugins/…` request the asset route (`droppen_plugins::serve`) did
        // not match — too few segments, say — must not be handed the shell for
        // the same reason a missing hashed chunk is not: a module loader would
        // cache `index.html` under the script's name and feed it to `import()`.
        None if trimmed.starts_with("plugins/") => {
            let mut response = json_error(StatusCode::NOT_FOUND, "not found");
            response.headers_mut().insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
            response
        }
        // Any other path is a client-side route: hand back the shell.
        None => match assets::lookup("index.html") {
            Some(shell) => embedded_response("index.html", shell, false, if_none_match, accept_br),
            None => assets::missing_response(),
        },
    }
}

fn content_versioned_hash(path: &str, sha256_hex: &str, version: &str) -> bool {
    let image = [".png", ".ico", ".svg", ".webp", ".jpg"].iter().any(|ext| path.ends_with(ext));
    if !image || version.len() < 8 || !version.chars().all(|c| c.is_ascii_hexdigit()) {
        return false;
    }
    sha256_hex.starts_with(&version.to_ascii_lowercase())
}

/// Whether `version` (a `?v=`) is this file's own content hash, which makes the
/// URL safe to cache for good: a different file would carry a different one.
///
/// Checked rather than trusted, and only for the images `index.html` and the
/// manifest link that way (`pnpm gen:pwa` writes the first twelve hex digits
/// of their SHA-256 into the links). Never the shell: `/index.html?v=x` must
/// not make the next deploy invisible for a year.
#[cfg(test)]
fn content_versioned(path: &str, body: &[u8], version: &str) -> bool {
    let image = [".png", ".ico", ".svg", ".webp", ".jpg"].iter().any(|ext| path.ends_with(ext));
    if !image || version.len() < 8 || !version.chars().all(|c| c.is_ascii_hexdigit()) {
        return false;
    }
    droppen_base::text::sha256_hex(body).starts_with(&version.to_ascii_lowercase())
}

/// A strong validator for a file's bytes: 128 bits of SHA-256, quoted.
#[cfg(test)]
fn etag_of(body: &[u8]) -> String {
    let hex = droppen_base::text::sha256_hex(body);
    format!("\"{}\"", &hex[..32])
}

/// Whether an `If-None-Match` names `etag`. Weakly: a proxy that compressed
/// the body on its way out (the tunnel does) hands the browser `W/"…"`, and
/// that is what comes back; and the tag of a file this server compresses is
/// weak itself ([`embedded_response`]).
fn matches_etag(if_none_match: &str, etag: &str) -> bool {
    let etag = etag.trim_start_matches("W/");
    if_none_match
        .split(',')
        .map(|candidate| candidate.trim().trim_start_matches("W/"))
        .any(|candidate| candidate == "*" || candidate == etag)
}

/// Zero-copy response for an embedded asset with precomputed `ETag` and
/// optional build-time Brotli bytes.
fn embedded_response(
    path: &str,
    asset: &assets::EmbeddedAsset,
    versioned: bool,
    if_none_match: Option<&str>,
    accept_br: bool,
) -> Response<Body> {
    let immutable = path.starts_with("assets/") || versioned;
    let compressible = asset.brotli || is_compressible_asset(asset.content_type, asset.raw_len);
    let etag = (!immutable).then_some(if compressible { asset.weak_etag } else { asset.etag });

    let cache = if immutable { "public, max-age=31536000, immutable" } else { "no-cache" };
    if let (Some(etag), Some(sent)) = (etag, if_none_match) {
        if matches_etag(sent, etag) {
            let mut response = Response::new(Body::empty());
            *response.status_mut() = StatusCode::NOT_MODIFIED;
            response.headers_mut().insert(header::CACHE_CONTROL, HeaderValue::from_static(cache));
            if compressible {
                response.headers_mut().insert(header::VARY, HeaderValue::from_static("accept-encoding"));
            }
            if let Ok(value) = HeaderValue::from_str(etag) {
                response.headers_mut().insert(header::ETAG, value);
            }
            return response;
        }
    }

    let (body, already_brotli) = if asset.brotli && accept_br {
        (Body::from(Bytes::from_static(asset.bytes)), true)
    } else if asset.brotli {
        (Body::from(assets::decompress(asset)), false)
    } else {
        (Body::from(Bytes::from_static(asset.bytes)), false)
    };

    let mut response = Response::new(body);
    let headers = response.headers_mut();
    headers.insert(header::CONTENT_TYPE, HeaderValue::from_static(asset.content_type));
    headers.insert(header::CACHE_CONTROL, HeaderValue::from_static(cache));
    if already_brotli {
        headers.insert(header::CONTENT_ENCODING, HeaderValue::from_static("br"));
    }
    if compressible {
        headers.insert(header::VARY, HeaderValue::from_static("accept-encoding"));
    }
    if let Some(etag) = etag {
        headers.insert(header::ETAG, HeaderValue::from_static(etag));
    }
    response
}

fn is_compressible_asset(mime: &str, raw_len: usize) -> bool {
    if raw_len < usize::from(COMPRESS_MIN) {
        return false;
    }
    let base = mime.split(';').next().unwrap_or("").trim();
    if base.starts_with("image/") && base != "image/svg+xml" {
        return false;
    }
    !base.starts_with("font/") && base != "text/event-stream" && base != "application/grpc"
}

#[cfg(test)]
fn file_response(path: &str, body: Vec<u8>, versioned: bool, if_none_match: Option<&str>) -> Response<Body> {
    // Vite writes a content hash into every filename under `assets/`, so those
    // are safe to pin forever, and so is a URL that carries its own content
    // hash as `?v=` (the icons `index.html` links). Everything else — the shell
    // above all, which must never outlive a deploy — is revalidated on every
    // use, but against an `ETag`, so an unchanged file costs a `304` rather than
    // its bytes again: the icons and the shell are most of a reload's requests.
    let immutable = path.starts_with("assets/") || versioned;
    let etag = (!immutable).then(|| etag_of(&body));
    let mut response = Response::new(Body::from(body));
    if let Ok(value) = HeaderValue::from_str(&content_type(path)) {
        response.headers_mut().insert(header::CONTENT_TYPE, value);
    }
    // A file [`compressed`] sends compressed to a client that takes it: then
    // every answer for it depends on `Accept-Encoding` — a `304` too, which
    // the compression layer leaves alone — and its tag is weak, the same for
    // each coding, as nginx makes it: the compressed bytes are not the ones a
    // strong tag of the file would name, only the same content.
    let compressible = Compressible.should_compress(&response);
    let etag = etag.map(|etag| if compressible { format!("W/{etag}") } else { etag });
    if matches!((&etag, if_none_match), (Some(etag), Some(sent)) if matches_etag(sent, etag)) {
        response = Response::new(Body::empty());
        *response.status_mut() = StatusCode::NOT_MODIFIED;
    }
    let cache = if immutable { "public, max-age=31536000, immutable" } else { "no-cache" };
    response.headers_mut().insert(header::CACHE_CONTROL, HeaderValue::from_static(cache));
    if compressible {
        response.headers_mut().insert(header::VARY, HeaderValue::from_static("accept-encoding"));
    }
    if let Some(value) = etag.and_then(|etag| HeaderValue::from_str(&etag).ok()) {
        response.headers_mut().insert(header::ETAG, value);
    }
    response
}

fn json_error(status: StatusCode, message: &str) -> Response<Body> {
    let body = serde_json::to_string(&droppen_http::error::Error { error: message.to_string() }).unwrap_or_default();
    let mut response = Response::new(Body::from(body));
    *response.status_mut() = status;
    response
        .headers_mut()
        .insert(header::CONTENT_TYPE, HeaderValue::from_static("application/json"));
    response
}

#[cfg(all(test, feature = "embed"))]
fn content_type(path: &str) -> String {
    mime_guess::from_path(path).first_or_octet_stream().to_string()
}

#[cfg(all(test, not(feature = "embed")))]
fn content_type(_path: &str) -> String {
    "text/html; charset=utf-8".to_string()
}

/// The embedded asset store, or a stub explaining how to produce one.
#[cfg(all(feature = "embed", not(web_dist_missing)))]
mod assets {
    use std::io::Read as _;

    use super::*;

    include!(concat!(env!("OUT_DIR"), "/embedded_dist.rs"));

    pub fn lookup(path: &str) -> Option<&'static EmbeddedAsset> {
        ASSETS.binary_search_by_key(&path, |a| a.path).ok().map(|idx| &ASSETS[idx])
    }

    pub fn decompress(asset: &EmbeddedAsset) -> Vec<u8> {
        let mut out = Vec::with_capacity(asset.raw_len);
        let mut decoder = brotli_decompressor::Decompressor::new(asset.bytes, 4096);
        decoder.read_to_end(&mut out).expect("embedded brotli asset is valid");
        out
    }

    #[cfg(test)]
    pub fn get(path: &str) -> Option<Vec<u8>> {
        lookup(path).map(|asset| if asset.brotli { decompress(asset) } else { asset.bytes.to_vec() })
    }

    pub fn missing_response() -> Response<Body> {
        json_error(StatusCode::NOT_FOUND, "not found")
    }
}

/// `web/dist` was absent at build time (see `build.rs`), so there is nothing to
/// embed. The API still works; the SPA route explains what to run.
#[cfg(any(not(feature = "embed"), web_dist_missing))]
mod assets {
    use super::*;

    #[derive(Clone, Copy)]
    pub struct EmbeddedAsset {
        pub content_type: &'static str,
        pub sha256: &'static str,
        pub etag: &'static str,
        pub weak_etag: &'static str,
        pub raw_len: usize,
        pub brotli: bool,
        pub bytes: &'static [u8],
    }

    pub fn lookup(_path: &str) -> Option<&'static EmbeddedAsset> {
        None
    }

    pub fn decompress(_asset: &EmbeddedAsset) -> Vec<u8> {
        Vec::new()
    }

    #[cfg(test)]
    pub fn get(_path: &str) -> Option<Vec<u8>> {
        None
    }

    pub fn missing_response() -> Response<Body> {
        let mut response = Response::new(Body::from(
            "<!doctype html><meta charset=utf-8><title>Droppen</title>\
             <p>The web app was not embedded in this binary. \
             Run <code>pnpm --filter @droppen/web build</code> and rebuild.",
        ));
        *response.status_mut() = StatusCode::SERVICE_UNAVAILABLE;
        response
            .headers_mut()
            .insert(header::CONTENT_TYPE, HeaderValue::from_static("text/html; charset=utf-8"));
        response
    }
}

#[cfg(test)]
mod tests;
