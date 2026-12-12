//! Persistent store and validation for the speech-to-text providers.
//!
//! Rows live in `Paths::instance_db()` (`voice_providers` table, the default
//! in `kv`). Writes are serialized through a process-wide mutex around the
//! read-modify-write cycle and land in one transaction each; the rows and the
//! default are always read together, in one snapshot (`droppen_instance::db`).

use std::collections::BTreeMap;
use std::fmt;
use std::path::PathBuf;

use gotcha::Schematic;
use serde::{Deserialize, Serialize, Serializer};

use droppen_base::outbound::endpoint_is_acceptable;
use droppen_base::time::iso8601;
use droppen_http::openapi_ext::Optional;
use droppen_instance::db::VoiceProviderRows;
use droppen_instance::paths::Paths;

use crate::credential_settings::{deserialize_non_null_optional, valid_slug};

/// Maximum length of a provider id.
const MAX_PROVIDER_ID: usize = 64;
/// Maximum number of providers configured per instance.
const MAX_PROVIDERS: usize = 16;
/// Maximum byte length of a provider's display label.
const MAX_LABEL: usize = 64;
/// Maximum byte length of a base URL.
const MAX_BASE_URL: usize = 2048;
/// Maximum byte length of an API key.
const MAX_API_KEY: usize = 4096;
/// Maximum byte length of a model name.
const MAX_MODEL: usize = 128;
/// Maximum byte length of a language hint (a BCP 47 tag).
const MAX_LANGUAGE: usize = 35;

/// Serialize read-modify-write updates to `voice_providers` within this process.
static WRITES: std::sync::Mutex<()> = std::sync::Mutex::new(());

/// Why the store refuses a request (`400`): a code a client shows in its own
/// language ([`Self::code`]) and an English sentence. None of them quotes
/// what was sent, so a key pasted into the wrong field stays unsaid.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum Refusal {
    /// The id is not a slug.
    #[error(
        "a voice provider id must be 1-{} lowercase letters, digits and dashes, starting with a letter or digit",
        MAX_PROVIDER_ID
    )]
    Id,
    /// A new provider names no kind.
    #[error("kind (\"openai\", \"gemini\" or \"fish\") is required when adding a voice provider")]
    KindRequired,
    /// The label is not one short line.
    #[error("the label must be a single line of at most {} bytes", MAX_LABEL)]
    Label,
    /// The base URL is empty, too long, or not a URL.
    #[error("the base URL must be a valid https:// URL of at most {} bytes", MAX_BASE_URL)]
    BaseUrl,
    /// The base URL carries a user name or password.
    #[error("the base URL must not contain credentials; put the key in the API key field")]
    BaseUrlCredentials,
    /// The base URL has a query string or fragment.
    #[error("the base URL must not have a query string or fragment")]
    BaseUrlQuery,
    /// The base URL is not `https://` to a public host.
    #[error("the base URL must use https:// and a public host name")]
    BaseUrlNotPublic,
    /// The API key is not one word of printable ASCII.
    #[error("the API key must be a single word of printable characters, at most {} bytes", MAX_API_KEY)]
    ApiKey,
    /// The model name has characters a request path or header cannot carry.
    #[error("the model must be 1-{} letters, digits and . _ : / -, with no empty, . or .. part", MAX_MODEL)]
    Model,
    /// The language hint is not a language code.
    #[error("the language must be a language code such as zh or en-US, or empty to detect it")]
    Language,
    /// The API or the address of a provider with a key changed, without the key.
    #[error("enter the API key again: a stored key is only sent to the provider and address it was saved for")]
    KeyRequired,
    /// The instance already has the most providers it may.
    #[error("at most {} voice providers can be configured per instance", MAX_PROVIDERS)]
    TooMany,
}

impl Refusal {
    /// The code a client acts on.
    pub const fn code(self) -> &'static str {
        match self {
            Self::Id => "voice_invalid_id",
            Self::KindRequired => "voice_kind_required",
            Self::Label => "voice_invalid_label",
            Self::BaseUrl => "voice_invalid_base_url",
            Self::BaseUrlCredentials => "voice_base_url_credentials",
            Self::BaseUrlQuery => "voice_base_url_query",
            Self::BaseUrlNotPublic => "voice_base_url_not_public",
            Self::ApiKey => "voice_invalid_api_key",
            Self::Model => "voice_invalid_model",
            Self::Language => "voice_invalid_language",
            Self::KeyRequired => "voice_key_required",
            Self::TooMany => "voice_too_many_providers",
        }
    }
}

/// Why a [`VoiceProviderStore`] call failed.
#[derive(Debug, thiserror::Error)]
pub enum VoiceStoreError {
    /// The request is refused (`400`).
    #[error(transparent)]
    Invalid(#[from] Refusal),
    /// No provider with this id (`404`).
    #[error("no such voice provider")]
    NotFound,
    /// Adding a provider under an id that is taken (`409`).
    #[error("a voice provider with this id already exists")]
    Exists,
    /// The stored row cannot be parsed by this binary version and is refused
    /// rather than silently overwritten (`409`).
    #[error("the stored voice provider uses an unrecognized format; refusing to overwrite it")]
    Unreadable,
    /// The database or the row encoding failed (`500`).
    #[error("{what}")]
    Internal {
        /// What the store was doing.
        what: &'static str,
        /// The failure underneath.
        #[source]
        source: Box<dyn std::error::Error + Send + Sync>,
    },
}

/// A closure turning a failure underneath into [`VoiceStoreError::Internal`].
fn internal<E: std::error::Error + Send + Sync + 'static>(what: &'static str) -> impl FnOnce(E) -> VoiceStoreError {
    move |source| VoiceStoreError::Internal {
        what,
        source: Box::new(source),
    }
}

/// An API key. It formats as `[redacted]` and has no `Serialize`: only the
/// stored row writes it out; a response says `hasKey`.
#[derive(Clone, Default, PartialEq, Eq, Deserialize)]
#[serde(transparent)]
pub struct ApiKey(String);

impl ApiKey {
    /// The key, for the request that sends it to its provider.
    pub fn expose(&self) -> &str {
        &self.0
    }

    /// Whether a key is stored.
    pub fn is_set(&self) -> bool {
        !self.0.is_empty()
    }
}

impl fmt::Debug for ApiKey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(if self.is_set() { "ApiKey([redacted])" } else { "ApiKey(none)" })
    }
}

impl fmt::Display for ApiKey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(if self.is_set() { "[redacted]" } else { "" })
    }
}

/// Documented as the string it is.
impl Schematic for ApiKey {
    fn name() -> &'static str {
        "string"
    }

    fn required() -> bool {
        true
    }

    fn type_() -> &'static str {
        "string"
    }
}

/// How the stored row writes its key.
fn serialize_api_key<S: Serializer>(key: &ApiKey, serializer: S) -> Result<S::Ok, S::Error> {
    serializer.serialize_str(key.expose())
}

/// Which API a provider speaks. OpenRouter and any other OpenAI-compatible
/// address are `openai` with a base URL of their own.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Schematic)]
#[serde(rename_all = "snake_case")]
pub enum VoiceProviderKind {
    /// OpenAI's audio transcription API, or one compatible with it.
    Openai,
    /// Google's Gemini API.
    Gemini,
    /// Fish Audio's speech-to-text API.
    Fish,
}

impl VoiceProviderKind {
    /// Wire / log name of this kind.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Openai => "openai",
            Self::Gemini => "gemini",
            Self::Fish => "fish",
        }
    }

    /// The base URL a provider of this kind gets when none is given.
    pub const fn default_base_url(self) -> &'static str {
        match self {
            Self::Openai => "https://api.openai.com/v1",
            Self::Gemini => "https://generativelanguage.googleapis.com/v1beta",
            Self::Fish => "https://api.fish.audio",
        }
    }

    /// The model a provider of this kind gets when none is given.
    pub const fn default_model(self) -> &'static str {
        match self {
            Self::Openai => "gpt-transcribe",
            Self::Gemini => "gemini-transcribe-1",
            Self::Fish => "transcribe-2-pro",
        }
    }

    /// The label a provider of this kind gets when none is given.
    pub const fn default_label(self) -> &'static str {
        match self {
            Self::Openai => "OpenAI",
            Self::Gemini => "Gemini",
            Self::Fish => "Fish Audio",
        }
    }
}

/// One configured provider, API key included. Never serialized to a client
/// response; always project through [`VoiceProvider::info`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VoiceProvider {
    /// Unique slug within this instance.
    pub id: String,
    /// Which API it speaks.
    pub kind: VoiceProviderKind,
    /// Human-readable display label.
    pub label: String,
    /// Endpoint root, `https://` to a public host, normalized, without a
    /// trailing slash.
    pub base_url: String,
    /// The API key; empty when none is stored.
    pub api_key: ApiKey,
    /// Model name sent to the provider.
    pub model: String,
    /// Language hint (BCP 47); `None` lets the provider detect it.
    pub language: Option<String>,
    /// ISO-8601 creation timestamp.
    pub created_at: String,
    /// ISO-8601 last-update timestamp.
    pub updated_at: String,
}

impl VoiceProvider {
    /// The client-visible projection: `hasKey`, never the key.
    pub fn info(&self) -> VoiceProviderInfo {
        VoiceProviderInfo {
            id: self.id.clone(),
            kind: self.kind,
            label: self.label.clone(),
            base_url: self.base_url.clone(),
            model: self.model.clone(),
            language: self.language.clone().into(),
            has_key: self.api_key.is_set(),
            created_at: self.created_at.clone(),
            updated_at: self.updated_at.clone(),
        }
    }
}

/// Every configured provider, oldest first, and the default among them.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Providers {
    /// The providers, oldest first.
    pub list: Vec<VoiceProvider>,
    /// The id of the one voice input uses; `None` when there is none.
    pub default: Option<String>,
}

impl Providers {
    /// The client-visible list.
    pub fn info(&self) -> VoiceProviderList {
        VoiceProviderList {
            providers: self.list.iter().map(VoiceProvider::info).collect(),
            default_id: self.default.clone().into(),
        }
    }
}

/// What [`VoiceProviderStore::save`] did.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Saved {
    /// The provider as now stored.
    pub provider: VoiceProvider,
    /// Whether it was added rather than changed.
    pub created: bool,
}

/// Whether [`VoiceProviderStore::save`] adds a provider or changes one.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SaveMode {
    /// Add a provider; [`VoiceStoreError::Exists`] when the id is taken.
    Create,
    /// Change a provider; [`VoiceStoreError::NotFound`] when there is none.
    Update,
}

/// What a client is allowed to learn about one speech-to-text provider.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Schematic)]
#[serde(rename_all = "camelCase")]
pub struct VoiceProviderInfo {
    /// Unique slug within this instance.
    pub id: String,
    /// Which API it speaks (`openai` covers OpenRouter and other OpenAI-compatible addresses).
    pub kind: VoiceProviderKind,
    /// Human-readable display label.
    pub label: String,
    /// Endpoint root (`https://` to a public host), normalized.
    pub base_url: String,
    /// Model name sent to the provider.
    pub model: String,
    /// Language hint (BCP 47); absent when the provider detects the language.
    #[serde(default, skip_serializing_if = "Optional::is_none")]
    pub language: Optional<String>,
    /// Whether an API key is stored. The key itself is never sent.
    pub has_key: bool,
    /// ISO-8601 creation timestamp.
    pub created_at: String,
    /// ISO-8601 last-update timestamp.
    pub updated_at: String,
}

/// Response of `GET /api/voice/providers` and `PUT /api/voice/default`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Schematic)]
#[serde(rename_all = "camelCase")]
pub struct VoiceProviderList {
    /// Configured providers, oldest first.
    pub providers: Vec<VoiceProviderInfo>,
    /// The provider voice input uses; absent when none is configured.
    #[serde(default, skip_serializing_if = "Optional::is_none")]
    pub default_id: Optional<String>,
}

/// Request body of `PUT /api/voice/providers/{id}`; every field follows patch
/// semantics (absent leaves the stored value untouched).
#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize, Schematic)]
#[serde(rename_all = "camelCase")]
pub struct VoiceProviderUpdate {
    /// Which API it speaks; required when adding a provider.
    #[serde(default, skip_serializing_if = "Optional::is_none")]
    pub kind: Optional<VoiceProviderKind>,
    /// Display label; `""` resets it to the kind's name.
    #[serde(default, skip_serializing_if = "Optional::is_none")]
    pub label: Optional<String>,
    /// Endpoint root, `https://` to a public host; defaults to the kind's own
    /// when adding. Stored normalized (as parsed, without a trailing slash).
    #[serde(default, skip_serializing_if = "Optional::is_none")]
    pub base_url: Optional<String>,
    /// API key, write-only: absent keeps the stored one, a value replaces it,
    /// `""` clears it (`null` returns 400). Changing `kind` or `baseUrl` of a
    /// provider that has a key needs the key again.
    #[serde(default, deserialize_with = "deserialize_non_null_optional", skip_serializing_if = "Optional::is_none")]
    pub api_key: Optional<ApiKey>,
    /// Model name (letters, digits and `. _ : / -`); defaults to the kind's
    /// own when adding.
    #[serde(default, skip_serializing_if = "Optional::is_none")]
    pub model: Optional<String>,
    /// Language hint (BCP 47, e.g. `zh` or `en-US`); `""` lets the provider detect it.
    #[serde(default, skip_serializing_if = "Optional::is_none")]
    pub language: Optional<String>,
}

/// Request body of `PUT /api/voice/default`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Schematic)]
#[serde(rename_all = "camelCase")]
pub struct VoiceDefault {
    /// The provider voice input should use.
    pub id: String,
}

/// Serialized row stored in `instance_db`'s `voice_providers` table.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct Stored {
    kind: VoiceProviderKind,
    #[serde(default)]
    label: String,
    base_url: String,
    #[serde(default, serialize_with = "serialize_api_key")]
    api_key: ApiKey,
    model: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    language: Option<String>,
    #[serde(default)]
    created_at: String,
    #[serde(default)]
    updated_at: String,
}

impl Stored {
    /// A provider of `kind` with the kind's own address and model, made `now`.
    fn new(kind: VoiceProviderKind, now: &str) -> Self {
        Self {
            kind,
            label: String::new(),
            base_url: kind.default_base_url().to_string(),
            api_key: ApiKey::default(),
            model: kind.default_model().to_string(),
            language: None,
            created_at: now.to_string(),
            updated_at: now.to_string(),
        }
    }

    /// The row `id` stores, refused when this binary cannot read it.
    fn decode(id: &str, raw: &str) -> Result<Self, VoiceStoreError> {
        serde_json::from_str(raw).map_err(|_| {
            tracing::warn!(provider_id = %id, "voice: refusing to overwrite unparseable voice_providers row");
            VoiceStoreError::Unreadable
        })
    }

    /// Every field `patch` gives, validated. Another kind first resets the
    /// address and the model: those of the one before mean nothing to it.
    fn apply(mut self, patch: &VoiceProviderUpdate) -> Result<Self, Refusal> {
        if let Some(kind) = patch.kind.0.filter(|kind| *kind != self.kind) {
            self.kind = kind;
            self.base_url = kind.default_base_url().to_string();
            self.model = kind.default_model().to_string();
        }
        if let Some(label) = patch.label.as_deref() {
            self.label = validate_label(label)?;
        }
        if let Some(base_url) = patch.base_url.as_deref() {
            self.base_url = normalize_base_url(base_url)?;
        }
        if let Some(model) = patch.model.as_deref() {
            self.model = validate_model(model)?;
        }
        if let Some(language) = patch.language.as_deref() {
            self.language = validate_language(language)?;
        }
        if let Some(key) = patch.api_key.0.as_ref() {
            self.api_key = validate_api_key(key)?;
        }
        Ok(self)
    }

    /// A stored key goes only where it was saved for: a provider whose API
    /// or address moved from `before` takes its key again, so a typo or a
    /// mistaken edit cannot send it to somebody else.
    fn guard_key_move(&self, before: &Self, patch: &VoiceProviderUpdate) -> Result<(), Refusal> {
        let moved = self.kind != before.kind || !same_address(&self.base_url, &before.base_url);
        if moved && before.api_key.is_set() && patch.api_key.is_none() {
            return Err(Refusal::KeyRequired);
        }
        Ok(())
    }

    fn into_provider(self, id: &str) -> VoiceProvider {
        let label = match self.label.trim() {
            "" => self.kind.default_label().to_string(),
            trimmed => trimmed.to_string(),
        };
        VoiceProvider {
            id: id.to_string(),
            kind: self.kind,
            label,
            base_url: self.base_url,
            api_key: self.api_key,
            model: self.model,
            language: self.language,
            created_at: self.created_at,
            updated_at: self.updated_at,
        }
    }
}

/// Validate a provider id (`[a-z0-9][a-z0-9-]{0,63}`).
fn validate_provider_id(id: &str) -> Result<(), Refusal> {
    if valid_slug(id, MAX_PROVIDER_ID) { Ok(()) } else { Err(Refusal::Id) }
}

/// A base URL as it is stored: parsed, normalized (the scheme and host
/// lower-cased, the default port and an empty user name dropped, as the
/// request will see them), without trailing slashes. It must be `https://` to
/// a public host ([`endpoint_is_acceptable`]), with no credentials, query or
/// fragment.
fn normalize_base_url(raw: &str) -> Result<String, Refusal> {
    let raw = raw.trim();
    if raw.is_empty() || raw.len() > MAX_BASE_URL || raw.chars().any(|c| c.is_control() || c.is_whitespace()) {
        return Err(Refusal::BaseUrl);
    }
    let parsed = reqwest::Url::parse(raw).map_err(|_| Refusal::BaseUrl)?;
    if !parsed.username().is_empty() || parsed.password().is_some() {
        return Err(Refusal::BaseUrlCredentials);
    }
    if parsed.query().is_some() || parsed.fragment().is_some() {
        return Err(Refusal::BaseUrlQuery);
    }
    let url = parsed.as_str().trim_end_matches('/');
    if url.len() > MAX_BASE_URL {
        return Err(Refusal::BaseUrl);
    }
    if !endpoint_is_acceptable(url, false) {
        return Err(Refusal::BaseUrlNotPublic);
    }
    Ok(url.to_string())
}

/// Whether two stored base URLs name the same address, comparing normalized
/// forms where they parse.
fn same_address(a: &str, b: &str) -> bool {
    let canonical = |url: &str| normalize_base_url(url).unwrap_or_else(|_| url.to_string());
    canonical(a) == canonical(b)
}

/// Validate an API key: one word of printable ASCII. The refusal never quotes it.
fn validate_api_key(raw: &ApiKey) -> Result<ApiKey, Refusal> {
    let key = raw.expose().trim();
    if key.len() > MAX_API_KEY || !key.bytes().all(|b| b.is_ascii_graphic()) {
        return Err(Refusal::ApiKey);
    }
    Ok(ApiKey(key.to_string()))
}

/// Validate a model name: 1–[`MAX_MODEL`] bytes of `[A-Za-z0-9._:/-]`, no
/// empty, `.` or `..` part between slashes. A request puts it in a URL path
/// or a header as it is.
fn validate_model(raw: &str) -> Result<String, Refusal> {
    let model = raw.trim();
    let allowed = |b: u8| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b':' | b'/' | b'-');
    let parts_ok = model.split('/').all(|part| !part.is_empty() && part != "." && part != "..");
    if model.is_empty() || model.len() > MAX_MODEL || !model.bytes().all(allowed) || !parts_ok {
        return Err(Refusal::Model);
    }
    Ok(model.to_string())
}

/// Validate a display label: one line of at most [`MAX_LABEL`] bytes.
fn validate_label(raw: &str) -> Result<String, Refusal> {
    let label = raw.trim();
    if label.len() > MAX_LABEL || label.chars().any(char::is_control) {
        return Err(Refusal::Label);
    }
    Ok(label.to_string())
}

/// Validate a language hint: `""` for none, else a BCP 47 shaped tag
/// (`zh`, `en-US`, `zh-Hant-TW`).
fn validate_language(raw: &str) -> Result<Option<String>, Refusal> {
    let tag = raw.trim();
    if tag.is_empty() {
        return Ok(None);
    }
    let mut parts = tag.split('-');
    let primary_ok = parts
        .next()
        .is_some_and(|primary| (2..=3).contains(&primary.len()) && primary.bytes().all(|b| b.is_ascii_alphabetic()));
    let rest_ok = parts.all(|part| (1..=8).contains(&part.len()) && part.bytes().all(|b| b.is_ascii_alphanumeric()));
    if tag.len() > MAX_LANGUAGE || !primary_ok || !rest_ok {
        return Err(Refusal::Language);
    }
    Ok(Some(tag.to_string()))
}

/// Decode stored rows, oldest first; rows this binary cannot parse are left out.
fn decode(rows: BTreeMap<String, String>) -> Vec<VoiceProvider> {
    let mut providers: Vec<VoiceProvider> = rows
        .into_iter()
        .filter(|(id, _)| validate_provider_id(id).is_ok())
        .filter_map(|(id, raw)| Some(serde_json::from_str::<Stored>(&raw).ok()?.into_provider(&id)))
        .collect();
    providers.sort_by(|a, b| a.created_at.cmp(&b.created_at).then_with(|| a.id.cmp(&b.id)));
    providers
}

/// Instance-scoped store over `Paths::instance_db()`.
#[derive(Debug, Clone)]
pub struct VoiceProviderStore(PathBuf);

impl VoiceProviderStore {
    /// Store for the instance named by `paths`.
    pub fn of(paths: &Paths) -> Self {
        Self(paths.instance_db())
    }

    /// The stored rows and the default, in one snapshot.
    fn snapshot(&self) -> Result<VoiceProviderRows, VoiceStoreError> {
        droppen_instance::db::at(&self.0)
            .try_voice_provider_rows()
            .map_err(internal("cannot read voice providers"))
    }

    /// Every configured provider, oldest first, and the default among them.
    /// A stored default that names no provider reads as none.
    pub fn list(&self) -> Result<Providers, VoiceStoreError> {
        let snapshot = self.snapshot()?;
        let list = decode(snapshot.rows);
        let default = snapshot.default.filter(|id| list.iter().any(|provider| &provider.id == id));
        Ok(Providers { list, default })
    }

    /// Add (`mode` [`SaveMode::Create`]) or change ([`SaveMode::Update`]) the
    /// provider `id`, applying `patch`. A new provider becomes the default
    /// when no provider is.
    ///
    /// Refuses with [`VoiceStoreError::Unreadable`] (`409`) if an existing
    /// row for `id` cannot be parsed by this binary version.
    pub fn save(&self, id: &str, patch: &VoiceProviderUpdate, mode: SaveMode) -> Result<Saved, VoiceStoreError> {
        validate_provider_id(id)?;
        let _writing = WRITES.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
        let snapshot = self.snapshot()?;
        let existing = snapshot.rows.get(id).map(|raw| Stored::decode(id, raw)).transpose()?;
        let now = iso8601(std::time::SystemTime::now());
        let mut next = match (&existing, mode) {
            (Some(_), SaveMode::Create) => return Err(VoiceStoreError::Exists),
            (None, SaveMode::Update) => return Err(VoiceStoreError::NotFound),
            (Some(before), SaveMode::Update) => {
                let next = before.clone().apply(patch)?;
                next.guard_key_move(before, patch)?;
                next
            }
            (None, SaveMode::Create) => {
                if snapshot.rows.len() >= MAX_PROVIDERS {
                    return Err(Refusal::TooMany.into());
                }
                let kind = patch.kind.0.ok_or(Refusal::KindRequired)?;
                Stored::new(kind, &now).apply(patch)?
            }
        };
        if next.created_at.is_empty() {
            next.created_at = now.clone();
        }
        next.updated_at = now;

        let created = existing.is_none();
        let make_default = created && snapshot.default.is_none_or(|default| !snapshot.rows.contains_key(&default));
        let encoded = serde_json::to_string(&next).map_err(internal("cannot encode the voice provider"))?;
        droppen_instance::db::at(&self.0)
            .put_voice_provider_row(id, &encoded, make_default)
            .map_err(internal("cannot save the voice provider"))?;
        Ok(Saved {
            provider: next.into_provider(id),
            created,
        })
    }

    /// Delete the provider `id`, giving back what it was (`None` for a row
    /// this binary could not read). When it was the default, the oldest
    /// provider left becomes the default.
    pub fn remove(&self, id: &str) -> Result<Option<VoiceProvider>, VoiceStoreError> {
        if validate_provider_id(id).is_err() {
            return Err(VoiceStoreError::NotFound);
        }
        let _writing = WRITES.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
        let providers = decode(self.snapshot()?.rows);
        let removed = providers.iter().find(|provider| provider.id == id).cloned();
        let successor = providers.into_iter().map(|provider| provider.id).find(|other| other != id);
        let found = droppen_instance::db::at(&self.0)
            .delete_voice_provider_row(id, successor.as_deref())
            .map_err(internal("cannot remove the voice provider"))?;
        if found { Ok(removed) } else { Err(VoiceStoreError::NotFound) }
    }

    /// Make the provider `id` the default.
    pub fn set_default(&self, id: &str) -> Result<(), VoiceStoreError> {
        if validate_provider_id(id).is_err() {
            return Err(VoiceStoreError::NotFound);
        }
        let _writing = WRITES.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
        let found = droppen_instance::db::at(&self.0)
            .set_voice_default(id)
            .map_err(internal("cannot set the default voice provider"))?;
        if found { Ok(()) } else { Err(VoiceStoreError::NotFound) }
    }

    /// Every stored API key, for exact-value redaction. A row this binary
    /// cannot parse still gives up its `apiKey` string, read from the JSON as
    /// it is.
    pub fn try_all_secrets(&self) -> Result<Vec<String>, VoiceStoreError> {
        let rows = droppen_instance::db::at(&self.0)
            .try_list_voice_provider_rows()
            .map_err(internal("cannot read voice providers"))?;
        Ok(rows
            .values()
            .filter_map(|raw| {
                let row = serde_json::from_str::<serde_json::Value>(raw).ok()?;
                Some(row.get("apiKey")?.as_str()?.trim().to_string())
            })
            .filter(|key| !key.is_empty())
            .collect())
    }
}

#[cfg(test)]
mod tests;
