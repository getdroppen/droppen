//! Antigravity (`agy`) session transcripts and discovery.
//!
//! Transcripts are kept under `<instance-dir>/agy-sessions/<session-id>.jsonl`
//! (and `archived/<session-id>.jsonl`) using the shared [`droppen_acp::store`]
//! and [`droppen_acp::transcript`] JSONL engine.

use std::path::PathBuf;

use droppen_acp::store::{AcpTranscriptSource, Layout, TranscriptStore};
use droppen_instance::paths::Paths;
use droppen_sessions::{Purged, Source};

const SUBDIR: &str = "agy-sessions";

/// The transcripts this instance keeps for Antigravity sessions:
/// `<instance-dir>/agy-sessions/`.
#[derive(Debug, Clone)]
pub struct AgyTranscripts(TranscriptStore);

impl AgyTranscripts {
    /// The Antigravity transcripts directory of the instance `paths` names.
    pub fn of(paths: &Paths) -> Self {
        Self(TranscriptStore::of(paths, SUBDIR, Layout::Flat))
    }

    /// Root directory holding active `<session-id>.jsonl` files.
    pub fn dir(&self) -> PathBuf {
        self.0.dir()
    }

    /// Active transcript path for session `id`, if valid.
    pub fn file(&self, id: &str) -> Option<PathBuf> {
        self.0.flat_file(id)
    }

    /// Archived transcript path for session `id`, if valid.
    pub fn archived_file(&self, id: &str) -> Option<PathBuf> {
        self.0.flat_archived_file(id)
    }

    /// Locate an active transcript for `id`.
    pub async fn locate(&self, id: &str) -> Option<PathBuf> {
        self.0.locate(id).await.map(|(_, path)| path)
    }

    /// Locate an archived transcript for `id`.
    pub async fn locate_archived(&self, id: &str) -> Option<PathBuf> {
        self.0.locate_archived(id).await.map(|(_, path)| path)
    }
}

/// Delete archived Antigravity transcripts older than `cutoff_ms`, skipping any
/// session with work in flight.
pub async fn purge_archived(paths: &Paths, cutoff_ms: i64, skip: &(dyn Fn(&str) -> bool + Sync)) -> Purged {
    TranscriptStore::of(paths, SUBDIR, Layout::Flat).purge_archived(cutoff_ms, skip).await
}

/// Antigravity transcripts implementation for [`droppen_sessions::TranscriptSources`].
pub const fn sessions() -> AcpTranscriptSource {
    AcpTranscriptSource {
        source: Source::Agy,
        subdir: SUBDIR,
        layout: Layout::Flat,
        use_bindings: true,
        count_own_sessions: true,
        external_reason: "this Antigravity session was started elsewhere; continue it where it was started",
    }
}
