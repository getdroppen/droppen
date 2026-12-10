//! Constant-cost byte-prefix verification for cached transcript parses.
//!
//! File-size and mtime signatures (`growth`) cheaply reject truncations and
//! older copies, but cannot distinguish an append from an in-place or longer
//! rewrite of the file's prefix. [`PrefixMark`] hashes fixed-size windows of
//! the parsed prefix (the entire prefix up to 12 KiB, or head + middle + tail
//! windows beyond that) so unanchored history routes can verify that a cached
//! prefix is still intact on disk in O(1) I/O.

use std::io;
use std::path::Path;

use sha2::{Digest, Sha256};
use tokio::io::{AsyncReadExt, AsyncSeekExt};

use crate::compressed;

/// Size of each sampled window for large transcripts.
const WINDOW_BYTES: u64 = 4096;

/// Prefix length below which every single byte of `[0, len)` is hashed directly.
const FULL_HASH_MAX_BYTES: u64 = WINDOW_BYTES * 3;

/// Fingerprint of the byte range `[0, len)` that a cached transcript parsed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PrefixMark {
    len: u64,
    digest: [u8; 32],
}

impl PrefixMark {
    /// Capture a mark for `path` at the byte length recorded in `sig`.
    ///
    /// Returns `None` for compressed transcripts, malformed signatures, or
    /// when the file's current length already differs from `sig`'s length.
    pub async fn capture(path: &Path, sig: &str) -> Option<Self> {
        let expected_len = sig.split_once(':')?.0.parse::<u64>().ok()?;
        let (found, mut file) = compressed::open(path).await.ok()?;
        if compressed::is_compressed(&found) {
            return None;
        }
        if file.metadata().await.ok()?.len() != expected_len {
            return None;
        }
        let digest = hash_prefix(&mut file, expected_len).await.ok()??;
        Some(Self { len: expected_len, digest })
    }

    /// Whether `path` on disk is still at least [`Self::len`] bytes long and
    /// retains the exact sampled bytes of `[0, len)`.
    pub async fn matches(&self, path: &Path) -> bool {
        let Ok((found, mut file)) = compressed::open(path).await else {
            return false;
        };
        if compressed::is_compressed(&found) {
            return false;
        }
        let Ok(metadata) = file.metadata().await else {
            return false;
        };
        if metadata.len() < self.len {
            return false;
        }
        matches!(hash_prefix(&mut file, self.len).await, Ok(Some(digest)) if digest == self.digest)
    }
}

/// Hash the prefix `[0, len)` of `file` using full hashing up to
/// [`FULL_HASH_MAX_BYTES`] and three 4 KiB windows (head, middle, tail) above it.
async fn hash_prefix(file: &mut tokio::fs::File, len: u64) -> io::Result<Option<[u8; 32]>> {
    let mut hasher = Sha256::new();
    hasher.update(b"droppen transcript prefix v1\0");
    hasher.update(len.to_le_bytes());

    if len == 0 {
        return Ok(Some(hasher.finalize().into()));
    }

    if len <= FULL_HASH_MAX_BYTES {
        let Some(bytes) = read_exact_at(file, 0, len as usize).await? else {
            return Ok(None);
        };
        hasher.update(&bytes);
        return Ok(Some(hasher.finalize().into()));
    }

    let mid = (len / 2).saturating_sub(WINDOW_BYTES / 2);
    let tail = len - WINDOW_BYTES;
    for offset in [0, mid, tail] {
        let Some(window) = read_exact_at(file, offset, WINDOW_BYTES as usize).await? else {
            return Ok(None);
        };
        hasher.update(&window);
    }
    Ok(Some(hasher.finalize().into()))
}

/// Read exactly `len` bytes starting at `offset`, returning `Ok(None)` on EOF.
async fn read_exact_at(file: &mut tokio::fs::File, offset: u64, len: usize) -> io::Result<Option<Vec<u8>>> {
    file.seek(io::SeekFrom::Start(offset)).await?;
    let mut buf = vec![0u8; len];
    match file.read_exact(&mut buf).await {
        Ok(_) => Ok(Some(buf)),
        Err(error) if error.kind() == io::ErrorKind::UnexpectedEof => Ok(None),
        Err(error) => Err(error),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;

    #[tokio::test]
    async fn prefix_mark_accepts_appends_and_rejects_truncation_or_rewrites() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("small.jsonl");
        let body = (0..100).map(|i| format!("line {i}\n")).collect::<String>();
        std::fs::write(&path, &body).expect("write");
        let sig = crate::file_signature(&path).await.expect("sig");
        let mark = PrefixMark::capture(&path, &sig).await.expect("mark");
        assert!(mark.matches(&path).await);

        // Append keeps prefix intact.
        let mut f = std::fs::OpenOptions::new().append(true).open(&path).expect("open");
        f.write_all(b"line 100\nline 101\n").expect("append");
        drop(f);
        assert!(mark.matches(&path).await);

        // Header rewrite with longer content fails.
        let rewritten = format!("HEADER\n{body}extra line\n");
        std::fs::write(&path, rewritten).expect("rewrite");
        assert!(!mark.matches(&path).await);

        // Truncation fails.
        std::fs::write(&path, "short\n").expect("truncate");
        assert!(!mark.matches(&path).await);
    }

    #[tokio::test]
    async fn prefix_mark_detects_head_mid_and_tail_edits_in_large_files() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("large.jsonl");
        let original = vec![b'a'; 32 * 1024];
        std::fs::write(&path, &original).expect("write");
        let sig = crate::file_signature(&path).await.expect("sig");
        let mark = PrefixMark::capture(&path, &sig).await.expect("mark");

        // Appending past 32 KiB still matches.
        let mut grown = original.clone();
        grown.extend_from_slice(b"appended tail\n");
        std::fs::write(&path, &grown).expect("grow");
        assert!(mark.matches(&path).await);

        // Mutating head, middle, or tail of the original prefix invalidates the mark.
        for offset in [0usize, 16 * 1024, 32 * 1024 - 1] {
            let mut mutated = grown.clone();
            mutated[offset] = b'z';
            std::fs::write(&path, &mutated).expect("mutate");
            assert!(!mark.matches(&path).await, "mutation at offset {offset} must fail");
        }
    }
}
