//! Discovery and metadata readers for Claude Code subagent sidecar files under
//! each session's `subagents/` directory.

use std::collections::HashMap;
use std::path::{Path, PathBuf};

use droppen_sessions::sidecars::{AgentEntry, SubagentMeta};

use super::subagent_cache;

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

/// Read the agent metas in one directory.
pub async fn list_agent_metas(dir: &Path) -> Vec<SubagentMeta> {
    subagent_cache::list_dir_metas(dir).await
}

/// Read the subagent metas that sit beside a session file.
pub async fn list_subagents(session_file: &Path) -> Vec<SubagentMeta> {
    let files = session_file.subagent_files().await;
    subagent_cache::list_session_metas(&files, &subagent_dir(session_file)).await
}

/// Every agent that ever wrote under a session, however deep and however filed.
///
/// [`list_subagents`] answers "which metas are here"; this answers "what work
/// exists", which is a different question in three ways that each cost a real
/// session its visibility:
///
/// * an agent with a transcript and **no meta at all** (a Skill spawns these) is
///   listed, because 800 KB of work with no sidecar is still work;
/// * an agent under a **subdirectory** of `subagents/` is listed, for the same
///   reason [`find_subagent_file`] looks there;
/// * every agent is listed **whatever its depth**, since a depth-2 child cannot
///   be reached from the main transcript by its `toolUseId` and would otherwise
///   have no entry point anywhere in the UI.
///
/// Cheap by construction — one `read_dir`, one `stat` and one small meta read
/// per agent, no transcript parsing — because it is the index a client opens
/// before deciding which child is worth loading.
pub async fn list_session_agents(session_file: &Path) -> Vec<AgentEntry> {
    let mut found: HashMap<String, AgentEntry> = HashMap::new();
    for SubagentFile { agent_id, kind, path } in session_file.subagent_files().await {
        match kind {
            SubagentFileKind::Meta => {
                let Some(meta) = subagent_cache::read_meta(&path, agent_id).await else {
                    continue;
                };
                let entry = found.entry(meta.agent_id.clone()).or_insert_with(|| AgentEntry::new(&meta.agent_id));
                entry.absorb(meta);
            }
            SubagentFileKind::Transcript => {
                // Not following the link: the entry names the agent's own file,
                // and a symlink there is described by its own stat, as a
                // directory listing describes it.
                let stat = tokio::fs::symlink_metadata(&path).await.ok();
                let entry = found.entry(agent_id.clone()).or_insert_with(|| AgentEntry::new(&agent_id));
                entry.has_transcript = true;
                entry.transcript_path = Some(path);
                entry.bytes = stat.as_ref().map(std::fs::Metadata::len).unwrap_or(0);
                entry.updated_at = stat.and_then(|stat| stat.modified().ok()).map(droppen_base::time::iso8601);
            }
        }
    }
    let mut agents: Vec<AgentEntry> = found.into_values().collect();
    // Newest work first, and stable for agents whose mtime is unreadable.
    agents.sort_by(|a, b| b.updated_at.cmp(&a.updated_at).then_with(|| a.agent_id.cmp(&b.agent_id)));
    agents
}

/// The metas describing the children of the transcript being parsed.
///
/// Two different questions behind one name: for a session file it is "which
/// agents did this session spawn", answered by the metas under its own
/// `subagents/` directory; for a subagent's file it is "which agents did *this
/// agent* spawn", answered by the metas beside it that name it as their parent.
pub(super) async fn agent_metas_for(file_path: &Path, sidechain: bool) -> Vec<SubagentMeta> {
    if !sidechain {
        return list_subagents(file_path).await;
    }
    let name = file_path.file_name().map(|name| name.to_string_lossy().into_owned());
    let Some(me) = name
        .as_deref()
        .and_then(|name| name.strip_prefix("agent-"))
        .and_then(|name| name.strip_suffix(".jsonl"))
    else {
        return vec![];
    };
    let Some(dir) = file_path.parent() else { return vec![] };
    list_agent_metas(dir)
        .await
        .into_iter()
        .filter(|meta| meta.parent_agent_id.as_deref() == Some(me))
        .collect()
}
