//! One parse of a transcript, with the fingerprint chain of its prefixes made
//! on first use, or on from the parse it went on from.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use super::fingerprint::{encode_fp, fingerprint_chain, fp_link, Fp};
use crate::util::TranscriptItem;

/// How many of a client's newest items a resume re-sends: `K` in
/// `feed`'s module docs. Those are the items the parser may still
/// rewrite in place, so they are neither trusted nor fingerprinted.
pub const RESUME_OVERLAP: usize = 3;

/// One parse of a transcript, plus the fingerprint of every prefix of it.
///
/// The chain is computed on first use rather than with the parse: the REST
/// detail and the subagent list read the same cache and never need it.
#[derive(Debug)]
pub struct Transcript {
    /// The normalized items, each behind an `Arc` of its own, so that a
    /// transcript made of another's items ([`Transcript::prefix`]) shares
    /// them rather than copying them.
    pub items: Arc<Vec<Arc<TranscriptItem>>>,
    file_path: PathBuf,
    pub(super) chain: std::sync::OnceLock<Arc<[Fp]>>,
}

impl Transcript {
    /// A parse of `file_path`, of items already shared, in a vector with no
    /// room to spare.
    ///
    /// Private, so that holds: a vector made with `collect` from a reader's
    /// own can keep that reader's buffer ([`Transcript::parsed`]).
    pub(super) fn new(file_path: &Path, items: Arc<Vec<Arc<TranscriptItem>>>) -> Self {
        Self {
            items,
            file_path: file_path.to_path_buf(),
            chain: std::sync::OnceLock::new(),
        }
    }

    /// A parse of `file_path` that went on from `base`, and whose items below
    /// `changed_from` are `base`'s as written ([`crate::resume::Resumed`]).
    /// When `base`'s chain is made, so is this one's, from it: its links up to
    /// there are copied, and only the items after are hashed. Otherwise it is
    /// made on first use, as any parse's is.
    pub(super) fn resumed(file_path: &Path, mut items: Vec<Arc<TranscriptItem>>, base: &Transcript, changed_from: usize) -> Self {
        items.shrink_to_fit();
        let transcript = Self::new(file_path, Arc::new(items));
        if let Some(base) = base.chain.get().filter(|chain| changed_from < chain.len()) {
            let mut chain = Vec::with_capacity(transcript.items.len() + 1);
            chain.extend_from_slice(&base[..=changed_from]);
            let mut link = base[changed_from];
            for item in &transcript.items[changed_from..] {
                link = fp_link(&link, item);
                chain.push(link);
            }
            let _ = transcript.chain.set(chain.into());
        }
        transcript
    }

    /// A parse of `file_path`, of the items its reader returned.
    pub fn parsed(file_path: &Path, items: Vec<TranscriptItem>) -> Self {
        // Not `collect`: it would keep the reader's buffer, room for every
        // item itself, to hold one pointer per item — tens of megabytes held
        // for nothing by a long transcript.
        let mut shared = Vec::with_capacity(items.len());
        shared.extend(items.into_iter().map(Arc::new));
        Self::new(file_path, Arc::new(shared))
    }

    /// How many items it holds.
    pub fn len(&self) -> usize {
        self.items.len()
    }

    /// Whether it holds none.
    pub fn is_empty(&self) -> bool {
        self.items.is_empty()
    }

    /// The fingerprint chain; see [`fingerprint_chain`].
    pub fn chain(&self) -> &Arc<[Fp]> {
        self.chain.get_or_init(|| fingerprint_chain(&self.file_path, &self.items).into())
    }

    /// The wire fingerprint of items `[0, at)`, or `None` past the end.
    pub fn fp_at(&self, at: usize) -> Option<String> {
        self.chain().get(at).map(encode_fp)
    }

    /// The resume marker of a window that ends where the transcript does: the
    /// fingerprint of `[0, len - K)`.
    pub fn prefix_fp(&self) -> String {
        self.fp_at(self.len().saturating_sub(RESUME_OVERLAP)).unwrap_or_default()
    }

    /// The parse of its first `end` items, of the same file, so its chain is
    /// this one's up to `end`. Panics when `end` is past the last item.
    ///
    /// Made of this one's items, not copies of them, and of its chain once
    /// that is made: no item is cloned and none is hashed again.
    pub fn prefix(&self, end: usize) -> Self {
        let prefix = Self::new(&self.file_path, Arc::new(self.items[..end].to_vec()));
        if let Some(chain) = self.chain.get() {
            let _ = prefix.chain.set(chain[..=end].into());
        }
        prefix
    }
}
