//! The speech-to-text providers voice input sends its recordings to.
//!
//! Each Droppen instance stores its providers in `instance_db`'s
//! `voice_providers` table (`0600` SQLite WAL), isolated from sibling
//! instances; which one is used is a `kv` row written in the same transaction.
//! The properties the tests pin down:
//!
//! * **The key never leaves the server.** Every response goes through
//!   [`VoiceProviderInfo`], which carries `hasKey` and no key; the key itself
//!   is an [`ApiKey`], which formats as `[redacted]` and does not serialize. A
//!   key is write-only on `PUT /api/voice/providers/{id}`: absent keeps it, a
//!   value replaces it, and none of the refusals quotes it.
//! * **The key goes only where it was saved for.** A base URL is `https://`
//!   to a public host ([`droppen_base::outbound::endpoint_is_acceptable`]),
//!   stored as parsed, and a provider whose API or address changes takes its
//!   key again.
//! * **The key is redacted like every other stored credential.** Every stored
//!   key is fed into [`droppen_provider::RunHost::redact`] through the
//!   [`droppen_provider::ExtraSecrets`] port, beside the extra MCP servers'.
//!   The keys are read when [`VoiceProviders`] is made; if reading
//!   `instance_db` later fails, it keeps the last keys it read.
//! * **Every change is audited, without the key.** Adding, changing, removing
//!   and choosing a provider each write an `agent_audit_log` row, as the extra
//!   MCP servers' changes do.
//! * **A recording goes to the provider and nowhere else.** `POST
//!   /api/voice/transcribe` takes a 16 kHz mono 16-bit WAV of at most two
//!   minutes ([`check_wav`]) and sends it to the provider chosen, or the
//!   default, on [`droppen_base::outbound::endpoint_client`]: its address is
//!   checked again as stored, every address its name resolves to must be
//!   public (before sending, through a proxy too, and again where a direct
//!   connection is dialled, where a fake-ip proxy's answer passes only for
//!   the providers' own hosts), and a redirect is answered, never followed, so
//!   the key goes nowhere else. A provider's own address (OpenAI,
//!   OpenRouter, Gemini, Fish Audio) is sent nothing without a key. What
//!   comes back that is not text is one of nine codes ([`TranscribeCode`])
//!   and the provider's own words, redacted; an answer that quotes a key is
//!   refused.

mod audio;
mod audit;
mod routes;
mod store;
mod transcribe;

use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use droppen_base::outbound::{endpoint_client, endpoint_is_acceptable, endpoint_origin, EndpointClient};
use droppen_instance::paths::Paths;
use droppen_provider::ExtraSecrets;

pub use audio::{check_wav, AudioRefusal, MAX_AUDIO_BYTES, MAX_SECONDS, MIN_MILLIS};
pub use routes::{VoiceRecording, VoiceSaveQuery, VoiceState, VoiceTranscribeQuery, VoiceTranscript, TRANSCRIBE_BODY_MAX};
pub use store::{
    ApiKey, Providers, Refusal, SaveMode, Saved, VoiceDefault, VoiceProvider, VoiceProviderInfo, VoiceProviderKind, VoiceProviderList,
    VoiceProviderStore, VoiceProviderUpdate, VoiceStoreError,
};
pub use transcribe::TranscribeCode;

/// How long a transcription may take, the upload included: two minutes of
/// speech come back in far less, and a phone waits on the answer.
const TRANSCRIBE_TIMEOUT: Duration = Duration::from_secs(90);

/// Why a recording was not transcribed.
#[derive(Debug, thiserror::Error)]
pub enum TranscribeError {
    /// The recording is not one this server sends.
    #[error(transparent)]
    Audio(#[from] AudioRefusal),
    /// The providers could not be read.
    #[error(transparent)]
    Store(#[from] VoiceStoreError),
    /// No provider is configured, or none is the default.
    #[error("no voice input provider is configured; add one in Settings")]
    NoProvider,
    /// The provider asked for does not exist.
    #[error("no such voice provider")]
    NotFound,
    /// The provider is at an address that takes nothing without a key, and
    /// none is stored; nothing was sent.
    #[error("no API key is stored for this provider; add one in Settings")]
    NoKey,
    /// The provider's address, or an address its name resolves to, is not a
    /// public one; nothing was sent.
    #[error("the provider's address must be https:// to a public host")]
    NotPublic,
    /// The provider's name resolves to a fake-ip proxy's address, which only
    /// the providers' own hosts are dialled at; nothing was sent.
    #[error(
        "the provider's name resolves to a proxy's fake address (198.18.0.0/15, a proxy in TUN or fake-IP mode), which only OpenAI's, \
         OpenRouter's, Gemini's and Fish Audio's own addresses are reached at: set the proxy as HTTPS_PROXY, or leave this host out of \
         fake-IP"
    )]
    FakeIp,
    /// The provider gave no text.
    #[error("the provider gave no text ({})", code.as_str())]
    Provider {
        /// What it ended in.
        code: TranscribeCode,
        /// The provider's own words, redacted, or what went wrong on the way.
        detail: String,
    },
    /// This server has no client to send with.
    #[error("cannot make outbound requests")]
    NoClient,
}

/// The instance's speech-to-text providers, the keys of theirs the
/// redaction last read, and the client recordings go out on.
pub struct VoiceProviders {
    paths: Arc<Paths>,
    last_known_secrets: Mutex<Vec<String>>,
    /// [`endpoint_client`], built once: each build makes a TLS configuration.
    client: Option<EndpointClient>,
    /// The client for provider stubs on this computer, once a test turns
    /// it on ([`Self::allow_local_stubs`]). Production builds have no field
    /// and no switch.
    #[cfg(any(test, feature = "test-support"))]
    local_stubs: std::sync::OnceLock<EndpointClient>,
}

impl VoiceProviders {
    /// The providers of the instance `paths` names, with their keys read
    /// once already, so a read that fails later still has them to redact.
    pub fn new(paths: Arc<Paths>) -> Self {
        let providers = Self {
            paths,
            last_known_secrets: Mutex::new(Vec::new()),
            client: endpoint_client(TRANSCRIBE_TIMEOUT, droppen_http::PACKAGE_VERSION, false, &transcribe::PROVIDER_HOSTS),
            #[cfg(any(test, feature = "test-support"))]
            local_stubs: std::sync::OnceLock::new(),
        };
        providers.refresh_secrets();
        providers
    }

    /// Backing store over `paths.instance_db()`.
    pub fn store(&self) -> VoiceProviderStore {
        VoiceProviderStore::of(&self.paths)
    }

    /// Every stored API key, read afresh; the last set read when the
    /// database cannot be.
    pub fn refresh_secrets(&self) -> Vec<String> {
        let mut cache = self.last_known_secrets.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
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

impl VoiceProviders {
    /// Transcribe the recording `wav` with the provider `id`, or the
    /// default one.
    pub async fn transcribe(&self, id: Option<&str>, wav: Vec<u8>) -> Result<VoiceTranscript, TranscribeError> {
        let length = check_wav(&wav)?;
        let providers = self.store().list()?;
        let provider = match id {
            Some(id) => providers
                .list
                .iter()
                .find(|provider| provider.id == id)
                .ok_or(TranscribeError::NotFound)?,
            None => providers
                .default
                .as_deref()
                .and_then(|id| providers.list.iter().find(|provider| provider.id == id))
                .ok_or(TranscribeError::NoProvider)?,
        };
        // OpenAI, OpenRouter, Gemini and Fish Audio refuse a request without
        // a key: the recording is not sent to be refused.
        if !provider.api_key.is_set() && transcribe::needs_key(provider) {
            return Err(TranscribeError::NoKey);
        }
        let (client, loopback) = self.outbound().ok_or(TranscribeError::NoClient)?;
        // The address was checked when it was stored; a row this server did
        // not write is checked here.
        if !endpoint_is_acceptable(&provider.base_url, loopback) {
            return Err(TranscribeError::NotPublic);
        }
        let secrets = self.refresh_secrets();
        let started = Instant::now();
        let outbound = transcribe::Outbound::new(client, provider, &secrets);
        let text = outbound.send(wav).await.map_err(|failure| match failure {
            transcribe::Failure::Provider { code, detail } => TranscribeError::Provider { code, detail },
            transcribe::Failure::AddressRefused => TranscribeError::NotPublic,
            transcribe::Failure::FakeIp => TranscribeError::FakeIp,
        })?;
        tracing::info!(
            provider_id = %provider.id,
            kind = provider.kind.as_str(),
            origin = %endpoint_origin(&provider.base_url),
            audio_ms = length.as_millis() as u64,
            took_ms = started.elapsed().as_millis() as u64,
            chars = text.chars().count(),
            "voice: transcribed"
        );
        Ok(VoiceTranscript {
            text,
            provider_id: provider.id.clone(),
        })
    }

    /// The client to send with, and whether a provider on this computer may
    /// be reached (only once a test has turned on `allow_local_stubs`).
    fn outbound(&self) -> Option<(&EndpointClient, bool)> {
        #[cfg(any(test, feature = "test-support"))]
        if let Some(client) = self.local_stubs.get() {
            return Some((client, true));
        }
        self.client.as_ref().map(|client| (client, false))
    }
}

#[cfg(any(test, feature = "test-support"))]
impl VoiceProviders {
    /// Let transcriptions reach provider stubs on this computer: a loopback
    /// base URL passes the address check, names may resolve to loopback, and
    /// no proxy is taken. For tests only: production builds have no such
    /// switch, and nothing outside a test reaches this one.
    pub fn allow_local_stubs(&self) {
        self.local_stubs.get_or_init(|| {
            endpoint_client(TRANSCRIBE_TIMEOUT, droppen_http::PACKAGE_VERSION, true, &transcribe::PROVIDER_HOSTS).expect("a client for local stubs")
        });
    }

    /// [`Self::allow_local_stubs`] with `client` (one whose names resolve to
    /// a stub): for this crate's tests.
    #[cfg(test)]
    fn use_local_client(&self, client: EndpointClient) {
        assert!(self.local_stubs.set(client).is_ok(), "a client for local stubs is set already");
    }
}

impl ExtraSecrets for VoiceProviders {
    fn secrets(&self) -> Vec<String> {
        self.refresh_secrets()
    }
}

#[cfg(test)]
mod tests;
