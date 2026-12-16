//! Where Claude sessions are on disk: listing and counting both roots
//! ([`list_claude_sessions`]), and finding one session's transcript by id
//! ([`find_claude_session`], [`probe_in_root`]).

use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::PathBuf;
use std::sync::{LazyLock, Mutex};

use super::archive;
use super::summary::{summarize_file, FinishExt};
use crate::claude_roots;
use droppen_instance::paths::{ClaudeRoot, Paths};
use droppen_sessions::SessionSummary;

/// Ids the user archived out of the list.
pub async fn archived_ids(paths: &Paths) -> HashSet<String> {
    archive::archived_ids(paths)
}

/// Every `<uuid>.jsonl` under one root's projects directory.
async fn root_transcripts(paths: &Paths, root: ClaudeRoot) -> Vec<(PathBuf, String)> {
    let Ok(mut project_dirs) = tokio::fs::read_dir(claude_roots::ClaudeRoots::of(paths).projects_dir(root)).await else {
        return vec![];
    };
    let mut files = Vec::new();
    while let Ok(Some(project)) = project_dirs.next_entry().await {
        let Ok(mut entries) = tokio::fs::read_dir(project.path()).await else {
            continue;
        };
        while let Ok(Some(entry)) = entries.next_entry().await {
            let name = entry.file_name().to_string_lossy().into_owned();
            let Some(id) = name.strip_suffix(".jsonl") else { continue };
            files.push((entry.path(), id.to_string()));
        }
    }
    files
}

/// Lightweight count of non-archived Claude sessions across both roots,
/// without reading transcripts or probing live CLI processes.
pub async fn count_claude_sessions(paths: &Paths) -> usize {
    let archived = archived_ids(paths).await;
    let mut ids: HashSet<String> = HashSet::new();
    for root in ClaudeRoot::ALL {
        for (_path, id) in root_transcripts(paths, root).await {
            if !archived.contains(&id) {
                ids.insert(id);
            }
        }
    }
    ids.len()
}

/// Every non-archived Claude session in either root, with live-process status
/// and account bindings applied.
///
/// `bindings` is the `sessionAccounts` map from the account store; it is passed
/// in rather than read here so session discovery keeps no dependency on the
/// account subsystem's caching.
pub async fn list_claude_sessions(paths: &Paths, bindings: &BTreeMap<String, String>) -> Vec<SessionSummary> {
    list_claude_sessions_filtered(paths, bindings, false).await
}

/// Every archived Claude session still present on disk in either root.
pub async fn list_archived_claude_sessions(paths: &Paths, bindings: &BTreeMap<String, String>) -> Vec<SessionSummary> {
    list_claude_sessions_filtered(paths, bindings, true).await
}

async fn list_claude_sessions_filtered(
    paths: &Paths,
    bindings: &BTreeMap<String, String>,
    only_archived: bool,
) -> Vec<SessionSummary> {
    // [`summarize_file`] takes a path and no instance, because a transcript is a
    // file on this machine and belongs to nobody here. This is where the index
    // it writes into is named — on the way past, by the caller that does hold a
    // `Paths`. See [`droppen_sessions::index::current`].
    droppen_sessions::index::install(paths);
    let archived = archived_ids(paths).await;

    // Ids are uuids, so a collision across roots means one file was copied by
    // hand. The managed copy wins: it is the one remote-hand knows how to spawn.
    let mut by_id: HashMap<String, SessionSummary> = HashMap::new();
    let mut order: Vec<String> = Vec::new();
    for root in ClaudeRoot::ALL {
        for (path, id) in root_transcripts(paths, root).await {
            if archived.contains(&id) != only_archived {
                continue;
            }
            let Ok(summary) = summarize_file(&path, &id, root).await else { continue };
            if let Some(previous) = by_id.get(&id) {
                warn_duplicate(&id, &previous.file_path, &summary.file_path);
            } else {
                order.push(id.clone());
            }
            by_id.insert(id, summary);
        }
    }

    let mut summaries: Vec<SessionSummary> = order.into_iter().filter_map(|id| by_id.remove(&id)).collect();
    for summary in &mut summaries {
        summary.account_id = bindings.get(&summary.id).cloned();
    }
    summaries.finish(paths).await;
    summaries
}

/// Ids already reported as living in both roots, so the warning stays a one-off.
static WARNED_DUPLICATES: LazyLock<Mutex<HashSet<String>>> = LazyLock::new(|| Mutex::new(HashSet::new()));

fn warn_duplicate(id: &str, previous: &str, winner: &str) {
    // The global feed re-lists every few seconds; one line per id is plenty.
    if WARNED_DUPLICATES.lock().expect("duplicate warnings poisoned").insert(id.to_string()) {
        tracing::warn!(%id, %winner, %previous, "claude session exists in both roots; using the managed copy");
    }
}

/// A located transcript and the config root it belongs to.
#[derive(Debug, Clone)]
pub struct ClaudeSessionFile {
    /// Absolute path of the transcript.
    pub file_path: PathBuf,
    /// Which root it was found in.
    pub root: ClaudeRoot,
}

/// Locate a session's transcript by id, managed root first.
///
/// Anything that is not a plain file name is rejected outright, so an id can
/// never walk out of the projects directory. Managed wins ties for the same
/// reason it wins in the list: it is the copy remote-hand knows how to spawn.
pub async fn find_claude_session(paths: &Paths, id: &str) -> Option<ClaudeSessionFile> {
    if archived_ids(paths).await.contains(id) {
        return None;
    }
    for root in [ClaudeRoot::Managed, ClaudeRoot::Local] {
        if let Some(file_path) = find_in_root(paths, root, id).await {
            return Some(ClaudeSessionFile { file_path, root });
        }
    }
    None
}

/// Whether an id can name a transcript file at all.
///
/// Anything that is not a plain file name is rejected outright, so an id can
/// never walk out of a projects directory. Dots are tolerated *inside* a name —
/// the CLIs have never minted one, but a lookup that refused would 404 a session
/// the user can see — while a name made only of dots is refused, because
/// `<project>/<id>` for `id = ".."` is the projects directory itself. That is
/// not a hypothetical: everything that strips `.jsonl` off a located path and
/// treats the remainder as this session's own directory would then be handed a
/// directory holding every session there is.
///
/// An id that becomes a *directory* of its own is held to the stricter
/// [`droppen_sessions::reference::is_path_segment_id`] instead.
pub fn is_session_id(id: &str) -> bool {
    !id.is_empty() && !id.bytes().all(|b| b == b'.') && id.chars().all(|c| c.is_alphanumeric() || c == '_' || c == '.' || c == '-')
}

/// Three-state probe of one *named* Claude root for session `id`'s transcript
/// file (`<projects>/<project>/<id>.jsonl`).
///
/// Unlike [`find_in_root`], distinguishes a confirmed absence
/// ([`droppen_sessions::DiskPresence::Missing`]) from a filesystem read error
/// ([`droppen_sessions::DiskPresence::Error`]) so boot-time orphan pruning
/// never deletes metadata or ownership entries when a root is unreadable.
///
/// The archive list is deliberately not consulted: discovery layers the hiding
/// rule on top, while orphan pruning checks raw file presence.
pub async fn probe_in_root(paths: &Paths, root: ClaudeRoot, id: &str) -> droppen_sessions::DiskPresence {
    if !is_session_id(id) {
        return droppen_sessions::DiskPresence::Missing;
    }
    let projects_dir = claude_roots::ClaudeRoots::of(paths).projects_dir(root);
    let mut project_dirs = match tokio::fs::read_dir(&projects_dir).await {
        Ok(dirs) => dirs,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            return droppen_sessions::DiskPresence::Missing;
        }
        Err(error) => {
            tracing::warn!(
                path = %projects_dir.display(),
                session = %id,
                %error,
                "failed to read Claude projects directory; treating transcript as present"
            );
            return droppen_sessions::DiskPresence::Error;
        }
    };
    let mut had_error = false;
    loop {
        match project_dirs.next_entry().await {
            Ok(Some(project)) => {
                let candidate = project.path().join(format!("{id}.jsonl"));
                match tokio::fs::metadata(&candidate).await {
                    Ok(_) => return droppen_sessions::DiskPresence::Present,
                    Err(error)
                        if error.kind() == std::io::ErrorKind::NotFound
                            || error.kind() == std::io::ErrorKind::NotADirectory =>
                    {
                        // A stray regular file inside `projects/` (e.g. `.DS_Store`)
                        // produces `ENOTDIR` when stating `<file>/<id>.jsonl`; that is
                        // not a root read error.
                    }
                    Err(error) => {
                        tracing::warn!(
                            path = %candidate.display(),
                            session = %id,
                            %error,
                            "failed to stat Claude transcript candidate; treating transcript as present"
                        );
                        had_error = true;
                    }
                }
            }
            Ok(None) => break,
            Err(error) => {
                tracing::warn!(
                    path = %projects_dir.display(),
                    session = %id,
                    %error,
                    "failed while iterating Claude projects directory; treating transcript as present"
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

/// Three-state probe across both Managed and Local Claude roots.
pub(super) async fn claude_disk_presence(paths: &Paths, id: &str) -> droppen_sessions::DiskPresence {
    let managed = probe_in_root(paths, ClaudeRoot::Managed, id).await;
    if managed == droppen_sessions::DiskPresence::Present {
        return droppen_sessions::DiskPresence::Present;
    }
    managed.or(probe_in_root(paths, ClaudeRoot::Local, id).await)
}

/// A session's transcript in one *named* root, ignoring the other.
///
/// The archive list is deliberately not consulted: this answers "is the file
/// there", which is what discovery and continuation need. Discovery layers the
/// hiding rule on top; boot pruning uses [`probe_in_root`] so filesystem errors
/// are never treated as confirmed absence.
pub async fn find_in_root(paths: &Paths, root: ClaudeRoot, id: &str) -> Option<PathBuf> {
    if !is_session_id(id) {
        return None;
    }
    let mut project_dirs = tokio::fs::read_dir(claude_roots::ClaudeRoots::of(paths).projects_dir(root)).await.ok()?;
    while let Ok(Some(project)) = project_dirs.next_entry().await {
        let candidate = project.path().join(format!("{id}.jsonl"));
        if tokio::fs::metadata(&candidate).await.is_ok() {
            return Some(candidate);
        }
    }
    None
}

/// Just the path of [`find_claude_session`].
pub async fn find_claude_session_file(paths: &Paths, id: &str) -> Option<PathBuf> {
    Some(find_claude_session(paths, id).await?.file_path)
}

/// Locate a Claude Code session's `.jsonl` transcript file on disk even if the
/// session is archived. Used by resident drivers when inspecting stale archived
/// transcripts or corroborating background work.
pub(crate) async fn find_claude_session_file_including_archived(paths: &Paths, id: &str) -> Option<PathBuf> {
    for root in [ClaudeRoot::Managed, ClaudeRoot::Local] {
        if let Some(file_path) = find_in_root(paths, root, id).await {
            return Some(file_path);
        }
    }
    None
}

/// One session's row, with live status applied, or `None` when it is gone.
pub async fn load_claude_summary(paths: &Paths, id: &str) -> Option<SessionSummary> {
    droppen_sessions::index::install(paths);
    let found = find_claude_session(paths, id).await?;
    let mut summary = summarize_file(&found.file_path, id, found.root).await.ok()?;
    std::slice::from_mut(&mut summary).finish(paths).await;
    Some(summary)
}
