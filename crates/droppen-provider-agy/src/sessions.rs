//! Antigravity (`agy`) session transcripts and discovery.
//!
//! Transcripts are kept under `<instance-dir>/agy-sessions/<session-id>.jsonl`
//! (and `archived/<session-id>.jsonl`) using the shared [`droppen_acp::transcript`]
//! JSONL format, with `source = Source::Agy` and account bindings populated from
//! [`droppen_accounts`].

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use droppen_acp::transcript::{
    parse_transcript, read_acp_context, read_cli_choice, spoken_texts, summary_of_file, valid_id,
};
use droppen_base::time::mtime_ms;
use droppen_instance::paths::Paths;
use droppen_sessions::{
    DiskPresence, Purged, SessionStatus, SessionSummary, Source, Transcripts,
};
use futures_util::future::BoxFuture;
use serde_json::{Map, Value};

/// The transcripts this instance keeps for Antigravity sessions:
/// `<instance-dir>/agy-sessions/`.
#[derive(Debug, Clone)]
pub struct AgyTranscripts(PathBuf);

impl AgyTranscripts {
    /// The Antigravity transcripts directory of the instance `paths` names.
    pub fn of(paths: &Paths) -> Self {
        Self(paths.instance_dir().join("agy-sessions"))
    }

    /// Root directory holding active `<session-id>.jsonl` files.
    pub fn dir(&self) -> PathBuf {
        self.0.clone()
    }

    /// Active transcript path for session `id`, if valid.
    pub fn file(&self, id: &str) -> Option<PathBuf> {
        valid_id(id).then(|| self.0.join(format!("{id}.jsonl")))
    }

    /// Archived transcript path for session `id`, if valid.
    pub fn archived_file(&self, id: &str) -> Option<PathBuf> {
        valid_id(id).then(|| self.0.join("archived").join(format!("{id}.jsonl")))
    }

    /// Locate an active transcript for `id`.
    pub async fn locate(&self, id: &str) -> Option<PathBuf> {
        let path = self.file(id)?;
        tokio::fs::metadata(&path)
            .await
            .ok()
            .filter(|m| m.is_file())
            .map(|_| path)
    }

    /// Locate an archived transcript for `id`.
    pub async fn locate_archived(&self, id: &str) -> Option<PathBuf> {
        let path = self.archived_file(id)?;
        tokio::fs::metadata(&path)
            .await
            .ok()
            .filter(|m| m.is_file())
            .map(|_| path)
    }

    /// Three-state disk presence probe across active and archived AGY transcripts.
    pub async fn disk_presence(&self, id: &str) -> DiskPresence {
        let (Some(active), Some(archived)) = (self.file(id), self.archived_file(id)) else {
            return DiskPresence::Missing;
        };
        let mut had_error = false;
        for candidate in [active, archived] {
            match tokio::fs::metadata(&candidate).await {
                Ok(m) if m.is_file() => return DiskPresence::Present,
                Ok(_) => {}
                Err(e) if e.kind() == std::io::ErrorKind::NotFound || e.kind() == std::io::ErrorKind::NotADirectory => {}
                Err(error) => {
                    tracing::warn!(path = %candidate.display(), session = %id, %error, "failed to stat AGY transcript");
                    had_error = true;
                }
            }
        }
        if had_error {
            DiskPresence::Error
        } else {
            DiskPresence::Missing
        }
    }
}

/// Delete archived Antigravity transcripts older than `cutoff_ms`, skipping any
/// session with work in flight.
pub async fn purge_archived(paths: &Paths, cutoff_ms: i64, skip: &(dyn Fn(&str) -> bool + Sync)) -> Purged {
    let mut purged = Purged::default();
    let dir = AgyTranscripts::of(paths).dir().join("archived");
    let Ok(mut entries) = tokio::fs::read_dir(&dir).await else {
        return purged;
    };
    while let Ok(Some(entry)) = entries.next_entry().await {
        let path = entry.path();
        if path.extension().and_then(|ext| ext.to_str()) != Some("jsonl") {
            continue;
        }
        let Some(id) = path.file_stem().and_then(|s| s.to_str()).map(str::to_owned) else {
            continue;
        };
        let Ok(metadata) = entry.metadata().await else { continue };
        if !metadata.is_file() || mtime_ms(&metadata) as i64 > cutoff_ms || skip(&id) {
            continue;
        }
        match tokio::fs::remove_file(&path).await {
            Ok(()) => {}
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => {
                tracing::warn!(session = %id, %error, "cannot delete archived AGY transcript");
                continue;
            }
        }
        purged.add(&id, metadata.len());
    }
    purged
}

/// List all active Antigravity sessions owned by this instance.
pub async fn list_sessions(paths: &Paths, bindings: &BTreeMap<String, String>) -> Vec<SessionSummary> {
    list_in_dir(paths, &AgyTranscripts::of(paths).dir(), bindings).await
}

/// List all archived Antigravity sessions owned by this instance.
pub async fn list_archived_sessions(paths: &Paths, bindings: &BTreeMap<String, String>) -> Vec<SessionSummary> {
    list_in_dir(paths, &AgyTranscripts::of(paths).dir().join("archived"), bindings).await
}

async fn list_in_dir(paths: &Paths, dir: &Path, bindings: &BTreeMap<String, String>) -> Vec<SessionSummary> {
    let titles = droppen_sessions::custom_titles(paths, Source::Agy).await;
    let Ok(mut entries) = tokio::fs::read_dir(dir).await else {
        return Vec::new();
    };
    let mut out = Vec::new();
    while let Ok(Some(entry)) = entries.next_entry().await {
        let name = entry.file_name().to_string_lossy().into_owned();
        let Some(id) = name.strip_suffix(".jsonl").filter(|id| valid_id(id)) else {
            continue;
        };
        let account_id = bindings.get(id).cloned();
        if let Some(summary) = summary_of_file(paths, Source::Agy, None, account_id, &dir.join(&name), id, &titles).await {
            out.push(summary);
        }
    }
    out
}

/// Find one Antigravity session summary by id.
pub async fn find_session(paths: &Paths, id: &str) -> Option<SessionSummary> {
    let file_path = AgyTranscripts::of(paths).locate(id).await?;
    let titles = droppen_sessions::custom_titles(paths, Source::Agy).await;
    summary_of_file(paths, Source::Agy, None, None, &file_path, id, &titles).await
}

/// Antigravity transcripts implementation for [`droppen_sessions::TranscriptSources`].
pub struct AgySessions;

impl Transcripts for AgySessions {
    fn source(&self) -> Source {
        Source::Agy
    }

    fn has_own_sessions<'a>(&'a self, paths: &'a Paths) -> BoxFuture<'a, bool> {
        Box::pin(async move {
            let Ok(mut entries) = tokio::fs::read_dir(AgyTranscripts::of(paths).dir()).await else {
                return false;
            };
            while let Ok(Some(entry)) = entries.next_entry().await {
                let name = entry.file_name().to_string_lossy().into_owned();
                if name.strip_suffix(".jsonl").is_some_and(valid_id) {
                    return true;
                }
            }
            false
        })
    }

    fn list<'a>(&'a self, paths: &'a Paths, bindings: &'a BTreeMap<String, String>) -> BoxFuture<'a, Vec<SessionSummary>> {
        Box::pin(list_sessions(paths, bindings))
    }

    fn list_archived<'a>(&'a self, paths: &'a Paths, bindings: &'a BTreeMap<String, String>) -> BoxFuture<'a, Vec<SessionSummary>> {
        Box::pin(list_archived_sessions(paths, bindings))
    }

    fn find<'a>(&'a self, paths: &'a Paths, id: &'a str) -> BoxFuture<'a, Option<SessionSummary>> {
        Box::pin(find_session(paths, id))
    }

    fn find_file<'a>(&'a self, paths: &'a Paths, id: &'a str) -> BoxFuture<'a, Option<PathBuf>> {
        Box::pin(async move { AgyTranscripts::of(paths).locate(id).await })
    }

    fn find_file_including_archived<'a>(&'a self, paths: &'a Paths, id: &'a str) -> BoxFuture<'a, Option<PathBuf>> {
        Box::pin(async move {
            let transcripts = AgyTranscripts::of(paths);
            if let Some(path) = transcripts.locate(id).await {
                return Some(path);
            }
            transcripts.locate_archived(id).await
        })
    }

    fn transcript_disk_presence<'a>(&'a self, paths: &'a Paths, id: &'a str) -> BoxFuture<'a, DiskPresence> {
        Box::pin(async move { AgyTranscripts::of(paths).disk_presence(id).await })
    }

    fn is_archived<'a>(&'a self, paths: &'a Paths, id: &'a str) -> BoxFuture<'a, bool> {
        Box::pin(async move { AgyTranscripts::of(paths).locate_archived(id).await.is_some() })
    }

    fn find_root<'a>(&'a self, _paths: &'a Paths, _id: &'a str) -> BoxFuture<'a, Option<droppen_instance::paths::ClaudeRoot>> {
        Box::pin(std::future::ready(None))
    }

    fn parse<'a>(&'a self, _paths: &'a Paths, file_path: &'a Path) -> BoxFuture<'a, std::io::Result<Vec<droppen_sessions::util::TranscriptItem>>> {
        Box::pin(parse_transcript(file_path))
    }

    fn cli_choice<'a>(&'a self, file_path: &'a Path) -> BoxFuture<'a, Option<droppen_sessions::CliChoice>> {
        Box::pin(read_cli_choice(file_path))
    }

    fn context<'a>(&'a self, file_path: &'a Path) -> BoxFuture<'a, Option<droppen_sessions::context::ContextUsage>> {
        Box::pin(read_acp_context(file_path))
    }

    fn spoken_texts(&self, entry: &Map<String, Value>) -> Vec<String> {
        spoken_texts(entry)
    }

    fn external_reason(&self) -> String {
        "this Antigravity session was started elsewhere; continue it where it was started".to_string()
    }

    fn live_block(&self, _status: SessionStatus) -> Option<String> {
        None
    }

    fn foreign_sessions(&self) -> bool {
        false
    }

    fn on_owned<'a>(&'a self, _paths: &'a Paths, _id: &'a str) -> BoxFuture<'a, ()> {
        Box::pin(std::future::ready(()))
    }

    fn watch_dirs<'a>(&'a self, paths: &'a Paths) -> BoxFuture<'a, Vec<PathBuf>> {
        Box::pin(async move {
            let dir = AgyTranscripts::of(paths).dir();
            let _ = tokio::fs::create_dir_all(&dir).await;
            vec![dir]
        })
    }
}
