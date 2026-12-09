//! Sessions driven over ACP: the transcript this server keeps for them, and
//! their discovery.
//!
//! An agent driven over the Agent Client Protocol ([`crate`])
//! streams a turn as `session/update` notifications and keeps nothing a client
//! can read back later except by `session/load`, which means starting the
//! agent. Its own history is its format, not this server's
//! contract. So the session view reads a transcript *this server* writes, one
//! per session, under [`AcpTranscripts::dir`]`/<agent id>/<session id>.jsonl`:
//! every update the driver hears is translated by [`Translator`] into the
//! small, stable record set below and appended. The feed watches that file the
//! way it watches a claude or codex transcript, which is what makes streamed
//! output show up as it arrives.
//!
//! The session id is this server's own, a UUID minted when the session is
//! created, not the agent's: an agent chooses its ids, and two agents are free
//! to choose the same one, while every route, feed and store here keys a
//! session by `(source, id)`. The agent's id is kept in the header and is what
//! the driver speaks to the agent with. The directory says which agent the
//! session runs on, and is the only agent it is ever reopened with.
//!
//! The records, one JSON object per line, each with a `timestamp`:
//!
//! * `session` — the first line: `id` (this server's), `agent` (the agent's id,
//!   [`crate::agents`]), `agentSessionId` (the id the agent gave it) and
//!   `cwd`.
//! * `user` — a message this server sent: `text`, and `images` / `files` paths.
//! * `delta` — a streamed piece of the agent's answer (`kind` `text`) or of its
//!   reasoning (`kind` `thinking`).
//! * `assistant` / `thinking` — the whole of a run of deltas, written as soon
//!   as the run ends. It supersedes the deltas before it, so a finished
//!   transcript reads as messages and only a turn still streaming reads as
//!   deltas. It is also the one line [`droppen_sessions::attention`] counts as the agent
//!   speaking, once per message rather than once per token.
//! * `tool_call` — `id`, `title`, `kind` and `input`; one that also carries
//!   `refine` fills in the call of its `id` rather than announcing a new one,
//!   which is how an agent's later title and input for a call are written;
//!   `tool_result` — `id`, `status` and `output`.
//! * `compact` — the agent handed its context off to a fresh one.
//! * `usage` — the context window reading: `used` of `size` tokens.
//! * `config` — the `model` and `effort` the session runs on from here, written
//!   when they change.
//! * `turn_end` — `stopReason`, as ACP spells it; `error` — `message`.
//! * `turbo` — the session's agent process went into Turbo (`on`: it runs
//!   with the agent's skip-all-permissions `flag`, and the agent is set to
//!   `mode`) or out of it ([`crate::turbo`]).
//!
//! Every session in an agent's directory was started by this server instance,
//! so every one is owned: there is no external ACP session to browse yet.
//! Listing an agent's own sessions (`session/list`) is left for when it can be
//! asked without starting a process per listing. A session whose agent was
//! removed stays listed under the id it recorded ([`crate::agents`] says what
//! that means for sending to it).

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use futures_util::future::BoxFuture;
use serde_json::{Map, Value};

pub use droppen_acp::transcript::{
    has_conversation, parse_lines, parse_transcript, read_acp_context, read_cli_choice, read_header, spoken_texts, summary_of_file,
    valid_id, Header, Record, Translator,
};
#[cfg(test)]
use droppen_acp::transcript::cli_choice_through;
#[cfg(test)]
use droppen_base::time::iso8601;
use droppen_base::time::mtime_ms;
use droppen_instance::paths::Paths;
use droppen_sessions::util::TranscriptItem;
#[cfg(test)]
use droppen_sessions::util::{ItemKind, Role, TurboChange};
#[cfg(test)]
use droppen_sessions::SessionScope;
use droppen_sessions::{Purged, SessionStatus, SessionSummary, Source};
#[cfg(test)]
use crate::protocol::SessionUpdate;

/// The transcripts this instance keeps for ACP sessions:
/// `<instance dir>/acp-sessions/`, one directory per agent.
///
/// Its own type rather than a method of [`Paths`], so that where they live is
/// this module's to say.
#[derive(Debug, Clone)]
pub struct AcpTranscripts(PathBuf);

impl AcpTranscripts {
    /// The ACP transcripts of the instance `paths` names.
    pub fn of(paths: &Paths) -> Self {
        Self(paths.instance_dir().join("acp-sessions"))
    }

    /// The directory, one subdirectory per agent.
    pub fn dir(&self) -> PathBuf {
        self.0.clone()
    }
}


/// The longest agent id.
pub const MAX_AGENT_ID: usize = 64;

/// Whether `id` can name an agent: ASCII lowercase letters, digits and `-`,
/// starting with a letter or digit. It is a directory name and a key, so
/// nothing else is let near either.
pub fn valid_agent_id(id: &str) -> bool {
    id.len() <= MAX_AGENT_ID
        && id.bytes().next().is_some_and(|first| first.is_ascii_lowercase() || first.is_ascii_digit())
        && id.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
}

impl AcpTranscripts {
    /// The directory one agent's transcripts are kept in, or `None` for an id
    /// that cannot name one ([`valid_agent_id`]).
    pub fn agent_dir(&self, agent: &str) -> Option<PathBuf> {
        valid_agent_id(agent).then(|| self.dir().join(agent))
    }

    /// Where the transcript of session `id` is, and which agent's directory it
    /// is in; `None` when there is no such session.
    pub async fn locate(&self, id: &str) -> Option<(String, PathBuf)> {
        if !valid_id(id) {
            return None;
        }
        for agent in self.agent_dirs().await {
            let file = self.dir().join(&agent).join(format!("{id}.jsonl"));
            if tokio::fs::metadata(&file).await.is_ok_and(|metadata| metadata.is_file()) {
                return Some((agent, file));
            }
        }
        None
    }

    /// Where an archived transcript of session `id` lives, and which agent's
    /// directory it belongs to; `None` when no archived transcript exists.
    pub async fn locate_archived(&self, id: &str) -> Option<(String, PathBuf)> {
        if !valid_id(id) {
            return None;
        }
        for agent in self.agent_dirs().await {
            let file = self.dir().join(&agent).join("archived").join(format!("{id}.jsonl"));
            if tokio::fs::metadata(&file).await.is_ok_and(|metadata| metadata.is_file()) {
                return Some((agent, file));
            }
        }
        None
    }

    /// Three-state disk presence probe across active and archived ACP
    /// transcripts for session `id`.
    ///
    /// Distinguishes confirmed absence ([`droppen_sessions::DiskPresence::Missing`])
    /// from filesystem errors ([`droppen_sessions::DiskPresence::Error`]) so
    /// boot-time orphan pruning never drops metadata on a read error.
    pub async fn disk_presence(&self, id: &str) -> droppen_sessions::DiskPresence {
        if !valid_id(id) {
            return droppen_sessions::DiskPresence::Missing;
        }
        let root = self.dir();
        let mut entries = match tokio::fs::read_dir(&root).await {
            Ok(entries) => entries,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                return droppen_sessions::DiskPresence::Missing;
            }
            Err(error) => {
                tracing::warn!(
                    path = %root.display(),
                    session = %id,
                    %error,
                    "failed to read ACP transcripts directory; treating transcript as present"
                );
                return droppen_sessions::DiskPresence::Error;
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
                    let active = root.join(&name).join(format!("{id}.jsonl"));
                    let archived = root.join(&name).join("archived").join(format!("{id}.jsonl"));
                    for candidate in [active, archived] {
                        match tokio::fs::metadata(&candidate).await {
                            Ok(metadata) if metadata.is_file() => return droppen_sessions::DiskPresence::Present,
                            Ok(_) => {}
                            Err(error)
                                if error.kind() == std::io::ErrorKind::NotFound
                                    || error.kind() == std::io::ErrorKind::NotADirectory => {}
                            Err(error) => {
                                tracing::warn!(
                                    path = %candidate.display(),
                                    session = %id,
                                    %error,
                                    "failed to stat ACP transcript candidate; treating transcript as present"
                                );
                                had_error = true;
                            }
                        }
                    }
                }
                Ok(None) => break,
                Err(error) => {
                    tracing::warn!(
                        path = %root.display(),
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
            droppen_sessions::DiskPresence::Error
        } else {
            droppen_sessions::DiskPresence::Missing
        }
    }

    /// Every agent directory there is, by agent id, in id order.
    async fn agent_dirs(&self) -> Vec<String> {
        let Ok(mut entries) = tokio::fs::read_dir(self.dir()).await else {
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
}

/// Delete archived ACP transcripts whose file mtime is at or before
/// `cutoff_ms`.
///
/// The archive move stamps the file with the archive instant, so mtime is the
/// age there is. `skip` is asked for each id that would otherwise go, so a
/// session some server is still driving keeps its transcript.
pub async fn purge_archived(paths: &Paths, cutoff_ms: i64, skip: &(dyn Fn(&str) -> bool + Sync)) -> Purged {
    let mut purged = Purged::default();
    let transcripts = AcpTranscripts::of(paths);
    for agent in transcripts.agent_dirs().await {
        let Ok(mut entries) = tokio::fs::read_dir(transcripts.dir().join(&agent).join("archived")).await else {
            continue;
        };
        while let Ok(Some(entry)) = entries.next_entry().await {
            let path = entry.path();
            if path.extension().and_then(|extension| extension.to_str()) != Some("jsonl") {
                continue;
            }
            let Some(id) = path.file_stem().and_then(|stem| stem.to_str()).map(str::to_owned) else {
                continue;
            };
            let Ok(metadata) = entry.metadata().await else { continue };
            if !metadata.is_file() || mtime_ms(&metadata) as i64 > cutoff_ms || skip(&id) {
                continue;
            }
            match tokio::fs::remove_file(&path).await {
                Ok(()) => {}
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
                Err(error) => {
                    tracing::warn!(session = %id, %error, "cannot delete an archived ACP transcript");
                    continue;
                }
            }
            purged.add(&id, metadata.len());
        }
    }
    purged
}


/// Every archived ACP session still on disk across all agent directories.
pub async fn list_archived_sessions(paths: &Paths) -> Vec<SessionSummary> {
    let titles = droppen_sessions::custom_titles(paths, Source::Acp).await;
    let transcripts = AcpTranscripts::of(paths);
    let mut out = Vec::new();
    for agent in transcripts.agent_dirs().await {
        let dir = transcripts.dir().join(&agent).join("archived");
        let Ok(mut entries) = tokio::fs::read_dir(&dir).await else { continue };
        while let Ok(Some(entry)) = entries.next_entry().await {
            let name = entry.file_name().to_string_lossy().into_owned();
            let Some(id) = name.strip_suffix(".jsonl").filter(|id| valid_id(id)) else { continue };
            if let Some(summary) = summary_of_file(paths, Source::Acp, Some(&agent), None, &dir.join(&name), id, &titles).await {
                out.push(summary);
            }
        }
    }
    out
}

/// Every ACP session this server made, on every agent, configured or not; the
/// order is the caller's.
pub async fn list_sessions(paths: &Paths) -> Vec<SessionSummary> {
    let titles = droppen_sessions::custom_titles(paths, Source::Acp).await;
    let transcripts = AcpTranscripts::of(paths);
    let mut out = Vec::new();
    for agent in transcripts.agent_dirs().await {
        let dir = transcripts.dir().join(&agent);
        let Ok(mut entries) = tokio::fs::read_dir(&dir).await else { continue };
        while let Ok(Some(entry)) = entries.next_entry().await {
            let name = entry.file_name().to_string_lossy().into_owned();
            let Some(id) = name.strip_suffix(".jsonl").filter(|id| valid_id(id)) else { continue };
            if let Some(summary) = summary_of_file(paths, Source::Acp, Some(&agent), None, &dir.join(&name), id, &titles).await {
                out.push(summary);
            }
        }
    }
    out
}

/// One session's list row, or `None` when there is no such session.
pub async fn find_session(paths: &Paths, id: &str) -> Option<SessionSummary> {
    let (agent, file_path) = AcpTranscripts::of(paths).locate(id).await?;
    let titles = droppen_sessions::custom_titles(paths, Source::Acp).await;
    summary_of_file(paths, Source::Acp, Some(&agent), None, &file_path, id, &titles).await
}

/// The ACP transcripts this server keeps, for [`droppen_sessions::TranscriptSources`]:
/// one directory per agent under [`AcpTranscripts::dir`].
pub struct AcpSessions;

impl droppen_sessions::Transcripts for AcpSessions {
    fn source(&self) -> Source {
        Source::Acp
    }

    /// False: for the first-run guide an install has been used once it has
    /// run a Claude Code or Codex session, and an ACP session alone does not
    /// count.
    fn has_own_sessions<'a>(&'a self, _paths: &'a Paths) -> BoxFuture<'a, bool> {
        Box::pin(async { false })
    }

    // The account store holds no ACP accounts, so no binding names an ACP
    // session.
    fn list<'a>(&'a self, paths: &'a Paths, _bindings: &'a BTreeMap<String, String>) -> BoxFuture<'a, Vec<SessionSummary>> {
        Box::pin(list_sessions(paths))
    }

    fn list_archived<'a>(&'a self, paths: &'a Paths, _bindings: &'a BTreeMap<String, String>) -> BoxFuture<'a, Vec<SessionSummary>> {
        Box::pin(list_archived_sessions(paths))
    }

    fn find<'a>(&'a self, paths: &'a Paths, id: &'a str) -> BoxFuture<'a, Option<SessionSummary>> {
        Box::pin(find_session(paths, id))
    }

    fn find_file<'a>(&'a self, paths: &'a Paths, id: &'a str) -> BoxFuture<'a, Option<PathBuf>> {
        Box::pin(async move { AcpTranscripts::of(paths).locate(id).await.map(|(_, path)| path) })
    }

    fn find_file_including_archived<'a>(&'a self, paths: &'a Paths, id: &'a str) -> BoxFuture<'a, Option<PathBuf>> {
        Box::pin(async move {
            let transcripts = AcpTranscripts::of(paths);
            if let Some((_, path)) = transcripts.locate(id).await {
                return Some(path);
            }
            transcripts.locate_archived(id).await.map(|(_, path)| path)
        })
    }

    fn transcript_disk_presence<'a>(&'a self, paths: &'a Paths, id: &'a str) -> BoxFuture<'a, droppen_sessions::DiskPresence> {
        Box::pin(async move { AcpTranscripts::of(paths).disk_presence(id).await })
    }

    fn is_archived<'a>(&'a self, paths: &'a Paths, id: &'a str) -> BoxFuture<'a, bool> {
        Box::pin(async move { AcpTranscripts::of(paths).locate_archived(id).await.is_some() })
    }

    // An ACP session's transcript is this server's own, in no Claude root.
    fn find_root<'a>(&'a self, _paths: &'a Paths, _id: &'a str) -> BoxFuture<'a, Option<droppen_instance::paths::ClaudeRoot>> {
        Box::pin(std::future::ready(None))
    }

    fn parse<'a>(&'a self, _paths: &'a Paths, file_path: &'a Path) -> BoxFuture<'a, std::io::Result<Vec<TranscriptItem>>> {
        Box::pin(parse_transcript(file_path))
    }

    // The `config` record the driver writes when the choice changes.
    fn cli_choice<'a>(&'a self, file_path: &'a Path) -> BoxFuture<'a, Option<droppen_sessions::CliChoice>> {
        Box::pin(read_cli_choice(file_path))
    }

    // The `usage` record the driver writes from the agent's own `usage_update`.
    fn context<'a>(&'a self, file_path: &'a Path) -> BoxFuture<'a, Option<droppen_sessions::context::ContextUsage>> {
        Box::pin(read_acp_context(file_path))
    }

    fn spoken_texts(&self, entry: &Map<String, Value>) -> Vec<String> {
        spoken_texts(entry)
    }

    fn external_reason(&self) -> String {
        "this ACP session was started elsewhere; continue it where it was started".to_string()
    }

    // An agent runs only under this server, so no live process of its own
    // stands between the composer and a session.
    fn live_block(&self, _status: SessionStatus) -> Option<String> {
        None
    }

    // Every row is `SessionScope::Owned`: only this server runs an ACP agent.
    fn foreign_sessions(&self) -> bool {
        false
    }

    // Owned by where its transcript is kept, so nothing records an ACP session
    // and a row naming one would be dropped on read.
    fn on_owned<'a>(&'a self, _paths: &'a Paths, _id: &'a str) -> BoxFuture<'a, ()> {
        Box::pin(std::future::ready(()))
    }

    // Made first, or the first ACP session would only reach the list on the
    // poll. One recursive watch covers every agent.
    fn watch_dirs<'a>(&'a self, paths: &'a Paths) -> BoxFuture<'a, Vec<PathBuf>> {
        Box::pin(async move {
            let dir = AcpTranscripts::of(paths).dir();
            let _ = tokio::fs::create_dir_all(&dir).await;
            vec![dir]
        })
    }
}


#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use serde_json::json;

    /// A line for the reader to read: `fields`, then `type`, then `timestamp`,
    /// as [`Record::stamped`] writes one.
    fn record(kind: &str, fields: Value) -> Value {
        let Value::Object(mut line) = fields else { panic!("a record is an object") };
        line.insert("type".into(), kind.into());
        line.insert("timestamp".into(), iso8601(std::time::SystemTime::now()).into());
        Value::Object(line)
    }

    /// A `session/update` as the wire spells it, read through its type.
    fn update(value: Value) -> SessionUpdate {
        serde_json::from_value(value).expect("a session update")
    }

    fn chunk(kind: &str, text: &str) -> SessionUpdate {
        update(json!({"sessionUpdate": kind, "content": {"type": "text", "text": text}}))
    }

    fn lines(records: &[Value]) -> Vec<String> {
        records.iter().map(Value::to_string).collect()
    }

    #[tokio::test]
    async fn purging_deletes_only_old_archived_transcripts() {
        let dir = tempfile::tempdir().expect("tempdir");
        let paths = Paths::new(dir.path().to_path_buf());
        let archived = AcpTranscripts::of(&paths).dir().join("agent").join("archived");
        std::fs::create_dir_all(&archived).expect("archive dir");
        let old = archived.join("old.jsonl");
        let fresh = archived.join("fresh.jsonl");
        std::fs::write(&old, b"gone").expect("old");
        std::fs::write(&fresh, b"kept").expect("fresh");
        let epoch = std::time::SystemTime::UNIX_EPOCH + std::time::Duration::from_secs(1_000_000);
        std::fs::File::options()
            .write(true)
            .open(&old)
            .expect("open")
            .set_modified(epoch)
            .expect("mtime");

        let purged = purge_archived(&paths, droppen_base::time::now_ms() - 86_400_000, &|_| false).await;

        assert_eq!(purged.sessions, 1);
        assert_eq!(purged.bytes, 4);
        assert_eq!(purged.ids, ["old"]);
        assert!(!old.exists(), "the old transcript is gone");
        assert!(fresh.exists(), "the fresh one stays");
    }

    /// A transcript line with its stamp written as `<timestamp>`, once the
    /// stamp is seen to be one: the wall clock is the only part of a line
    /// that differs from run to run, and every other byte, key order
    /// included, is what this and other versions read back.
    pub(crate) fn unstamped(line: &str) -> String {
        const KEY: &str = r#""timestamp":""#;
        assert_eq!(line.matches(KEY).count(), 1, "one stamp: {line}");
        let start = line.find(KEY).expect("a stamp") + KEY.len();
        let end = start + line[start..].find('"').expect("a closed stamp");
        let stamp = &line[start..end];
        assert_eq!(
            stamp.replace(|c: char| c.is_ascii_digit(), "0"),
            "0000-00-00T00:00:00.000Z",
            "a UTC stamp to the millisecond: {line}"
        );
        format!("{}<timestamp>{}", &line[..start], &line[end..])
    }

    /// The lines `records` are written as, unstamped.
    fn unstamped_lines(records: &[Value]) -> Vec<String> {
        lines(records).iter().map(|line| unstamped(line)).collect()
    }

    #[test]
    fn a_record_is_its_fields_in_their_order_then_its_type_and_stamp() {
        let line = record("x", json!({"zeta": 1, "alpha": null, "mid": [""]})).to_string();
        assert_eq!(
            unstamped(&line),
            r#"{"zeta":1,"alpha":null,"mid":[""],"type":"x","timestamp":"<timestamp>"}"#
        );
    }

    #[test]
    fn streamed_pieces_and_the_messages_they_close_keep_their_bytes() {
        let mut translator = Translator::default();
        let mut records = translator.update(&chunk("agent_thought_chunk", "let me "));
        records.extend(translator.update(&chunk("agent_thought_chunk", "think")));
        // A piece of the other kind closes the run before it.
        records.extend(translator.update(&chunk("agent_message_chunk", "Hé said \"hi\"\n")));
        records.extend(translator.update(&chunk("agent_message_chunk", "\tbye")));
        records.extend(translator.flush());
        assert_eq!(
            unstamped_lines(&records),
            [
                r#"{"kind":"thinking","text":"let me ","type":"delta","timestamp":"<timestamp>"}"#,
                r#"{"kind":"thinking","text":"think","type":"delta","timestamp":"<timestamp>"}"#,
                r#"{"text":"let me think","type":"thinking","timestamp":"<timestamp>"}"#,
                r#"{"kind":"text","text":"Hé said \"hi\"\n","type":"delta","timestamp":"<timestamp>"}"#,
                r#"{"kind":"text","text":"\tbye","type":"delta","timestamp":"<timestamp>"}"#,
                r#"{"text":"Hé said \"hi\"\n\tbye","type":"assistant","timestamp":"<timestamp>"}"#,
            ]
        );
    }

    #[test]
    fn a_tool_call_keeps_the_agents_input_as_it_came() {
        let mut translator = Translator::default();
        let mut records = translator.update(&update(json!({
            "sessionUpdate": "tool_call", "toolCallId": "call-1", "title": "ls -la", "kind": "execute",
            "status": "in_progress", "rawInput": {"path": "/w", "cmd": ["ls", "-la"], "timeout": 1.5, "env": {"Z": "1", "A": null}},
        })));
        records.extend(translator.update(&update(
            json!({"sessionUpdate": "tool_call", "toolCallId": "call-2", "kind": "read", "rawInput": "notes.txt"}),
        )));
        // No input, no title and no kind: an empty title, `other`, and a
        // `null` input, never a missing key.
        records.extend(translator.update(&update(json!({"sessionUpdate": "tool_call", "toolCallId": "call-3"}))));
        records.extend(translator.update(&update(
            json!({"sessionUpdate": "tool_call", "toolCallId": "call-4", "title": "x", "kind": "fetch", "rawInput": null}),
        )));
        assert_eq!(
            unstamped_lines(&records),
            [
                r#"{"id":"call-1","title":"ls -la","kind":"execute","input":{"path":"/w","cmd":["ls","-la"],"timeout":1.5,"env":{"Z":"1","A":null}},"type":"tool_call","timestamp":"<timestamp>"}"#,
                r#"{"id":"call-2","title":"","kind":"read","input":"notes.txt","type":"tool_call","timestamp":"<timestamp>"}"#,
                r#"{"id":"call-3","title":"","kind":"other","input":null,"type":"tool_call","timestamp":"<timestamp>"}"#,
                r#"{"id":"call-4","title":"x","kind":"fetch","input":null,"type":"tool_call","timestamp":"<timestamp>"}"#,
            ]
        );
    }

    #[test]
    fn a_tool_result_keeps_its_bytes_whatever_its_output_came_as() {
        let mut translator = Translator::default();
        let result = |translator: &mut Translator, fields: Value| {
            let mut body = json!({"sessionUpdate": "tool_call_update", "toolCallId": "call-1"});
            body.as_object_mut().unwrap().extend(fields.as_object().unwrap().clone());
            translator.update(&update(body))
        };
        let mut records = result(&mut translator, json!({"status": "in_progress", "rawOutput": "not yet"}));
        assert!(records.is_empty(), "only an ended call has a result");
        records.extend(result(
            &mut translator,
            json!({"status": "completed", "content": [
                {"type": "content", "content": {"type": "text", "text": "done"}},
                {"type": "diff", "path": "/w/a.rs", "oldText": "a", "newText": "b"},
                {"type": "terminal", "terminalId": "t"},
            ], "rawOutput": "not shown"}),
        ));
        records.extend(result(&mut translator, json!({"status": "failed", "content": [], "rawOutput": "exit 1"})));
        records.extend(result(&mut translator, json!({"status": "completed", "rawOutput": {"z": 1, "a": [true]}})));
        records.extend(result(&mut translator, json!({"status": "completed", "rawOutput": null})));
        records.extend(result(&mut translator, json!({"status": "failed"})));
        assert_eq!(
            unstamped_lines(&records),
            [
                r#"{"id":"call-1","status":"completed","output":"done\nedited /w/a.rs","type":"tool_result","timestamp":"<timestamp>"}"#,
                r#"{"id":"call-1","status":"failed","output":"exit 1","type":"tool_result","timestamp":"<timestamp>"}"#,
                r#"{"id":"call-1","status":"completed","output":"{\n  \"z\": 1,\n  \"a\": [\n    true\n  ]\n}","type":"tool_result","timestamp":"<timestamp>"}"#,
                r#"{"id":"call-1","status":"completed","output":"","type":"tool_result","timestamp":"<timestamp>"}"#,
                r#"{"id":"call-1","status":"failed","output":"","type":"tool_result","timestamp":"<timestamp>"}"#,
            ]
        );
    }

    #[test]
    fn a_compaction_and_a_usage_reading_keep_their_bytes() {
        let mut translator = Translator::default();
        let mut records = translator.update(&update(
            json!({"sessionUpdate": "tool_call", "toolCallId": "t", "title": "Context compacting", "_meta": {"contextCompaction": true}}),
        ));
        records.extend(translator.update(&update(
            json!({"sessionUpdate": "tool_call_update", "toolCallId": "t", "status": "completed", "_meta": {"contextCompaction": true}}),
        )));
        records.extend(translator.update(&update(json!({"sessionUpdate": "usage_update", "used": 4020, "size": 128000}))));
        assert_eq!(
            unstamped_lines(&records),
            [
                r#"{"type":"compact","timestamp":"<timestamp>"}"#,
                r#"{"used":4020,"size":128000,"type":"usage","timestamp":"<timestamp>"}"#,
            ]
        );
    }

    #[test]
    fn a_replayed_user_message_is_its_text_alone() {
        let mut translator = Translator::default();
        let mut records = translator.replayed(&chunk("user_message_chunk", "an old question"));
        records.extend(translator.replayed(&chunk("agent_message_chunk", "an old answer")));
        // The user's next message closes the answer before it.
        records.extend(translator.replayed(&chunk("user_message_chunk", "and \"then\"?")));
        assert_eq!(
            unstamped_lines(&records),
            [
                r#"{"text":"an old question","type":"user","timestamp":"<timestamp>"}"#,
                r#"{"kind":"text","text":"an old answer","type":"delta","timestamp":"<timestamp>"}"#,
                r#"{"text":"an old answer","type":"assistant","timestamp":"<timestamp>"}"#,
                r#"{"text":"and \"then\"?","type":"user","timestamp":"<timestamp>"}"#,
            ]
        );
    }

    fn parse(records: &[Value]) -> Vec<TranscriptItem> {
        let lines = lines(records);
        parse_lines(lines.iter().map(String::as_str))
    }

    #[test]
    fn a_streamed_answer_is_one_message_once_it_ends() {
        let mut translator = Translator::default();
        let mut records = vec![record("session", json!({"id": "s", "cwd": "/w"})), record("user", json!({"text": "hi"}))];
        records.extend(translator.update(&chunk("agent_thought_chunk", "let me ")));
        records.extend(translator.update(&chunk("agent_thought_chunk", "think")));
        records.extend(translator.update(&chunk("agent_message_chunk", "Hel")));
        records.extend(translator.update(&update(json!({"sessionUpdate": "usage_update", "used": 10, "size": 100}))));
        records.extend(translator.update(&chunk("agent_message_chunk", "lo")));
        records.extend(translator.update(&update(json!({"sessionUpdate": "usage_update", "used": 12, "size": 100}))));

        // Mid-stream: the answer so far is on screen, from its deltas.
        let streaming = parse(&records);
        assert_eq!(streaming.len(), 3, "{streaming:?}");
        assert_eq!((streaming[1].kind, streaming[1].text.as_str()), (ItemKind::Thinking, "let me think"));
        assert_eq!((streaming[2].kind, streaming[2].text.as_str()), (ItemKind::Text, "Hello"));

        records.extend(translator.flush());
        records.push(record("turn_end", json!({"stopReason": "end_turn"})));
        let done = parse(&records);
        assert_eq!(done.len(), 3, "the closing record replaces its deltas: {done:?}");
        assert_eq!((done[2].role, done[2].text.as_str()), (Role::Assistant, "Hello"));
        let spoken: Vec<_> = records.iter().filter_map(|r| r.as_object()).flat_map(spoken_texts).collect();
        assert_eq!(spoken, vec!["Hello"], "one message, counted once");
    }

    #[test]
    fn a_tool_call_and_its_result_pair_up() {
        let mut translator = Translator::default();
        let mut records = translator.update(&chunk("agent_message_chunk", "Looking."));
        records.extend(translator.update(&update(json!({
            "sessionUpdate": "tool_call", "toolCallId": "call-1", "title": "ls -la", "kind": "execute",
            "status": "in_progress", "rawInput": {"cmd": "ls -la"},
        }))));
        records.extend(translator.update(&update(
            json!({"sessionUpdate": "tool_call_update", "toolCallId": "call-1", "status": "in_progress"}),
        )));
        records.extend(translator.update(&update(json!({
            "sessionUpdate": "tool_call_update", "toolCallId": "call-1", "status": "failed",
            "content": [{"type": "content", "content": {"type": "text", "text": "$ ls -la\n\nno such file"}}],
        }))));
        let items = parse(&records);
        assert_eq!(items.len(), 3, "{items:?}");
        assert_eq!(items[0].text, "Looking.", "a tool call closes the answer before it");
        assert_eq!((items[1].kind, items[1].tool_name.0.as_deref()), (ItemKind::ToolUse, Some("shell")));
        assert_eq!(items[1].text, "ls -la");
        assert_eq!(items[1].tool_use_id.as_deref(), Some("call-1"));
        assert_eq!((items[2].kind, items[2].result_of.as_deref()), (ItemKind::ToolResult, Some("call-1")));
        assert!(items[2].is_error);
        assert_eq!(items[2].text, "$ ls -la");
        assert_eq!(items[2].tool_name.0.as_deref(), Some("shell"));
    }

    #[test]
    fn a_progress_update_fills_in_the_title_and_input_the_call_left_out() {
        let mut translator = Translator::default();
        let mut records = translator.update(&update(json!({
            "sessionUpdate": "tool_call", "toolCallId": "call-1", "title": "exec", "kind": "execute",
        })));
        // Neither a title nor an input: nothing new to draw.
        records.extend(translator.update(&update(
            json!({"sessionUpdate": "tool_call_update", "toolCallId": "call-1", "status": "in_progress"}),
        )));
        records.extend(translator.update(&update(json!({
            "sessionUpdate": "tool_call_update", "toolCallId": "call-1", "status": "pending",
            "title": "List current directory", "rawInput": {"command": "ls -la"},
        }))));
        assert_eq!(
            unstamped_lines(&records),
            [
                r#"{"id":"call-1","title":"exec","kind":"execute","input":null,"type":"tool_call","timestamp":"<timestamp>"}"#,
                r#"{"id":"call-1","title":"List current directory","kind":"execute","input":{"command":"ls -la"},"refine":true,"type":"tool_call","timestamp":"<timestamp>"}"#,
            ]
        );
    }

    #[test]
    fn a_later_line_fills_the_call_it_names_rather_than_drawing_it_twice() {
        let records = [
            record("tool_call", json!({"id": "call-1", "title": "exec", "kind": "execute", "input": null})),
            record(
                "tool_call",
                json!({"id": "call-1", "title": "List current directory", "kind": "execute", "input": {"command": "ls -la"}, "refine": true}),
            ),
        ];
        let items = parse(&records);
        assert_eq!(items.len(), 1);
        assert_eq!(items[0].text, "List current directory");
        assert_eq!(items[0].detail.0.as_deref(), Some("{\n  \"command\": \"ls -la\"\n}"));
        assert_eq!(items[0].tool_use_id.as_deref(), Some("call-1"));
    }

    #[test]
    fn an_announced_call_reusing_an_id_is_drawn_again() {
        let records = [
            record("tool_call", json!({"id": "call-1", "title": "one", "kind": "execute", "input": null})),
            record("tool_call", json!({"id": "call-1", "title": "two", "kind": "execute", "input": null})),
        ];
        let items = parse(&records);
        assert_eq!(items.len(), 2);
        assert_eq!((items[0].text.as_str(), items[1].text.as_str()), ("one", "two"));
    }

    #[test]
    fn a_replay_keeps_the_users_messages_and_a_live_turn_does_not_echo_them() {
        let mut translator = Translator::default();
        assert!(translator.update(&chunk("user_message_chunk", "hi")).is_empty());
        let mut records = translator.replayed(&chunk("user_message_chunk", "hi"));
        records.extend(translator.replayed(&chunk("agent_message_chunk", "hello")));
        records.extend(translator.replayed(&chunk("user_message_chunk", "again")));
        let items = parse(&records);
        let texts: Vec<_> = items.iter().map(|item| (item.role, item.text.as_str())).collect();
        assert_eq!(texts, vec![(Role::User, "hi"), (Role::Assistant, "hello"), (Role::User, "again")]);
    }

    #[test]
    fn interruptions_errors_and_compaction_are_said() {
        let mut translator = Translator::default();
        let mut records = translator.update(&update(
            json!({"sessionUpdate": "tool_call", "toolCallId": "t", "title": "Context compacting", "_meta": {"contextCompaction": true}}),
        ));
        records.extend(translator.update(&update(
            json!({"sessionUpdate": "tool_call_update", "toolCallId": "t", "status": "completed", "_meta": {"contextCompaction": true}}),
        )));
        records.push(record("turn_end", json!({"stopReason": "cancelled"})));
        records.push(record("error", json!({"message": "the ACP agent exited"})));
        let items = parse(&records);
        assert_eq!(
            items.iter().map(|item| item.kind).collect::<Vec<_>>(),
            vec![ItemKind::Compact, ItemKind::Text, ItemKind::Text]
        );
        assert_eq!(items[1].text, "Interrupted");
        assert!(items[2].is_error);
    }

    /// The process going into Turbo and out of it is a line of the session's
    /// own, written as every other record is, with what a client draws it from.
    #[test]
    fn going_into_turbo_and_out_is_said() {
        let on = Record::Turbo { on: true, flag: "--dangerously-skip-permissions", mode: Some("auto") }.stamped();
        assert_eq!(
            unstamped(&on.to_string()),
            r#"{"on":true,"flag":"--dangerously-skip-permissions","mode":"auto","type":"turbo","timestamp":"<timestamp>"}"#
        );
        let off = Record::Turbo { on: false, flag: "--dangerously-skip-permissions", mode: None }.stamped();
        let items = parse(&[on, off]);
        assert_eq!(
            items.iter().map(|item| (item.role, item.kind, item.text.as_str())).collect::<Vec<_>>(),
            vec![
                (Role::System, ItemKind::Text, "Turbo on: this session's agent runs with --dangerously-skip-permissions + mode auto"),
                (Role::System, ItemKind::Text, "Turbo off: this session's agent runs without --dangerously-skip-permissions"),
            ]
        );
        assert_eq!(items[0].turbo, Some(TurboChange { on: true, flag: "--dangerously-skip-permissions".into(), mode: Some("auto".into()) }));
        assert_eq!(serde_json::to_value(&items[1]).unwrap()["turbo"], json!({"on": false, "flag": "--dangerously-skip-permissions"}));
    }

    #[test]
    fn attachments_are_shown_on_the_message_they_came_with() {
        let items = parse(&[record("user", json!({"text": "see", "images": ["/u/a.png"], "files": ["/u/notes.txt"]}))]);
        assert_eq!(items[0].images.as_deref(), Some(&["/u/a.png".to_string()][..]));
        assert_eq!(items[0].files.as_ref().map(|files| files[0].name.as_str()), Some("notes.txt"));
    }

    #[tokio::test]
    async fn a_transcript_lists_as_an_owned_session_of_its_agent() {
        let home = tempfile::tempdir().expect("tempdir");
        let paths = Paths::new(home.path().to_path_buf());
        let dir = AcpTranscripts::of(&paths).agent_dir("mine").expect("a slug");
        tokio::fs::create_dir_all(&dir).await.unwrap();
        let file = dir.join("abc123.jsonl");
        let body = lines(&[
            record("session", json!({"id": "abc123", "agent": "mine", "agentSessionId": "agent-1", "cwd": "/work"})),
            record("user", json!({"text": "fix the build\nplease"})),
        ])
        .join("\n");
        tokio::fs::write(&file, body + "\n").await.unwrap();
        tokio::fs::write(dir.join("not an id!.jsonl"), "").await.unwrap();
        // Neither a directory an agent id cannot name, nor a stray file, is an agent.
        tokio::fs::create_dir_all(AcpTranscripts::of(&paths).dir().join("Not An Agent")).await.unwrap();
        tokio::fs::write(AcpTranscripts::of(&paths).dir().join("Not An Agent").join("zzz.jsonl"), "").await.unwrap();
        tokio::fs::write(AcpTranscripts::of(&paths).dir().join("stray.jsonl"), "").await.unwrap();

        let listed = list_sessions(&paths).await;
        assert_eq!(listed.len(), 1, "{listed:?}");
        let row = &listed[0];
        assert_eq!((row.source, row.scope), (Source::Acp, SessionScope::Owned));
        assert_eq!(row.acp_agent.as_deref(), Some("mine"));
        assert_eq!(row.title, "fix the build");
        assert_eq!(row.cwd.0.as_deref(), Some("/work"));
        assert!(has_conversation(&file).await);
        assert!(find_session(&paths, "../abc123").await.is_none());
        assert!(find_session(&paths, "zzz").await.is_none());
        assert_eq!(find_session(&paths, "abc123").await.and_then(|row| row.acp_agent), Some("mine".into()));
        let header = read_header(&file).await.expect("a header");
        assert_eq!(header.agent_session_id.as_deref(), Some("agent-1"));
        assert_eq!(header.cwd.as_deref(), Some("/work"));
        assert!(AcpTranscripts::of(&paths).agent_dir("../x").is_none());
    }

    #[tokio::test]
    async fn sessions_of_two_agents_are_listed_with_their_own_agent() {
        let home = tempfile::tempdir().expect("tempdir");
        let paths = Paths::new(home.path().to_path_buf());
        for (agent, id) in [("one", "s-1"), ("two", "s-2")] {
            let dir = AcpTranscripts::of(&paths).agent_dir(agent).unwrap();
            tokio::fs::create_dir_all(&dir).await.unwrap();
            // Both agents gave their session the same id; this server's ids differ.
            let header = record("session", json!({"id": id, "agent": agent, "agentSessionId": "same", "cwd": "/w"}));
            tokio::fs::write(dir.join(format!("{id}.jsonl")), format!("{header}\n")).await.unwrap();
        }
        let mut listed: Vec<(String, Option<String>)> = list_sessions(&paths).await.into_iter().map(|row| (row.id, row.acp_agent)).collect();
        listed.sort();
        assert_eq!(listed, vec![("s-1".into(), Some("one".into())), ("s-2".into(), Some("two".into()))]);
        assert_eq!(AcpTranscripts::of(&paths).locate("s-2").await.map(|(agent, _)| agent).as_deref(), Some("two"));
    }

    #[test]
    fn an_agent_id_is_a_slug() {
        for good in ["bub", "open-code", "a1", "9", &"x".repeat(MAX_AGENT_ID)] {
            assert!(valid_agent_id(good), "{good}");
        }
        for bad in ["", "-x", "Bub", "a_b", "a.b", "../x", "a/b", "é", &"x".repeat(MAX_AGENT_ID + 1)] {
            assert!(!valid_agent_id(bad), "{bad}");
        }
    }

    #[test]
    fn replayed_media_and_resource_uris_preserve_attachment_paths() {
        let mut translator = Translator::default();
        let img_update: SessionUpdate = serde_json::from_value(json!({
            "sessionUpdate": "user_message_chunk",
            "content": { "type": "image", "data": "AAAA", "mimeType": "image/png", "uri": "file:///uploads/u/my%20shot.png" }
        }))
        .unwrap();
        let link_update: SessionUpdate = serde_json::from_value(json!({
            "sessionUpdate": "user_message_chunk",
            "content": { "type": "resource_link", "name": "notes.txt", "uri": "file:///uploads/u/notes.txt" }
        }))
        .unwrap();
        let res_update: SessionUpdate = serde_json::from_value(json!({
            "sessionUpdate": "user_message_chunk",
            "content": { "type": "resource", "resource": { "uri": "file:///uploads/u/spec.md", "text": "hi" } }
        }))
        .unwrap();

        let mut records = Vec::new();
        records.extend(translator.replayed(&img_update));
        records.extend(translator.replayed(&link_update));
        records.extend(translator.replayed(&res_update));
        let lines: Vec<String> = records.into_iter().map(|r| r.to_string()).collect();
        let items = parse_lines(lines.iter().map(String::as_str));
        assert_eq!(items.len(), 3);
        assert_eq!(items[0].images.as_deref(), Some(["/uploads/u/my shot.png".to_string()].as_slice()));
        assert_eq!(items[1].files.as_deref().unwrap()[0].path, "/uploads/u/notes.txt");
        assert_eq!(items[2].files.as_deref().unwrap()[0].path, "/uploads/u/spec.md");
    }

    #[tokio::test]
    async fn config_records_carry_permission_when_present_and_read_cli_choice_reads_it() {
        let without = Record::Config {
            model: Some("m1"),
            effort: Some("high"),
            permission: None,
        }
        .stamped()
        .to_string();
        assert_eq!(
            unstamped(&without),
            r#"{"model":"m1","effort":"high","type":"config","timestamp":"<timestamp>"}"#
        );
        let with = Record::Config {
            model: Some("m1"),
            effort: Some("high"),
            permission: Some("accept-edits"),
        }
        .stamped()
        .to_string();
        assert_eq!(
            unstamped(&with),
            r#"{"model":"m1","effort":"high","permission":"accept-edits","type":"config","timestamp":"<timestamp>"}"#
        );

        let dir = tempfile::tempdir().expect("tempdir");
        let file = dir.path().join("s.jsonl");
        tokio::fs::write(&file, format!("{without}\n{with}\n")).await.unwrap();
        let choice = read_cli_choice(&file).await.expect("cli choice");
        assert_eq!(choice.model.0.as_deref(), Some("m1"));
        assert_eq!(choice.effort.0.as_deref(), Some("high"));
        assert_eq!(choice.permission.0.as_deref(), Some("accept-edits"));
    }

    /// The choice is written down only when it changes, so a long session's
    /// is far behind the end: it is found however far back it is, and the
    /// transcript growing after it — a turn longer than any tail — does not
    /// lose it, nor hide a newer one written later.
    #[tokio::test]
    async fn the_choice_is_found_however_far_behind_the_end_it_was_written() {
        let config = |model: &str| {
            Record::Config {
                model: Some(model),
                effort: Some("high"),
                permission: None,
            }
            .stamped()
            .to_string()
        };
        let deltas = |count: usize| -> String {
            (0..count)
                .map(|n| format!("{}\n", Record::Delta { kind: "text", text: &format!("chunk {n} {}", "x".repeat(200)) }.stamped()))
                .collect()
        };
        let model = |choice: Option<droppen_sessions::CliChoice>| choice.and_then(|choice| choice.model.0);
        let dir = tempfile::tempdir().expect("tempdir");
        let file = dir.path().join("long.jsonl");
        // Well past 64 KiB of answer after the one record of the choice.
        tokio::fs::write(&file, format!("{}\n{}", config("m:carbon"), deltas(1_000))).await.unwrap();
        assert!(tokio::fs::metadata(&file).await.unwrap().len() > 4 * 64 * 1024);
        assert_eq!(model(read_cli_choice(&file).await).as_deref(), Some("m:carbon"));

        // Written through before it is read, as the driver's appends are.
        let append = |text: String| {
            use std::io::Write;
            std::fs::OpenOptions::new().append(true).open(&file).unwrap().write_all(text.as_bytes()).unwrap();
        };
        append(deltas(500));
        assert_eq!(model(read_cli_choice(&file).await).as_deref(), Some("m:carbon"), "still there as it grows");
        append(format!("{}\n{}", config("m:neon"), deltas(500)));
        assert_eq!(model(read_cli_choice(&file).await).as_deref(), Some("m:neon"), "the newer one wins");

        // Shorter than it was read at: not the same transcript, read again.
        tokio::fs::write(&file, deltas(10)).await.unwrap();
        assert!(read_cli_choice(&file).await.is_none());
    }

    /// A record written between two readings is found by the second, whatever
    /// was appended after the second measured the file: it reads what it
    /// measured, from where the first ended — never from past the record,
    /// which a reading up to the file's end by the time it is opened would
    /// start at, and then never look behind again.
    #[tokio::test]
    async fn a_record_is_not_skipped_by_what_was_appended_while_it_was_read() {
        let config = |model: &str| {
            Record::Config {
                model: Some(model),
                effort: Some("high"),
                permission: None,
            }
            .stamped()
            .to_string()
        };
        let model = |choice: Option<droppen_sessions::CliChoice>| choice.and_then(|choice| choice.model.0);
        let dir = tempfile::tempdir().expect("tempdir");
        let file = dir.path().join("racing.jsonl");
        let append = |text: &str| {
            use std::io::Write;
            std::fs::OpenOptions::new().create(true).append(true).open(&file).unwrap().write_all(text.as_bytes()).unwrap();
        };
        append(&format!("{}\n", config("m:carbon")));
        assert_eq!(model(read_cli_choice(&file).await).as_deref(), Some("m:carbon"));
        // The next reading measures the file with the new record in it ...
        append(&format!("{}\n", config("m:neon")));
        let measured = std::fs::metadata(&file).unwrap().len();
        // ... and far more is appended before it gets to read.
        let flood: String = (0..100)
            .map(|n| format!("{}\n", Record::Delta { kind: "text", text: &format!("chunk {n} {}", "x".repeat(200)) }.stamped()))
            .collect();
        append(&flood);
        assert_eq!(model(cli_choice_through(&file, measured).await).as_deref(), Some("m:neon"));
        assert_eq!(model(read_cli_choice(&file).await).as_deref(), Some("m:neon"), "and it stays found");
    }

    /// A record read half-written is found once it is whole: the next reading
    /// starts a little before where the last one ended.
    #[tokio::test]
    async fn a_record_read_half_written_is_found_once_whole() {
        let record = Record::Config {
            model: Some("m:carbon"),
            effort: Some("high"),
            permission: None,
        }
        .stamped()
        .to_string();
        let model = |choice: Option<droppen_sessions::CliChoice>| choice.and_then(|choice| choice.model.0);
        let dir = tempfile::tempdir().expect("tempdir");
        let file = dir.path().join("half.jsonl");
        let append = |text: &str| {
            use std::io::Write;
            std::fs::OpenOptions::new().create(true).append(true).open(&file).unwrap().write_all(text.as_bytes()).unwrap();
        };
        append(&format!("{}\n", Record::Delta { kind: "text", text: "before" }.stamped()));
        let (head, tail) = record.split_at(record.len() / 2);
        append(head);
        assert!(read_cli_choice(&file).await.is_none(), "nothing whole to read yet");
        append(&format!("{tail}\n"));
        assert_eq!(model(read_cli_choice(&file).await).as_deref(), Some("m:carbon"));
    }

    #[test]
    fn acp_execute_prefers_tool_summary_on_initial_and_refine() {
        let initial_only = parse(&[record(
            "tool_call",
            json!({
                "id": "call-1",
                "title": "set -euo pipefail\ncargo test --workspace",
                "kind": "execute",
                "input": {
                    "CommandLine": "set -euo pipefail\ncargo test --workspace",
                    "toolSummary": "Run unit tests",
                },
            }),
        )]);
        assert_eq!(initial_only.len(), 1);
        assert_eq!(initial_only[0].tool_name.0.as_deref(), Some("shell"));
        assert_eq!(initial_only[0].text, "Run unit tests");
        assert!(
            initial_only[0]
                .detail
                .0
                .as_deref()
                .is_some_and(|d| d.contains("cargo test --workspace")),
            "full input JSON stays in detail"
        );

        let refined = parse(&[
            record("tool_call", json!({"id": "call-2", "title": "run_command", "kind": "execute", "input": null})),
            record(
                "tool_call",
                json!({
                    "id": "call-2",
                    "title": "git status\ngit diff --stat",
                    "kind": "execute",
                    "input": {
                        "CommandLine": "git status\ngit diff --stat",
                        "toolSummary": "Git status check\nextra line",
                    },
                    "refine": true,
                }),
            ),
        ]);
        assert_eq!(refined.len(), 1);
        assert_eq!(refined[0].text, "Git status check", "only the first line of toolSummary");
        assert!(refined[0].detail.0.as_deref().is_some_and(|d| d.contains("git diff --stat")));

        let blank_summary = parse(&[record(
            "tool_call",
            json!({
                "id": "call-3",
                "title": "ls -la",
                "kind": "execute",
                "input": {"CommandLine": "ls -la", "toolSummary": "   "},
            }),
        )]);
        assert_eq!(blank_summary[0].text, "ls -la", "whitespace toolSummary falls back to title");
    }

    #[test]
    fn acp_edit_renders_path_headline_and_diff_detail() {
        let items = parse(&[
            record(
                "tool_call",
                json!({
                    "id": "edit-1",
                    "title": "edit_file",
                    "kind": "edit",
                    "input": {
                        "Path": "src/lib.rs",
                        "Target": "let a = 1;\nlet b = 2;",
                        "Replacement": "let a = 1;\nlet b = 3;",
                        "toolSummary": "Update default constant",
                    },
                }),
            ),
            record("tool_call", json!({"id": "edit-2", "title": "edit_file", "kind": "edit", "input": null})),
            record(
                "tool_call",
                json!({
                    "id": "edit-2",
                    "title": "edit_file",
                    "kind": "other",
                    "input": {
                        "Path": "src/main.rs",
                        "Target": "old_call()",
                        "Replacement": "",
                    },
                    "refine": true,
                }),
            ),
            record(
                "tool_call",
                json!({
                    "id": "edit-3",
                    "title": "No-op edit",
                    "kind": "edit",
                    "input": {
                        "Path": "src/empty.rs",
                        "Target": "",
                        "Replacement": "",
                    },
                }),
            ),
        ]);
        assert_eq!(items.len(), 3);

        assert_eq!(items[0].tool_name.0.as_deref(), Some("edit"));
        assert_eq!(items[0].text, "src/lib.rs");
        assert_eq!(items[0].meta.0.as_deref(), Some("Update default constant"));
        assert_eq!(
            items[0].detail.0.as_deref(),
            Some("- let a = 1;\n- let b = 2;\n+ let a = 1;\n+ let b = 3;")
        );

        assert_eq!(items[1].tool_name.0.as_deref(), Some("edit"));
        assert_eq!(items[1].text, "src/main.rs");
        assert_eq!(items[1].meta.0, None);
        assert_eq!(items[1].detail.0.as_deref(), Some("- old_call()\n+ "));

        // When Target and Replacement are both empty, fall back to title + pretty JSON.
        assert_eq!(items[2].text, "No-op edit");
        assert!(items[2].detail.0.as_deref().is_some_and(|d| d.contains("\"Path\"")));
    }

    #[test]
    fn acp_refine_without_input_preserves_structured_headline_and_ignores_blank_title() {
        let items = parse(&[
            record(
                "tool_call",
                json!({
                    "id": "exec-1",
                    "title": "set -euo pipefail\ncargo test",
                    "kind": "execute",
                    "input": {
                        "CommandLine": "set -euo pipefail\ncargo test",
                        "toolSummary": "Run unit tests",
                    },
                }),
            ),
            record(
                "tool_call",
                json!({
                    "id": "exec-1",
                    "title": "set -euo pipefail\ncargo test",
                    "kind": "execute",
                    "input": null,
                    "refine": true,
                }),
            ),
            record(
                "tool_call",
                json!({
                    "id": "edit-1",
                    "title": "edit_file",
                    "kind": "edit",
                    "input": {
                        "Path": "src/lib.rs",
                        "Target": "old_fn()",
                        "Replacement": "new_fn()",
                        "toolSummary": "Rename helper",
                    },
                }),
            ),
            record(
                "tool_call",
                json!({
                    "id": "edit-1",
                    "title": "edit_file",
                    "kind": "edit",
                    "input": null,
                    "refine": true,
                }),
            ),
            record("tool_call", json!({"id": "plain-1", "title": "Inspect logs", "kind": "read", "input": null})),
            record(
                "tool_call",
                json!({"id": "plain-1", "title": "   ", "kind": "read", "input": null, "refine": true}),
            ),
        ]);
        assert_eq!(items.len(), 3);

        assert_eq!(items[0].text, "Run unit tests");
        assert!(items[0].detail.0.as_deref().is_some_and(|d| d.contains("cargo test")));

        assert_eq!(items[1].text, "src/lib.rs");
        assert_eq!(items[1].meta.0.as_deref(), Some("Rename helper"));
        assert_eq!(items[1].detail.0.as_deref(), Some("- old_fn()\n+ new_fn()"));

        assert_eq!(items[2].text, "Inspect logs", "whitespace-only refine title must not blank text");
    }

    #[tokio::test]
    async fn acp_disk_presence_treats_fs_errors_as_present() {
        use droppen_sessions::DiskPresence;

        let dir = tempfile::tempdir().expect("tempdir");
        let paths = Paths::new(dir.path().to_path_buf());
        let transcripts = AcpTranscripts::of(&paths);

        // Missing root -> confirmed Missing.
        assert_eq!(transcripts.disk_presence("sess-1").await, DiskPresence::Missing);

        // Regular file where `acp-sessions/` dir belongs -> ENOTDIR -> Error (never Missing).
        std::fs::create_dir_all(transcripts.dir().parent().expect("instance dir")).expect("instance dir");
        std::fs::write(transcripts.dir(), "not-a-directory").expect("broken acp-sessions path");
        assert_eq!(transcripts.disk_presence("sess-1").await, DiskPresence::Error);

        // Healthy directory with active + archived files + stray file.
        std::fs::remove_file(transcripts.dir()).expect("remove broken path");
        let agent_dir = transcripts.dir().join("agy");
        let archived_dir = agent_dir.join("archived");
        std::fs::create_dir_all(&archived_dir).expect("archived dir");
        std::fs::write(transcripts.dir().join(".DS_Store"), "finder").expect("stray file");
        std::fs::write(agent_dir.join("active-1.jsonl"), "{}\n").expect("active transcript");
        std::fs::write(archived_dir.join("archived-1.jsonl"), "{}\n").expect("archived transcript");

        assert_eq!(transcripts.disk_presence("active-1").await, DiskPresence::Present);
        assert_eq!(transcripts.disk_presence("archived-1").await, DiskPresence::Present);
        assert_eq!(transcripts.disk_presence("gone-1").await, DiskPresence::Missing);
    }
}
