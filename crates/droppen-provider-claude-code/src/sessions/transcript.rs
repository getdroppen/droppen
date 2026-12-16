//! Claude JSONL -> normalized transcript items.
//!
//! Port of `parseClaudeTranscript` in the former TypeScript server's
//! `claude.ts`. The parse is deliberately tolerant: every line goes through
//! `serde_json::Value`, so an unknown block type is skipped rather than failing
//! the file, and a line that does not parse at all (a half-written tail while
//! the CLI is mid-write) is ignored exactly as the TypeScript does.
//!
//! A parse can go on from an earlier one rather than read the file from its
//! start ([`Resumable::resume`]): it keeps what reading an entry needs of the
//! entries before it (`ClaudeParse`), reads only the lines appended since,
//! and says how far back it changed an item it had made
//! ([`Resumed::changed_from`]). Whatever it went on from, the items are the
//! ones a parse from the start would make; the tests in
//! `transcript_resume_tests` hold it to that.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use futures_util::future::BoxFuture;

use droppen_sessions::item_log::ItemLog;
#[cfg(doc)]
use droppen_sessions::resume::Resumable;
use droppen_sessions::resume::{ResumableLines, Resumed};
use droppen_sessions::sidecars::{AgentEntry, SubagentMeta, Subagents};
use droppen_sessions::util::TranscriptItem;

#[cfg(test)]
use droppen_sessions::util::{ItemKind, Role};
#[cfg(test)]
use droppen_sessions::Source;
#[cfg(test)]
use serde_json::Value;

mod items;
mod parse;
pub(super) mod subagent_cache;
mod subagent_files;
mod subagents;

pub use items::{block_text, content_blocks, user_title_candidate};
pub(crate) use parse::absorbed_prompt;
use parse::{run, ClaudeParse};
use subagent_files::parse_agent_file_name;
pub use subagent_files::{find_subagent_file, subagent_dir, subagent_path, SubagentFile, SubagentFileKind, SubagentFilesExt};
pub use subagents::{list_agent_metas, list_session_agents, list_subagents};

/// Claude Code's subagents, for [`droppen_sessions::Transcripts::subagents`]: the
/// transcripts under each session's `subagents/` directory.
impl Subagents for super::claude::ClaudeCodeSessions {
    fn agents<'a>(&'a self, session_file: &'a Path) -> BoxFuture<'a, Vec<AgentEntry>> {
        Box::pin(list_session_agents(session_file))
    }

    fn agent_file<'a>(&'a self, session_file: &'a Path, agent_id: &'a str) -> BoxFuture<'a, Option<PathBuf>> {
        Box::pin(find_subagent_file(session_file, agent_id))
    }

    fn agent_metas<'a>(&'a self, dir: &'a Path) -> BoxFuture<'a, Vec<SubagentMeta>> {
        Box::pin(list_agent_metas(dir))
    }

    // The sidechain kept: an agent's own transcript is all sidechain.
    fn agent_items<'a>(
        &'a self,
        paths: &'a droppen_instance::paths::Paths,
        file_path: &'a Path,
    ) -> BoxFuture<'a, std::io::Result<Vec<TranscriptItem>>> {
        Box::pin(parse_claude_transcript(paths, file_path, true))
    }
}

/// Normalize a Claude session transcript into renderable items.
///
/// `sidechain` controls whether entries marked `isSidechain` are kept (they are
/// the subagent's own transcript, browsed separately).
///
/// `paths` is threaded through for the mentioned-file annotation, which resolves
/// relative paths against the session's own `cwd` and refuses anything outside
/// the home directory.
pub async fn parse_claude_transcript(
    paths: &droppen_instance::paths::Paths,
    file_path: &Path,
    sidechain: bool,
) -> std::io::Result<Vec<TranscriptItem>> {
    let parsed = read_claude_transcript(paths, file_path, sidechain).await?;
    Ok(parsed.items.into_iter().map(Arc::unwrap_or_clone).collect())
}

/// [`parse_claude_transcript`], as shared items, with what a later parse goes
/// on from ([`Resumable::resume`], which goes on from a subagent's own
/// transcript too: whether the sidechain is kept is in the state).
pub async fn read_claude_transcript(paths: &droppen_instance::paths::Paths, file_path: &Path, sidechain: bool) -> std::io::Result<Resumed> {
    let lines = ResumableLines::open(file_path).await?;
    run(paths, file_path, lines, ClaudeParse::new(file_path, sidechain), ItemLog::new()).await
}

#[cfg(test)]
mod tests;
