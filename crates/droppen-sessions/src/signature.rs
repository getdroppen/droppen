//! Transcript mtime+size signatures and monotonic append/growth checks shared
//! by the transcript cache and `?sig=` polling.

use std::path::Path;

use droppen_base::time::mtime_ms;

use crate::compressed;

/// The mtime+size signature the transcript cache and the `?sig=` poll share.
///
/// Of the transcript in the form it is on disk ([`compressed`]), by the length
/// of its text: Codex keeps the mtime when it compresses or decompresses one,
/// so the signature does not move when the form does.
pub async fn file_signature(path: &Path) -> Option<String> {
    let (found, metadata) = compressed::locate(path).await.ok()?;
    Some(format!("{}:{}", compressed::content_len(&found, &metadata).await, mtime_ms(&metadata)))
}

/// How far a transcript moved on between two of its [`file_signature`]s; see
/// [`growth`].
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Growth {
    /// How much longer its text is.
    pub bytes: u64,
    /// How much later it was last written, in milliseconds.
    pub millis: f64,
}

/// How far a transcript whose [`file_signature`] is `now` moved on from the
/// one read at `then`, when it can be that one with lines appended since: its
/// text no shorter, its mtime no earlier. `None` when it cannot, or when either
/// signature does not read as one.
///
/// A cheap refusal, not a proof. A file truncated, or replaced by a shorter or
/// an older copy, fails it; one rewritten into something longer passes, and
/// only a fingerprint can tell that one apart.
pub fn growth(then: &str, now: &str) -> Option<Growth> {
    fn read(sig: &str) -> Option<(u64, f64)> {
        let (len, mtime) = sig.split_once(':')?;
        Some((len.parse().ok()?, mtime.parse().ok()?))
    }
    let ((then_len, then_at), (now_len, now_at)) = (read(then)?, read(now)?);
    (now_len >= then_len && now_at >= then_at).then(|| Growth {
        bytes: now_len - then_len,
        millis: now_at - then_at,
    })
}

/// Whether a transcript at signature `now` can be the one read at `then` with
/// lines appended since; [`growth`] without the distance.
pub fn may_have_grown(then: &str, now: &str) -> bool {
    growth(then, now).is_some()
}
