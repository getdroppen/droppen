//! What a session is given of the instance's extra MCP servers: one
//! `droppen mcp-bridge` per server its agent may use, pointed at the loopback
//! proxy with an `rhm1` token for this session. A server's own URL, headers,
//! command and environment never leave this server: not in the bridge's argv
//! or environment, and not in any config file the agent reads. A `stdio`
//! server's process runs here too ([`super::host`]).

use std::collections::HashMap;
use std::sync::Arc;

use droppen_base::process_env::{MCP_TOKEN_ENV, MCP_URL_ENV};
use droppen_base::time::now_ms;
use droppen_instance::db::scope;
use droppen_instance::instance::InstanceDirs;
use droppen_instance::paths::Paths;
use droppen_provider::{ExtraMcp, McpLease, StdioMcpServer};
use droppen_sessions::attention::seen::key_of;
use droppen_sessions::Source;

use super::lease::Lease;
use super::store::{McpServer, McpServerStore};
use super::token::{mint_token_with_secret, verify_renewal_with_secret_at, TokenScope};

/// The hidden subcommand an agent starts for each extra MCP server.
pub const BRIDGE_SUBCOMMAND: &str = "mcp-bridge";

/// Whether `server` is attached to agent sessions at all: it is enabled.
pub fn attached(server: &McpServer) -> bool {
    server.enabled
}

/// Whether `server` is attached to sessions of `agent`: it
/// is [`attached`], and its `agents` filter is empty or names `agent`.
pub fn attaches(server: &McpServer, agent: &str) -> bool {
    attached(server) && (server.agents.is_empty() || server.agents.iter().any(|allowed| allowed == agent))
}

/// Read-only predicate reporting whether `(source, agent)` is shadowed by a
/// pre-existing legacy custom ACP agent in `paths`. Wired at server startup
/// from `droppen_provider_acp::agents::is_shadowed_by_custom_acp`.
type CustomAcpChecker = fn(&Paths, Source, &str) -> bool;

static CUSTOM_ACP_CHECKER: std::sync::RwLock<Option<CustomAcpChecker>> = std::sync::RwLock::new(None);

/// Register the process-wide read-only checker used by
/// [`is_shadowed_by_custom_acp`] so `droppen-drive` never reads the ACP
/// registry's private kv scope or dispatches on `Source` variants directly.
pub fn register_custom_acp_checker(checker: CustomAcpChecker) {
    *CUSTOM_ACP_CHECKER.write().unwrap_or_else(|e| e.into_inner()) = Some(checker);
}

/// Whether `(source, agent)` is shadowed by a pre-existing legacy custom ACP
/// agent configured under the same reserved id.
///
/// While a legacy custom ACP agent exists under a reserved built-in provider
/// id (`claude`, `codex`, `agy`), explicit MCP `agents` filters naming that id
/// remain scoped strictly to the custom ACP agent rather than expanding to
/// native sessions without user action. Empty filters (`agents: []`) still
/// attach to all non-chat sessions.
pub fn is_shadowed_by_custom_acp(paths: &Paths, source: Source, agent: &str) -> bool {
    let checker = *CUSTOM_ACP_CHECKER.read().unwrap_or_else(|e| e.into_inner());
    checker.is_some_and(|check| check(paths, source, agent))
}

/// Pure source-aware attachment check given whether `(source, agent)` is
/// shadowed by a legacy custom ACP agent.
pub(crate) fn attaches_for_source_with_shadow(server: &McpServer, agent: &str, shadowed: bool) -> bool {
    if !attached(server) {
        return false;
    }
    if server.agents.is_empty() {
        return true;
    }
    if shadowed {
        return false;
    }
    server.agents.iter().any(|allowed| allowed == agent)
}

/// Whether `server` is attached to sessions of `source` running `agent`:
/// enabled, and either `agents` is empty or names `agent` without being
/// shadowed by a legacy custom ACP agent of the same id.
pub fn attaches_for_source(paths: &Paths, server: &McpServer, source: Source, agent: &str) -> bool {
    attaches_for_source_with_shadow(server, agent, is_shadowed_by_custom_acp(paths, source, agent))
}

/// The extra MCP servers session `id` of `source`, running `agent`, is given
/// ([`bridges_for`]), and the [`Lease`] their tokens are good for, which the
/// process given them is to hold.
pub async fn extra_for(paths: &Paths, instance: &InstanceDirs, source: Source, id: &str, agent: &str) -> ExtraMcp {
    let given: Vec<McpServer> = McpServerStore::of(paths)
        .list()
        .into_iter()
        .filter(|server| attaches_for_source(paths, server, source, agent))
        .collect();
    if given.is_empty() {
        return ExtraMcp::default();
    }
    let lease = Lease::new(paths, source, id);
    let servers = bridges(paths, instance, source, id, agent, given, lease.nonce()).await;
    for server in &servers {
        lease.issued_to(&server.name);
    }
    ExtraMcp {
        lease: (!servers.is_empty()).then(|| Arc::new(lease) as Arc<dyn McpLease>),
        servers,
    }
}

/// What [`extra_for`] would start for `agent`'s sessions, as a
/// command and its arguments, no token issued: the one bridge command, when
/// any server is the agent's.
pub fn specs_for(paths: &Paths, agent: &str) -> Vec<StdioMcpServer> {
    let any = McpServerStore::of(paths).list().iter().any(|server| attaches(server, agent));
    match std::env::current_exe() {
        Ok(command) if any => vec![StdioMcpServer {
            name: BRIDGE_SUBCOMMAND.to_string(),
            command,
            args: vec![BRIDGE_SUBCOMMAND.to_string()],
            env: Vec::new(),
        }],
        _ => Vec::new(),
    }
}

/// Re-register an in-memory [`Lease`] after a server restart from validated
/// `rhm1` tokens recovered from a live resident's private (`0600`) MCP config
/// file (`claude-<shim>.json` or `codex-<shim>.json`).
///
/// Every token is verified against the instance's signing secret, checked for
/// `(source, id, agent)` scope, checked against the durable session revocation
/// watermark (`scope::MCP_PROXY_REVOKED`), and required to still be within its
/// renewal window. Returns `None` if no valid token survives verification.
pub fn rehydrate_lease(
    paths: &Paths,
    instance: &InstanceDirs,
    source: Source,
    id: &str,
    agent: &str,
    tokens: &[String],
) -> Option<Arc<dyn McpLease>> {
    if tokens.is_empty() || id.is_empty() || agent.is_empty() {
        return None;
    }
    let secret = droppen_notify::notify::store::read_secret_sync(paths)?;
    let session_key = key_of(source, id);
    let revoked_at = droppen_instance::db::at(paths.instance_db())
        .kv_get(scope::MCP_PROXY_REVOKED, &session_key)
        .and_then(|mark| mark.parse::<u64>().ok());
    let now = u64::try_from(now_ms()).unwrap_or(0);

    let mut chosen_nonce: Option<String> = None;
    let mut servers: HashMap<String, u64> = HashMap::new();
    for raw in tokens {
        let Ok(caller) = verify_renewal_with_secret_at(&secret, instance.name(), raw.trim(), now) else {
            continue;
        };
        if caller.source() != source || caller.session_id() != id || caller.agent_id() != agent {
            continue;
        }
        if revoked_at.is_some_and(|mark| caller.iat_ms() <= mark) {
            continue;
        }
        let nonce = caller.nonce();
        match &chosen_nonce {
            None => chosen_nonce = Some(nonce.to_string()),
            Some(expected) if expected != nonce => continue,
            Some(_) => {}
        }
        servers
            .entry(caller.server_id().to_string())
            .and_modify(|seen| *seen = (*seen).max(caller.iat_ms()))
            .or_insert_with(|| caller.iat_ms());
    }
    let nonce = chosen_nonce?;
    let lease = Lease::rehydrate(paths, source, id, nonce, servers);
    Some(Arc::new(lease) as Arc<dyn McpLease>)
}

/// The bridges session `id` of `source`, running the ACP agent `agent`, is
/// given, in server id order, for the process holding the lease `nonce`;
/// none when this server has not written its port yet or has no signing
/// secret, which a session survives.
pub async fn bridges_for(paths: &Paths, instance: &InstanceDirs, source: Source, id: &str, agent: &str, nonce: &str) -> Vec<StdioMcpServer> {
    let given = McpServerStore::of(paths)
        .list()
        .into_iter()
        .filter(|server| attaches_for_source(paths, server, source, agent))
        .collect();
    bridges(paths, instance, source, id, agent, given, nonce).await
}

async fn bridges(paths: &Paths, instance: &InstanceDirs, source: Source, id: &str, agent: &str, servers: Vec<McpServer>, nonce: &str) -> Vec<StdioMcpServer> {
    if servers.is_empty() {
        return Vec::new();
    }
    let Some(port) = tokio::fs::read_to_string(instance.port_file())
        .await
        .ok()
        .and_then(|port| port.trim().parse::<u16>().ok())
    else {
        tracing::warn!("mcp: this server's port is not known yet; no extra MCP servers attached");
        return Vec::new();
    };
    let secret = match droppen_notify::notify::store::secret(paths).await {
        Ok(secret) => secret,
        Err(error) => {
            tracing::warn!(%error, "mcp: no usable token secret; no extra MCP servers attached");
            return Vec::new();
        }
    };
    let Ok(binary) = std::env::current_exe() else {
        tracing::warn!("mcp: this server's own executable is unknown; no extra MCP servers attached");
        return Vec::new();
    };
    servers
        .into_iter()
        .filter_map(|server| {
            let scope = TokenScope {
                source,
                session_id: id,
                agent_id: agent,
                server_id: &server.id,
                generation: &server.generation,
                nonce,
            };
            let Some(token) = mint_token_with_secret(&secret, instance.name(), scope) else {
                tracing::warn!(server_id = %server.id, "mcp: cannot mint a proxy token; server not attached");
                return None;
            };
            Some(StdioMcpServer {
                name: server.id.clone(),
                command: binary.clone(),
                args: vec![BRIDGE_SUBCOMMAND.to_string()],
                env: vec![
                    (MCP_URL_ENV.to_string(), format!("http://127.0.0.1:{port}/api/mcp-proxy/{}", server.id)),
                    (MCP_TOKEN_ENV.to_string(), token),
                ],
            })
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::mcp::store::{McpHeaderInput, McpServerUpdate, McpTransport};
    use crate::mcp::token::verify_token_with_secret;

    fn http(url: &str, agents: Vec<&str>) -> McpServerUpdate {
        McpServerUpdate {
            transport: Some(McpTransport::Http).into(),
            url: Some(url.to_string()).into(),
            agents: Some(agents.into_iter().map(str::to_string).collect()).into(),
            headers: Some(vec![McpHeaderInput {
                name: "Authorization".into(),
                value: "Bearer example-attach-aaaaaaaa".into(),
            }])
            .into(),
            ..Default::default()
        }
    }

    #[tokio::test]
    async fn a_session_gets_a_bridge_per_server_its_agent_may_use_and_never_a_credential() {
        let home = tempfile::tempdir().expect("tempdir");
        let paths = Paths::for_instance(home.path().to_path_buf(), "default");
        let instance = InstanceDirs::new(&paths.data_dir(), "default").expect("instance");
        std::fs::create_dir_all(instance.port_file().parent().expect("instance dir")).expect("instance dir");
        std::fs::write(instance.port_file(), "4800\n").expect("port");
        let store = McpServerStore::of(&paths);
        store.upsert("example-all", &http("https://mcp.example.test/mcp?key=example-query-bbbbbbbb", vec![])).expect("all");
        store.upsert("example-only-other", &http("https://mcp.example.test/mcp", vec!["other-agent"])).expect("other");
        store.upsert("example-only-this", &http("https://mcp.example.test/mcp", vec!["example-agent"])).expect("this");
        store
            .upsert(
                "example-off",
                &McpServerUpdate {
                    enabled: Some(false).into(),
                    ..http("https://mcp.example.test/mcp", vec![])
                },
            )
            .expect("off");
        store
            .upsert(
                "example-local",
                &McpServerUpdate {
                    transport: Some(McpTransport::Stdio).into(),
                    command: Some("example-bin".into()).into(),
                    ..Default::default()
                },
            )
            .expect("stdio");

        let bridges = bridges_for(&paths, &instance, Source::Acp, "sess-1", "example-agent", "nonce-1").await;
        let names: Vec<&str> = bridges.iter().map(|bridge| bridge.name.as_str()).collect();
        assert_eq!(names, ["example-all", "example-local", "example-only-this"], "a stdio server too, hosted by the proxy");

        let secret = droppen_notify::notify::store::secret(&paths).await.expect("secret");
        for bridge in &bridges {
            assert_eq!(bridge.args, [BRIDGE_SUBCOMMAND]);
            let env: Vec<&str> = bridge.env.iter().map(|(name, _)| name.as_str()).collect();
            assert_eq!(env, [MCP_URL_ENV, MCP_TOKEN_ENV]);
            assert_eq!(bridge.env[0].1, format!("http://127.0.0.1:4800/api/mcp-proxy/{}", bridge.name));
            let caller = verify_token_with_secret(&secret, "default", &bridge.env[1].1).expect("a valid token");
            assert_eq!(caller.server_id(), bridge.name);
            assert_eq!(caller.agent_id(), "example-agent");
            assert_eq!(caller.session_key(), "acp/sess-1");
            assert_eq!(caller.generation(), store.get(&bridge.name).expect("server").generation);
            assert_eq!(caller.nonce(), "nonce-1");
            let described = format!("{bridge:?}");
            let token = bridge.env[1].1.as_str();
            for credential in ["example-attach-aaaaaaaa", "example-query-bbbbbbbb", "mcp.example.test", token] {
                assert!(!described.contains(credential), "{described}");
            }
        }

        // The tokens are good for as long as the process holds its lease.
        let extra = extra_for(&paths, &instance, Source::Acp, "sess-1", "example-agent").await;
        assert_eq!(extra.servers.len(), 3);
        let caller = verify_token_with_secret(&secret, "default", &extra.servers[0].env[1].1).expect("a valid token");
        assert!(crate::mcp::lease::is_live(&paths, &caller));
        assert!(!format!("{extra:?}").contains(&extra.servers[0].env[1].1), "the token is not shown");
        drop(extra);
        assert!(!crate::mcp::lease::is_live(&paths, &caller), "dropped with the process");

        // What the idle check tells the bridges by: their command, no token.
        let specs = specs_for(&paths, "example-agent");
        assert_eq!(specs.len(), 1);
        assert_eq!(specs[0].args, [BRIDGE_SUBCOMMAND]);
        assert!(specs[0].env.is_empty());
        assert!(specs_for(&paths, "nobody").len() == 1, "example-all is every agent's");

        // No port yet: nothing, rather than a bridge that cannot connect.
        std::fs::remove_file(instance.port_file()).expect("rm port");
        assert!(bridges_for(&paths, &instance, Source::Acp, "sess-1", "example-agent", "nonce-1").await.is_empty());
    }
}
