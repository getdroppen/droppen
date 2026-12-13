//! Extra MCP server mounting, `thread/start` lease rebinding, renewal, and
//! restart lease rehydration for Codex App Server sessions.
//!
//! Each extra MCP server is passed to `codex app-server` as a single
//! whole-table TOML override:
//!
//! ```text
//! -c mcp_servers.<key>={command="...",args=["mcp-bridge"],env={DROPPEN_MCP_CONFIG="...",DROPPEN_MCP_SERVER="<key>"}}
//! ```
//!
//! Because Codex deep-merges `-c` TOML tables onto existing `[mcp_servers.<id>]`
//! tables in its configuration layers (`$CODEX_HOME/config.toml`,
//! `/etc/codex/config.toml`, and trusted project `.codex/config.toml`), Droppen
//! inspects those layers read-only before spawning. When `<id>` already exists
//! in an active layer (HTTP or stdio), Droppen disables the user entry for this
//! session (`-c mcp_servers.<id>.enabled=false` for global/user layers, or
//! `config: {"mcp_servers.<id>.enabled": false}` on `thread/start` /
//! `thread/resume` for project-only layers) and mounts Droppen's bridge under a
//! deterministic non-colliding alias (`<id>-droppen`, `<id>-droppen-2`, ...).
//! User config files are never modified; disabling or deleting the Droppen
//! server removes both overrides so the user entry resumes cleanly. Credentials
//! (`rhm1` tokens) live solely inside the instance-private `0600`
//! `codex-<shim>.json` file under `"servers"`.

use std::collections::{HashMap, HashSet};
use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Instant, SystemTime};

use serde_json::{json, Map, Value};

use droppen_accounts::store::AccountProvider;
use droppen_base::process_env::{
    clean_env, clean_env_bare, Env, AGENTS_TOKEN_ENV, AGENTS_URL_ENV, MCP_CONFIG_ENV, MCP_SERVER_ENV, MCP_TOKEN_ENV,
    MCP_URL_ENV,
};
use droppen_base::procs;
use droppen_base::time::iso8601;
use droppen_provider::children::{self, ChildProcess, McpSpec};
use droppen_provider::common::{new_uuid, session_workdir};
use droppen_provider::{require_provider, runs, shim, InjectError, McpLease, StdioMcpServer};
use droppen_sessions::Source;

use super::codex_config::{discover_existing_codex_mcp, resolve_codex_mounts};
use super::driver::Driver;
use super::protocol::{
    rpc, rpc_raw, write, ApprovalPolicy, ClientInfo, InitializeParams, NoParams, Notification, ThreadParams,
    ThreadSettings,
};
use super::{codex_mcp_args, toml_string, Cmd, CodexAccount, CodexRun, CodexRuns};

/// Agent identifier used in MCP `agents` filters for Codex sessions.
pub(super) const CODEX_AGENT_ID: &str = "codex";

/// Maximum bytes read from `codex-<shim>.json` when rehydrating leases after a
/// server restart (256 KiB).
const MAX_REHYDRATE_BYTES: u64 = 256 * 1024;

/// Maximum canonical server id length accepted from Droppen MCP settings.
const MAX_SERVER_KEY_LEN: usize = 64;

/// Maximum Codex mount key length (allows a 64-byte slug plus `-droppen-<n>`).
const MAX_MOUNT_KEY_LEN: usize = 96;

/// Per-driver extra MCP state (process-scoped lease + deferred refresh flag).
pub(super) struct DriverMcp {
    pub(super) lease: Option<Arc<dyn McpLease>>,
    pub(super) refresh: bool,
}

impl DriverMcp {
    pub(super) fn new(lease: Option<Arc<dyn McpLease>>) -> Self {
        Self { lease, refresh: false }
    }

    pub(super) fn due(&self, chat: bool) -> bool {
        !chat && (self.refresh || self.lease.as_ref().is_some_and(|lease| lease.expired()))
    }

    pub(super) fn clear(&mut self) {
        self.lease = None;
        self.refresh = false;
    }
}

/// Prepared `-c mcp_servers.*` flags, per-thread `config` overrides, `0600`
/// config path, and process-scoped [`McpLease`] for a `codex app-server` spawn.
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
    fn empty() -> Self {
        Self {
            config_path: None,
            args: Vec::new(),
            lease: None,
            has_agents: false,
            has_extra: false,
            mount_keys: HashMap::new(),
            thread_config: Map::new(),
        }
    }

    /// Optional `config` map to pass on `thread/start` and `thread/resume`.
    pub(super) fn thread_config(&self) -> Option<&Map<String, Value>> {
        (!self.thread_config.is_empty()).then_some(&self.thread_config)
    }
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
        && key
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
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
    let encoded_args = server
        .args
        .iter()
        .map(|arg| toml_string(arg))
        .collect::<Vec<_>>()
        .join(",");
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
pub(crate) fn write_codex_mcp_file(
    path: &Path,
    agents: Option<&StdioMcpServer>,
    extra: &[StdioMcpServer],
) -> Result<(), String> {
    let entries: Vec<(String, &StdioMcpServer)> = extra.iter().map(|s| (s.name.clone(), s)).collect();
    write_codex_mcp_file_with_keys(path, agents, &entries)
}

/// Extract extra MCP `rhm1` tokens from a private (`0600`) `codex-<shim>.json`
/// file for post-restart lease rehydration.
pub(crate) fn read_codex_mcp_tokens(path: &Path) -> Vec<String> {
    let Ok(file) = std::fs::File::open(path) else {
        return Vec::new();
    };
    if droppen_base::fsutil::check_private_file(&file).is_err() {
        return Vec::new();
    }
    let mut buf = Vec::new();
    if file.take(MAX_REHYDRATE_BYTES + 1).read_to_end(&mut buf).is_err() {
        return Vec::new();
    }
    if buf.len() as u64 > MAX_REHYDRATE_BYTES {
        return Vec::new();
    }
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

impl CodexRuns {
    /// Prepare `-c mcp_servers.*` arguments, per-thread `config` disables,
    /// pre-spawn `0600` `codex-<shim>.json` credentials file, and the
    /// process-scoped [`McpLease`] (temporary `starting-<shim>` lease when
    /// `id` is `None`).
    pub(super) async fn prepare_codex_mcp(
        &self,
        id: Option<&str>,
        shim_id: &str,
        chat: bool,
        cwd: &Path,
        env: &Env,
    ) -> CodexMcpSetup {
        if chat {
            return CodexMcpSetup::empty();
        }
        let config_path = self.mcp_configs_dir.join(format!("codex-{shim_id}.json"));
        let agents_server = match id {
            Some(id) => self.decoration.mcp_servers(Source::Codex, id).await,
            None => self.decoration.pending_mcp_servers(Source::Codex).await,
        }
        .into_iter()
        .next();

        let startup_session = format!("starting-{shim_id}");
        let lease_session = id.unwrap_or(&startup_session);
        let extra = self
            .decoration
            .extra_mcp_servers(Source::Codex, lease_session, CODEX_AGENT_ID)
            .await;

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
            let cwd_cloned = cwd.to_path_buf();
            tokio::task::spawn_blocking(move || discover_existing_codex_mcp(&paths, &env_cloned, &cwd_cloned))
                .await
                .unwrap_or_default()
        };

        let resolved = resolve_codex_mounts(valid_candidates, &existing, &reserved);
        let mut mount_keys = HashMap::new();
        let mut thread_config = Map::new();
        let mut mounted = Vec::new();
        for item in resolved {
            let extra_args = codex_extra_mcp_args_as(&item.server, &item.mount_key, &config_path);
            if extra_args.is_empty() {
                tracing::warn!(name = %item.server.name, mount_key = %item.mount_key, "ignoring Codex extra MCP server with invalid mount key");
                continue;
            }
            if item.disable_global {
                args.push("-c".to_string());
                args.push(format!("mcp_servers.{}.enabled=false", item.server.name));
            } else if item.disable_project {
                thread_config.insert(format!("mcp_servers.{}.enabled", item.server.name), Value::Bool(false));
            }
            args.extend(extra_args);
            mount_keys.insert(item.server.name.clone(), item.mount_key.clone());
            mounted.push((item.mount_key, item.server));
        }
        let has_extra = !mounted.is_empty();

        if !has_agents && !has_extra {
            return CodexMcpSetup::empty();
        }

        // On `thread/resume` (`id.is_some()`), write both `droppen-agents` and
        // extra MCP tokens up front. On `thread/start` (`id.is_none()`), write
        // the temporary startup extra MCP tokens up front so `mcp-bridge` can
        // answer `initialize`/`tools/list` during `thread/start`; `droppen-agents`
        // and the formal extra lease are written atomically once `thread.id`
        // arrives (`rebind_codex_mcp`).
        let prewrite_agents = id.and(agents_for_file.as_ref());
        let needs_prewrite = prewrite_agents.is_some() || has_extra;
        if needs_prewrite {
            let entries: Vec<(String, &StdioMcpServer)> = mounted.iter().map(|(k, s)| (k.clone(), s)).collect();
            if let Err(error) = write_codex_mcp_file_with_keys(&config_path, prewrite_agents, &entries) {
                tracing::warn!(%error, "cannot write Codex MCP config; skipping injected MCP servers");
                return CodexMcpSetup::empty();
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
            self.decoration
                .extra_mcp_servers(Source::Codex, resolved_id, CODEX_AGENT_ID)
                .await
        } else {
            droppen_provider::ExtraMcp::default()
        };
        if agents_server.is_none() && formal_extra.servers.is_empty() {
            setup.lease = None;
            return;
        }
        let entries: Vec<(String, &StdioMcpServer)> = formal_extra
            .servers
            .iter()
            .map(|server| {
                let key = setup
                    .mount_keys
                    .get(&server.name)
                    .cloned()
                    .unwrap_or_else(|| server.name.clone());
                (key, server)
            })
            .collect();
        match write_codex_mcp_file_with_keys(config_path, agents_server.as_ref(), &entries) {
            Ok(()) => {
                setup.lease = formal_extra.lease;
            }
            Err(error) => {
                tracing::warn!(session = %resolved_id, %error, "cannot rewrite Codex MCP config after thread/start");
                setup.lease = None;
            }
        }
    }

    /// Re-register the in-memory [`McpLease`] for an adopted Codex app-server
    /// from its preserved `0600` `codex-<shim_id>.json` file.
    pub(super) fn rehydrate_codex_mcp_lease(&self, id: &str, shim_id: &str, chat: bool) -> Option<Arc<dyn McpLease>> {
        if chat {
            return None;
        }
        let path = self.mcp_configs_dir.join(format!("codex-{shim_id}.json"));
        let tokens = read_codex_mcp_tokens(&path);
        if tokens.is_empty() {
            return None;
        }
        self.decoration.rehydrate_mcp_lease(Source::Codex, id, CODEX_AGENT_ID, &tokens)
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
        children::list_non_mcp_descendants_since(&process_cache, self.record.cli_pid, json_files, &extra_specs, min_at)
            .await
    }

    /// List live non-MCP descendants of this Codex app-server using the latest
    /// snapshot.
    pub(super) async fn codex_non_mcp_descendants(&self) -> Result<Vec<ChildProcess>, ()> {
        let extra_specs = self.codex_mcp_specs().await;
        let json_files = self.codex_json_mcp_files();
        let process_cache = self.runs.process_cache();
        children::list_non_mcp_descendants(&process_cache, self.record.cli_pid, json_files, &extra_specs).await
    }

    /// Handle [`Cmd::RefreshMcp`]: retire immediately if idle, else defer to
    /// between turns without disturbing the active turn.
    pub(super) async fn on_refresh_mcp(&mut self) {
        if self.record.payload.chat || self.retiring || self.state.archived {
            return;
        }
        self.mcp.refresh = true;
        self.try_mcp_idle_retire().await;
    }

    /// If an MCP refresh or lease expiry is due and the session is idle,
    /// retire immediately without waiting for the normal idle grace period.
    pub(super) async fn try_mcp_idle_retire(&mut self) {
        if !self.mcp.due(self.record.payload.chat) || self.is_busy_for_idle() {
            return;
        }
        self.idle_shutdown_inner(true).await;
    }

    /// Between turns when a queued message is ready to submit: if extra MCP
    /// servers changed or the lease expired, gracefully stop the old
    /// `codex app-server` and spawn a replacement on the same thread before
    /// submitting the next turn.
    pub(super) async fn maybe_respawn_for_mcp(&mut self) -> Result<(), InjectError> {
        if !self.mcp.due(self.record.payload.chat) {
            return Ok(());
        }
        self.mcp.refresh = false;
        let account = self
            .runs
            .resolve_respawn_account(self.record.payload.codex_account.as_deref())
            .await?;

        // Close stdin politely and wait for the old process to exit before
        // spawning a replacement on the same Codex thread.
        if tokio::time::timeout(self.runs.close_grace(), self.link.close_stdin()).await.is_err() {
            self.link.kill_claude(libc::SIGTERM);
        }
        let close_deadline = Instant::now() + self.runs.close_grace();
        while procs::is_same_process(self.record.cli_pid, self.record.pid_token.as_deref())
            && Instant::now() < close_deadline
        {
            tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        }
        if procs::is_same_process(self.record.cli_pid, self.record.pid_token.as_deref()) {
            self.link.kill_claude(libc::SIGTERM);
            let term_deadline = Instant::now() + self.runs.retire_term_grace();
            while procs::is_same_process(self.record.cli_pid, self.record.pid_token.as_deref())
                && Instant::now() < term_deadline
            {
                tokio::time::sleep(std::time::Duration::from_millis(50)).await;
            }
        }
        if procs::is_same_process(self.record.cli_pid, self.record.pid_token.as_deref()) {
            return Err(InjectError::message(
                "Codex App Server did not exit to refresh MCP servers; retry after it stops",
            ));
        }

        // Old process is gone: revoke its lease and delete its config file.
        self.mcp.lease = None;
        self.runs.remove_mcp_config(self.record.shim.as_deref());

        let cwd = session_workdir(&self.runs.host.paths, self.record.cwd.as_deref());
        let Some(thread_cwd) = cwd.to_str() else {
            return Err(InjectError::message("the session's working directory is not valid UTF-8"));
        };
        let sidecars = shim::Sidecars::new(self.runs.host.shim_dir.clone(), new_uuid());
        let launch = account.as_ref().map(|account| &account.launch);
        let mut args: Vec<String> = vec!["app-server".into()];
        args.extend(launch.into_iter().flat_map(|launch| launch.extra_args.iter().cloned()));
        let env = match launch {
            Some(launch) => clean_env(launch.env.iter().cloned()),
            None => clean_env_bare(),
        };
        let mcp_setup = self
            .runs
            .prepare_codex_mcp(Some(&self.record.session_id), sidecars.id(), false, &cwd, &env)
            .await;
        args.extend(mcp_setup.args.iter().cloned());
        #[cfg(test)]
        droppen_provider::testing::shims_run_as(super::tests::SHIMS);
        let permit = self.lease.respawn_permit();
        let mut new_link = match shim::spawn_via_shim(shim::Spawn {
            permit: &permit,
            sidecars: &sidecars,
            program: "codex",
            args: &args,
            workdir: Some(&cwd),
            env: &env,
            buffer_bytes: None,
        })
        .await
        {
            Ok(link) => link,
            Err(error) => {
                self.runs.remove_mcp_config(Some(sidecars.id()));
                return Err(InjectError::message(error.to_string()));
            }
        };

        let setup = async {
            let client_info = ClientInfo {
                name: "remote_hand",
                title: "remote-hand",
                version: droppen_http::PACKAGE_VERSION,
            };
            rpc(&self.runs, &mut new_link, "initialize", InitializeParams { client_info }).await?;
            write(
                &mut new_link,
                &Notification {
                    method: "initialized",
                    params: NoParams {},
                },
            )
            .await?;
            let mut params = ThreadParams {
                cwd: thread_cwd,
                approval_policy: ApprovalPolicy::Never,
                thread_id: Some(&self.record.session_id),
                exclude_turns: true,
                model_provider: launch
                    .is_some_and(|launch| !launch.extra_args.is_empty())
                    .then_some(crate::login::CODEX_PROVIDER_ID),
                base_instructions: None,
                config: mcp_setup.thread_config(),
            };
            let result = match rpc_raw(&self.runs, &mut new_link, "thread/resume", &params).await {
                Ok(result) => result,
                Err(failure) if failure.is_exclude_turns_rejection() => {
                    params.exclude_turns = false;
                    rpc(&self.runs, &mut new_link, "thread/resume", &params).await?
                }
                Err(failure) => return Err(failure.into_inject_error()),
            };
            if result["thread"]["id"].as_str() != Some(self.record.session_id.as_str()) {
                return Err(InjectError::message("Codex resumed a different thread"));
            }
            Ok::<_, InjectError>(result)
        }
        .await;

        let result = match setup {
            Ok(result) => result,
            Err(error) => {
                self.runs.remove_mcp_config(Some(sidecars.id()));
                let _ = new_link.close_stdin().await;
                return Err(error);
            }
        };

        let old_run_id = self.record.run_id.clone();
        self.state.cursor = new_link.at();
        self.state.settings = serde_json::to_value(ThreadSettings {
            model: &result["model"],
            effort: &result["reasoningEffort"],
            sandbox_policy: &result["sandbox"],
        })
        .expect("thread settings encode");
        self.record = runs::RunRecord {
            run_id: new_uuid(),
            source: Source::Codex,
            session_id: self.record.session_id.clone(),
            cwd: self.record.cwd.clone(),
            cli_pid: new_link.claude_pid(),
            started_at: iso8601(SystemTime::now()),
            pid_token: procs::start_token(new_link.claude_pid()),
            resident: false,
            shim: Some(sidecars.id().into()),
            payload: CodexRun {
                codex: Some(self.state.clone()),
                codex_account: self.record.payload.codex_account.clone(),
                chat: self.record.payload.chat,
                ..CodexRun::default()
            },
        };
        self.runs.host.journal.add(self.record.clone());
        self.runs.host.journal.remove(&old_run_id);
        self.link = new_link;
        self.mcp.lease = mcp_setup.lease;
        self.idle_guard.reset_for_respawn();
        self.checkpoint();
        tracing::info!(
            session = %self.record.session_id,
            pid = self.record.cli_pid,
            shim = %sidecars.id(),
            "restarted codex app-server to refresh extra MCP servers"
        );
        Ok(())
    }
}
