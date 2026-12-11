//! The speech-to-text providers voice input sends its recordings to.
//!
//! Each Droppen instance stores its providers in `instance_db`'s
//! `voice_providers` table (`0600` SQLite WAL), isolated from sibling
//! instances; which one is used is a `kv` row written in the same transaction.
//! The properties the tests pin down:
//!
//! * **The key never leaves the server.** Every response goes through
//!   [`VoiceProviderInfo`], which carries `hasKey` and no key. A key is
//!   write-only on `PUT /api/voice/providers/{id}`: absent keeps it, a value
//!   replaces it, and none of the refusals quotes it.
//! * **The key goes only where it was saved for.** A base URL is `https://`
//!   to a public host ([`droppen_base::outbound::endpoint_is_acceptable`]),
//!   and a provider whose API or address changes takes its key again.
//! * **The key is redacted like every other stored credential.** Every stored
//!   key is fed into [`droppen_provider::RunHost::redact`] through the
//!   [`droppen_provider::ExtraSecrets`] port, beside the extra MCP servers'.
//!   If reading `instance_db` fails, [`VoiceProviders`] keeps the last keys
//!   it read.

pub mod routes;
pub mod store;

use std::sync::{Arc, Mutex};

use droppen_instance::paths::Paths;
use droppen_provider::ExtraSecrets;

pub use routes::VoiceState;
pub use store::{
    VoiceDefault, VoiceProvider, VoiceProviderInfo, VoiceProviderKind, VoiceProviderList, VoiceProviderStore,
    VoiceProviderUpdate, VoiceStoreError,
};

/// The instance's speech-to-text providers, and the keys of theirs the
/// redaction last read.
pub struct VoiceProviders {
    paths: Arc<Paths>,
    last_known_secrets: Mutex<Vec<String>>,
}

impl VoiceProviders {
    /// The providers of the instance `paths` names.
    pub fn new(paths: Arc<Paths>) -> Self {
        Self {
            paths,
            last_known_secrets: Mutex::new(Vec::new()),
        }
    }

    /// Backing store over `paths.instance_db()`.
    pub fn store(&self) -> VoiceProviderStore {
        VoiceProviderStore::of(&self.paths)
    }

    /// Every stored API key, read afresh; the last set read when the
    /// database cannot be.
    pub fn refresh_secrets(&self) -> Vec<String> {
        let mut cache = self
            .last_known_secrets
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        match self.store().try_all_secrets() {
            Ok(secrets) => {
                cache.clone_from(&secrets);
                secrets
            }
            Err(error) => {
                tracing::warn!(%error, "voice: cannot read voice_providers for redaction; keeping cached keys");
                cache.clone()
            }
        }
    }
}

impl ExtraSecrets for VoiceProviders {
    fn secrets(&self) -> Vec<String> {
        self.refresh_secrets()
    }
}
