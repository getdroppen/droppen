//! Extra MCP server mounting, `thread/start` lease rebinding, renewal,
//! restart lease rehydration, and unified app-server startup with MCP config
//! fallback for Codex App Server sessions.
//!
//! Each extra MCP server is passed to `codex app-server` as a single
//! whole-table TOML override:
//!
//! ```text
//! -c mcp_servers.<key>={command="...",args=["mcp-bridge"],env={DROPPEN_MCP_CONFIG="...",DROPPEN_MCP_SERVER="<key>"}}
//! ```
//!
//! Because Codex deep-merges `-c` TOML tables onto existing `[mcp_servers.<id>]`
//! tables in its configuration layers (`/etc/codex/config.toml`,
//! `/etc/codex/managed_config.toml`, `$CODEX_HOME/config.toml`, and trusted
//! project `.codex/config.toml`), Droppen inspects those layers read-only
//! before spawning. When `<id>` already exists in an active layer (HTTP or
//! stdio), Droppen disables the user entry for this session
//! (`-c mcp_servers.<id>.enabled=false` for global/user/managed layers, or
//! `config: {"mcp_servers.<id>.enabled": false}` on `thread/start` /
//! `thread/resume` for project-only layers) and mounts Droppen's bridge under a
//! deterministic non-colliding alias (`<id>-droppen`, `<id>-droppen-2`, ...).
//! If any active Codex config layer cannot be read completely (oversized,
//! permission-denied, or invalid TOML), every Droppen server is mounted under a
//! `<id>-droppen` alias without emitting `enabled=false` for unknown entries.
//! If Codex still rejects an `mcp_servers.*` configuration on startup or thread
//! open, Droppen falls back in at most two stages (never trusting the server
//! key named in Codex's error text):
//! 1. Keep detected collision handling and alias every remaining Droppen server
//!    (`McpMountMode::AliasAll`), logging one warning without URLs.
//! 2. If that still fails, drop all Droppen extra MCP servers and `enabled=false`
//!    overrides (`McpMountMode::SkipAllExtra`), logging one warning without URLs.

use std::collections::{HashMap, HashSet};
use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime};

use serde_json::{json, Map, Value};

use droppen_accounts::store::AccountProvider;
use droppen_base::process_env::{
    clean_env, clean_env_bare, Env, AGENTS_CONFIG_ENV, AGENTS_SCHEDULES_ENV, AGENTS_TOKEN_ENV, AGENTS_URL_ENV, MCP_CONFIG_ENV, MCP_SERVER_ENV,
    MCP_TOKEN_ENV, MCP_URL_ENV,
};
use droppen_base::procs;
use droppen_base::time::iso8601;
use droppen_provider::children::{self, ChildProcess, McpSpec};
use droppen_provider::common::{new_uuid, session_workdir};
use droppen_provider::{require_provider, runs, shim, InjectError, McpLease, SpawnPermit, StdioMcpServer};
use droppen_sessions::Source;

use super::approval::GRANULAR_DOWNGRADE_NOTICE;
use super::codex_config::{discover_existing_codex_mcp, is_mcp_config_error, resolve_codex_mounts, DisableScope};
use super::driver::Driver;
use super::handshake::HandshakeOutcome;
use super::{claim_refusal, Cmd, CodexAccount, CodexRun, CodexRuns};

/// Agent identifier used in MCP `agents` filters for Codex sessions.
pub(super) const CODEX_AGENT_ID: &str = "codex";

/// Maximum bytes read from `codex-<shim>.json` when rehydrating leases after a
/// server restart (256 KiB).
const MAX_REHYDRATE_BYTES: u64 = 256 * 1024;

/// Maximum bytes read from a failed Codex child's stderr when classifying a
/// pre-initialize `mcp_servers.<key>` config load failure (16 KiB).
const MAX_STDERR_CLASSIFY_BYTES: u64 = 16 * 1024;

/// Maximum canonical server id length accepted from Droppen MCP settings.
const MAX_SERVER_KEY_LEN: usize = 64;

/// Maximum Codex mount key length (allows a 64-byte slug plus `-droppen-<n>`).
const MAX_MOUNT_KEY_LEN: usize = 96;

/// Fallback retry interval when an MCP-triggered idle retirement is blocked by
/// active subagents or non-MCP children and normal idle exit is disabled.
const MCP_BLOCKED_RETRY_DEFAULT: Duration = Duration::from_secs(30);

/// Per-driver extra MCP state (process-scoped lease, deferred refresh flag,
/// and backoff timestamp when idle retirement is blocked by child work).
pub(super) struct DriverMcp {
    pub(super) lease: Option<Arc<dyn McpLease>>,
    pub(super) refresh: bool,
    pub(super) blocked_until: Option<tokio::time::Instant>,
}

impl DriverMcp {
    pub(super) fn new(lease: Option<Arc<dyn McpLease>>, refresh: bool) -> Self {
        Self {
            lease,
            refresh,
            blocked_until: None,
        }
    }

    /// True only for known non-chat sessions (`Some(false)`) that have a
    /// pending refresh or an expired lease. Instant chats (`Some(true)`) and
    /// pre-upgrade records whose chat flag is unknown (`None`) never refresh.
    pub(super) fn due(&self, chat: Option<bool>) -> bool {
        chat == Some(false) && (self.refresh || self.lease.as_ref().is_some_and(|lease| lease.expired()))
    }

    pub(super) fn clear(&mut self) {
        self.lease = None;
        self.refresh = false;
        self.blocked_until = None;
    }
}

/// Prepared `-c mcp_servers.*` flags, per-thread `config` overrides, `0600`
/// config path, and process-scoped [`McpLease`] for a `codex app-server` spawn.
#[derive(Default)]
pub(super) struct CodexMcpSetup {
    pub(super) config_path: Option<PathBuf>,
    pub(super) args: Vec<String>,
    pub(super) lease: Option<Arc<dyn McpLease>>,
    has_agents: bool,
    has_extra: bool,
    /// Canonical Droppen server id -> mount key used in Codex `-c` and `codex-<shim>.json`.
    mount_keys: HashMap<String, String>,
    /// Per-thread `config` overrides (`mcp_servers.<id>.enabled = false`) for
    /// project-only `.codex/config.toml` collisions.
    thread_config: Map<String, Value>,
}

impl CodexMcpSetup {
    /// Optional `config` map to pass on `thread/start` and `thread/resume`.
    pub(super) fn thread_config(&self) -> Option<&Map<String, Value>> {
        (!self.thread_config.is_empty()).then_some(&self.thread_config)
    }

    /// Whether at least one Droppen extra MCP server is mounted under its
    /// unaliased canonical name.
    fn has_unaliased_extra(&self) -> bool {
        self.mount_keys.iter().any(|(canonical, mount_key)| canonical == mount_key)
    }
}

/// Mounting strategy for one `codex app-server` startup attempt.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum McpMountMode {
    /// Alias positively discovered collisions (and all servers when an active
    /// config layer was unreadable); mount other servers under canonical names.
    Normal,
    /// Stage 1 fallback: keep positively discovered collision handling and
    /// alias every remaining Droppen extra MCP server.
    AliasAll,
    /// Stage 2 fallback: mount no Droppen extra MCP servers and emit no
    /// `enabled=false` overrides so the session starts cleanly.
    SkipAllExtra,
}

/// Parameters for opening a fresh or resumed Codex App Server thread.
pub(super) struct CodexOpenArgs<'a> {
    pub(super) id: Option<&'a str>,
    pub(super) cwd: &'a Path,
    pub(super) thread_cwd: &'a str,
    pub(super) chat: bool,
    pub(super) permission: Option<&'a str>,
    pub(super) account: Option<&'a CodexAccount>,
    #[cfg(test)]
    pub(super) emit_test_steps: bool,
}

/// Live Codex App Server process after `initialize` + `thread/start|resume`.
pub(super) struct OpenedCodexThread {
    pub(super) sidecars: shim::Sidecars,
    pub(super) link: shim::Link,
    pub(super) thread_id: String,
    pub(super) result: Value,
    pub(super) mcp_lease: Option<Arc<dyn McpLease>>,
    pub(super) granular_supported: bool,
}

enum OpenError {
    McpConfig {
        had_extra: bool,
        has_unaliased_extra: bool,
        error: InjectError,
    },
    Fatal(InjectError),
}

pub(super) fn toml_string(value: &str) -> String {
    let encoded = serde_json::to_string(value).expect("string JSON encoding is infallible");
    // TOML 1.0 basic strings forbid unescaped DEL (U+007F), whereas JSON allows it.
    if encoded.contains('\x7f') {
        encoded.replace('\x7f', "\\u007f")
    } else {
        encoded
    }
}

fn sanitize_codex_mcp_key(name: &str) -> Option<String> {
    let key: String = name
        .trim()
        .chars()
        .map(|ch| if ch.is_ascii_alphanumeric() || ch == '_' { ch } else { '_' })
        .collect();
    if key.is_empty() || key.chars().all(|ch| ch == '_') {
        return None;
    }
    Some(key)
}

/// Build `-c` TOML config overrides for `codex app-server` registering one
/// injected stdio MCP server (`droppen_agents`) that reads its `0600` loopback
/// credentials from `config_path`.
///
/// Returns an empty `Vec` if `server.name` cannot form a valid non-empty TOML
/// table key.
pub(crate) fn codex_mcp_args(server: &StdioMcpServer, config_path: &Path) -> Vec<String> {
    let Some(key) = sanitize_codex_mcp_key(&server.name) else {
        return Vec::new();
    };
    let encoded_args = server.args.iter().map(|arg| toml_string(arg)).collect::<Vec<_>>().join(",");
    // Which tools it lists it has to know before there are credentials, and it
    // is none: beside the path, not in the file.
    let schedules = server
        .env
        .iter()
        .find(|(name, _)| name == AGENTS_SCHEDULES_ENV)
        .map(|(name, value)| format!(",{name}={}", toml_string(value)))
        .unwrap_or_default();
    vec![
        "-c".to_string(),
        format!("mcp_servers.{key}.command={}", toml_string(&server.command.to_string_lossy())),
        "-c".to_string(),
        format!("mcp_servers.{key}.args=[{encoded_args}]"),
        "-c".to_string(),
        format!(
            "mcp_servers.{key}.env={{{AGENTS_CONFIG_ENV}={}{schedules}}}",
            toml_string(&config_path.to_string_lossy())
        ),
    ]
}

#[cfg(test)]
pub(super) fn write_codex_mcp_config(path: &Path, server: &StdioMcpServer) -> Result<(), String> {
    write_codex_mcp_file(path, Some(server), &[])
}

/// Whether `id` is a safe canonical TOML bare key slug (`^[a-z0-9][a-z0-9-]{0,63}$`).
pub(crate) fn is_valid_codex_extra_key(id: &str) -> bool {
    is_valid_codex_slug(id, MAX_SERVER_KEY_LEN)
}

/// Whether `key` is a safe Codex mount key slug (canonical slug or collision alias).
fn is_valid_codex_mount_key(key: &str) -> bool {
    is_valid_codex_slug(key, MAX_MOUNT_KEY_LEN)
}

fn is_valid_codex_slug(key: &str, max_len: usize) -> bool {
    !key.is_empty()
        && key.len() <= max_len
        && key.as_bytes()[0].is_ascii_alphanumeric()
        && key.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
}

/// Build a single whole-table `-c mcp_servers.<mount_key>={...}` override for
/// one extra MCP server backed by `droppen mcp-bridge` in `0600` file mode.
///
/// Returns an empty `Vec` if `server.name` or `mount_key` is not a valid bare
/// TOML slug.
pub(crate) fn codex_extra_mcp_args_as(server: &StdioMcpServer, mount_key: &str, config_path: &Path) -> Vec<String> {
    if !is_valid_codex_extra_key(&server.name) || !is_valid_codex_mount_key(mount_key) {
        return Vec::new();
    }
    let encoded_args = server.args.iter().map(|arg| toml_string(arg)).collect::<Vec<_>>().join(",");
    vec![
        "-c".to_string(),
        format!(
            "mcp_servers.{mount_key}={{command={},args=[{encoded_args}],env={{{MCP_CONFIG_ENV}={}, {MCP_SERVER_ENV}={}}}}}",
            toml_string(&server.command.to_string_lossy()),
            toml_string(&config_path.to_string_lossy()),
            toml_string(mount_key),
        ),
    ]
}

/// Build a whole-table `-c mcp_servers.<id>={...}` override using `server.name`
/// directly as the mount key (no collision aliasing).
#[cfg(test)]
pub(crate) fn codex_extra_mcp_args(server: &StdioMcpServer, config_path: &Path) -> Vec<String> {
    codex_extra_mcp_args_as(server, &server.name, config_path)
}

/// Atomically write the private (`0600`) `codex-<shim>.json` credentials file
/// carrying optional `droppen-agents` (`url`, `token`) and optional extra MCP
/// server entries keyed by `(mount_key, server)`.
pub(crate) fn write_codex_mcp_file_with_keys(
    path: &Path,
    agents: Option<&StdioMcpServer>,
    extra: &[(String, &StdioMcpServer)],
) -> Result<(), String> {
    let mut root = Map::new();
    if let Some(server) = agents {
        let url = server
            .env
            .iter()
            .find(|(k, _)| k == AGENTS_URL_ENV)
            .map(|(_, v)| v.as_str())
            .ok_or_else(|| format!("missing {AGENTS_URL_ENV}"))?;
        let token = server
            .env
            .iter()
            .find(|(k, _)| k == AGENTS_TOKEN_ENV)
            .map(|(_, v)| v.as_str())
            .ok_or_else(|| format!("missing {AGENTS_TOKEN_ENV}"))?;
        root.insert("url".to_string(), Value::String(url.to_string()));
        root.insert("token".to_string(), Value::String(token.to_string()));
    }
    if !extra.is_empty() {
        let mut servers = Map::new();
        for (mount_key, server) in extra {
            let Some(url) = server.env.iter().find(|(k, _)| k == MCP_URL_ENV).map(|(_, v)| v.as_str()) else {
                continue;
            };
            let Some(token) = server.env.iter().find(|(k, _)| k == MCP_TOKEN_ENV).map(|(_, v)| v.as_str()) else {
                continue;
            };
            servers.insert(mount_key.clone(), json!({ "url": url, "token": token }));
        }
        if !servers.is_empty() {
            root.insert("servers".to_string(), Value::Object(servers));
        }
    }
    if root.is_empty() {
        return Err("no Codex MCP credentials to write".to_string());
    }
    if let Some(parent) = path.parent().filter(|p| !p.as_os_str().is_empty()) {
        droppen_base::fsutil::ensure_private_dir(parent).map_err(|error| format!("{}: {error}", parent.display()))?;
    }
    let payload = serde_json::to_vec(&Value::Object(root)).map_err(|error| error.to_string())?;
    droppen_base::fsutil::write_private_reporting_path(path, &payload)
}

/// Convenience wrapper for tests writing unaliased extra MCP server entries.
#[cfg(test)]
pub(crate) fn write_codex_mcp_file(path: &Path, agents: Option<&StdioMcpServer>, extra: &[StdioMcpServer]) -> Result<(), String> {
    let entries: Vec<(String, &StdioMcpServer)> = extra.iter().map(|s| (s.name.clone(), s)).collect();
    write_codex_mcp_file_with_keys(path, agents, &entries)
}

/// Extract extra MCP `rhm1` tokens from a private (`0600`) `codex-<shim>.json`
/// file for post-restart lease rehydration.
pub(crate) fn read_codex_mcp_tokens(path: &Path) -> Vec<String> {
    let Ok(buf) = droppen_base::fsutil::read_private_file_bounded(path, MAX_REHYDRATE_BYTES) else {
        return Vec::new();
    };
    let Ok(parsed) = serde_json::from_slice::<Value>(&buf) else {
        return Vec::new();
    };
    let Some(servers) = parsed.get("servers").and_then(Value::as_object) else {
        return Vec::new();
    };
    servers
        .values()
        .filter_map(|entry| {
            entry
                .get("token")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|token| !token.is_empty())
                .map(str::to_string)
        })
        .collect()
}

/// Read up to [`MAX_STDERR_CLASSIFY_BYTES`] from a failed child's stderr solely
/// to classify `mcp_servers.*` config errors; its raw text is never logged.
async fn stderr_has_mcp_config_error(sidecars: &shim::Sidecars) -> bool {
    let stderr_path = sidecars.stderr();
    let exit_path = sidecars.exit();
    let read_matches = || -> bool {
        let Ok(file) = std::fs::File::open(&stderr_path) else {
            return false;
        };
        let mut buf = Vec::new();
        if file.take(MAX_STDERR_CLASSIFY_BYTES).read_to_end(&mut buf).is_err() {
            return false;
        }
        is_mcp_config_error(&String::from_utf8_lossy(&buf))
    };
    // When `codex` exits immediately on a config error, a concurrent stdin
    // write (`initialize`) can hit EPIPE and disconnect the shim link a few
    // milliseconds before the shim finishes draining stderr and writing
    // `stderr_path` (followed strictly by `exit_path`). Wait briefly for it.
    let deadline = tokio::time::Instant::now() + Duration::from_millis(600);
    loop {
        if read_matches() {
            return true;
        }
        if exit_path.exists() || tokio::time::Instant::now() >= deadline {
            return read_matches();
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
}

impl CodexRuns {
    /// Prepare `-c mcp_servers.*` arguments, per-thread `config` disables,
    /// pre-spawn `0600` `codex-<shim>.json` credentials file, and the
    /// process-scoped [`McpLease`] (temporary `starting-<shim>` lease when
    /// `id` is `None`).
    async fn prepare_codex_mcp_with_mode(&self, req: &CodexOpenArgs<'_>, shim_id: &str, env: &Env, mode: McpMountMode) -> CodexMcpSetup {
        if req.chat {
            return CodexMcpSetup::default();
        }
        let config_path = self.mcp_configs_dir.join(format!("codex-{shim_id}.json"));
        let agents_server = match req.id {
            Some(id) => self.decoration.mcp_servers(Source::Codex, id).await,
            None => self.decoration.pending_mcp_servers(Source::Codex).await,
        }
        .into_iter()
        .next();

        let startup_session = format!("starting-{shim_id}");
        let lease_session = req.id.unwrap_or(&startup_session);
        let extra = if mode == McpMountMode::SkipAllExtra {
            droppen_provider::ExtraMcp::default()
        } else {
            self.decoration.extra_mcp_servers(Source::Codex, lease_session, CODEX_AGENT_ID).await
        };

        let mut args = Vec::new();
        let mut has_agents = false;
        let mut agents_for_file = None;
        let mut reserved = HashSet::from(["droppen_agents".to_string(), "droppen-agents".to_string()]);
        if let Some(server) = agents_server {
            let mcp_args = codex_mcp_args(&server, &config_path);
            if mcp_args.is_empty() {
                tracing::warn!(name = %server.name, "ignoring Codex MCP server with invalid key");
            } else {
                reserved.insert(server.name.clone());
                reserved.insert(server.name.replace('-', "_"));
                args.extend(mcp_args);
                has_agents = true;
                agents_for_file = Some(server);
            }
        }

        let valid_candidates: Vec<StdioMcpServer> = extra
            .servers
            .into_iter()
            .filter(|server| {
                if is_valid_codex_extra_key(&server.name) {
                    true
                } else {
                    tracing::warn!(name = %server.name, "ignoring Codex extra MCP server with invalid key");
                    false
                }
            })
            .collect();

        let existing = if valid_candidates.is_empty() {
            Default::default()
        } else {
            let paths = self.host.paths.clone();
            let env_cloned = env.clone();
            let cwd_cloned = req.cwd.to_path_buf();
            tokio::task::spawn_blocking(move || discover_existing_codex_mcp(&paths, &env_cloned, &cwd_cloned))
                .await
                .unwrap_or_default()
        };

        let force_alias_all = mode == McpMountMode::AliasAll;
        let resolved = resolve_codex_mounts(valid_candidates, &existing, &reserved, force_alias_all);
        let mut mount_keys = HashMap::new();
        let mut thread_config = Map::new();
        let mut mounted = Vec::new();
        for item in resolved {
            let extra_args = codex_extra_mcp_args_as(&item.server, &item.mount_key, &config_path);
            if extra_args.is_empty() {
                tracing::warn!(name = %item.server.name, mount_key = %item.mount_key, "ignoring Codex extra MCP server with invalid mount key");
                continue;
            }
            match item.disable {
                DisableScope::Global => {
                    args.push("-c".to_string());
                    args.push(format!("mcp_servers.{}.enabled=false", item.server.name));
                }
                DisableScope::Project => {
                    thread_config.insert(format!("mcp_servers.{}.enabled", item.server.name), Value::Bool(false));
                }
                DisableScope::None => {}
            }
            args.extend(extra_args);
            mount_keys.insert(item.server.name.clone(), item.mount_key.clone());
            mounted.push((item.mount_key, item.server));
        }
        let has_extra = !mounted.is_empty();

        if !has_agents && !has_extra {
            return CodexMcpSetup::default();
        }

        let prewrite_agents = req.id.and(agents_for_file.as_ref());
        let needs_prewrite = prewrite_agents.is_some() || has_extra;
        if needs_prewrite {
            let entries: Vec<(String, &StdioMcpServer)> = mounted.iter().map(|(k, s)| (k.clone(), s)).collect();
            if let Err(error) = write_codex_mcp_file_with_keys(&config_path, prewrite_agents, &entries) {
                tracing::warn!(%error, "cannot write Codex MCP config; skipping injected MCP servers");
                return CodexMcpSetup::default();
            }
        }

        CodexMcpSetup {
            config_path: Some(config_path),
            args,
            lease: has_extra.then_some(extra.lease).flatten(),
            has_agents,
            has_extra,
            mount_keys,
            thread_config,
        }
    }

    /// Spawn `codex app-server`, complete `initialize` + `thread/start|resume`,
    /// and apply at most two fallback stages if Codex rejects `mcp_servers.*`:
    /// 1. Keep positively detected collision overrides and alias every
    ///    remaining Droppen extra MCP server (`McpMountMode::AliasAll`).
    /// 2. If that still fails, drop all Droppen extra MCP servers and
    ///    `enabled=false` overrides (`McpMountMode::SkipAllExtra`).
    pub(super) async fn open_codex_thread(
        self: &Arc<Self>,
        permit: &mut SpawnPermit<'_>,
        req: &CodexOpenArgs<'_>,
    ) -> Result<OpenedCodexThread, InjectError> {
        match self.open_codex_thread_once(permit, req, McpMountMode::Normal).await {
            Ok(opened) => Ok(opened),
            Err(OpenError::Fatal(error)) => Err(error),
            Err(OpenError::McpConfig {
                had_extra,
                has_unaliased_extra,
                error,
            }) => {
                if !had_extra {
                    return Err(error);
                }
                if has_unaliased_extra {
                    tracing::warn!("Codex rejected MCP configuration; retrying session with aliased extra MCP server names");
                    match self.open_codex_thread_once(permit, req, McpMountMode::AliasAll).await {
                        Ok(opened) => return Ok(opened),
                        Err(OpenError::Fatal(error)) => return Err(error),
                        Err(OpenError::McpConfig { .. }) => {}
                    }
                }
                tracing::warn!("Codex rejected MCP configuration; retrying session without extra MCP servers");
                self.open_codex_thread_once(permit, req, McpMountMode::SkipAllExtra)
                    .await
                    .map_err(|err| match err {
                        OpenError::McpConfig { error, .. } | OpenError::Fatal(error) => error,
                    })
            }
        }
    }

    async fn open_codex_thread_once(
        self: &Arc<Self>,
        permit: &mut SpawnPermit<'_>,
        req: &CodexOpenArgs<'_>,
        mode: McpMountMode,
    ) -> Result<OpenedCodexThread, OpenError> {
        let sidecars = shim::Sidecars::new(self.host.shim_dir.clone(), new_uuid());
        let launch = req.account.map(|account| &account.launch);
        let mut args: Vec<String> = vec!["app-server".into()];
        args.extend(launch.into_iter().flat_map(|launch| launch.extra_args.iter().cloned()));
        let env = match launch {
            Some(launch) => clean_env(launch.env.iter().cloned()),
            None => clean_env_bare(),
        };
        let mut mcp_setup = self.prepare_codex_mcp_with_mode(req, sidecars.id(), &env, mode).await;
        args.extend(mcp_setup.args.iter().cloned());
        #[cfg(test)]
        droppen_provider::testing::shims_run_as(super::tests::SHIMS);
        let mut link = match shim::spawn_via_shim(shim::Spawn {
            permit,
            sidecars: &sidecars,
            program: "codex",
            args: &args,
            workdir: Some(req.cwd),
            env: &env,
            buffer_bytes: None,
        })
        .await
        {
            Ok(link) => link,
            Err(error) => {
                self.remove_mcp_config(Some(sidecars.id()));
                return Err(OpenError::Fatal(InjectError::message(error.to_string())));
            }
        };
        #[cfg(test)]
        if req.emit_test_steps {
            self.host.step("codex started", Source::Codex, req.id);
        }

        let setup = self.handshake_codex_thread(permit, &mut link, req, &mut mcp_setup).await;
        match setup {
            Ok((thread_id, result, granular_supported)) => Ok(OpenedCodexThread {
                sidecars,
                link,
                thread_id,
                result,
                mcp_lease: mcp_setup.lease,
                granular_supported,
            }),
            Err((error, rpc_is_mcp_error)) => {
                if req.id.is_none() {
                    permit.unclaim();
                }
                self.remove_mcp_config(Some(sidecars.id()));
                if let Some(old) = mcp_setup.lease.take() {
                    old.retire().await;
                }
                let _ = link.close_stdin().await;
                let is_mcp_error = rpc_is_mcp_error || (mcp_setup.has_extra && stderr_has_mcp_config_error(&sidecars).await);
                if is_mcp_error {
                    Err(OpenError::McpConfig {
                        had_extra: mcp_setup.has_extra,
                        has_unaliased_extra: mcp_setup.has_unaliased_extra(),
                        error,
                    })
                } else {
                    permit.unclaim();
                    #[cfg(test)]
                    if req.emit_test_steps {
                        self.host.step("codex setup failed", Source::Codex, req.id);
                    }
                    Err(OpenError::Fatal(error))
                }
            }
        }
    }

    async fn handshake_codex_thread(
        self: &Arc<Self>,
        permit: &mut SpawnPermit<'_>,
        link: &mut shim::Link,
        req: &CodexOpenArgs<'_>,
        mcp_setup: &mut CodexMcpSetup,
    ) -> Result<(String, Value, bool), (InjectError, bool)> {
        let HandshakeOutcome {
            result,
            granular_supported,
            downgraded,
        } = self.handshake_initialize_and_open_thread(link, req, mcp_setup).await?;
        let resolved = result["thread"]["id"]
            .as_str()
            .ok_or_else(|| (InjectError::message("Codex returned no thread id"), false))?
            .to_owned();
        if req.id.is_some_and(|id| id != resolved) {
            return Err((InjectError::message("Codex resumed a different thread"), false));
        }
        if downgraded {
            self.host
                .record_notice(Source::Codex, &resolved, GRANULAR_DOWNGRADE_NOTICE.to_string());
        }
        if req.id.is_none() {
            permit.claim(Source::Codex, &resolved).map_err(|e| (claim_refusal(e), false))?;
            self.rebind_codex_mcp(mcp_setup, &resolved).await;
        }
        #[cfg(test)]
        if req.emit_test_steps {
            self.host.step("codex thread", Source::Codex, Some(&resolved));
        }
        Ok((resolved, result, granular_supported))
    }

    /// After `thread/start` returns the canonical `resolved_id` (and before
    /// `turn/start` is sent), atomically rewrite `codex-<shim>.json` with
    /// canonical `droppen-agents` credentials and formal extra MCP tokens,
    /// replacing and dropping the temporary `starting-<shim>` lease.
    pub(super) async fn rebind_codex_mcp(&self, setup: &mut CodexMcpSetup, resolved_id: &str) {
        let Some(config_path) = setup.config_path.as_deref() else {
            return;
        };
        let agents_server = if setup.has_agents {
            self.decoration.mcp_servers(Source::Codex, resolved_id).await.into_iter().next()
        } else {
            None
        };
        let formal_extra = if setup.has_extra {
            self.decoration.extra_mcp_servers(Source::Codex, resolved_id, CODEX_AGENT_ID).await
        } else {
            droppen_provider::ExtraMcp::default()
        };
        let entries: Vec<(String, &StdioMcpServer)> = formal_extra
            .servers
            .iter()
            .filter(|server| setup.mount_keys.contains_key(&server.name))
            .map(|server| {
                let key = setup.mount_keys.get(&server.name).cloned().unwrap_or_else(|| server.name.clone());
                (key, server)
            })
            .collect();
        if agents_server.is_none() && entries.is_empty() {
            if let Some(old) = setup.lease.take() {
                old.retire().await;
            }
            return;
        }
        match write_codex_mcp_file_with_keys(config_path, agents_server.as_ref(), &entries) {
            Ok(()) => {
                let old = std::mem::replace(&mut setup.lease, formal_extra.lease);
                if let Some(old) = old {
                    old.retire().await;
                }
            }
            Err(error) => {
                tracing::warn!(session = %resolved_id, %error, "cannot rewrite Codex MCP config after thread/start");
                if let Some(old) = setup.lease.take() {
                    old.retire().await;
                }
            }
        }
    }

    /// Re-register the in-memory [`McpLease`] for an adopted Codex app-server
    /// from its preserved `0600` `codex-<shim_id>.json` file.
    ///
    /// Returns `(lease, needs_refresh)`. When a known non-chat session
    /// (`chat == Some(false)`) has extra MCP tokens on disk that can no longer
    /// be rehydrated (e.g. past the 96h renewal window), `needs_refresh` is set
    /// so the app-server retires when idle or respawns between turns.
    pub(super) fn rehydrate_codex_mcp_lease(&self, id: &str, shim_id: &str, chat: Option<bool>) -> (Option<Arc<dyn McpLease>>, bool) {
        if chat == Some(true) {
            return (None, false);
        }
        let path = self.mcp_configs_dir.join(format!("codex-{shim_id}.json"));
        let tokens = read_codex_mcp_tokens(&path);
        if tokens.is_empty() {
            return (None, false);
        }
        match self.decoration.rehydrate_mcp_lease(Source::Codex, id, CODEX_AGENT_ID, &tokens) {
            Some(lease) => (Some(lease), false),
            None if chat == Some(false) => {
                tracing::info!(
                    session = %id,
                    "cannot rehydrate Codex extra MCP lease from saved config; scheduling refresh"
                );
                (None, true)
            }
            None => (None, false),
        }
    }

    /// Notify every live Codex app-server that the instance's extra MCP
    /// servers changed.
    pub(super) fn refresh_mcp(&self) {
        let servers = self.codex_servers.lock().unwrap_or_else(|e| e.into_inner());
        for handle in servers.values() {
            if handle.alive() {
                let _ = handle.tx.send(Cmd::RefreshMcp);
            }
        }
    }

    /// Resolve the account launch settings for an existing Codex session
    /// during a between-turn MCP respawn.
    async fn resolve_respawn_account(&self, account_id: Option<&str>) -> Result<Option<CodexAccount>, InjectError> {
        let Some(account_id) = account_id else {
            return Ok(None);
        };
        let launch = self.host.accounts.account_env(account_id).await?;
        require_provider(&launch, AccountProvider::Codex)?;
        Ok(Some(CodexAccount {
            id: account_id.to_string(),
            launch,
        }))
    }
}

impl Driver {
    /// Collect both user `config.toml` MCP specs and Droppen's extra
    /// `mcp-bridge` specs so idle/archive descendant checks never mistake
    /// injected MCP bridges for background user processes.
    async fn codex_mcp_specs(&self) -> Vec<McpSpec> {
        let codex_toml = crate::sessions::codex::CodexHome::of(&self.runs.host.paths).config();
        let mut specs = children::collect_codex_toml_mcp_specs(codex_toml).await;
        let injected = self.runs.decoration.extra_mcp_specs(CODEX_AGENT_ID).await;
        specs.extend(injected.iter().map(McpSpec::from_stdio_server));
        specs
    }

    fn codex_json_mcp_files(&self) -> Vec<PathBuf> {
        let mut files = Vec::new();
        if let Some(cwd) = self.record.cwd.as_deref() {
            files.push(Path::new(cwd).join(".mcp.json"));
        }
        files
    }

    /// List live non-MCP descendants of this Codex app-server using a process
    /// snapshot taken at or after `min_at`.
    pub(super) async fn codex_non_mcp_descendants_since(&self, min_at: Instant) -> Result<Vec<ChildProcess>, ()> {
        let extra_specs = self.codex_mcp_specs().await;
        let json_files = self.codex_json_mcp_files();
        let process_cache = self.runs.process_cache();
        children::list_non_mcp_descendants_since(&process_cache, self.record.cli_pid, json_files, &extra_specs, min_at).await
    }

    /// List live non-MCP descendants of this Codex app-server using the latest
    /// cached snapshot.
    pub(super) async fn codex_non_mcp_descendants(&self) -> Result<Vec<ChildProcess>, ()> {
        let extra_specs = self.codex_mcp_specs().await;
        let json_files = self.codex_json_mcp_files();
        let process_cache = self.runs.process_cache();
        children::list_non_mcp_descendants(&process_cache, self.record.cli_pid, json_files, &extra_specs).await
    }

    /// Handle [`Cmd::RefreshMcp`]: mark for refresh and clear any previous
    /// child-block delay so the idle deadline fires promptly on state change
    /// (preserving any retirement semaphore backoff).
    pub(super) fn on_refresh_mcp(&mut self) {
        if self.record.payload.chat != Some(false) || self.retiring || self.state.archived {
            return;
        }
        self.mcp.refresh = true;
        self.mcp.blocked_until = None;
    }

    /// Compute the next idle-retirement deadline, pulling the deadline to now
    /// when an MCP refresh or lease expiry is due while preserving semaphore
    /// backoff and child-block retry delays.
    pub(super) fn mcp_idle_deadline(&self, since: Instant) -> Option<tokio::time::Instant> {
        let grace = if self.mcp.due(self.record.payload.chat) {
            match self.mcp.blocked_until {
                Some(until) => Some(until.saturating_duration_since(tokio::time::Instant::from_std(since))),
                None => Some(Duration::ZERO),
            }
        } else {
            self.runs.effective_idle_grace(&self.record.session_id)
        };
        self.idle_guard.next_deadline(since, grace, self.runs.idle_env_override())
    }

    /// Whether the current idle-shutdown wakeup should ignore normal post-turn
    /// idle grace because an MCP refresh or lease expiry is due now.
    pub(super) fn mcp_ignore_grace(&self) -> bool {
        self.mcp.due(self.record.payload.chat) && self.mcp.blocked_until.is_none_or(|until| tokio::time::Instant::now() >= until)
    }

    /// Defer the next MCP-triggered idle-retirement probe when active subagents
    /// or non-MCP descendants are currently blocking retirement.
    pub(super) fn note_mcp_retire_blocked(&mut self) {
        if self.mcp.due(self.record.payload.chat) {
            let delay = self
                .runs
                .effective_idle_grace(&self.record.session_id)
                .unwrap_or(MCP_BLOCKED_RETRY_DEFAULT);
            self.mcp.blocked_until = Some(tokio::time::Instant::now() + delay);
        }
    }

    /// Gracefully stop the outgoing `codex app-server` before respawning a
    /// replacement on the same thread.
    async fn stop_process_for_respawn(&mut self) -> Result<(), InjectError> {
        if tokio::time::timeout(self.runs.close_grace(), self.link.close_stdin()).await.is_err() {
            self.link.kill_claude(libc::SIGTERM);
        }
        let close_deadline = Instant::now() + self.runs.close_grace();
        while procs::is_same_process(self.record.cli_pid, self.record.pid_token.as_deref()) && Instant::now() < close_deadline {
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        if procs::is_same_process(self.record.cli_pid, self.record.pid_token.as_deref()) {
            self.link.kill_claude(libc::SIGTERM);
            let term_deadline = Instant::now() + self.runs.retire_term_grace();
            while procs::is_same_process(self.record.cli_pid, self.record.pid_token.as_deref()) && Instant::now() < term_deadline {
                tokio::time::sleep(Duration::from_millis(50)).await;
            }
        }
        if procs::is_same_process(self.record.cli_pid, self.record.pid_token.as_deref()) {
            return Err(InjectError::message(
                "Codex App Server did not exit to refresh MCP servers; retry after it stops",
            ));
        }
        Ok(())
    }

    /// Between turns when a queued message is ready to submit: if extra MCP
    /// servers changed or the lease expired, gracefully stop the old
    /// `codex app-server` and spawn a replacement on the same thread before
    /// submitting the next turn.
    pub(super) async fn maybe_respawn_for_mcp(&mut self) -> Result<(), InjectError> {
        if !self.mcp.due(self.record.payload.chat) {
            return Ok(());
        }
        let account = self.runs.resolve_respawn_account(self.record.payload.codex_account.as_deref()).await?;

        self.decline_and_clear_pending_permissions().await;
        self.stop_process_for_respawn().await?;

        // Old process is gone: revoke its lease and delete its config file.
        self.mcp.lease = None;
        self.runs.remove_mcp_config(self.record.shim.as_deref());

        let cwd = session_workdir(&self.runs.host.paths, self.record.cwd.as_deref());
        let Some(thread_cwd) = cwd.to_str() else {
            return Err(InjectError::message("the session's working directory is not valid UTF-8"));
        };
        let mut permit = self.lease.respawn_permit();
        let permission = self.respawn_permission_hint();
        let opened = self
            .runs
            .open_codex_thread(
                &mut permit,
                &CodexOpenArgs {
                    id: Some(&self.record.session_id),
                    cwd: &cwd,
                    thread_cwd,
                    chat: self.record.payload.chat == Some(true),
                    permission,
                    account: account.as_ref(),
                    #[cfg(test)]
                    emit_test_steps: false,
                },
            )
            .await?;

        let old_run_id = self.record.run_id.clone();
        self.state.cursor = opened.link.at();
        self.state.granular_supported = opened.granular_supported;
        super::driver_io::apply_reopened_settings(&mut self.state, &opened.result);
        self.record = runs::RunRecord {
            run_id: new_uuid(),
            source: Source::Codex,
            session_id: self.record.session_id.clone(),
            cwd: self.record.cwd.clone(),
            cli_pid: opened.link.claude_pid(),
            started_at: iso8601(SystemTime::now()),
            pid_token: procs::start_token(opened.link.claude_pid()),
            resident: false,
            shim: Some(opened.sidecars.id().into()),
            payload: CodexRun {
                codex: Some(self.state.clone()),
                codex_account: self.record.payload.codex_account.clone(),
                chat: self.record.payload.chat,
                ..CodexRun::default()
            },
        };
        self.runs.host.journal.add(self.record.clone());
        self.runs.host.journal.remove(&old_run_id);
        self.link = opened.link;
        self.mcp.lease = opened.mcp_lease;
        self.mcp.refresh = false;
        self.mcp.blocked_until = None;
        self.idle_guard.reset_for_respawn();
        self.checkpoint();
        tracing::info!(
            session = %self.record.session_id,
            pid = self.record.cli_pid,
            shim = %opened.sidecars.id(),
            "restarted codex app-server to refresh extra MCP servers"
        );
        Ok(())
    }
}
