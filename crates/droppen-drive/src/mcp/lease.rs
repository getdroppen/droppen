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
//! A lease also says when its tokens last were issued, so a process whose
//! bridges slept past their renewal (a laptop shut for the night) is started
//! anew before its session's next turn ([`droppen_provider::McpLease`]). The
//! grace a lapsed token could be renewed within, were there one, would be
//! decided here ([`renewable`]).

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::{Mutex, OnceLock};

use droppen_base::time::now_ms;
use droppen_instance::paths::Paths;
use droppen_sessions::attention::seen::key_of;
use droppen_sessions::Source;

use super::token::{McpProxyCaller, DEFAULT_TOKEN_TTL};

/// One process's place: the instance (its database), the session, the nonce.
type Key = (PathBuf, String, String);

/// When a token for each live process was last issued, in Unix milliseconds.
fn live() -> &'static Mutex<HashMap<Key, u64>> {
    static LIVE: OnceLock<Mutex<HashMap<Key, u64>>> = OnceLock::new();
    LIVE.get_or_init(Mutex::default)
}

fn now() -> u64 {
    u64::try_from(now_ms()).unwrap_or(0)
}

fn ttl_ms() -> u64 {
    u64::try_from(DEFAULT_TOKEN_TTL.as_millis()).unwrap_or(u64::MAX)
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
        live().lock().unwrap_or_else(|poisoned| poisoned.into_inner()).insert(key.clone(), now());
        Self { key }
    }

    /// The nonce its tokens carry.
    pub fn nonce(&self) -> &str {
        &self.key.2
    }
}

impl Drop for Lease {
    fn drop(&mut self) {
        live().lock().unwrap_or_else(|poisoned| poisoned.into_inner()).remove(&self.key);
    }
}

impl droppen_provider::McpLease for Lease {
    fn expired(&self) -> bool {
        let issued = live().lock().unwrap_or_else(|poisoned| poisoned.into_inner()).get(&self.key).copied();
        issued.is_none_or(|issued| issued.saturating_add(ttl_ms()) <= now())
    }
}

fn key(paths: &Paths, caller: &McpProxyCaller) -> Key {
    (paths.instance_db(), caller.session_key(), caller.nonce().to_string())
}

/// Whether the process `caller`'s token was issued to still holds its lease.
pub fn is_live(paths: &Paths, caller: &McpProxyCaller) -> bool {
    live().lock().unwrap_or_else(|poisoned| poisoned.into_inner()).contains_key(&key(paths, caller))
}

/// Note that a token for `caller`'s process was issued now (a renewal).
pub fn issued(paths: &Paths, caller: &McpProxyCaller) {
    if let Some(at) = live().lock().unwrap_or_else(|poisoned| poisoned.into_inner()).get_mut(&key(paths, caller)) {
        *at = now();
    }
}

/// Whether `caller`'s token, past its expiry, may still be renewed. Never:
/// an expired token is refused before it gets here, and the process it was
/// issued to is started anew before its next turn instead. A grace for a
/// laptop shut over a weekend would be granted here, and the guard told.
pub fn renewable(_caller: &McpProxyCaller) -> bool {
    false
}

/// Make every live process of the instance at `paths` look as if its tokens
/// were issued `by` earlier: the wall clock jumping, for the tests.
#[cfg(any(test, feature = "test-support"))]
pub fn age(paths: &Paths, by: std::time::Duration) {
    let by = u64::try_from(by.as_millis()).unwrap_or(u64::MAX);
    let db = paths.instance_db();
    for (key, at) in live().lock().unwrap_or_else(|poisoned| poisoned.into_inner()).iter_mut() {
        if key.0 == db {
            *at = at.saturating_sub(by);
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
        assert!(lease.expired(), "a TTL after its last issue");
        drop(other);
        assert!(lease.expired());
        drop(lease);
        assert!(live().lock().unwrap().keys().all(|key| key.0 != paths.instance_db()), "dropped with the process");
    }
}
