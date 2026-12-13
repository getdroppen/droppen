//! Read-only discovery and server-side import of extra MCP servers from
//! Claude Code configuration files (`.claude.json`).
//!
//! Security boundaries enforced here:
//! * **Fixed trusted sources only**: scans only `paths.home/.claude.json`
//!   (`local`) and `paths.claude_root(Managed)/.claude.json` (`managed`), in
//!   `ClaudeRoot::ALL` order, deduplicated by `(dev, ino)` on Unix. Never reads
//!   process `CLAUDE_CONFIG_DIR`, `~/.claude/.claude.json`, project-level
//!   `.mcp.json`, or `projects.*` entries.
//! * **Hardened file I/O**: files are opened off the async runtime with
//!   `O_NOFOLLOW | O_NONBLOCK | O_CLOEXEC`, verified as regular files via
//!   `fstat`, and bounded to [`MAX_IMPORT_FILE_BYTES`] (8 MiB) via both
//!   metadata and `Read::take`.
//! * **Zero credential echo**: discovery returns only `headerNames`,
//!   `envNames`, query-masked URLs (strictly after `validate_url` succeeds),
//!   and `argsCount` (never raw `args`, raw error messages, or local file
//!   paths). Import accepts only `(source, rawName)` selectors and re-reads
//!   the trusted file on the server.
//! * **Loop prevention**: built-in `droppen-agents` / `droppen_agents`,
//!   self-invoking `droppen mcp-agents|mcp-bridge` commands, and loopback
//!   `/api/mcp-proxy/` URLs are hard-skipped from candidates and refused with
//!   `400` if requested directly.

mod classify;
mod scan;

use std::collections::HashSet;
use std::sync::Arc;

use futures_util::stream::{self, StreamExt};
use gotcha::Schematic;
use serde::{Deserialize, Serialize};

use droppen_http::error::ApiError;
use droppen_http::openapi_ext::Optional;
use droppen_instance::paths::{ClaudeRoot, Paths};

use super::check::check_server;
use super::redact::Redactor;
use super::routes::{attachment_change, record_mcp_audit, record_mcp_check_audit, renew_in_background, McpCaller, McpState};
use super::store::{
    validate_agents, validate_server_id, McpServer, McpServerCheck, McpServerInfo, McpServerUpdate, McpTransport, StoreError, MAX_NAME, MAX_SERVERS,
    RESERVED_SERVER_ID,
};

use classify::{is_reserved_raw_name, suggest_id, EntryDisposition, RawServer, RawTransport};
use scan::ScannedSources;

/// Hard upper bound on a `.claude.json` file read during MCP import (8 MiB).
pub const MAX_IMPORT_FILE_BYTES: u64 = 8 * 1024 * 1024;
/// Maximum byte length of a Claude Code `mcpServers` entry key.
pub const MAX_IMPORT_RAW_NAME: usize = 128;
/// Maximum number of servers checked concurrently after a batch import.
const CHECK_CONCURRENCY: usize = 4;

/// Outcome of reading one trusted Claude Code configuration file.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Schematic)]
#[serde(rename_all = "snake_case")]
pub enum McpImportSourceStatus {
    /// File parsed as a valid JSON object (may contain zero servers).
    Ok,
    /// File does not exist.
    Missing,
    /// File could not be opened or is not a regular file (for example a FIFO or directory).
    Unreadable,
    /// File is not valid UTF-8, not valid JSON, or has an invalid `mcpServers` shape.
    Invalid,
    /// File exceeds [`MAX_IMPORT_FILE_BYTES`].
    TooLarge,
    /// Final `.claude.json` path is a symbolic link and was refused.
    SymlinkRefused,
}

impl McpImportSourceStatus {
    const fn failure_reason(self) -> &'static str {
        match self {
            Self::Ok => "ok",
            Self::Missing => "source_missing",
            Self::Unreadable => "source_unreadable",
            Self::Invalid => "source_invalid",
            Self::TooLarge => "source_too_large",
            Self::SymlinkRefused => "source_symlink_refused",
        }
    }
}

/// Summary of one scanned Claude Code configuration source (never includes paths).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Schematic)]
#[serde(rename_all = "camelCase")]
pub struct McpImportSourceInfo {
    /// Which trusted Claude Code root was scanned (`local` or `managed`).
    pub source: ClaudeRoot,
    /// Outcome of opening and parsing this source file.
    pub status: McpImportSourceStatus,
    /// Number of non-skipped candidate entries discovered in this source.
    pub server_count: u32,
}

/// Non-blocking warning surfaced for an importable candidate.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Schematic)]
#[serde(rename_all = "snake_case")]
pub enum McpImportWarning {
    /// Non-loopback `http://` endpoint transmits headers in cleartext.
    CleartextHttp,
    /// Local `stdio` server executes a command as this server's OS user.
    StdioExec,
    /// Another source also defines a server with the same suggested id.
    DuplicateSource,
}

/// Machine-readable reason why a discovered Claude Code MCP entry cannot be imported.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Schematic)]
#[serde(rename_all = "snake_case")]
pub enum McpImportUnsupportedReason {
    /// Transport type is not supported (for example `sse`, `sdk`, `claudeai-proxy`, or unknown).
    UnsupportedTransport,
    /// One or more fields contain an unexpanded `${VAR}` environment template.
    EnvTemplateUnsupported,
    /// Entry configures an `oauth` block which Droppen cannot import.
    OauthUnsupported,
    /// Entry uses a functional field Droppen does not support (for example `cwd` or `headersHelper`).
    UnsupportedField,
    /// Entry sets a Droppen- or HTTP-framing-reserved header name.
    DeniedHeader,
    /// Entry sets a Droppen- or loader-reserved environment variable name.
    DeniedEnvKey,
    /// HTTP URL is missing, invalid, uses a non-http(s) scheme, or embeds userinfo.
    InvalidUrl,
    /// Stdio command is missing, relative with `/`, or invalid.
    InvalidCommand,
    /// HTTP headers are malformed or exceed limits.
    InvalidHeaders,
    /// Stdio arguments are malformed or exceed limits.
    InvalidArgs,
    /// Stdio environment variables are malformed, multi-line, or exceed limits.
    InvalidEnv,
    /// Entry name exceeds 128 bytes, contains control characters, or cannot form a valid slug.
    InvalidName,
    /// Entry JSON structure is invalid or mixes `http` and `stdio` fields.
    InvalidConfig,
}

impl McpImportUnsupportedReason {
    const fn as_str(self) -> &'static str {
        match self {
            Self::UnsupportedTransport => "unsupported_transport",
            Self::EnvTemplateUnsupported => "env_template_unsupported",
            Self::OauthUnsupported => "oauth_unsupported",
            Self::UnsupportedField => "unsupported_field",
            Self::DeniedHeader => "denied_header",
            Self::DeniedEnvKey => "denied_env_key",
            Self::InvalidUrl => "invalid_url",
            Self::InvalidCommand => "invalid_command",
            Self::InvalidHeaders => "invalid_headers",
            Self::InvalidArgs => "invalid_args",
            Self::InvalidEnv => "invalid_env",
            Self::InvalidName => "invalid_name",
            Self::InvalidConfig => "invalid_config",
        }
    }
}

/// One secret-free candidate discovered from a trusted Claude Code `.claude.json`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Schematic)]
#[serde(rename_all = "camelCase")]
pub struct McpImportCandidate {
    /// Which trusted source contained this entry (`local` or `managed`).
    pub source: ClaudeRoot,
    /// Entry key under top-level `mcpServers` (clipped when over 128 bytes).
    pub raw_name: String,
    /// Normalized slug id suggested for Droppen's `mcp_servers` table.
    pub suggested_id: String,
    /// Suggested initial `enabled` state (`false` when Claude Code marks `disabled: true`).
    pub suggested_enabled: bool,
    /// Detected transport (`http` or `stdio`), when recognized.
    #[serde(default, skip_serializing_if = "Optional::is_none")]
    pub transport: Optional<McpTransport>,
    /// Query-masked HTTP URL (`?key=[redacted]`), returned only after `validate_url` succeeds.
    #[serde(default, skip_serializing_if = "Optional::is_none")]
    pub url: Optional<String>,
    /// Valid HTTP header names configured on this entry (values are never returned).
    pub header_names: Vec<String>,
    /// Stdio executable command, when present and single-line.
    #[serde(default, skip_serializing_if = "Optional::is_none")]
    pub command: Optional<String>,
    /// Number of stdio arguments (raw `args` are never returned by discovery).
    #[serde(default, skip_serializing_if = "Optional::is_none")]
    pub args_count: Optional<u32>,
    /// Valid stdio environment variable names (values are never returned).
    pub env_names: Vec<String>,
    /// Whether this instance already has a row stored under `suggestedId`.
    pub already_exists: bool,
    /// Whether the other Claude Code source also contains a candidate with the same `suggestedId`.
    pub duplicate_in_other_source: bool,
    /// Non-blocking warnings to display before import.
    pub warnings: Vec<McpImportWarning>,
    /// Present when this entry cannot be imported; explains why without leaking values.
    #[serde(default, skip_serializing_if = "Optional::is_none")]
    pub unsupported_reason: Optional<McpImportUnsupportedReason>,
}

/// Response of `GET /api/mcp-servers/import/candidates`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Schematic)]
#[serde(rename_all = "camelCase")]
pub struct McpImportCandidatesResponse {
    /// Scan status for each trusted Claude Code configuration file.
    pub sources: Vec<McpImportSourceInfo>,
    /// Secret-free candidates discovered in `local`-first order.
    pub candidates: Vec<McpImportCandidate>,
}

/// One server selected for import in `POST /api/mcp-servers/import/run`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Schematic)]
#[serde(rename_all = "camelCase")]
pub struct McpImportItemRequest {
    /// Which trusted source to read the server from (`local` or `managed`).
    pub source: ClaudeRoot,
    /// Exact key under top-level `mcpServers` in that source file.
    pub raw_name: String,
    /// Optional target slug id override; defaults to the normalized `rawName`.
    #[serde(default, skip_serializing_if = "Optional::is_none")]
    pub id: Optional<String>,
    /// Optional display name override.
    #[serde(default, skip_serializing_if = "Optional::is_none")]
    pub name: Optional<String>,
    /// Optional enabled override; defaults to `false` if Claude Code marks `disabled: true`, else `true`.
    #[serde(default, skip_serializing_if = "Optional::is_none")]
    pub enabled: Optional<bool>,
    /// Optional agent allowlist override (`claude`, `codex`, `agy`, or custom ACP agent ids); empty applies to all non-chat sessions.
    #[serde(default, skip_serializing_if = "Optional::is_none")]
    pub agents: Optional<Vec<String>>,
    /// Whether to overwrite an existing server with the same target id (defaults to `false`).
    #[serde(default)]
    pub overwrite: bool,
}

/// Request body of `POST /api/mcp-servers/import/run`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Schematic)]
#[serde(rename_all = "camelCase")]
pub struct McpImportRequest {
    /// Servers to import from trusted Claude Code files (`1..=32`).
    pub items: Vec<McpImportItemRequest>,
    /// Whether to run connectivity checks after saving enabled servers (defaults to `true`; disabled servers are skipped).
    #[serde(default, skip_serializing_if = "Optional::is_none")]
    pub run_check: Optional<bool>,
}

/// Per-item outcome of `POST /api/mcp-servers/import/run`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Schematic)]
#[serde(rename_all = "snake_case")]
pub enum McpImportItemStatus {
    /// Server was persisted to this instance's `mcp_servers` table.
    Imported,
    /// Server was skipped without modifying existing state (for example `already_exists`).
    Skipped,
    /// Server could not be imported (source unavailable, missing, unsupported, or conflict).
    Failed,
}

/// Result for one item requested in `POST /api/mcp-servers/import/run`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Schematic)]
#[serde(rename_all = "camelCase")]
pub struct McpImportItemResult {
    /// Source requested for this item.
    pub source: ClaudeRoot,
    /// Entry key requested for this item.
    pub raw_name: String,
    /// Target server slug id resolved for this item.
    pub id: String,
    /// Outcome (`imported`, `skipped`, or `failed`).
    pub status: McpImportItemStatus,
    /// Static reason code when `skipped` or `failed` (never contains secrets or raw parser errors).
    #[serde(default, skip_serializing_if = "Optional::is_none")]
    pub reason: Optional<String>,
    /// Saved server projection when `imported` (same cloud/local redaction as `PUT`).
    #[serde(default, skip_serializing_if = "Optional::is_none")]
    pub server: Optional<McpServerInfo>,
    /// Connectivity check outcome when `imported` and `runCheck` was enabled.
    #[serde(default, skip_serializing_if = "Optional::is_none")]
    pub check: Optional<McpServerCheck>,
}

/// Response of `POST /api/mcp-servers/import/run`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Schematic)]
#[serde(rename_all = "camelCase")]
pub struct McpImportResponse {
    /// Per-item results in request order.
    pub results: Vec<McpImportItemResult>,
}

/// Discover secret-free MCP server import candidates from trusted Claude Code files.
pub(super) async fn discover_candidates(paths: Arc<Paths>) -> McpImportCandidatesResponse {
    let existing_ids: HashSet<String> = droppen_instance::db::at(paths.instance_db()).list_mcp_server_rows().into_keys().collect();
    let scanned = ScannedSources::load(paths).await;
    scanned.candidates_response(&existing_ids)
}

/// Validated per-item plan built before touching SQLite.
struct PlannedItem {
    req: McpImportItemRequest,
    target_id: String,
    override_name: Option<String>,
    override_agents: Option<Vec<String>>,
}

/// Validate batch structure, target slugs, duplicates, overrides, and hard-skip guardrails.
fn plan_batch(items: Vec<McpImportItemRequest>, scanned: &ScannedSources) -> Result<Vec<PlannedItem>, ApiError> {
    if items.is_empty() || items.len() > MAX_SERVERS {
        return Err(ApiError::bad_request(format!(
            "import batch must contain between 1 and {MAX_SERVERS} items"
        )));
    }
    let mut seen_ids = HashSet::with_capacity(items.len());
    let mut planned = Vec::with_capacity(items.len());
    for req in items {
        if req.raw_name.is_empty() || req.raw_name.len() > MAX_IMPORT_RAW_NAME || req.raw_name.chars().any(char::is_control) {
            return Err(ApiError::bad_request("invalid MCP server rawName"));
        }
        if is_reserved_raw_name(&req.raw_name) || suggest_id(&req.raw_name) == RESERVED_SERVER_ID {
            return Err(ApiError::bad_request(format!(
                "\"{RESERVED_SERVER_ID}\" is reserved for Droppen's built-in agent bus"
            )));
        }
        let target_id = match req.id.as_deref() {
            Some(explicit) => explicit.to_string(),
            None => suggest_id(&req.raw_name),
        };
        validate_server_id(&target_id).map_err(ApiError::bad_request)?;
        if !seen_ids.insert(target_id.clone()) {
            return Err(ApiError::bad_request(format!(
                "duplicate target MCP server id \"{target_id}\" in import batch"
            )));
        }
        let override_name = match req.name.as_deref() {
            Some(raw) => {
                let trimmed = raw.trim();
                if trimmed.len() > MAX_NAME || trimmed.chars().any(char::is_control) {
                    return Err(ApiError::bad_request(format!(
                        "the MCP server name must be a single line of at most {MAX_NAME} bytes"
                    )));
                }
                Some(trimmed.to_string())
            }
            None => None,
        };
        let override_agents = match req.agents.0.as_deref() {
            Some(agents) => Some(validate_agents(agents).map_err(ApiError::bad_request)?),
            None => None,
        };
        if matches!(scanned.find_entry(req.source, &req.raw_name), Some(EntryDisposition::HardSkipped)) {
            return Err(ApiError::bad_request(
                "refusing to import a Droppen built-in or loopback proxy MCP server",
            ));
        }
        planned.push(PlannedItem {
            req,
            target_id,
            override_name,
            override_agents,
        });
    }
    Ok(planned)
}

/// Orchestrator for `POST /api/mcp-servers/import/run`.
pub(super) struct McpImporter<'a> {
    state: &'a McpState,
    caller: &'a McpCaller,
}

impl<'a> McpImporter<'a> {
    /// Construct an importer bound to the current request state and caller.
    pub(super) fn new(state: &'a McpState, caller: &'a McpCaller) -> Self {
        Self { state, caller }
    }

    /// Re-read trusted Claude Code files, persist selected servers under per-id
    /// locks, refresh redaction secrets, renew affected ACP sessions, and run
    /// bounded concurrent connectivity checks.
    pub(super) async fn execute(self, request: McpImportRequest) -> Result<McpImportResponse, ApiError> {
        let run_check = request.run_check.0.unwrap_or(true);
        let scanned = ScannedSources::load(self.state.drive.paths.clone()).await;
        let planned = plan_batch(request.items, &scanned)?;
        let is_cloud = self.caller.is_cloud();

        let mut results = Vec::with_capacity(planned.len());
        let mut check_targets: Vec<(usize, McpServer)> = Vec::new();
        let mut any_imported = false;
        let mut renew_agents: Option<Vec<String>> = None;

        for item in planned {
            let outcome = self.import_one(&scanned, item, is_cloud).await;
            if let Some(saved) = outcome.saved {
                any_imported = true;
                merge_renew_agents(&mut renew_agents, outcome.renew);
                if saved.enabled {
                    check_targets.push((results.len(), saved));
                }
            }
            results.push(outcome.result);
        }

        if any_imported {
            // Keep the fallback secret cache current immediately after writes;
            // check redaction also queries `ExtraSecrets::secrets()` live.
            let _ = self.state.drive.mcp.refresh_secrets();
            if let Some(agents) = renew_agents {
                renew_in_background(self.state, agents);
            }
            if run_check && !check_targets.is_empty() {
                self.run_checks(check_targets, &mut results).await;
            }
        }

        Ok(McpImportResponse { results })
    }

    async fn import_one(&self, scanned: &ScannedSources, item: PlannedItem, is_cloud: bool) -> SingleImportOutcome {
        let source_status = scanned.source_status(item.req.source);
        if source_status != McpImportSourceStatus::Ok {
            return SingleImportOutcome::failed(&item, source_status.failure_reason());
        }
        let raw_server = match scanned.find_entry(item.req.source, &item.req.raw_name) {
            None => return SingleImportOutcome::failed(&item, "not_found"),
            Some(EntryDisposition::HardSkipped) => {
                return SingleImportOutcome::failed(&item, "reserved_or_loop");
            }
            Some(EntryDisposition::Candidate(cand)) => {
                if let Some(reason) = cand.unsupported_reason {
                    return SingleImportOutcome::failed(&item, reason.as_str());
                }
                match cand.raw.as_ref() {
                    Some(raw) => raw,
                    None => return SingleImportOutcome::failed(&item, "invalid_config"),
                }
            }
        };

        let _changing = self.state.drive.mcp.stdio().changing(&item.target_id).await;
        let db = droppen_instance::db::at(self.state.drive.paths.instance_db());
        if !item.req.overwrite && db.get_mcp_server_row(&item.target_id).is_some() {
            return SingleImportOutcome::skipped(&item, "already_exists");
        }

        let before = self.state.drive.mcp.store().get(&item.target_id);
        let update = build_server_update(raw_server, &item);
        match self.state.drive.mcp.store().upsert(&item.target_id, &update) {
            Ok((saved, created)) => {
                let action = if created { "mcp_server_create" } else { "mcp_server_update" };
                record_mcp_audit(&self.state.drive, self.caller, action, &saved);
                let renew = attachment_change(before.as_ref(), Some(&saved));
                if before.as_ref().is_some_and(|prev| prev.transport == McpTransport::Stdio) {
                    let now = (saved.enabled && saved.transport == McpTransport::Stdio).then_some(&saved);
                    self.state.drive.mcp.stdio().stop_server(&item.target_id, now);
                }
                let info = if is_cloud { saved.info_for_use() } else { saved.info() };
                SingleImportOutcome {
                    result: McpImportItemResult {
                        source: item.req.source,
                        raw_name: item.req.raw_name,
                        id: item.target_id,
                        status: McpImportItemStatus::Imported,
                        reason: None.into(),
                        server: Some(info).into(),
                        check: None.into(),
                    },
                    saved: Some(saved),
                    renew,
                }
            }
            Err(StoreError::Conflict(_)) => SingleImportOutcome::failed(&item, "conflict"),
            Err(StoreError::Invalid(_)) => {
                let reason = invalid_upsert_reason(&self.state.drive.paths, &item.target_id);
                SingleImportOutcome::failed(&item, reason)
            }
            Err(StoreError::Internal(_)) => SingleImportOutcome::failed(&item, "internal_error"),
        }
    }

    async fn run_checks(&self, imported: Vec<(usize, McpServer)>, results: &mut [McpImportItemResult]) {
        let drive = &self.state.drive;
        let caller = self.caller;
        let checked: Vec<(usize, McpServerCheck)> = stream::iter(imported)
            .map(|(idx, server)| async move {
                let redactor = Redactor::of(drive.injections.host.known_secrets().into_iter().chain(server.secret_values()));
                let result = check_server(drive.mcp.http_for(&server.url), &server, &drive.paths.home, move |text| {
                    redactor.redact(text)
                })
                .await;
                drive.mcp.store().record_check(&server, &result);
                record_mcp_check_audit(drive, caller, &server, &result);
                (idx, result)
            })
            .buffer_unordered(CHECK_CONCURRENCY)
            .collect()
            .await;

        for (idx, check) in checked {
            if let Some(slot) = results.get_mut(idx) {
                if let Some(ref mut server_info) = slot.server.0 {
                    server_info.last_check = Some(check.clone().without_error()).into();
                }
                slot.check = Some(check).into();
            }
        }
    }
}

struct SingleImportOutcome {
    result: McpImportItemResult,
    saved: Option<McpServer>,
    renew: Option<Vec<String>>,
}

impl SingleImportOutcome {
    fn skipped(item: &PlannedItem, reason: &str) -> Self {
        Self {
            result: McpImportItemResult {
                source: item.req.source,
                raw_name: item.req.raw_name.clone(),
                id: item.target_id.clone(),
                status: McpImportItemStatus::Skipped,
                reason: Some(reason.to_string()).into(),
                server: None.into(),
                check: None.into(),
            },
            saved: None,
            renew: None,
        }
    }

    fn failed(item: &PlannedItem, reason: &str) -> Self {
        Self {
            result: McpImportItemResult {
                source: item.req.source,
                raw_name: item.req.raw_name.clone(),
                id: item.target_id.clone(),
                status: McpImportItemStatus::Failed,
                reason: Some(reason.to_string()).into(),
                server: None.into(),
                check: None.into(),
            },
            saved: None,
            renew: None,
        }
    }
}

/// Classify a `StoreError::Invalid` returned by `McpServerStore::upsert`
/// structurally (without matching error text), distinguishing capacity full
/// (`limit_reached`, including under a concurrent 31->32 insert race) from
/// configuration validation failures (`invalid_config`).
fn invalid_upsert_reason(paths: &Paths, target_id: &str) -> &'static str {
    let rows = droppen_instance::db::at(paths.instance_db()).list_mcp_server_rows();
    if !rows.contains_key(target_id) && rows.len() >= MAX_SERVERS {
        "limit_reached"
    } else {
        "invalid_config"
    }
}

fn merge_renew_agents(acc: &mut Option<Vec<String>>, next: Option<Vec<String>>) {
    let Some(next_agents) = next else {
        return;
    };
    match acc {
        None => *acc = Some(next_agents),
        Some(existing) if existing.is_empty() => {}
        Some(existing) if next_agents.is_empty() => existing.clear(),
        Some(existing) => {
            for agent in next_agents {
                if !existing.contains(&agent) {
                    existing.push(agent);
                }
            }
        }
    }
}

fn build_server_update(raw: &RawServer, item: &PlannedItem) -> McpServerUpdate {
    let display_name = item
        .override_name
        .clone()
        .unwrap_or_else(|| default_display_name(&item.req.raw_name, &item.target_id));
    let enabled = item.req.enabled.0.unwrap_or(!raw.disabled);
    let agents = item.override_agents.clone().unwrap_or_default();
    match &raw.transport {
        RawTransport::Http { url, headers } => McpServerUpdate {
            name: Some(display_name).into(),
            enabled: Some(enabled).into(),
            transport: Some(McpTransport::Http).into(),
            agents: Some(agents).into(),
            url: Some(url.clone()).into(),
            headers: Some(headers.clone()).into(),
            command: None.into(),
            args: None.into(),
            env: None.into(),
            timeout_secs: Some(None),
        },
        RawTransport::Stdio {
            command, args, env_block, ..
        } => McpServerUpdate {
            name: Some(display_name).into(),
            enabled: Some(enabled).into(),
            transport: Some(McpTransport::Stdio).into(),
            agents: Some(agents).into(),
            url: None.into(),
            headers: None.into(),
            command: Some(command.clone()).into(),
            args: Some(args.clone()).into(),
            env: Some(env_block.clone()).into(),
            timeout_secs: Some(None),
        },
    }
}

fn default_display_name(raw_name: &str, fallback_id: &str) -> String {
    let trimmed = raw_name.trim();
    if trimmed.is_empty() || trimmed.chars().any(char::is_control) {
        return fallback_id.to_string();
    }
    if trimmed.len() <= MAX_NAME {
        return trimmed.to_string();
    }
    let mut end = MAX_NAME;
    while end > 0 && !trimmed.is_char_boundary(end) {
        end -= 1;
    }
    let clipped = trimmed[..end].trim();
    if clipped.is_empty() {
        fallback_id.to_string()
    } else {
        clipped.to_string()
    }
}

#[cfg(test)]
mod tests;
