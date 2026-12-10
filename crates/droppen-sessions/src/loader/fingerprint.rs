//! Prefix fingerprint chains for normalized transcript items.
//!
//! Each entry `i` in a chain hashes items `[0, i)` seeded by the transcript's
//! path so two files never share fingerprints and prefix agreement can be
//! tested by binary search.

use std::borrow::Borrow;
use std::path::Path;

use base64::Engine;
use sha2::{Digest, Sha256};

use crate::util::TranscriptItem;

/// One link of a transcript's fingerprint chain: 128 bits of SHA-256.
pub type Fp = [u8; 16];

fn truncate_digest(digest: &[u8]) -> Fp {
    let mut fp = [0u8; 16];
    fp.copy_from_slice(&digest[..16]);
    fp
}

/// The chain's first link, which is what makes a fingerprint name a *file* and
/// not just a run of items: a transcript copied elsewhere (an adoption) is
/// another file, and a client resuming against it gets a fresh window.
fn fp_seed(file_path: &Path) -> Fp {
    let mut hasher = Sha256::new();
    hasher.update(b"remote-hand transcript fingerprint v1\0");
    hasher.update(file_path.as_os_str().as_encoded_bytes());
    truncate_digest(&hasher.finalize())
}

/// The link after `previous` for `item` as its transcript wrote it: without
/// the mentioned-file chips, which say what the filesystem held at parse time
/// ([`TranscriptItem::as_transcribed`]). Two parses of an unchanged file chain
/// the same, whatever was created or deleted in between.
pub(super) fn fp_link(previous: &Fp, item: &TranscriptItem) -> Fp {
    let mut hasher = Sha256::new();
    hasher.update(previous);
    hasher.update(serde_json::to_vec(item.as_transcribed()).unwrap_or_default());
    truncate_digest(&hasher.finalize())
}

/// How a fingerprint is spelled on the wire and in a query string.
pub fn encode_fp(fp: &Fp) -> String {
    base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(fp)
}

/// The fingerprint chain of `items` read from `file_path`: entry `i` covers
/// items `[0, i)`, so there are `items.len() + 1` of them. `items` are a
/// [`super::Transcript`]'s, each behind its `Arc`, or a reader's own.
pub fn fingerprint_chain(file_path: &Path, items: &[impl Borrow<TranscriptItem>]) -> Vec<Fp> {
    let mut chain = Vec::with_capacity(items.len() + 1);
    let mut link = fp_seed(file_path);
    chain.push(link);
    for item in items {
        link = fp_link(&link, item.borrow());
        chain.push(link);
    }
    chain
}
