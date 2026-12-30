//! Antigravity (`agy`) session transcripts and discovery.
//!
//! Transcripts are kept under `<instance-dir>/agy-sessions/<session-id>.jsonl`
//! (and `archived/<session-id>.jsonl`) using the shared [`droppen_acp::store`]
//! and [`droppen_acp::transcript`] JSONL engine.

use droppen_acp::store::{AcpTranscriptSource, Layout, TranscriptStore};
use droppen_instance::paths::Paths;
use droppen_provider::SpawnGate;
use droppen_sessions::{Purged, Source};

const SUBDIR: &str = "agy-sessions";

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

/// On-disk transcript store for Antigravity sessions under `paths`.
pub fn store(paths: &Paths) -> TranscriptStore {
    sessions().store(paths)
}

/// Delete archived Antigravity transcripts older than `cutoff_ms`, skipping any
/// session with work in flight.
pub async fn purge_archived(gate: &SpawnGate, paths: &Paths, cutoff_ms: i64, skip: &(dyn Fn(&str) -> bool + Sync)) -> Purged {
    store(paths).purge_archived(cutoff_ms, skip, || gate.permit()).await
}
