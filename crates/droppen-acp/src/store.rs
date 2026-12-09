//! Shared filesystem store and [`Transcripts`] implementation for ACP-backed
//! providers (`droppen-provider-acp` and `droppen-provider-agy`).

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::time::SystemTime;

use droppen_instance::paths::Paths;
use droppen_sessions::context::ContextUsage;
use droppen_sessions::resume::Resumable;
use droppen_sessions::util::TranscriptItem;
use droppen_sessions::{CliChoice, DiskPresence, Purged, SessionSummary, Source, Transcripts};
use futures_util::future::BoxFuture;
use serde_json::{Map, Value};

use crate::transcript::{
    parse_transcript, purge_archived_dir, read_acp_context, read_cli_choice, spoken_texts, summary_of_file, valid_id, AcpResumable,
};

/// Maximum length of an ACP agent id slug.
pub const MAX_AGENT_ID: usize = 64;

/// Whether `id` is a valid ACP agent slug (ASCII lowercase letters, digits, and
/// `-`, starting with a letter or digit).
pub fn valid_agent_id(id: &str) -> bool {
    id.len() <= MAX_AGENT_ID
        && id.bytes().next().is_some_and(|first| first.is_ascii_lowercase() || first.is_ascii_digit())
        && id.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
}

/// Directory layout for an ACP transcript store.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Layout {
    /// `<root>/<id>.jsonl` and `<root>/archived/<id>.jsonl` (used by `agy`).
    Flat,
    /// `<root>/<agent>/<id>.jsonl` and `<root>/<agent>/archived/<id>.jsonl` (used by generic `acp`).
    PerAgent,
}

/// On-disk JSONL transcript store for one ACP-backed [`Source`].
#[derive(Debug, Clone)]
pub struct TranscriptStore {
    root: PathBuf,
    layout: Layout,
}

impl TranscriptStore {
    /// Construct a store rooted at `<instance-dir>/<subdir>` with `layout`.
    pub fn of(paths: &Paths, subdir: &str, layout: Layout) -> Self {
        Self {
            root: paths.instance_dir().join(subdir),
            layout,
        }
    }

    /// Root directory of this store.
    pub fn dir(&self) -> PathBuf {
        self.root.clone()
    }

    /// Per-agent subdirectory (only meaningful for [`Layout::PerAgent`]).
    pub fn agent_dir(&self, agent: &str) -> Option<PathBuf> {
        valid_agent_id(agent).then(|| self.root.join(agent))
    }

    /// Active transcript path for a flat store.
    pub fn flat_file(&self, id: &str) -> Option<PathBuf> {
        valid_id(id).then(|| self.root.join(format!("{id}.jsonl")))
    }

    /// Archived transcript path for a flat store.
    pub fn flat_archived_file(&self, id: &str) -> Option<PathBuf> {
        valid_id(id).then(|| self.root.join("archived").join(format!("{id}.jsonl")))
    }

    /// Every valid agent subdirectory in sorted order (empty for flat stores).
    pub async fn agent_dirs(&self) -> Vec<String> {
        let Ok(mut entries) = tokio::fs::read_dir(&self.root).await else {
            return Vec::new();
        };
        let mut agents = Vec::new();
        while let Ok(Some(entry)) = entries.next_entry().await {
            let name = entry.file_name().to_string_lossy().into_owned();
            if valid_agent_id(&name) && entry.file_type().await.is_ok_and(|kind| kind.is_dir()) {
                agents.push(name);
            }
        }
        agents.sort();
        agents
    }

    /// Locate an active transcript for a [`Layout::PerAgent`] store.
    pub async fn locate_agent(&self, id: &str) -> Option<(String, PathBuf)> {
        self.locate(id).await.and_then(|(agent, path)| Some((agent?, path)))
    }

    /// Locate an archived transcript for a [`Layout::PerAgent`] store.
    pub async fn locate_agent_archived(&self, id: &str) -> Option<(String, PathBuf)> {
        self.locate_archived(id).await.and_then(|(agent, path)| Some((agent?, path)))
    }

    /// Locate an active transcript for a [`Layout::Flat`] store.
    pub async fn locate_flat(&self, id: &str) -> Option<PathBuf> {
        self.locate(id).await.map(|(_, path)| path)
    }

    /// Locate an archived transcript for a [`Layout::Flat`] store.
    pub async fn locate_flat_archived(&self, id: &str) -> Option<PathBuf> {
        self.locate_archived(id).await.map(|(_, path)| path)
    }

    /// Locate an active transcript, returning `(optional_agent_id, path)`.
    pub async fn locate(&self, id: &str) -> Option<(Option<String>, PathBuf)> {
        if !valid_id(id) {
            return None;
        }
        match self.layout {
            Layout::Flat => {
                let path = self.root.join(format!("{id}.jsonl"));
                tokio::fs::metadata(&path)
                    .await
                    .ok()
                    .filter(|m| m.is_file())
                    .map(|_| (None, path))
            }
            Layout::PerAgent => {
                for agent in self.agent_dirs().await {
                    let path = self.root.join(&agent).join(format!("{id}.jsonl"));
                    if tokio::fs::metadata(&path).await.is_ok_and(|m| m.is_file()) {
                        return Some((Some(agent), path));
                    }
                }
                None
            }
        }
    }

    /// Locate an archived transcript, returning `(optional_agent_id, path)`.
    pub async fn locate_archived(&self, id: &str) -> Option<(Option<String>, PathBuf)> {
        if !valid_id(id) {
            return None;
        }
        match self.layout {
            Layout::Flat => {
                let path = self.root.join("archived").join(format!("{id}.jsonl"));
                tokio::fs::metadata(&path)
                    .await
                    .ok()
                    .filter(|m| m.is_file())
                    .map(|_| (None, path))
            }
            Layout::PerAgent => {
                for agent in self.agent_dirs().await {
                    let path = self.root.join(&agent).join("archived").join(format!("{id}.jsonl"));
                    if tokio::fs::metadata(&path).await.is_ok_and(|m| m.is_file()) {
                        return Some((Some(agent), path));
                    }
                }
                None
            }
        }
    }

    /// Three-state disk presence probe across active and archived transcripts.
    pub async fn disk_presence(&self, id: &str) -> DiskPresence {
        if !valid_id(id) {
            return DiskPresence::Missing;
        }
        match self.layout {
            Layout::Flat => {
                let candidates = [
                    self.root.join(format!("{id}.jsonl")),
                    self.root.join("archived").join(format!("{id}.jsonl")),
                ];
                probe_candidates(&candidates, id).await
            }
            Layout::PerAgent => {
                let mut entries = match tokio::fs::read_dir(&self.root).await {
                    Ok(entries) => entries,
                    Err(error) if error.kind() == std::io::ErrorKind::NotFound => return DiskPresence::Missing,
                    Err(error) => {
                        tracing::warn!(
                            path = %self.root.display(),
                            session = %id,
                            %error,
                            "failed to read ACP transcripts directory; treating transcript as present"
                        );
                        return DiskPresence::Error;
                    }
                };
                let mut had_error = false;
                loop {
                    match entries.next_entry().await {
                        Ok(Some(entry)) => {
                            let name = entry.file_name().to_string_lossy().into_owned();
                            if !valid_agent_id(&name) {
                                continue;
                            }
                            match entry.file_type().await {
                                Ok(kind) if !kind.is_dir() && !kind.is_symlink() => continue,
                                Ok(_) => {}
                                Err(error) => {
                                    tracing::warn!(
                                        path = %entry.path().display(),
                                        session = %id,
                                        %error,
                                        "failed to inspect ACP agent directory; treating transcript as present"
                                    );
                                    had_error = true;
                                    continue;
                                }
                            }
                            let candidates = [
                                self.root.join(&name).join(format!("{id}.jsonl")),
                                self.root.join(&name).join("archived").join(format!("{id}.jsonl")),
                            ];
                            match probe_candidates(&candidates, id).await {
                                DiskPresence::Present => return DiskPresence::Present,
                                DiskPresence::Error => had_error = true,
                                DiskPresence::Missing => {}
                            }
                        }
                        Ok(None) => break,
                        Err(error) => {
                            tracing::warn!(
                                path = %self.root.display(),
                                session = %id,
                                %error,
                                "failed while iterating ACP transcripts directory; treating transcript as present"
                            );
                            had_error = true;
                            break;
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
    }

    /// Delete archived transcripts whose mtime is at or before `cutoff_ms`.
    pub async fn purge_archived(&self, cutoff_ms: i64, skip: &(dyn Fn(&str) -> bool + Sync)) -> Purged {
        let mut purged = Purged::default();
        match self.layout {
            Layout::Flat => {
                purge_archived_dir(&self.root.join("archived"), cutoff_ms, skip, &mut purged).await;
            }
            Layout::PerAgent => {
                for agent in self.agent_dirs().await {
                    purge_archived_dir(&self.root.join(&agent).join("archived"), cutoff_ms, skip, &mut purged).await;
                }
            }
        }
        purged
    }

    /// List active or archived sessions in this store.
    pub async fn list_sessions(
        &self,
        paths: &Paths,
        source: Source,
        archived: bool,
        bindings: Option<&BTreeMap<String, String>>,
    ) -> Vec<SessionSummary> {
        let titles = droppen_sessions::custom_titles(paths, source).await;
        let mut out = Vec::new();
        match self.layout {
            Layout::Flat => {
                let dir = if archived { self.root.join("archived") } else { self.root.clone() };
                list_dir(paths, source, None, bindings, &dir, &titles, &mut out).await;
            }
            Layout::PerAgent => {
                for agent in self.agent_dirs().await {
                    let dir = if archived {
                        self.root.join(&agent).join("archived")
                    } else {
                        self.root.join(&agent)
                    };
                    list_dir(paths, source, Some(&agent), bindings, &dir, &titles, &mut out).await;
                }
            }
        }
        out
    }

    /// Find one active session summary by id.
    pub async fn find_session(&self, paths: &Paths, source: Source, id: &str) -> Option<SessionSummary> {
        let (agent, file_path) = self.locate(id).await?;
        let titles = droppen_sessions::custom_titles(paths, source).await;
        summary_of_file(paths, source, agent.as_deref(), None, &file_path, id, &titles).await
    }

    /// Whether the store contains at least one active transcript file.
    pub async fn has_any_active(&self) -> bool {
        let Ok(mut entries) = tokio::fs::read_dir(&self.root).await else {
            return false;
        };
        while let Ok(Some(entry)) = entries.next_entry().await {
            let name = entry.file_name().to_string_lossy().into_owned();
            if name.strip_suffix(".jsonl").is_some_and(valid_id) {
                return true;
            }
        }
        false
    }
}

/// Move `from` into `to` (creating `to`'s parent directory) and stamp `to`'s
/// mtime to `SystemTime::now()` so `purge_archived` measures age from the
/// archive instant rather than the session's last edit.
pub async fn archive_file(from: &Path, to: &Path) -> std::io::Result<()> {
    if let Some(parent) = to.parent() {
        tokio::fs::create_dir_all(parent).await?;
    }
    tokio::fs::rename(from, to).await?;
    let path = to.to_path_buf();
    let _ = tokio::task::spawn_blocking(move || {
        if let Ok(file) = std::fs::OpenOptions::new().write(true).open(&path) {
            let _ = file.set_modified(SystemTime::now());
        }
    })
    .await;
    Ok(())
}

/// Move an archived transcript back to its active path.
pub async fn unarchive_file(from: &Path, to: &Path) -> std::io::Result<()> {
    tokio::fs::rename(from, to).await
}

async fn probe_candidates(candidates: &[PathBuf; 2], id: &str) -> DiskPresence {
    let mut had_error = false;
    for candidate in candidates {
        match tokio::fs::metadata(candidate).await {
            Ok(metadata) if metadata.is_file() => return DiskPresence::Present,
            Ok(_) => {}
            Err(error)
                if error.kind() == std::io::ErrorKind::NotFound || error.kind() == std::io::ErrorKind::NotADirectory => {}
            Err(error) => {
                tracing::warn!(
                    path = %candidate.display(),
                    session = %id,
                    %error,
                    "failed to stat transcript candidate; treating transcript as present"
                );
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

async fn list_dir(
    paths: &Paths,
    source: Source,
    agent: Option<&str>,
    bindings: Option<&BTreeMap<String, String>>,
    dir: &Path,
    titles: &std::collections::HashMap<String, String>,
    out: &mut Vec<SessionSummary>,
) {
    let Ok(mut entries) = tokio::fs::read_dir(dir).await else {
        return;
    };
    while let Ok(Some(entry)) = entries.next_entry().await {
        let name = entry.file_name().to_string_lossy().into_owned();
        let Some(id) = name.strip_suffix(".jsonl").filter(|id| valid_id(id)) else {
            continue;
        };
        let account_id = bindings.and_then(|map| map.get(id).cloned());
        if let Some(summary) = summary_of_file(paths, source, agent, account_id, &dir.join(&name), id, titles).await {
            out.push(summary);
        }
    }
}

/// Reusable [`Transcripts`] implementation for an ACP-backed provider.
pub struct AcpTranscriptSource {
    /// Session source (`Source::Acp` or `Source::Agy`).
    pub source: Source,
    /// Instance subdirectory (`"acp-sessions"` or `"agy-sessions"`).
    pub subdir: &'static str,
    /// On-disk transcript layout.
    pub layout: Layout,
    /// Whether this source carries account bindings from `bindings`.
    pub use_bindings: bool,
    /// Whether sessions of this source count as "own sessions" for onboarding.
    pub count_own_sessions: bool,
    /// Error message when a session was not started by this server.
    pub external_reason: &'static str,
}

impl AcpTranscriptSource {
    /// Open this source's on-disk [`TranscriptStore`] for `paths`.
    pub fn store(&self, paths: &Paths) -> TranscriptStore {
        TranscriptStore::of(paths, self.subdir, self.layout)
    }
}

impl Transcripts for AcpTranscriptSource {
    fn source(&self) -> Source {
        self.source
    }

    fn has_own_sessions<'a>(&'a self, paths: &'a Paths) -> BoxFuture<'a, bool> {
        Box::pin(async move {
            if !self.count_own_sessions {
                return false;
            }
            self.store(paths).has_any_active().await
        })
    }

    fn list<'a>(&'a self, paths: &'a Paths, bindings: &'a BTreeMap<String, String>) -> BoxFuture<'a, Vec<SessionSummary>> {
        Box::pin(async move {
            let b = self.use_bindings.then_some(bindings);
            self.store(paths).list_sessions(paths, self.source, false, b).await
        })
    }

    fn list_archived<'a>(&'a self, paths: &'a Paths, bindings: &'a BTreeMap<String, String>) -> BoxFuture<'a, Vec<SessionSummary>> {
        Box::pin(async move {
            let b = self.use_bindings.then_some(bindings);
            self.store(paths).list_sessions(paths, self.source, true, b).await
        })
    }

    fn find<'a>(&'a self, paths: &'a Paths, id: &'a str) -> BoxFuture<'a, Option<SessionSummary>> {
        Box::pin(async move { self.store(paths).find_session(paths, self.source, id).await })
    }

    fn find_file<'a>(&'a self, paths: &'a Paths, id: &'a str) -> BoxFuture<'a, Option<PathBuf>> {
        Box::pin(async move { self.store(paths).locate(id).await.map(|(_, path)| path) })
    }

    fn find_file_including_archived<'a>(&'a self, paths: &'a Paths, id: &'a str) -> BoxFuture<'a, Option<PathBuf>> {
        Box::pin(async move {
            let store = self.store(paths);
            if let Some((_, path)) = store.locate(id).await {
                return Some(path);
            }
            store.locate_archived(id).await.map(|(_, path)| path)
        })
    }

    fn transcript_disk_presence<'a>(&'a self, paths: &'a Paths, id: &'a str) -> BoxFuture<'a, DiskPresence> {
        Box::pin(async move { self.store(paths).disk_presence(id).await })
    }

    fn is_archived<'a>(&'a self, paths: &'a Paths, id: &'a str) -> BoxFuture<'a, bool> {
        Box::pin(async move { self.store(paths).locate_archived(id).await.is_some() })
    }

    fn parse<'a>(&'a self, _paths: &'a Paths, file_path: &'a Path) -> BoxFuture<'a, std::io::Result<Vec<TranscriptItem>>> {
        Box::pin(parse_transcript(file_path))
    }

    fn resumable(&self) -> Option<&dyn Resumable> {
        Some(&AcpResumable)
    }

    fn cli_choice<'a>(&'a self, file_path: &'a Path) -> BoxFuture<'a, Option<CliChoice>> {
        Box::pin(read_cli_choice(file_path))
    }

    fn context<'a>(&'a self, file_path: &'a Path) -> BoxFuture<'a, Option<ContextUsage>> {
        Box::pin(read_acp_context(file_path))
    }

    fn spoken_texts(&self, entry: &Map<String, Value>) -> Vec<String> {
        spoken_texts(entry)
    }

    fn external_reason(&self) -> String {
        self.external_reason.to_string()
    }

    fn watch_dirs<'a>(&'a self, paths: &'a Paths) -> BoxFuture<'a, Vec<PathBuf>> {
        Box::pin(async move {
            let dir = self.store(paths).dir();
            if let Err(error) = tokio::fs::create_dir_all(&dir).await {
                tracing::warn!(path = %dir.display(), %error, "cannot create ACP transcripts directory");
            }
            vec![dir]
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_transcript(id: &str, agent: &str) -> String {
        format!(
            "{{\"type\":\"session\",\"id\":\"{id}\",\"agent\":\"{agent}\",\"agentSessionId\":\"a-1\",\"cwd\":\"/tmp\",\"timestamp\":\"2026-01-01T00:00:00Z\"}}\n\
             {{\"type\":\"user\",\"text\":\"hello world\",\"images\":[],\"files\":[],\"timestamp\":\"2026-01-01T00:00:01Z\"}}\n\
             {{\"type\":\"assistant\",\"text\":\"hi back\",\"timestamp\":\"2026-01-01T00:00:02Z\"}}\n"
        )
    }

    #[test]
    fn valid_agent_id_enforces_slug_rules() {
        assert!(valid_agent_id("my-agent-1"));
        assert!(valid_agent_id("0a"));
        assert!(!valid_agent_id(""));
        assert!(!valid_agent_id("-leading"));
        assert!(!valid_agent_id("Upper"));
        assert!(!valid_agent_id("has_under"));
        assert!(!valid_agent_id(&"a".repeat(MAX_AGENT_ID + 1)));
    }

    #[tokio::test]
    async fn flat_store_locate_archive_unarchive_and_purge() {
        let home = tempfile::tempdir().expect("tempdir");
        let paths = Paths::new(home.path().to_path_buf());
        let store = TranscriptStore::of(&paths, "agy-transcripts", Layout::Flat);
        let id = "11111111-2222-3333-4444-555555555555";
        let path = store.flat_file(id).expect("valid flat path");
        tokio::fs::create_dir_all(path.parent().unwrap()).await.unwrap();
        tokio::fs::write(&path, sample_transcript(id, "agy")).await.unwrap();

        assert_eq!(store.locate_flat(id).await, Some(path.clone()));
        assert!(store.has_any_active().await);
        assert_eq!(store.disk_presence(id).await, DiskPresence::Present);
        assert_eq!(store.disk_presence("../escape").await, DiskPresence::Missing);
        assert!(store.find_session(&paths, Source::Agy, id).await.is_some());
        assert_eq!(store.list_sessions(&paths, Source::Agy, false, None).await.len(), 1);

        // Archive moves file under archived/ and preserves disk presence.
        let archived = store.flat_archived_file(id).expect("archived path");
        archive_file(&path, &archived).await.expect("archive");
        assert!(store.locate_flat(id).await.is_none());
        assert!(!store.has_any_active().await);
        assert_eq!(store.locate_flat_archived(id).await, Some(archived.clone()));
        assert_eq!(store.disk_presence(id).await, DiskPresence::Present);
        assert_eq!(store.list_sessions(&paths, Source::Agy, true, None).await.len(), 1);

        // Purge with skip=true keeps it; skip=false deletes it when cutoff is in the future.
        let future_ms = i64::MAX / 2;
        let skipped = store.purge_archived(future_ms, &|_| true).await;
        assert_eq!(skipped.sessions, 0);
        assert!(store.locate_flat_archived(id).await.is_some());

        // Unarchive restores active path.
        unarchive_file(&archived, &path).await.expect("unarchive");
        assert!(store.locate_flat(id).await.is_some());
        assert!(store.locate_flat_archived(id).await.is_none());

        archive_file(&path, &archived).await.expect("re-archive");
        let purged = store.purge_archived(future_ms, &|_| false).await;
        assert_eq!(purged.sessions, 1);
        assert_eq!(store.disk_presence(id).await, DiskPresence::Missing);
    }

    #[tokio::test]
    async fn per_agent_store_discovers_and_archives_across_agents() {
        let home = tempfile::tempdir().expect("tempdir");
        let paths = Paths::new(home.path().to_path_buf());
        let store = TranscriptStore::of(&paths, "acp-transcripts", Layout::PerAgent);
        let id = "aaaaaaaa-bbbb-cccc-dddd-eeeeeeeeeeee";
        let agent_dir = store.agent_dir("alpha").expect("valid agent");
        tokio::fs::create_dir_all(&agent_dir).await.unwrap();
        let file = agent_dir.join(format!("{id}.jsonl"));
        tokio::fs::write(&file, sample_transcript(id, "alpha")).await.unwrap();

        assert_eq!(store.agent_dirs().await, vec!["alpha"]);
        assert_eq!(store.locate_agent(id).await, Some(("alpha".to_string(), file.clone())));
        assert_eq!(store.disk_presence(id).await, DiskPresence::Present);

        let archived = agent_dir.join("archived").join(format!("{id}.jsonl"));
        archive_file(&file, &archived).await.expect("archive");
        assert!(store.locate_agent(id).await.is_none());
        assert_eq!(store.locate_agent_archived(id).await.map(|(a, _)| a), Some("alpha".to_string()));
    }
}
