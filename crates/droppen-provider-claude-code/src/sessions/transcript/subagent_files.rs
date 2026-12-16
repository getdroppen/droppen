//! Path helpers and directory walking for files under a Claude session's
//! `subagents/` directory.

use std::path::{Path, PathBuf};

/// Subagent transcripts live next to the session file: `<dir>/<sid>/subagents/agent-<id>.jsonl`.
pub fn subagent_dir(session_file: &Path) -> PathBuf {
    let stem = session_file.to_string_lossy();
    let base = stem.strip_suffix(".jsonl").unwrap_or(&stem).to_string();
    PathBuf::from(base).join("subagents")
}

/// One subagent's transcript file.
pub fn subagent_path(session_file: &Path, agent_id: &str) -> PathBuf {
    subagent_dir(session_file).join(format!("agent-{agent_id}.jsonl"))
}

/// What one file under a session's `subagents/` directory is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SubagentFileKind {
    /// `agent-<id>.jsonl`, the agent's own transcript.
    Transcript,
    /// `agent-<id>.meta.json`, the sidecar naming its parent and spawn call.
    Meta,
}

/// One file the CLI wrote under a session's `subagents/` directory.
#[derive(Debug, Clone)]
pub struct SubagentFile {
    /// The agent's id, taken from the file name.
    pub agent_id: String,
    /// Which of the agent's two files this is.
    pub kind: SubagentFileKind,
    /// Where it is.
    pub path: PathBuf,
}

/// `agent-<id>.jsonl` / `agent-<id>.meta.json` -> the id and the kind.
pub(super) fn parse_agent_file_name(name: &str) -> Option<(String, SubagentFileKind)> {
    let rest = name.strip_prefix("agent-")?;
    if let Some(id) = rest.strip_suffix(".jsonl") {
        return Some((id.to_string(), SubagentFileKind::Transcript));
    }
    let id = rest.strip_suffix(".meta.json")?;
    Some((id.to_string(), SubagentFileKind::Meta))
}

/// The files under a session's `subagents/` directory.
pub trait SubagentFilesExt {
    /// Every agent transcript and meta at the top level and one level down, in a
    /// stable order.
    ///
    /// An ordinary subagent is written at the top level, but the CLI files an
    /// agent spawned by a workflow one level down
    /// (`subagents/workflows/agent-<id>.jsonl`), so that level is searched too.
    /// Every reader goes through this one walk, so no reader can miss a class of
    /// agent another one sees.
    fn subagent_files(&self) -> impl std::future::Future<Output = Vec<SubagentFile>> + Send;
}

impl SubagentFilesExt for Path {
    async fn subagent_files(&self) -> Vec<SubagentFile> {
        let dir = subagent_dir(self);
        let mut dirs = vec![dir.clone()];
        if let Ok(mut entries) = tokio::fs::read_dir(&dir).await {
            while let Ok(Some(entry)) = entries.next_entry().await {
                if entry.file_type().await.map(|kind| kind.is_dir()).unwrap_or(false) {
                    dirs.push(entry.path());
                }
            }
        }
        let mut files = Vec::new();
        for dir in dirs {
            let Ok(mut entries) = tokio::fs::read_dir(&dir).await else { continue };
            while let Ok(Some(entry)) = entries.next_entry().await {
                let name = entry.file_name().to_string_lossy().into_owned();
                let Some((agent_id, kind)) = parse_agent_file_name(&name) else {
                    continue;
                };
                files.push(SubagentFile {
                    agent_id,
                    kind,
                    path: entry.path(),
                });
            }
        }
        // Stable order, so a sweep that finds two agents replays the same way on
        // every machine.
        files.sort_by(|a, b| a.path.cmp(&b.path));
        files
    }
}

/// The transcript of one agent, wherever under `subagents/` it was written.
///
/// Normally that is the directory itself, but the CLI also files an agent under
/// a subdirectory of its own — `subagents/workflows/agent-<id>.jsonl` for one
/// spawned by a workflow — and a reader that only looks at the top level answers
/// "no such agent" for work that is sitting right there, silently skipping a
/// whole class of children. One level of subdirectory is what the CLI uses and what this searches.
pub async fn find_subagent_file(session_file: &Path, agent_id: &str) -> Option<PathBuf> {
    let file = session_file
        .subagent_files()
        .await
        .into_iter()
        .find(|file| file.kind == SubagentFileKind::Transcript && file.agent_id == agent_id)?;
    // A dangling link is not a transcript: answering with its path would turn
    // the route's 404 into an empty 200.
    tokio::fs::metadata(&file.path).await.ok().map(|_| file.path)
}
