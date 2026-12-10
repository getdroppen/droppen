//! Hardened file reading and source snapshot orchestration for Claude Code
//! `.claude.json` MCP server discovery.

use std::collections::{HashMap, HashSet};
use std::fmt;
use std::io::Read as _;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use serde_json::Value;

use droppen_instance::paths::{ClaudeRoot, Paths};

use super::classify::{classify_entry, EntryDisposition};
use super::{McpImportCandidate, McpImportCandidatesResponse, McpImportSourceInfo, McpImportSourceStatus, McpImportWarning, MAX_IMPORT_FILE_BYTES};

struct ScannedSource {
    source: ClaudeRoot,
    status: McpImportSourceStatus,
    entries: Vec<(String, EntryDisposition)>,
}

impl fmt::Debug for ScannedSource {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ScannedSource")
            .field("source", &self.source)
            .field("status", &self.status)
            .field("entry_count", &self.entries.len())
            .finish()
    }
}

/// Snapshot of both trusted Claude Code configuration files.
#[derive(Debug)]
pub(super) struct ScannedSources {
    sources: Vec<ScannedSource>,
}

impl ScannedSources {
    /// Read and classify both trusted Claude Code `.claude.json` files off the async runtime.
    pub(super) async fn load(paths: Arc<Paths>) -> Self {
        match tokio::task::spawn_blocking(move || Self::load_blocking(&paths)).await {
            Ok(scanned) => scanned,
            Err(_) => Self {
                sources: ClaudeRoot::ALL
                    .into_iter()
                    .map(|source| ScannedSource {
                        source,
                        status: McpImportSourceStatus::Unreadable,
                        entries: Vec::new(),
                    })
                    .collect(),
            },
        }
    }

    fn load_blocking(paths: &Paths) -> Self {
        let mut seen_inodes: HashSet<(u64, u64)> = HashSet::new();
        let mut sources = Vec::with_capacity(ClaudeRoot::ALL.len());
        for source in ClaudeRoot::ALL {
            let path = claude_config_path(paths, source);
            sources.push(scan_one_file(source, &path, &mut seen_inodes));
        }
        Self { sources }
    }

    /// Build the secret-free `GET /api/mcp-servers/import-candidates` response.
    pub(super) fn candidates_response(&self, existing_ids: &HashSet<String>) -> McpImportCandidatesResponse {
        let mut ids_by_source: HashMap<ClaudeRoot, HashSet<String>> = HashMap::new();
        for scanned in &self.sources {
            let set = ids_by_source.entry(scanned.source).or_default();
            for (_, disp) in &scanned.entries {
                if let EntryDisposition::Candidate(cand) = disp {
                    if !cand.suggested_id.is_empty() {
                        set.insert(cand.suggested_id.clone());
                    }
                }
            }
        }

        let mut source_infos = Vec::with_capacity(self.sources.len());
        let mut candidates = Vec::new();

        for scanned in &self.sources {
            let mut count: u32 = 0;
            for (_, disp) in &scanned.entries {
                let EntryDisposition::Candidate(cand) = disp else {
                    continue;
                };
                count = count.saturating_add(1);
                let duplicate_in_other_source = !cand.suggested_id.is_empty()
                    && ids_by_source
                        .iter()
                        .any(|(other, ids)| *other != scanned.source && ids.contains(&cand.suggested_id));
                let mut item_warnings = cand.warnings.clone();
                if duplicate_in_other_source && !item_warnings.contains(&McpImportWarning::DuplicateSource) {
                    item_warnings.push(McpImportWarning::DuplicateSource);
                }
                candidates.push(McpImportCandidate {
                    source: scanned.source,
                    raw_name: cand.display_raw_name.clone(),
                    suggested_id: cand.suggested_id.clone(),
                    suggested_enabled: cand.suggested_enabled,
                    transport: cand.transport.into(),
                    url: cand.masked_url.clone().into(),
                    header_names: cand.header_names.clone(),
                    command: cand.command.clone().into(),
                    args_count: cand.args_count.into(),
                    env_names: cand.env_names.clone(),
                    already_exists: !cand.suggested_id.is_empty() && existing_ids.contains(&cand.suggested_id),
                    duplicate_in_other_source,
                    warnings: item_warnings,
                    unsupported_reason: cand.unsupported_reason.into(),
                });
            }
            source_infos.push(McpImportSourceInfo {
                source: scanned.source,
                status: scanned.status,
                server_count: count,
            });
        }

        McpImportCandidatesResponse {
            sources: source_infos,
            candidates,
        }
    }

    pub(super) fn source_status(&self, source: ClaudeRoot) -> McpImportSourceStatus {
        self.sources
            .iter()
            .find(|s| s.source == source)
            .map_or(McpImportSourceStatus::Missing, |s| s.status)
    }

    pub(super) fn find_entry(&self, source: ClaudeRoot, raw_name: &str) -> Option<&EntryDisposition> {
        let scanned = self.sources.iter().find(|s| s.source == source)?;
        scanned.entries.iter().find(|(key, _)| key == raw_name).map(|(_, disp)| disp)
    }
}

/// Trusted `.claude.json` path for a given [`ClaudeRoot`].
fn claude_config_path(paths: &Paths, source: ClaudeRoot) -> PathBuf {
    match source {
        ClaudeRoot::Local => paths.home.join(".claude.json"),
        ClaudeRoot::Managed => paths.claude_root(ClaudeRoot::Managed).join(".claude.json"),
    }
}

enum FileReadOutcome {
    Bytes(Vec<u8>),
    Deduplicated,
    Error(McpImportSourceStatus),
}

/// Open and read one `.claude.json` file with symlink, file-type, inode-dedup, and size guardrails.
fn read_bounded_file(path: &Path, seen_inodes: &mut HashSet<(u64, u64)>) -> FileReadOutcome {
    let mut options = std::fs::OpenOptions::new();
    options.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK | libc::O_CLOEXEC);
    }

    let file = match options.open(path) {
        Ok(file) => file,
        Err(err) => return FileReadOutcome::Error(classify_open_error(&err)),
    };

    let Ok(meta) = file.metadata() else {
        return FileReadOutcome::Error(McpImportSourceStatus::Unreadable);
    };
    if !meta.is_file() {
        return FileReadOutcome::Error(McpImportSourceStatus::Unreadable);
    }

    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        if !seen_inodes.insert((meta.dev(), meta.ino())) {
            return FileReadOutcome::Deduplicated;
        }
    }
    #[cfg(not(unix))]
    {
        let _ = seen_inodes;
    }

    if meta.len() > MAX_IMPORT_FILE_BYTES {
        return FileReadOutcome::Error(McpImportSourceStatus::TooLarge);
    }

    let mut bytes = Vec::new();
    if file.take(MAX_IMPORT_FILE_BYTES + 1).read_to_end(&mut bytes).is_err() {
        return FileReadOutcome::Error(McpImportSourceStatus::Unreadable);
    }
    if (bytes.len() as u64) > MAX_IMPORT_FILE_BYTES {
        return FileReadOutcome::Error(McpImportSourceStatus::TooLarge);
    }
    FileReadOutcome::Bytes(bytes)
}

fn scan_one_file(source: ClaudeRoot, path: &Path, seen_inodes: &mut HashSet<(u64, u64)>) -> ScannedSource {
    let bytes = match read_bounded_file(path, seen_inodes) {
        FileReadOutcome::Bytes(bytes) => bytes,
        FileReadOutcome::Deduplicated => {
            return ScannedSource {
                source,
                status: McpImportSourceStatus::Ok,
                entries: Vec::new(),
            };
        }
        FileReadOutcome::Error(status) => {
            return ScannedSource {
                source,
                status,
                entries: Vec::new(),
            };
        }
    };

    let Ok(text) = std::str::from_utf8(&bytes) else {
        return ScannedSource {
            source,
            status: McpImportSourceStatus::Invalid,
            entries: Vec::new(),
        };
    };
    // Never retain or propagate `serde_json::Error` text (may quote secrets).
    let Ok(root) = serde_json::from_str::<Value>(text) else {
        return ScannedSource {
            source,
            status: McpImportSourceStatus::Invalid,
            entries: Vec::new(),
        };
    };
    let Some(root_obj) = root.as_object() else {
        return ScannedSource {
            source,
            status: McpImportSourceStatus::Invalid,
            entries: Vec::new(),
        };
    };

    let servers_map = match root_obj.get("mcpServers") {
        None | Some(Value::Null) => {
            return ScannedSource {
                source,
                status: McpImportSourceStatus::Ok,
                entries: Vec::new(),
            };
        }
        Some(Value::Object(map)) => map,
        Some(_) => {
            return ScannedSource {
                source,
                status: McpImportSourceStatus::Invalid,
                entries: Vec::new(),
            };
        }
    };

    let entries = servers_map
        .iter()
        .map(|(name, value)| (name.clone(), classify_entry(name, value)))
        .collect();
    ScannedSource {
        source,
        status: McpImportSourceStatus::Ok,
        entries,
    }
}

fn classify_open_error(err: &std::io::Error) -> McpImportSourceStatus {
    if err.kind() == std::io::ErrorKind::NotFound {
        return McpImportSourceStatus::Missing;
    }
    #[cfg(unix)]
    if err.raw_os_error() == Some(libc::ELOOP) {
        return McpImportSourceStatus::SymlinkRefused;
    }
    McpImportSourceStatus::Unreadable
}
