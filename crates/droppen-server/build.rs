use std::fmt::Write as _;
use std::fs;
use std::io::Write as _;
use std::path::{Path, PathBuf};

use sha2::{Digest, Sha256};

/// Minimum size (bytes) to pre-compress with Brotli at build time, matching
/// `static_files::COMPRESS_MIN`.
const COMPRESS_MIN: usize = 1024;

/// The `embed` feature is default-on so a release build always ships the SPA.
/// When `web/dist/index.html` is present and `embed` is enabled, this build
/// script walks `web/dist` in deterministic bytewise path order, computes each
/// asset's SHA-256, `ETag`, and MIME type, and pre-compresses compressible
/// assets with Brotli into `OUT_DIR` (never mutating `web/dist`, so
/// `scripts/web-manifest.mjs` and `sw.js` stay byte-identical).
///
/// Absent `web/dist` is a *deliberate* state, not a default one: a build fails
/// unless `DROPPEN_ALLOW_MISSING_WEB_DIST=1` says the caller meant a
/// server-only build.
fn main() {
    println!("cargo::rustc-check-cfg=cfg(web_dist_missing)");
    let manifest_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    let dist_dir = manifest_dir.join("../../web/dist");
    let index_html = dist_dir.join("index.html");
    println!("cargo::rerun-if-changed={}", index_html.display());
    rerun_if_changed(&["DROPPEN_ALLOW_MISSING_WEB_DIST"]);

    if !index_html.exists() {
        if build_var("DROPPEN_ALLOW_MISSING_WEB_DIST").as_deref() != Some("1") {
            panic!(
                "web/dist/index.html is missing, so this binary would serve a placeholder page \
                 instead of the SPA. Run `pnpm build:web` first, or set \
                 DROPPEN_ALLOW_MISSING_WEB_DIST=1 for a deliberately server-only build."
            );
        }
        println!("cargo::rustc-cfg=web_dist_missing");
        println!(
            "cargo::warning=web/dist not found; the SPA will not be embedded. \
             Run `pnpm --filter @droppen/web build` and rebuild."
        );
        return;
    }

    if std::env::var_os("CARGO_FEATURE_EMBED").is_none() {
        return;
    }

    let out_dir = PathBuf::from(std::env::var("OUT_DIR").expect("OUT_DIR"));
    let blob_dir = out_dir.join("embedded_dist");
    let _ = fs::remove_dir_all(&blob_dir);
    fs::create_dir_all(&blob_dir).expect("create OUT_DIR/embedded_dist");

    let mut files = Vec::new();
    collect_files(&dist_dir, &dist_dir, &mut files);
    files.sort_by(|a, b| a.0.as_bytes().cmp(b.0.as_bytes()));

    let quality: u32 = if std::env::var("PROFILE").as_deref() == Ok("release") {
        9
    } else {
        4
    };

    let mut code = String::with_capacity(files.len() * 256);
    code.push_str(
        "#[derive(Clone, Copy)]\n\
         pub struct EmbeddedAsset {\n\
             pub path: &'static str,\n\
             pub content_type: &'static str,\n\
             pub sha256: &'static str,\n\
             pub etag: &'static str,\n\
             pub weak_etag: &'static str,\n\
             pub raw_len: usize,\n\
             pub brotli: bool,\n\
             pub bytes: &'static [u8],\n\
         }\n\n\
         pub static ASSETS: &[EmbeddedAsset] = &[\n",
    );

    for (idx, (rel, abs)) in files.iter().enumerate() {
        println!("cargo::rerun-if-changed={}", abs.display());
        let raw = fs::read(abs).unwrap_or_else(|e| panic!("read {}: {e}", abs.display()));
        let raw_len = raw.len();
        let sha256 = sha256_hex(&raw);
        let etag = format!("\"{}\"", &sha256[..32]);
        let weak_etag = format!("W/{etag}");
        let mut content_type = mime_guess::from_path(rel).first_or_octet_stream().to_string();
        if content_type == "text/html" {
            content_type = "text/html; charset=utf-8".to_string();
        }
        let compressible = raw_len >= COMPRESS_MIN && is_compressible_mime(&content_type);

        let (blob_name, brotli) = if compressible {
            let compressed = brotli_compress(&raw, quality);
            if compressed.len() < raw_len {
                let name = format!("{idx}.br");
                fs::write(blob_dir.join(&name), &compressed).expect("write compressed blob");
                (name, true)
            } else {
                let name = format!("{idx}.raw");
                fs::write(blob_dir.join(&name), &raw).expect("write raw blob");
                (name, false)
            }
        } else {
            let name = format!("{idx}.raw");
            fs::write(blob_dir.join(&name), &raw).expect("write raw blob");
            (name, false)
        };

        writeln!(
            code,
            "    EmbeddedAsset {{\n\
                 path: {rel:?},\n\
                 content_type: {content_type:?},\n\
                 sha256: {sha256:?},\n\
                 etag: {etag:?},\n\
                 weak_etag: {weak_etag:?},\n\
                 raw_len: {raw_len},\n\
                 brotli: {brotli},\n\
                 bytes: include_bytes!(concat!(env!(\"OUT_DIR\"), \"/embedded_dist/{blob_name}\")),\n\
             }},"
        )
        .expect("format asset entry");
    }

    code.push_str("];\n");
    fs::write(out_dir.join("embedded_dist.rs"), code).expect("write embedded_dist.rs");
}

fn collect_files(root: &Path, dir: &Path, out: &mut Vec<(String, PathBuf)>) {
    println!("cargo::rerun-if-changed={}", dir.display());
    let mut entries: Vec<_> = fs::read_dir(dir)
        .unwrap_or_else(|e| panic!("read_dir {}: {e}", dir.display()))
        .map(|entry| entry.expect("dir entry"))
        .collect();
    entries.sort_by_key(|e| e.file_name());
    for entry in entries {
        let path = entry.path();
        let ft = entry.file_type().expect("file_type");
        if ft.is_dir() {
            collect_files(root, &path, out);
        } else if ft.is_file() {
            let rel = path
                .strip_prefix(root)
                .expect("strip prefix")
                .to_string_lossy()
                .replace('\\', "/");
            out.push((rel, path));
        }
    }
}

/// Matches `static_files::Compressible`: everything except already-compressed
/// raster images (`image/*` other than `image/svg+xml`), `font/*`, SSE, gRPC.
fn is_compressible_mime(mime: &str) -> bool {
    let base = mime.split(';').next().unwrap_or("").trim();
    if base.starts_with("image/") && base != "image/svg+xml" {
        return false;
    }
    if base.starts_with("font/") || base == "text/event-stream" || base == "application/grpc" {
        return false;
    }
    true
}

fn brotli_compress(input: &[u8], quality: u32) -> Vec<u8> {
    let mut out = Vec::with_capacity(input.len() / 3);
    let mut writer = brotli::CompressorWriter::new(&mut out, 4096, quality, 22);
    writer.write_all(input).expect("brotli write");
    writer.flush().expect("brotli flush");
    drop(writer);
    out
}

fn sha256_hex(bytes: &[u8]) -> String {
    let digest = Sha256::digest(bytes);
    let mut out = String::with_capacity(64);
    for b in digest {
        let _ = write!(out, "{b:02x}");
    }
    out
}

/// Rebuild when any of `names` changes.
fn rerun_if_changed(names: &[&str]) {
    for name in names {
        println!("cargo::rerun-if-env-changed={name}");
    }
}

/// A build variable from the environment: trimmed, and empty counts as unset.
fn build_var(name: &str) -> Option<String> {
    std::env::var(name)
        .ok()
        .map(|v| v.trim().to_string())
        .filter(|v| !v.is_empty())
}
