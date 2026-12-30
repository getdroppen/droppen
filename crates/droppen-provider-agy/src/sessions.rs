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

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn purge_archived_serializes_expired_candidate_on_spawn_gate() {
        let dir = tempfile::tempdir().expect("tempdir");
        let paths = Paths::new(dir.path().to_path_buf());
        let active = store(&paths).flat_file("raced").expect("active path");
        let archived = store(&paths).flat_archived_file("raced").expect("archived path");
        std::fs::create_dir_all(archived.parent().unwrap()).expect("archive dir");
        std::fs::write(&archived, b"preserve-agy").expect("archived");
        let epoch = std::time::SystemTime::UNIX_EPOCH + std::time::Duration::from_secs(1_000_000);
        std::fs::File::options()
            .write(true)
            .open(&archived)
            .expect("open")
            .set_modified(epoch)
            .expect("mtime");

        let registry = droppen_provider::ProviderRegistry::new(droppen_provider::testing::injection_registry(dir.path()), |_, _| {});
        let permit = registry.gate().permit().await;

        let purge_task = {
            let registry = registry.clone();
            let paths = paths.clone();
            tokio::spawn(async move {
                purge_archived(registry.gate(), &paths, droppen_base::time::now_ms() - 60_000, &|_| false).await
            })
        };

        tokio::time::timeout(std::time::Duration::from_secs(2), async {
            while registry.gate().waiting() == 0 {
                tokio::task::yield_now().await;
            }
        })
        .await
        .expect("Antigravity purge must acquire SpawnGate for expired candidate");

        droppen_acp::store::unarchive_file(&archived, &active).await.expect("unarchive");
        droppen_acp::store::archive_file(&active, &archived).await.expect("re-archive");
        drop(permit);

        let purged = tokio::time::timeout(std::time::Duration::from_secs(2), purge_task)
            .await
            .expect("purge finished")
            .expect("join");
        assert_eq!(purged.sessions, 0, "SpawnGate serialization must prevent deleting re-archived Antigravity file");
        assert_eq!(std::fs::read(&archived).expect("archived kept"), b"preserve-agy");
    }
}
