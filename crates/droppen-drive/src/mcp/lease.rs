//! Which processes a session's `rhm1` tokens are good for.
//!
//! Each process given extra MCP servers is given them under a fresh nonce,
//! which every token minted or renewed for it carries ([`super::TokenScope`]).
//! The nonce is live for as long as the process holds its [`Lease`], in this
//! server's memory only: a process that ends (it exits, idles out, is
//! replaced, or its session is archived) drops it, and its tokens are refused
//! from then on, renewed or not. A restart of this server ends every one, and
//! the sessions get new ones as their processes start again.
//!
//! A lease also says when each server's token last was issued. A token past
//! its expiry is still renewed for [`RENEWAL_GRACE`] after it ([`renewable`]),
//! and for nothing else, so a bridge that slept past its renewal (a laptop
//! shut for the night) renews its own on waking. A process one of whose
//! tokens is past that too, or whose bridge was refused, is started anew
//! before its session's next turn ([`droppen_provider::McpLease`]): the
//! oldest of them counts.

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::{Mutex, OnceLock};
use std::time::Duration;

use droppen_base::time::now_ms;
use droppen_instance::paths::Paths;
use droppen_sessions::attention::seen::key_of;
use droppen_sessions::Source;

use super::token::{McpProxyCaller, DEFAULT_TOKEN_TTL};

/// One process's place: the instance (its database), the session, the nonce.
type Key = (PathBuf, String, String);

/// How long past its expiry a token may still be renewed: renewed, and used
/// for nothing else meanwhile (the guard lets a token this far past its
/// expiry through to the renewal route only), while the process it was issued
/// to still runs, its server's generation is the same and its session is not
/// revoked. A deliberate trade-off, the project's call: a laptop shut or
/// asleep over a weekend wakes with its sessions' extra MCP servers working,
/// each bridge renewing its own token, at the cost of a token taken from such
/// a process being good, for a renewal, that much longer. Past it, the
/// process is started anew before its session's next turn.
pub const RENEWAL_GRACE: Duration = Duration::from_secs(72 * 60 * 60);

/// When each live process's tokens were issued, in Unix milliseconds.
#[derive(Debug, Default)]
struct Issued {
    /// When the process was given them.
    given: u64,
    /// When each server's last was issued, by server id, a renewal's included.
    servers: HashMap<String, u64>,
}

impl Issued {
    /// The oldest token the process holds: its servers' oldest, or when it
    /// was given them, if none was noted.
    fn oldest(&self) -> u64 {
        self.servers.values().copied().min().unwrap_or(self.given)
    }
}

fn live() -> &'static Mutex<HashMap<Key, Issued>> {
    static LIVE: OnceLock<Mutex<HashMap<Key, Issued>>> = OnceLock::new();
    LIVE.get_or_init(Mutex::default)
}

fn now() -> u64 {
    u64::try_from(now_ms()).unwrap_or(0)
}

fn ttl_ms() -> u64 {
    u64::try_from(DEFAULT_TOKEN_TTL.as_millis()).unwrap_or(u64::MAX)
}

fn grace_ms() -> u64 {
    u64::try_from(RENEWAL_GRACE.as_millis()).unwrap_or(u64::MAX)
}

/// One process's hold on its tokens; dropped with the process.
#[derive(Debug)]
pub struct Lease {
    key: Key,
}

impl Lease {
    /// A new nonce for a process of session `session_id` of `source`, live
    /// from now, its tokens issued now.
    pub fn new(paths: &Paths, source: Source, session_id: &str) -> Self {
        let key = (paths.instance_db(), key_of(source, session_id), droppen_provider::common::new_uuid());
        let issued = Issued {
            given: now(),
            servers: HashMap::new(),
        };
        live().lock().unwrap_or_else(|poisoned| poisoned.into_inner()).insert(key.clone(), issued);
        Self { key }
    }

    /// Re-register an existing process nonce after a server restart so a live
    /// shim-hosted agent can keep calling `/api/mcp-proxy/{id}` without
    /// interruption. `servers` records each server's verified token `iat_ms`.
    pub fn rehydrate(
        paths: &Paths,
        source: Source,
        session_id: &str,
        nonce: String,
        servers: HashMap<String, u64>,
    ) -> Self {
        let key = (paths.instance_db(), key_of(source, session_id), nonce);
        let given = servers.values().copied().min().unwrap_or_else(now);
        let issued = Issued { given, servers };
        live().lock().unwrap_or_else(|poisoned| poisoned.into_inner()).insert(key.clone(), issued);
        Self { key }
    }

    /// Note that a token for `server_id` was issued to the process now.
    pub fn issued_to(&self, server_id: &str) {
        if let Some(issued) = live().lock().unwrap_or_else(|poisoned| poisoned.into_inner()).get_mut(&self.key) {
            issued.servers.insert(server_id.to_string(), now());
        }
    }

    /// The nonce its tokens carry.
    pub fn nonce(&self) -> &str {
        &self.key.2
    }
}

impl Drop for Lease {
    fn drop(&mut self) {
        live().lock().unwrap_or_else(|poisoned| poisoned.into_inner()).remove(&self.key);
        let _ = super::host::stop_lease(&self.key.0, &self.key.1, &self.key.2);
    }
}

impl droppen_provider::McpLease for Lease {
    /// Past renewing: the oldest of its tokens expired more than
    /// [`RENEWAL_GRACE`] ago.
    fn expired(&self) -> bool {
        let oldest = live().lock().unwrap_or_else(|poisoned| poisoned.into_inner()).get(&self.key).map(Issued::oldest);
        oldest.is_none_or(|oldest| oldest.saturating_add(ttl_ms()).saturating_add(grace_ms()) <= now())
    }

    fn retire(&self) -> futures_util::future::BoxFuture<'_, ()> {
        live().lock().unwrap_or_else(|poisoned| poisoned.into_inner()).remove(&self.key);
        let pending = super::host::stop_lease(&self.key.0, &self.key.1, &self.key.2);
        Box::pin(async move {
            for mut done in pending {
                let _ = done.wait_for(|done| *done).await;
            }
        })
    }
}

fn key(paths: &Paths, caller: &McpProxyCaller) -> Key {
    (paths.instance_db(), caller.session_key(), caller.nonce().to_string())
}

/// Whether the process `caller`'s token was issued to still holds its lease.
pub fn is_live(paths: &Paths, caller: &McpProxyCaller) -> bool {
    live().lock().unwrap_or_else(|poisoned| poisoned.into_inner()).contains_key(&key(paths, caller))
}

/// Whether the process holding nonce `nonce` of the session `session_key`, on
/// the instance whose database is `instance_db`, still holds its lease.
pub(crate) fn is_live_at(instance_db: &std::path::Path, session_key: &str, nonce: &str) -> bool {
    live()
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .contains_key(&(instance_db.to_path_buf(), session_key.to_string(), nonce.to_string()))
}

/// Note that a token for `caller`'s process and server was issued now (a
/// renewal).
pub fn issued(paths: &Paths, caller: &McpProxyCaller) {
    if let Some(issued) = live().lock().unwrap_or_else(|poisoned| poisoned.into_inner()).get_mut(&key(paths, caller)) {
        issued.servers.insert(caller.server_id().to_string(), now());
    }
}

/// Whether `caller`'s token may still be renewed: up to [`RENEWAL_GRACE`]
/// past its expiry, by the wall clock. What else a renewal asks (the process,
/// the generation, the session) the renewal route checks as for any request.
pub fn renewable(caller: &McpProxyCaller) -> bool {
    renewable_at(caller, now())
}

/// [`renewable`] at `now_ms`.
pub fn renewable_at(caller: &McpProxyCaller, now_ms: u64) -> bool {
    now_ms < caller.exp_ms().saturating_add(grace_ms())
}

/// Make every live process of the instance at `paths` look as if its tokens
/// were issued `by` earlier: the wall clock jumping, for the tests.
#[cfg(any(test, feature = "test-support"))]
pub fn age(paths: &Paths, by: std::time::Duration) {
    let by = u64::try_from(by.as_millis()).unwrap_or(u64::MAX);
    let db = paths.instance_db();
    for (key, issued) in live().lock().unwrap_or_else(|poisoned| poisoned.into_inner()).iter_mut() {
        if key.0 == db {
            issued.given = issued.given.saturating_sub(by);
            for at in issued.servers.values_mut() {
                *at = at.saturating_sub(by);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use droppen_provider::McpLease;

    #[test]
    fn a_lease_is_live_until_dropped_and_expires_a_ttl_after_its_last_issue() {
        let dir = tempfile::tempdir().expect("tempdir");
        let paths = Paths::for_instance(dir.path().to_path_buf(), "default");
        let lease = Lease::new(&paths, Source::Acp, "sess-1");
        let other = Lease::new(&paths, Source::Acp, "sess-1");
        assert_ne!(lease.nonce(), other.nonce(), "each process its own");
        assert!(!lease.expired());
        age(&paths, DEFAULT_TOKEN_TTL);
        assert!(!lease.expired(), "a TTL after its last issue: its tokens still renew");
        age(&paths, RENEWAL_GRACE);
        assert!(lease.expired(), "the grace after that too");
        drop(other);
        assert!(lease.expired());
        drop(lease);
        assert!(live().lock().unwrap().keys().all(|key| key.0 != paths.instance_db()), "dropped with the process");
    }

    /// r2 N4: the oldest of a process's servers' tokens counts: one server's
    /// renewal does not hide another's lapse.
    #[test]
    fn the_oldest_servers_token_decides_when_a_process_expires() {
        const SECRET: &[u8] = b"test-secret-aaaaaaaaaaaaaaaaaaaa";
        let dir = tempfile::tempdir().expect("tempdir");
        let paths = Paths::for_instance(dir.path().to_path_buf(), "default");
        let lease = Lease::new(&paths, Source::Acp, "sess-1");
        lease.issued_to("example-a");
        lease.issued_to("example-b");
        let renewal_of = |server_id: &str| {
            let scope = super::super::TokenScope {
                source: Source::Acp,
                session_id: "sess-1",
                agent_id: "example-agent",
                server_id,
                generation: "gen-1",
                nonce: lease.nonce(),
            };
            let token = super::super::mint_proxy_token_with_secret(SECRET, "default", scope).expect("mint");
            super::super::verify_proxy_token_with_secret(SECRET, "default", &token).expect("verify")
        };
        age(&paths, DEFAULT_TOKEN_TTL + RENEWAL_GRACE);
        assert!(lease.expired());
        issued(&paths, &renewal_of("example-a"));
        assert!(lease.expired(), "example-b's token lapsed all the same");
        issued(&paths, &renewal_of("example-b"));
        assert!(!lease.expired());
    }

    /// Renewal grace: a token renews up to the grace past its expiry, by the
    /// wall clock, and not from then on.
    #[test]
    fn a_token_renews_up_to_the_grace_past_its_expiry() {
        const SECRET: &[u8] = b"test-secret-aaaaaaaaaaaaaaaaaaaa";
        let issued_at = 1_700_000_000_000;
        let scope = super::super::TokenScope {
            source: Source::Acp,
            session_id: "sess-1",
            agent_id: "example-agent",
            server_id: "example-a",
            generation: "gen-1",
            nonce: "nonce-1",
        };
        let token = super::super::mint_proxy_token_with_secret_at(SECRET, "default", scope, issued_at, DEFAULT_TOKEN_TTL).expect("mint");
        let caller = super::super::verify_proxy_token_with_secret_at(SECRET, "default", &token, issued_at + 1).expect("verify");
        let expires = caller.exp_ms();
        let hour = 60 * 60 * 1000;
        assert!(renewable_at(&caller, expires - 1));
        assert!(renewable_at(&caller, expires + hour), "an hour past its expiry");
        assert!(renewable_at(&caller, expires + grace_ms() - 1));
        assert!(!renewable_at(&caller, expires + grace_ms()), "the grace over");
        assert!(!renewable_at(&caller, expires + grace_ms() + hour));
    }
}
