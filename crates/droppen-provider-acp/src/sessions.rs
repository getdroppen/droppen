//! Sessions driven over ACP: the transcript this server keeps for them, and
//! their discovery.
//!
//! An agent driven over the Agent Client Protocol ([`crate`])
//! streams a turn as `session/update` notifications and keeps nothing a client
//! can read back later except by `session/load`, which means starting the
//! agent. Its own history is its format, not this server's
//! contract. So the session view reads a transcript *this server* writes, one
//! per session, under `<instance dir>/acp-sessions/<agent id>/<session id>.jsonl`:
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
//!
//! Every session in an agent's directory was started by this server instance,
//! so every one is owned: there is no external ACP session to browse yet.
//! Listing an agent's own sessions (`session/list`) is left for when it can be
//! asked without starting a process per listing. A session whose agent was
//! removed stays listed under the id it recorded ([`crate::agents`] says what
//! that means for sending to it).

pub use droppen_acp::store::{valid_agent_id, AcpTranscriptSource, Layout, TranscriptStore, MAX_AGENT_ID};
pub use droppen_acp::transcript::{
    has_conversation, parse_lines, parse_transcript, read_acp_context, read_cli_choice, read_header, spoken_texts,
    valid_id, Header, Record, Translator,
};
#[cfg(test)]
use droppen_acp::transcript::cli_choice_through;
#[cfg(test)]
use droppen_base::time::iso8601;
use droppen_instance::paths::Paths;
use droppen_provider::SpawnGate;
#[cfg(test)]
use droppen_sessions::util::{ItemKind, McpNotice, McpNoticeReason, Role, TranscriptItem, TurboChange};
#[cfg(test)]
use droppen_sessions::SessionScope;
use droppen_sessions::{Purged, SessionSummary, Source};
#[cfg(test)]
use serde_json::Value;
#[cfg(test)]
use crate::protocol::SessionUpdate;

const SUBDIR: &str = "acp-sessions";

/// On-disk transcript store for ACP sessions under `paths`.
pub fn store(paths: &Paths) -> TranscriptStore {
    sessions().store(paths)
}

/// Delete archived ACP transcripts whose file mtime is at or before `cutoff_ms`.
pub async fn purge_archived(gate: &SpawnGate, paths: &Paths, cutoff_ms: i64, skip: &(dyn Fn(&str) -> bool + Sync)) -> Purged {
    store(paths).purge_archived(cutoff_ms, skip, || gate.permit()).await
}

/// Every archived ACP session still on disk across all agent directories.
pub async fn list_archived_sessions(paths: &Paths) -> Vec<SessionSummary> {
    store(paths).list_sessions(paths, Source::Acp, true, None).await
}

/// Every ACP session this server made, on every agent, configured or not.
pub async fn list_sessions(paths: &Paths) -> Vec<SessionSummary> {
    store(paths).list_sessions(paths, Source::Acp, false, None).await
}

/// One session's list row, or `None` when there is no such session.
pub async fn find_session(paths: &Paths, id: &str) -> Option<SessionSummary> {
    store(paths).find_session(paths, Source::Acp, id).await
}

/// The ACP transcripts implementation for [`droppen_sessions::TranscriptSources`].
pub const fn sessions() -> AcpTranscriptSource {
    AcpTranscriptSource {
        source: Source::Acp,
        subdir: SUBDIR,
        layout: Layout::PerAgent,
        use_bindings: false,
        count_own_sessions: false,
        external_reason: "this ACP session was started elsewhere; continue it where it was started",
    }
}


#[cfg(test)]
pub(crate) mod tests;
