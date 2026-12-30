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

const ARCHIVE_EXISTS_MSG: &str = "an archived transcript for this session already exists";
const UNARCHIVE_EXISTS_MSG: &str = "an active transcript for this session already exists";

/// Move `from` into `to` without overwriting an existing destination
/// (creating `to`'s parent directory) and stamp `to`'s mtime to
/// `SystemTime::now()` so `purge_archived` measures age from the archive
/// instant rather than the session's last edit.
///
/// Fails with [`std::io::ErrorKind::AlreadyExists`] if `to` already exists and
/// refers to a different file, leaving both files untouched on disk. If `from`
/// and `to` are hard links to the same underlying file (`dev`, `ino` equal with
/// `ino != 0`, `nlink >= 2`, and matching size and mtime), unlinks `from` and
/// succeeds.
pub async fn archive_file(from: &Path, to: &Path) -> std::io::Result<()> {
    if let Some(parent) = to.parent() {
        tokio::fs::create_dir_all(parent).await?;
    }
    rename_no_replace(from, to, ARCHIVE_EXISTS_MSG).await?;
    let path = to.to_path_buf();
    let _ = tokio::task::spawn_blocking(move || {
        if let Ok(file) = std::fs::OpenOptions::new().write(true).open(&path) {
            let _ = file.set_modified(SystemTime::now());
        }
    })
    .await;
    Ok(())
}

/// Move an archived transcript back to its active path without overwriting an
/// existing active file.
///
/// Fails with [`std::io::ErrorKind::AlreadyExists`] if `to` already exists and
/// refers to a different file, leaving both files untouched on disk. If `from`
/// and `to` are hard links to the same underlying file (`dev`, `ino` equal with
/// `ino != 0`, `nlink >= 2`, and matching size and mtime), unlinks `from` and
/// succeeds.
pub async fn unarchive_file(from: &Path, to: &Path) -> std::io::Result<()> {
    rename_no_replace(from, to, UNARCHIVE_EXISTS_MSG).await
}

/// Return whether `from` and `to` are two distinct hard links to the same
/// underlying file (`dev` and `ino` equal with `ino != 0`, `nlink >= 2`, and
/// matching size and modification time).
///
/// Returns `false` if any attribute cannot be read or on non-Unix platforms,
/// so callers fail closed and treat ambiguous pairs as distinct files.
pub async fn is_same_hard_linked_file(from: &Path, to: &Path) -> bool {
    let from = from.to_path_buf();
    let to = to.to_path_buf();
    tokio::task::spawn_blocking(move || same_hard_linked_file(&from, &to))
        .await
        .unwrap_or(false)
}

async fn rename_no_replace(from: &Path, to: &Path, exists_message: &'static str) -> std::io::Result<()> {
    let from = from.to_path_buf();
    let to = to.to_path_buf();
    tokio::task::spawn_blocking(move || rename_no_replace_sync(&from, &to, exists_message))
        .await
        .map_err(|error| std::io::Error::other(format!("rename task failed: {error}")))?
}

fn rename_no_replace_sync(from: &Path, to: &Path, exists_message: &'static str) -> std::io::Result<()> {
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    {
        use std::ffi::CString;
        use std::os::unix::ffi::OsStrExt;

        let src = CString::new(from.as_os_str().as_bytes())
            .map_err(|_| std::io::Error::new(std::io::ErrorKind::InvalidInput, "source path contains interior NUL"))?;
        let dst = CString::new(to.as_os_str().as_bytes())
            .map_err(|_| std::io::Error::new(std::io::ErrorKind::InvalidInput, "destination path contains interior NUL"))?;
        if rename_noreplace_raw(&src, &dst) == 0 {
            return Ok(());
        }
        let err = std::io::Error::last_os_error();
        if err.kind() == std::io::ErrorKind::AlreadyExists {
            if same_hard_linked_file(from, to) {
                return unlink_source_after_link(from, |path| std::fs::remove_file(path));
            }
            return Err(std::io::Error::new(std::io::ErrorKind::AlreadyExists, exists_message));
        }
        if !is_noreplace_unsupported(&err) {
            return Err(err);
        }
    }
    link_and_unlink_no_replace(from, to, exists_message)
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
fn is_noreplace_unsupported(err: &std::io::Error) -> bool {
    err.raw_os_error()
        .is_some_and(|code| code == libc::ENOSYS || code == libc::EOPNOTSUPP || code == libc::ENOTSUP || code == libc::EINVAL)
}

#[cfg(target_os = "linux")]
fn rename_noreplace_raw(src: &std::ffi::CStr, dst: &std::ffi::CStr) -> libc::c_int {
    // SAFETY: `src` and `dst` are valid NUL-terminated C strings; `renameat2`
    // with `RENAME_NOREPLACE` atomically fails with `EEXIST` if `dst` exists.
    unsafe { libc::renameat2(libc::AT_FDCWD, src.as_ptr(), libc::AT_FDCWD, dst.as_ptr(), libc::RENAME_NOREPLACE) }
}

#[cfg(target_os = "macos")]
fn rename_noreplace_raw(src: &std::ffi::CStr, dst: &std::ffi::CStr) -> libc::c_int {
    // SAFETY: `src` and `dst` are valid NUL-terminated C strings; `renamex_np`
    // with `RENAME_EXCL` atomically fails with `EEXIST` if `dst` exists.
    unsafe { libc::renamex_np(src.as_ptr(), dst.as_ptr(), libc::RENAME_EXCL) }
}

#[cfg(unix)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct FileIdentity {
    dev: u64,
    ino: u64,
    nlink: u64,
    size: u64,
    modified: SystemTime,
}

#[cfg(unix)]
impl FileIdentity {
    fn from_metadata(meta: &std::fs::Metadata) -> Option<Self> {
        use std::os::unix::fs::MetadataExt;
        Some(Self {
            dev: meta.dev(),
            ino: meta.ino(),
            nlink: meta.nlink(),
            size: meta.len(),
            modified: meta.modified().ok()?,
        })
    }

    fn same_hard_linked(self, other: Self) -> bool {
        self.ino != 0
            && self.dev == other.dev
            && self.ino == other.ino
            && self.nlink >= 2
            && other.nlink >= 2
            && self.size == other.size
            && self.modified == other.modified
    }
}

#[cfg(unix)]
fn same_hard_linked_file(from: &Path, to: &Path) -> bool {
    let (Ok(from_meta), Ok(to_meta)) = (std::fs::symlink_metadata(from), std::fs::symlink_metadata(to)) else {
        return false;
    };
    let (Some(from_id), Some(to_id)) = (FileIdentity::from_metadata(&from_meta), FileIdentity::from_metadata(&to_meta)) else {
        return false;
    };
    from_id.same_hard_linked(to_id)
}

#[cfg(not(unix))]
fn same_hard_linked_file(_from: &Path, _to: &Path) -> bool {
    false
}

fn link_and_unlink_no_replace(from: &Path, to: &Path, exists_message: &'static str) -> std::io::Result<()> {
    link_and_unlink_no_replace_with(from, to, exists_message, |path| std::fs::remove_file(path))
}

/// Fallback non-overwriting move via `hard_link` + source unlink.
///
/// Never deletes `to` if unlinking `from` fails: on network filesystems a
/// failed unlink (`EIO`, `ESTALE`, or a retried `ENOENT`) may have already
/// removed `from`, so deleting `to` would destroy the only remaining copy.
/// When `from` is already gone (`NotFound`), the move succeeded; on any other
/// error both paths are left intact so a retry can finish by recognizing the
/// shared hard-linked inode.
fn link_and_unlink_no_replace_with(
    from: &Path,
    to: &Path,
    exists_message: &'static str,
    remove_source: impl FnOnce(&Path) -> std::io::Result<()>,
) -> std::io::Result<()> {
    if let Err(err) = std::fs::hard_link(from, to) {
        if err.kind() == std::io::ErrorKind::AlreadyExists {
            if same_hard_linked_file(from, to) {
                return unlink_source_after_link(from, remove_source);
            }
            return Err(std::io::Error::new(std::io::ErrorKind::AlreadyExists, exists_message));
        }
        return Err(err);
    }
    unlink_source_after_link(from, remove_source)
}

fn unlink_source_after_link(from: &Path, remove_source: impl FnOnce(&Path) -> std::io::Result<()>) -> std::io::Result<()> {
    match remove_source(from) {
        Ok(()) => Ok(()),
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(err) => Err(err),
    }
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

    #[tokio::test]
    async fn archive_file_refuses_to_overwrite_existing_archived_file() {
        let dir = tempfile::tempdir().expect("tempdir");
        let active = dir.path().join("sess.jsonl");
        let archived = dir.path().join("archived").join("sess.jsonl");
        tokio::fs::create_dir_all(archived.parent().unwrap()).await.unwrap();
        let active_bytes = b"{\"type\":\"session\",\"text\":\"active\"}\n";
        let archived_bytes = b"{\"type\":\"session\",\"text\":\"original-archived\"}\n";
        tokio::fs::write(&active, active_bytes).await.unwrap();
        tokio::fs::write(&archived, archived_bytes).await.unwrap();

        let err = archive_file(&active, &archived)
            .await
            .expect_err("archive_file must refuse to overwrite an existing archived transcript");
        assert_eq!(err.kind(), std::io::ErrorKind::AlreadyExists, "unexpected error: {err}");
        assert!(
            err.to_string().contains("archived"),
            "error should explain that an archived copy already exists: {err}"
        );
        assert_eq!(tokio::fs::read(&active).await.unwrap(), active_bytes);
        assert_eq!(tokio::fs::read(&archived).await.unwrap(), archived_bytes);
    }

    #[tokio::test]
    async fn unarchive_file_refuses_to_overwrite_existing_active_file() {
        let dir = tempfile::tempdir().expect("tempdir");
        let active = dir.path().join("sess.jsonl");
        let archived = dir.path().join("archived").join("sess.jsonl");
        tokio::fs::create_dir_all(archived.parent().unwrap()).await.unwrap();
        let active_bytes = b"{\"type\":\"session\",\"text\":\"active\"}\n";
        let archived_bytes = b"{\"type\":\"session\",\"text\":\"original-archived\"}\n";
        tokio::fs::write(&active, active_bytes).await.unwrap();
        tokio::fs::write(&archived, archived_bytes).await.unwrap();

        let err = unarchive_file(&archived, &active)
            .await
            .expect_err("unarchive_file must refuse to overwrite an existing active transcript");
        assert_eq!(err.kind(), std::io::ErrorKind::AlreadyExists, "unexpected error: {err}");
        assert_eq!(tokio::fs::read(&active).await.unwrap(), active_bytes);
        assert_eq!(tokio::fs::read(&archived).await.unwrap(), archived_bytes);
    }

    #[tokio::test]
    async fn archive_and_unarchive_complete_when_destination_is_same_hard_linked_file() {
        let dir = tempfile::tempdir().expect("tempdir");
        let active = dir.path().join("sess.jsonl");
        let archived = dir.path().join("archived").join("sess.jsonl");
        tokio::fs::create_dir_all(archived.parent().unwrap()).await.unwrap();
        let bytes = b"{\"type\":\"session\",\"text\":\"shared-inode\"}\n";
        tokio::fs::write(&active, bytes).await.unwrap();

        // Archive direction: active and archived are hard links to the same file.
        std::fs::hard_link(&active, &archived).unwrap();
        archive_file(&active, &archived)
            .await
            .expect("archive_file must finish moving when destination is same hard-linked file");
        assert!(!active.exists(), "source link must be removed");
        assert_eq!(tokio::fs::read(&archived).await.unwrap(), bytes);

        // Unarchive direction: archived and active are hard links to the same file.
        std::fs::hard_link(&archived, &active).unwrap();
        unarchive_file(&archived, &active)
            .await
            .expect("unarchive_file must finish moving when destination is same hard-linked file");
        assert!(!archived.exists(), "archived link must be removed");
        assert_eq!(tokio::fs::read(&active).await.unwrap(), bytes);
    }

    #[cfg(unix)]
    #[test]
    fn same_hard_linked_identity_requires_nonzero_inode_links_size_and_mtime() {
        let now = SystemTime::UNIX_EPOCH + std::time::Duration::from_secs(1_700_000_000);
        let base = FileIdentity {
            dev: 7,
            ino: 42,
            nlink: 2,
            size: 128,
            modified: now,
        };
        assert!(base.same_hard_linked(base));
        assert!(!FileIdentity { ino: 0, ..base }.same_hard_linked(FileIdentity { ino: 0, ..base }));
        assert!(!base.same_hard_linked(FileIdentity { dev: 8, ..base }));
        assert!(!base.same_hard_linked(FileIdentity { ino: 43, ..base }));
        assert!(!FileIdentity { nlink: 1, ..base }.same_hard_linked(base));
        assert!(!base.same_hard_linked(FileIdentity { nlink: 1, ..base }));
        assert!(!base.same_hard_linked(FileIdentity { size: 129, ..base }));
        assert!(!base.same_hard_linked(FileIdentity {
            modified: now + std::time::Duration::from_secs(1),
            ..base
        }));
        let dir = tempfile::tempdir().expect("tempdir");
        let existing = dir.path().join("exists.jsonl");
        std::fs::write(&existing, b"ok\n").unwrap();
        assert!(!same_hard_linked_file(&existing, &dir.path().join("missing.jsonl")));
    }

    #[test]
    fn fallback_move_refuses_different_existing_destination_in_both_directions() {
        let dir = tempfile::tempdir().expect("tempdir");
        let active = dir.path().join("sess.jsonl");
        let archived = dir.path().join("archived").join("sess.jsonl");
        std::fs::create_dir_all(archived.parent().unwrap()).unwrap();
        let active_bytes = b"{\"type\":\"session\",\"text\":\"active\"}\n";
        let archived_bytes = b"{\"type\":\"session\",\"text\":\"archived\"}\n";
        std::fs::write(&active, active_bytes).unwrap();
        std::fs::write(&archived, archived_bytes).unwrap();

        let arch_err = link_and_unlink_no_replace(&active, &archived, ARCHIVE_EXISTS_MSG)
            .expect_err("fallback archive must refuse overwriting distinct file");
        assert_eq!(arch_err.kind(), std::io::ErrorKind::AlreadyExists);
        assert!(arch_err.to_string().contains("archived"), "unexpected error: {arch_err}");
        assert_eq!(std::fs::read(&active).unwrap(), active_bytes);
        assert_eq!(std::fs::read(&archived).unwrap(), archived_bytes);

        let unarch_err = link_and_unlink_no_replace(&archived, &active, UNARCHIVE_EXISTS_MSG)
            .expect_err("fallback unarchive must refuse overwriting distinct file");
        assert_eq!(unarch_err.kind(), std::io::ErrorKind::AlreadyExists);
        assert!(unarch_err.to_string().contains("active"), "unexpected error: {unarch_err}");
        assert_eq!(std::fs::read(&active).unwrap(), active_bytes);
        assert_eq!(std::fs::read(&archived).unwrap(), archived_bytes);
    }

    #[test]
    fn fallback_move_completes_when_destination_is_same_hard_linked_file_in_both_directions() {
        let dir = tempfile::tempdir().expect("tempdir");
        let active = dir.path().join("sess.jsonl");
        let archived = dir.path().join("archived").join("sess.jsonl");
        std::fs::create_dir_all(archived.parent().unwrap()).unwrap();
        let bytes = b"{\"type\":\"session\",\"text\":\"half-moved\"}\n";
        std::fs::write(&active, bytes).unwrap();

        // Single link (same path) must be refused and kept intact.
        let same_path_err = link_and_unlink_no_replace(&active, &active, ARCHIVE_EXISTS_MSG)
            .expect_err("fallback move must refuse same path with nlink == 1");
        assert_eq!(same_path_err.kind(), std::io::ErrorKind::AlreadyExists);
        assert_eq!(std::fs::read(&active).unwrap(), bytes);

        // Archive direction.
        std::fs::hard_link(&active, &archived).unwrap();
        link_and_unlink_no_replace(&active, &archived, ARCHIVE_EXISTS_MSG).expect("fallback archive completes");
        assert!(!active.exists());
        assert_eq!(std::fs::read(&archived).unwrap(), bytes);

        // Unarchive direction.
        std::fs::hard_link(&archived, &active).unwrap();
        link_and_unlink_no_replace(&archived, &active, UNARCHIVE_EXISTS_MSG).expect("fallback unarchive completes");
        assert!(!archived.exists());
        assert_eq!(std::fs::read(&active).unwrap(), bytes);
    }

    #[test]
    fn fallback_move_keeps_both_files_when_source_unlink_fails_and_source_remains() {
        for (msg, direction) in [(ARCHIVE_EXISTS_MSG, "archive"), (UNARCHIVE_EXISTS_MSG, "unarchive")] {
            let dir = tempfile::tempdir().expect("tempdir");
            let from = dir.path().join("from.jsonl");
            let to = dir.path().join("to.jsonl");
            let bytes = format!("{{\"direction\":\"{direction}\"}}\n").into_bytes();
            std::fs::write(&from, &bytes).unwrap();

            let err = link_and_unlink_no_replace_with(&from, &to, msg, |_| {
                Err(std::io::Error::from_raw_os_error(libc::EIO))
            })
            .expect_err("non-NotFound unlink error must propagate");
            assert_eq!(err.raw_os_error(), Some(libc::EIO), "{direction}: unexpected error {err}");
            assert_eq!(std::fs::read(&from).unwrap(), bytes, "{direction}: source must remain intact");
            assert_eq!(std::fs::read(&to).unwrap(), bytes, "{direction}: destination must never be deleted");

            // A subsequent retry finishes cleanly because both links share the same inode.
            link_and_unlink_no_replace(&from, &to, msg).expect("retry after unlink failure must recover");
            assert!(!from.exists(), "{direction}: retry must unlink source");
            assert_eq!(std::fs::read(&to).unwrap(), bytes, "{direction}: destination intact after retry");
        }
    }

    #[test]
    fn fallback_move_handles_unlink_not_found_and_unlink_error_after_removal() {
        for (msg, direction) in [(ARCHIVE_EXISTS_MSG, "archive"), (UNARCHIVE_EXISTS_MSG, "unarchive")] {
            // Case 1: source was already removed and unlink reports ENOENT -> treat as success.
            let dir = tempfile::tempdir().expect("tempdir");
            let from = dir.path().join("from.jsonl");
            let to = dir.path().join("to.jsonl");
            let bytes = format!("{{\"case\":\"not-found\",\"direction\":\"{direction}\"}}\n").into_bytes();
            std::fs::write(&from, &bytes).unwrap();

            link_and_unlink_no_replace_with(&from, &to, msg, |path| {
                std::fs::remove_file(path)?;
                Err(std::io::Error::from_raw_os_error(libc::ENOENT))
            })
            .expect("NotFound after hard_link means source is already gone and move succeeded");
            assert!(!from.exists(), "{direction}: source is gone");
            assert_eq!(std::fs::read(&to).unwrap(), bytes, "{direction}: destination must remain intact");

            // Case 2: source was removed on disk but unlink reports EIO (e.g. lost NFS reply)
            // -> propagate error, NEVER delete destination!
            let dir2 = tempfile::tempdir().expect("tempdir");
            let from2 = dir2.path().join("from.jsonl");
            let to2 = dir2.path().join("to.jsonl");
            let bytes2 = format!("{{\"case\":\"eio-after-unlink\",\"direction\":\"{direction}\"}}\n").into_bytes();
            std::fs::write(&from2, &bytes2).unwrap();

            let err = link_and_unlink_no_replace_with(&from2, &to2, msg, |path| {
                std::fs::remove_file(path)?;
                Err(std::io::Error::from_raw_os_error(libc::EIO))
            })
            .expect_err("EIO must propagate");
            assert_eq!(err.raw_os_error(), Some(libc::EIO), "{direction}: unexpected error {err}");
            assert!(!from2.exists(), "{direction}: source was already removed");
            assert_eq!(
                std::fs::read(&to2).unwrap(),
                bytes2,
                "{direction}: destination must survive unlink error even after source disappeared"
            );
        }
    }

    #[cfg(any(target_os = "linux", target_os = "macos"))]
    #[test]
    fn noreplace_unsupported_classifies_all_four_os_errors() {
        for code in [libc::ENOSYS, libc::EOPNOTSUPP, libc::ENOTSUP, libc::EINVAL] {
            let err = std::io::Error::from_raw_os_error(code);
            assert!(is_noreplace_unsupported(&err), "errno {code} must trigger fallback");
        }
        for code in [libc::EEXIST, libc::ENOENT, libc::EACCES, libc::EIO] {
            let err = std::io::Error::from_raw_os_error(code);
            assert!(!is_noreplace_unsupported(&err), "errno {code} must not trigger fallback");
        }
    }
}
