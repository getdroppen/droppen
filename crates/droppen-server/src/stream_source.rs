//! What the link's streams copy, read from this server's sessions: the agent's
//! [`StreamSource`] over the session list, the transcript parser and its
//! cache. The account bindings, the drivers and the drafts are the drive's,
//! which `app` hands in ([`LiveSessions`]). It is the entry's, so neither
//! cloud nor the agent names the sessions crate for it.

use std::collections::BTreeMap;
use std::path::Path;
use std::sync::Arc;

use futures_util::future::BoxFuture;
use serde_json::Value;

use droppen_agent::streams::source::{CompactionTranscript, DraftFeed, Fingerprints, Items, ListedSession, SessionRow, StreamSource, Transcript};
use droppen_instance::paths::Paths;
use droppen_sessions::loader::{self, encode_fp, RESUME_OVERLAP};
use droppen_sessions::{DriverStates, ScopeFilter, SessionScope, SessionSummary, Source, TranscriptSources};

/// What the session list and the drafts need of the drive.
pub trait LiveSessions: Send + Sync {
    /// Which account each session is bound to, by session key.
    fn bindings(&self) -> BoxFuture<'_, BTreeMap<String, String>>;
    /// What the drivers know about the sessions they run, read now.
    fn driver_states(&self) -> DriverStates;
    /// The draft of session `id` of `source` as it changes, when that session
    /// publishes one.
    fn drafts(&self, source: Source, id: &str) -> Option<Box<dyn DraftFeed>>;
}

/// The streams' [`StreamSource`]: this server's sessions, as its own session
/// list and feeds read them.
pub struct SessionStreams {
    paths: Arc<Paths>,
    transcripts: TranscriptSources,
    live: Arc<dyn LiveSessions>,
}

impl SessionStreams {
    /// The sessions under `paths`, read through `transcripts`, with the
    /// bindings, drivers and drafts of `live`.
    pub fn new(paths: Arc<Paths>, transcripts: TranscriptSources, live: Arc<dyn LiveSessions>) -> Self {
        Self { paths, transcripts, live }
    }
}

/// `source` as a [`Source`], the way a stream row's name is read back.
fn parse_source(source: &str) -> Option<Source> {
    serde_json::from_value(Value::String(source.to_string())).ok()
}

impl StreamSource for SessionStreams {
    fn sessions(&self, external: bool) -> BoxFuture<'_, Vec<Box<dyn ListedSession>>> {
        Box::pin(async move {
            let bindings = self.live.bindings().await;
            let drivers = self.live.driver_states();
            let filter = if external { ScopeFilter::All } else { ScopeFilter::Owned };
            self.transcripts
                .list_and_filter(&self.paths, &bindings, &drivers, None, None, filter)
                .await
                .into_iter()
                .map(|summary| {
                    Box::new(Listed {
                        summary,
                        paths: self.paths.clone(),
                        transcripts: self.transcripts.clone(),
                    }) as Box<dyn ListedSession>
                })
                .collect()
        })
    }

    fn knows(&self, source: &str) -> bool {
        parse_source(source).is_some()
    }

    fn drafts(&self, source: &str, id: &str) -> Option<Box<dyn DraftFeed>> {
        self.live.drafts(parse_source(source)?, id)
    }

    fn transcript_for_compaction<'a>(&'a self, source: &'a str, id: &'a str) -> BoxFuture<'a, CompactionTranscript> {
        Box::pin(async move {
            let Some(source) = parse_source(source) else {
                return CompactionTranscript::Missing;
            };
            if let Some(path) = self.transcripts.find_file(&self.paths, source, id).await {
                let Some(sig) = droppen_sessions::file_signature(&path).await else {
                    return CompactionTranscript::Unreadable;
                };
                let (transcript, current) = self.transcripts.load_checked(&self.paths, source, &path, &sig).await;
                return if current {
                    CompactionTranscript::Ready {
                        transcript: Arc::new(LoadedTranscript(transcript)),
                        sig,
                        archived: false,
                    }
                } else {
                    CompactionTranscript::Unreadable
                };
            }
            let Some(path) = self.transcripts.find_file_including_archived(&self.paths, source, id).await else {
                return CompactionTranscript::Missing;
            };
            let Some(sig) = droppen_sessions::file_signature(&path).await else {
                return CompactionTranscript::Unreadable;
            };
            match self.transcripts.read_uncached(&self.paths, source, &path).await {
                Some(transcript) => CompactionTranscript::Ready {
                    transcript: Arc::new(LoadedTranscript(Arc::new(transcript))),
                    sig,
                    archived: true,
                },
                None => CompactionTranscript::Unreadable,
            }
        })
    }
}

/// A row of the session list, with where its transcript is parsed from.
struct Listed {
    summary: SessionSummary,
    paths: Arc<Paths>,
    transcripts: TranscriptSources,
}

impl SessionRow for Listed {
    fn source(&self) -> &str {
        self.summary.source.as_str()
    }
    fn id(&self) -> &str {
        &self.summary.id
    }
    fn updated_at(&self) -> &str {
        &self.summary.updated_at
    }
    fn owned(&self) -> bool {
        self.summary.scope == SessionScope::Owned
    }
    fn json(&self) -> Option<String> {
        serde_json::to_string(&self.summary).ok()
    }
}

impl ListedSession for Listed {
    fn signature(&self) -> BoxFuture<'_, Option<String>> {
        Box::pin(droppen_sessions::file_signature(Path::new(&self.summary.file_path)))
    }

    fn transcript<'a>(&'a self, sig: &'a str) -> BoxFuture<'a, Option<Arc<dyn Transcript>>> {
        Box::pin(async move {
            let (transcript, current) = self
                .transcripts
                .load_checked(&self.paths, self.summary.source, Path::new(&self.summary.file_path), sig)
                .await;
            current.then(|| Arc::new(LoadedTranscript(transcript)) as Arc<dyn Transcript>)
        })
    }

    fn read_transcript(&self) -> BoxFuture<'_, Option<Arc<dyn Transcript>>> {
        Box::pin(async move {
            self.transcripts
                .read_uncached(&self.paths, self.summary.source, Path::new(&self.summary.file_path))
                .await
                .map(|transcript| Arc::new(LoadedTranscript(Arc::new(transcript))) as Arc<dyn Transcript>)
        })
    }
}

/// One parse of a session's transcript as the agent's streams read it: the
/// loader's parse, whose items and chain the agent's [`Transcript`],
/// [`Items`] and [`Fingerprints`] answer from. The agent cannot name the
/// loader, nor the loader the agent, so the entry holds the one in the other.
struct LoadedTranscript(Arc<loader::Transcript>);

impl Transcript for LoadedTranscript {
    fn items(&self) -> &dyn Items {
        self
    }
    fn chain(&self) -> &dyn Fingerprints {
        self
    }
    fn prefix(&self, end: usize) -> Arc<dyn Transcript> {
        Arc::new(LoadedTranscript(Arc::new(loader::Transcript::prefix(&self.0, end))))
    }
}

/// A transcript's items.
impl Items for LoadedTranscript {
    fn len(&self) -> usize {
        self.0.items.len()
    }
    fn json(&self, i: usize) -> Value {
        serde_json::to_value(&self.0.items[i]).unwrap_or(Value::Null)
    }
    fn size(&self, i: usize) -> usize {
        serde_json::to_vec(&self.0.items[i]).map_or(0, |b| b.len())
    }
    fn timestamp(&self, i: usize) -> Option<&str> {
        self.0.items[i].timestamp.0.as_deref()
    }
}

/// A transcript's chain, as [`loader::Transcript::chain`] keeps it.
impl Fingerprints for LoadedTranscript {
    fn len(&self) -> usize {
        self.0.chain().len()
    }
    fn at(&self, at: usize) -> Option<String> {
        self.0.chain().get(at).map(encode_fp)
    }
    fn resume(&self, end: usize) -> Option<String> {
        self.0.chain().get(end.saturating_sub(RESUME_OVERLAP)).map(encode_fp)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use droppen_sessions::util::TranscriptItem;
    use droppen_agent::streams::test_transcripts::{TestItems, TestTranscript};

    /// The agent's streams tests read transcripts made the way the loader
    /// makes them (`droppen_agent::streams::test_transcripts`). This holds a
    /// loader's transcript, read through [`LoadedTranscript`] as the streams
    /// read it, against that stand-in for the same items: the same items,
    /// chain, fingerprints and resume markers, of the whole and of a prefix,
    /// with a mentioned file's chip on one item. A change to how the loader
    /// chains or spells a fingerprint fails here until the stand-in follows it.
    #[tokio::test]
    async fn a_loaded_transcript_reads_as_the_streams_stand_in_does() {
        let path = Path::new("/tmp/t.jsonl");
        let mut items: Vec<TranscriptItem> = (0..6)
            .map(|i| {
                serde_json::from_value(serde_json::json!({
                    "role": if i % 2 == 0 { "user" } else { "assistant" }, "kind": "text", "text": format!("{i}:{}", "x".repeat(i * 7)),
                    "detail": null, "toolName": null, "meta": null, "isError": false, "question": null,
                    "timestamp": if i == 2 { Value::Null } else { Value::String(format!("2026-10-1{i}T08:00:00.000Z")) },
                    "truncated": false,
                }))
                .unwrap()
            })
            .collect();
        let home = tempfile::tempdir().unwrap();
        std::fs::write(home.path().join("notes.md"), "hi").unwrap();
        items[1].text = "wrote `~/notes.md`".into();
        droppen_sessions::mentions::annotate_mentioned_files(home.path(), &mut items, None, droppen_sessions::mentions::no_citations).await;
        assert!(items[1].is_annotated(), "the chip is there to be left out");
        let loaded = LoadedTranscript(Arc::new(loader::Transcript::parsed(path, items.clone())));
        let json = |item: &TranscriptItem| serde_json::to_value(item).unwrap();
        let transcribed = items
            .iter()
            .enumerate()
            .filter(|(_, item)| item.is_annotated())
            .map(|(i, item)| (i, json(item.as_transcribed())))
            .collect();
        let stand_in = TestTranscript::new(path, TestItems(items.iter().map(json).collect(), transcribed));
        let same = |real: &dyn Transcript, test: &dyn Transcript| {
            assert_eq!(real.len(), test.len());
            for i in 0..real.len() {
                assert_eq!(real.items().json(i), test.items().json(i), "item {i}");
                assert_eq!(real.items().size(i), test.items().size(i), "item {i}");
                assert_eq!(real.items().timestamp(i), test.items().timestamp(i), "item {i}");
            }
            assert_eq!(real.chain().len(), real.len() + 1);
            assert_eq!(real.chain().len(), test.chain().len());
            for at in 0..real.chain().len() + 2 {
                assert_eq!(real.chain().at(at), test.chain().at(at), "entry {at}");
                assert_eq!(real.chain().resume(at), test.chain().resume(at), "resume at {at}");
            }
        };
        same(&loaded, &stand_in);
        same(&*loaded.prefix(3), &*stand_in.prefix(3));
    }

    /// A transcript that cannot be read is no transcript to the streams, not
    /// the last good parse the cache answers it with: a copy brought up to
    /// that would take it for the version on disk, and not read the file
    /// again until it changed once more. The next round that reads it gets
    /// that version, though the file has not changed since.
    #[cfg(unix)]
    #[tokio::test]
    async fn a_transcript_that_cannot_be_read_is_none_and_read_again_next_time() {
        use std::os::unix::fs::PermissionsExt;

        let dir = tempfile::tempdir().expect("tempdir");
        let file = dir.path().join("session.jsonl");
        let line = |text: &str| serde_json::json!({"type": "assistant", "message": {"content": [{"type": "text", "text": text}]}}).to_string() + "\n";
        std::fs::write(&file, line("one")).expect("seed");
        let summary: SessionSummary = serde_json::from_value(serde_json::json!({
            "pinned": false, "id": "s", "source": "claude", "scope": "owned", "server": "s", "title": "t",
            "cwd": null, "repoKey": null, "gitBranch": null, "updatedAt": "", "createdAt": "",
            "sizeBytes": 1, "filePath": file.to_string_lossy(), "status": "idle", "activity": "idle", "resident": null,
            "claudeRoot": null, "accountId": null, "attentionAt": null, "unread": false, "unreadCount": 0,
        }))
        .unwrap_or_else(|error| panic!("a session row: {error}"));
        let listed = Listed {
            summary,
            paths: Arc::new(Paths::new(dir.path().to_path_buf())),
            transcripts: crate::app::transcript_sources(),
        };
        let older = listed.signature().await.expect("sig");
        assert_eq!(listed.transcript(&older).await.map(|transcript| transcript.len()), Some(1));

        std::fs::OpenOptions::new()
            .append(true)
            .open(&file)
            .and_then(|mut handle| std::io::Write::write_all(&mut handle, line("two").as_bytes()))
            .expect("append");
        let newer = listed.signature().await.expect("sig");
        std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o000)).expect("unreadable");
        assert!(listed.transcript(&newer).await.is_none(), "not the last good parse");
        std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o644)).expect("readable again");
        assert_eq!(listed.signature().await.as_ref(), Some(&newer), "the file has not changed since");
        assert_eq!(listed.transcript(&newer).await.map(|transcript| transcript.len()), Some(2));
    }

    struct EmptyLive;

    impl LiveSessions for EmptyLive {
        fn bindings(&self) -> BoxFuture<'_, BTreeMap<String, String>> {
            Box::pin(std::future::ready(BTreeMap::new()))
        }
        fn driver_states(&self) -> DriverStates {
            DriverStates::default()
        }
        fn drafts(&self, _source: Source, _id: &str) -> Option<Box<dyn DraftFeed>> {
            None
        }
    }

    /// Archived Claude, ACP, and Codex transcripts are omitted from active
    /// `sessions()` listing, remain directly readable through
    /// `transcript_for_compaction`, do not pollute the live parse cache, and
    /// are never restored into the active list.
    #[tokio::test]
    async fn archived_sessions_compact_across_all_providers_without_listing_or_caching() {
        let dir = tempfile::tempdir().expect("tempdir");
        let paths = Arc::new(Paths::new(dir.path().to_path_buf()));
        let transcripts = crate::app::transcript_sources();
        let streams = SessionStreams::new(paths.clone(), transcripts.clone(), Arc::new(EmptyLive));

        // 1. Claude: active + archived transcripts in the managed root.
        let claude_proj = droppen_provider_claude_code::claude_roots::ClaudeRoots::of(&paths)
            .projects_dir(droppen_instance::paths::ClaudeRoot::Managed)
            .join("proj");
        std::fs::create_dir_all(&claude_proj).expect("claude proj");
        let claude_line = |text: &str| {
            serde_json::json!({"type": "assistant", "message": {"content": [{"type": "text", "text": text}]}}).to_string() + "\n"
        };
        let claude_active_id = "claude-active-1";
        let claude_active_file = claude_proj.join(format!("{claude_active_id}.jsonl"));
        std::fs::write(&claude_active_file, claude_line("active claude")).expect("claude active");
        let claude_archived_id = "claude-archived-1";
        let claude_archived_file = claude_proj.join(format!("{claude_archived_id}.jsonl"));
        std::fs::write(&claude_archived_file, claude_line("archived claude")).expect("claude archived");
        droppen_provider_claude_code::sessions::claude::archive::archive_claude_session(&paths, claude_archived_id)
            .await
            .expect("archive claude");

        // 2. ACP: archived transcript moved under `acp-sessions/<agent>/archived/`.
        let acp_archived_id = "acp-archived-1";
        let acp_archived_dir = droppen_provider_acp::sessions::AcpTranscripts::of(&paths)
            .dir()
            .join("agent-a")
            .join("archived");
        std::fs::create_dir_all(&acp_archived_dir).expect("acp archived dir");
        let acp_archived_file = acp_archived_dir.join(format!("{acp_archived_id}.jsonl"));
        let acp_content = [
            serde_json::json!({"type": "session", "id": acp_archived_id, "agent": "agent-a", "agentSessionId": "a1", "cwd": "/tmp", "timestamp": "2026-12-01T00:00:00.000Z"}).to_string(),
            serde_json::json!({"type": "assistant", "text": "archived acp", "timestamp": "2026-12-01T00:00:01.000Z"}).to_string(),
        ]
        .join("\n")
            + "\n";
        std::fs::write(&acp_archived_file, acp_content).expect("acp archived");

        // 3. Codex: archived rollout in `~/.codex/archived_sessions/` + state DB (`archived = 1`).
        let codex_archived_id = "019a0000-0000-7000-8000-000000000001";
        let codex_archived_dir = paths.codex_dir().join("archived_sessions");
        std::fs::create_dir_all(&codex_archived_dir).expect("codex archived dir");
        let codex_archived_file = codex_archived_dir.join(format!("rollout-2026-12-01T00-00-00-{codex_archived_id}.jsonl"));
        let codex_content = [
            serde_json::json!({"timestamp": "2026-12-01T00:00:00.000Z", "type": "session_meta", "payload": {"id": codex_archived_id, "cwd": "/tmp"}}).to_string(),
            serde_json::json!({"timestamp": "2026-12-01T00:00:01.000Z", "type": "response_item", "payload": {"type": "message", "role": "assistant", "content": [{"type": "output_text", "text": "archived codex"}]}}).to_string(),
        ]
        .join("\n")
            + "\n";
        std::fs::write(&codex_archived_file, codex_content).expect("codex archived");
        {
            let db_path = paths.codex_dir().join("state_5.sqlite");
            let conn = rusqlite::Connection::open(&db_path).expect("codex state db");
            conn.execute_batch(
                "CREATE TABLE threads (id TEXT PRIMARY KEY, title TEXT, first_user_message TEXT, cwd TEXT, git_branch TEXT, updated_at INTEGER, updated_at_ms INTEGER, rollout_path TEXT, created_at INTEGER, archived INTEGER, source TEXT);",
            )
            .expect("schema");
            conn.execute(
                "INSERT INTO threads (id, title, cwd, updated_at, updated_at_ms, rollout_path, created_at, archived, source) VALUES (?1, 't', '/tmp', 1700000000, 1700000000000, ?2, 1700000000, 1, 'cli')",
                rusqlite::params![codex_archived_id, codex_archived_file.to_string_lossy().as_ref()],
            )
            .expect("insert");
        }

        // 4. Codex fallback (no state DB row) + compressed `.jsonl.zst` archived rollout.
        let codex_zst_id = "019a0000-0000-7000-8000-000000000002";
        let codex_zst_plain = codex_archived_dir.join(format!("rollout-2026-12-01T00-00-02-{codex_zst_id}.jsonl"));
        let codex_zst_file = droppen_sessions::compressed::compressed_path(&codex_zst_plain);
        let codex_zst_content = [
            serde_json::json!({"timestamp": "2026-12-01T00:00:02.000Z", "type": "session_meta", "payload": {"id": codex_zst_id, "cwd": "/tmp"}}).to_string(),
            serde_json::json!({"timestamp": "2026-12-01T00:00:03.000Z", "type": "response_item", "payload": {"type": "message", "role": "assistant", "content": [{"type": "output_text", "text": "archived compressed codex"}]}}).to_string(),
        ]
        .join("\n")
            + "\n";
        std::fs::write(&codex_zst_file, droppen_sessions::compressed::compress(codex_zst_content.as_bytes())).expect("codex zst");

        let listed_keys = |list: &[Box<dyn ListedSession>]| -> Vec<String> { list.iter().map(|s| s.row_key()).collect() };

        // None of the archived sessions appears in active listing.
        let before_keys = listed_keys(&streams.sessions(true).await);
        assert!(before_keys.contains(&format!("claude/{claude_active_id}")));
        assert!(!before_keys.contains(&format!("claude/{claude_archived_id}")));
        assert!(!before_keys.contains(&format!("acp/{acp_archived_id}")));
        assert!(!before_keys.contains(&format!("codex/{codex_archived_id}")));
        assert!(!before_keys.contains(&format!("codex/{codex_zst_id}")));

        // Active Claude session resolves with `archived = false` and uses the live parse cache.
        match streams.transcript_for_compaction("claude", claude_active_id).await {
            CompactionTranscript::Ready { transcript, archived, .. } => {
                assert!(!archived);
                assert_eq!(transcript.len(), 1);
            }
            _ => panic!("expected active claude transcript"),
        }
        assert!(transcripts.newest_cached(&claude_active_file).is_some(), "active session uses live parse cache");

        // All archived sessions (including compressed Codex without a state DB row)
        // resolve with `archived = true` and leave the live parse cache untouched.
        for (source, id, path) in [
            ("claude", claude_archived_id, &claude_archived_file),
            ("acp", acp_archived_id, &acp_archived_file),
            ("codex", codex_archived_id, &codex_archived_file),
            ("codex", codex_zst_id, &codex_zst_plain),
        ] {
            match streams.transcript_for_compaction(source, id).await {
                CompactionTranscript::Ready { transcript, sig, archived } => {
                    assert!(archived, "{source}/{id} must be flagged archived");
                    assert!(!sig.is_empty(), "{source}/{id} must report a file signature");
                    assert_eq!(transcript.len(), 1, "{source}/{id} must parse its archived item");
                }
                CompactionTranscript::Missing => panic!("{source}/{id} unexpectedly missing"),
                CompactionTranscript::Unreadable => panic!("{source}/{id} unexpectedly unreadable"),
            }
            assert!(
                transcripts.newest_cached(path).is_none(),
                "archived {source}/{id} must not pollute live parse cache"
            );
        }

        // Missing sessions across all providers return `Missing`.
        for source in ["claude", "acp", "codex"] {
            assert!(matches!(
                streams.transcript_for_compaction(source, "does-not-exist-uuid").await,
                CompactionTranscript::Missing
            ));
        }

        // Active listing is completely unchanged (archived sessions stay hidden and un-restored).
        let after_keys = listed_keys(&streams.sessions(true).await);
        assert_eq!(after_keys, before_keys, "archived sessions must never reappear in active listing");
    }

    /// An archived Codex thread whose claim belongs to a sibling instance must
    /// stay hidden (`CompactionTranscript::Missing`) for compaction lookup, even
    /// when both `state_5.sqlite` and `archived_sessions/` hold the rollout.
    #[tokio::test]
    async fn codex_archived_thread_claimed_by_sibling_is_missing_for_compaction() {
        let dir = tempfile::tempdir().expect("tempdir");
        let paths = Arc::new(Paths::new(dir.path().to_path_buf()));
        assert_ne!(paths.instance(), "sibling");
        let transcripts = crate::app::transcript_sources();
        let streams = SessionStreams::new(paths.clone(), transcripts, Arc::new(EmptyLive));

        let id = "019a0000-0000-7000-8000-000000000099";
        let archived_dir = paths.codex_dir().join("archived_sessions");
        std::fs::create_dir_all(&archived_dir).expect("archived dir");
        let rollout_file = archived_dir.join(format!("rollout-2026-12-01T00-00-00-{id}.jsonl"));
        let content = [
            serde_json::json!({"timestamp": "2026-12-01T00:00:00.000Z", "type": "session_meta", "payload": {"id": id, "cwd": "/tmp"}}).to_string(),
            serde_json::json!({"timestamp": "2026-12-01T00:00:01.000Z", "type": "response_item", "payload": {"type": "message", "role": "assistant", "content": [{"type": "output_text", "text": "sibling archived codex"}]}}).to_string(),
        ]
        .join("\n")
            + "\n";
        std::fs::write(&rollout_file, content).expect("rollout");

        let db_path = paths.codex_dir().join("state_5.sqlite");
        let conn = rusqlite::Connection::open(&db_path).expect("state db");
        conn.execute_batch(
            "CREATE TABLE threads (id TEXT PRIMARY KEY, title TEXT, first_user_message TEXT, cwd TEXT, git_branch TEXT, updated_at INTEGER, updated_at_ms INTEGER, rollout_path TEXT, created_at INTEGER, archived INTEGER, source TEXT);",
        )
        .expect("schema");
        conn.execute(
            "INSERT INTO threads (id, title, cwd, updated_at, updated_at_ms, rollout_path, created_at, archived, source) VALUES (?1, 't', '/tmp', 1700000000, 1700000000000, ?2, 1700000000, 1, 'cli')",
            rusqlite::params![id, rollout_file.to_string_lossy().as_ref()],
        )
        .expect("insert");
        drop(conn);

        // Claim the thread for a sibling instance.
        let claims_dir = paths.codex_claims_dir();
        std::fs::create_dir_all(&claims_dir).expect("claims dir");
        let claim_file = claims_dir.join(id);
        std::fs::write(&claim_file, "sibling").expect("write sibling claim");

        assert!(
            matches!(
                streams.transcript_for_compaction("codex", id).await,
                CompactionTranscript::Missing
            ),
            "archived codex thread claimed by a sibling instance must return Missing"
        );

        // Removing the sibling claim makes the exact same archived rollout readable,
        // proving the claim itself was what hid it.
        std::fs::remove_file(&claim_file).expect("remove claim");
        match streams.transcript_for_compaction("codex", id).await {
            CompactionTranscript::Ready { transcript, archived, .. } => {
                assert!(archived);
                assert_eq!(transcript.len(), 1);
            }
            _ => panic!("expected archived codex transcript once sibling claim is gone"),
        }
    }
}
