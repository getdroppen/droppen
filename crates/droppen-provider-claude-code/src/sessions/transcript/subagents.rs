//! Metadata readers and session-agent listings for Claude Code subagents.

use std::collections::HashMap;
use std::path::Path;

use droppen_sessions::sidecars::{AgentEntry, SubagentMeta};

use super::subagent_cache;
#[cfg(doc)]
use super::subagent_files::find_subagent_file;
use super::subagent_files::{subagent_dir, SubagentFile, SubagentFileKind, SubagentFilesExt};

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
