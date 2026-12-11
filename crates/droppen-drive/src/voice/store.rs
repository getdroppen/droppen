//! Persistent store and validation for the speech-to-text providers.
//!
//! Rows live in `Paths::instance_db()` (`voice_providers` table, the default
//! in `kv`). Writes are serialized through a process-wide mutex around the
//! read-modify-write cycle and land in one transaction each
//! (`droppen_instance::db`).

use std::fmt;
use std::path::PathBuf;

use gotcha::Schematic;
use serde::{Deserialize, Serialize};

use droppen_base::outbound::endpoint_is_acceptable;
use droppen_base::time::iso8601;
use droppen_http::openapi_ext::Optional;
use droppen_instance::paths::Paths;

use crate::mcp::store::{deserialize_non_null_optional, valid_slug};

/// Maximum length of a provider id.
pub const MAX_PROVIDER_ID: usize = 64;
/// Maximum number of providers configured per instance.
pub const MAX_PROVIDERS: usize = 16;
/// Maximum byte length of a provider's display label.
pub const MAX_LABEL: usize = 64;
/// Maximum byte length of a base URL.
pub const MAX_BASE_URL: usize = 2048;
/// Maximum byte length of an API key.
pub const MAX_API_KEY: usize = 4096;
/// Maximum byte length of a model name.
pub const MAX_MODEL: usize = 128;
/// Maximum byte length of a language hint (a BCP 47 tag).
pub const MAX_LANGUAGE: usize = 35;

/// Serialize read-modify-write updates to `voice_providers` within this process.
static WRITES: std::sync::Mutex<()> = std::sync::Mutex::new(());

/// Typed error returned by [`VoiceProviderStore`] writes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum VoiceStoreError {
    /// Client supplied invalid input or exceeded instance limits (`400`).
    Invalid(String),
    /// No provider with this id (`404`).
    NotFound,
    /// Existing stored row cannot be parsed by this binary version and is
    /// refused rather than silently overwritten (`409`).
    Conflict(String),
    /// Database I/O or serialization failure (`500`).
    Internal(String),
}

impl fmt::Display for VoiceStoreError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Invalid(msg) | Self::Conflict(msg) | Self::Internal(msg) => f.write_str(msg),
            Self::NotFound => f.write_str("no such voice provider"),
        }
    }
}

impl std::error::Error for VoiceStoreError {}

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
#[derive(Clone, PartialEq, Eq)]
pub struct VoiceProvider {
    /// Unique slug within this instance.
    pub id: String,
    /// Which API it speaks.
    pub kind: VoiceProviderKind,
    /// Human-readable display label.
    pub label: String,
    /// Endpoint root, `https://` to a public host, without a trailing slash.
    pub base_url: String,
    /// The API key; empty when none is stored.
    pub api_key: String,
    /// Model name sent to the provider.
    pub model: String,
    /// Language hint (BCP 47); `None` lets the provider detect it.
    pub language: Option<String>,
    /// ISO-8601 creation timestamp.
    pub created_at: String,
    /// ISO-8601 last-update timestamp.
    pub updated_at: String,
}

impl fmt::Debug for VoiceProvider {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("VoiceProvider")
            .field("id", &self.id)
            .field("kind", &self.kind)
            .field("label", &self.label)
            .field("base_url", &self.base_url)
            .field("has_key", &!self.api_key.is_empty())
            .field("model", &self.model)
            .field("language", &self.language)
            .finish_non_exhaustive()
    }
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
            has_key: !self.api_key.is_empty(),
            created_at: self.created_at.clone(),
            updated_at: self.updated_at.clone(),
        }
    }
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
    /// Endpoint root (`https://` to a public host).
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
#[derive(Clone, Default, PartialEq, Eq, Serialize, Deserialize, Schematic)]
#[serde(rename_all = "camelCase")]
pub struct VoiceProviderUpdate {
    /// Which API it speaks; required when creating a provider.
    #[serde(default, skip_serializing_if = "Optional::is_none")]
    pub kind: Optional<VoiceProviderKind>,
    /// Display label; `""` resets it to the kind's name.
    #[serde(default, skip_serializing_if = "Optional::is_none")]
    pub label: Optional<String>,
    /// Endpoint root, `https://` to a public host; defaults to the kind's own on create.
    #[serde(default, skip_serializing_if = "Optional::is_none")]
    pub base_url: Optional<String>,
    /// API key, write-only: absent keeps the stored one, a value replaces it,
    /// `""` clears it (`null` returns 400). Changing `kind` or `baseUrl` of a
    /// provider that has a key needs the key again.
    #[serde(
        default,
        deserialize_with = "deserialize_non_null_optional",
        skip_serializing_if = "Optional::is_none"
    )]
    pub api_key: Optional<String>,
    /// Model name; defaults to the kind's own on create.
    #[serde(default, skip_serializing_if = "Optional::is_none")]
    pub model: Optional<String>,
    /// Language hint (BCP 47, e.g. `zh` or `en-US`); `""` lets the provider detect it.
    #[serde(default, skip_serializing_if = "Optional::is_none")]
    pub language: Optional<String>,
}

/// Written out so the API key is never formatted into logs or panic messages.
impl fmt::Debug for VoiceProviderUpdate {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("VoiceProviderUpdate")
            .field("kind", &self.kind.0)
            .field("label", &self.label.0)
            .field("base_url", &self.base_url.0)
            .field("api_key", &self.api_key.0.as_ref().map(|_| "[redacted]"))
            .field("model", &self.model.0)
            .field("language", &self.language.0)
            .finish()
    }
}

/// Request body of `PUT /api/voice/default`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Schematic)]
#[serde(rename_all = "camelCase")]
pub struct VoiceDefault {
    /// The provider voice input should use.
    pub id: String,
}

/// Serialized row stored in `instance_db`'s `voice_providers` table.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct Stored {
    kind: VoiceProviderKind,
    #[serde(default)]
    label: String,
    base_url: String,
    #[serde(default)]
    api_key: String,
    model: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    language: Option<String>,
    #[serde(default)]
    created_at: String,
    #[serde(default)]
    updated_at: String,
}

impl fmt::Debug for Stored {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Stored")
            .field("kind", &self.kind)
            .field("label", &self.label)
            .field("base_url", &self.base_url)
            .field("has_key", &!self.api_key.is_empty())
            .field("model", &self.model)
            .field("language", &self.language)
            .finish_non_exhaustive()
    }
}

impl Stored {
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
pub fn validate_provider_id(id: &str) -> Result<(), String> {
    if valid_slug(id) && id.len() <= MAX_PROVIDER_ID {
        Ok(())
    } else {
        Err(format!(
            "a voice provider id must be 1-{MAX_PROVIDER_ID} lowercase letters, digits and dashes, starting with a letter or digit"
        ))
    }
}

/// Validate a base URL: `https://` to a public host
/// ([`endpoint_is_acceptable`]), no credentials, query or fragment. Returns it
/// without trailing slashes. The refusals never quote the URL.
pub fn validate_base_url(raw: &str) -> Result<String, String> {
    let url = raw.trim().trim_end_matches('/');
    if url.is_empty() {
        return Err("the base URL must not be empty".into());
    }
    if url.len() > MAX_BASE_URL {
        return Err(format!("the base URL must be at most {MAX_BASE_URL} bytes"));
    }
    if url.chars().any(|c| c.is_control() || c.is_whitespace()) {
        return Err("the base URL must not contain whitespace or control characters".into());
    }
    let parsed = reqwest::Url::parse(url).map_err(|_| "the base URL is not a valid https:// URL".to_string())?;
    if !parsed.username().is_empty() || parsed.password().is_some() {
        return Err("the base URL must not contain credentials; put the key in the API key field".into());
    }
    if parsed.query().is_some() || parsed.fragment().is_some() {
        return Err("the base URL must not have a query string or fragment".into());
    }
    if !endpoint_is_acceptable(url, false) {
        return Err("the base URL must use https:// and a public host name".into());
    }
    Ok(url.to_string())
}

/// Validate an API key: one word of printable ASCII. The refusal never quotes it.
fn validate_api_key(raw: &str) -> Result<String, String> {
    let key = raw.trim();
    if key.len() > MAX_API_KEY || !key.bytes().all(|b| b.is_ascii_graphic()) {
        return Err(format!(
            "the API key must be a single word of printable characters, at most {MAX_API_KEY} bytes"
        ));
    }
    Ok(key.to_string())
}

/// Validate a model name: one word of at most [`MAX_MODEL`] bytes.
fn validate_model(raw: &str) -> Result<String, String> {
    let model = raw.trim();
    if model.is_empty() || model.len() > MAX_MODEL || model.chars().any(|c| c.is_control() || c.is_whitespace()) {
        return Err(format!("the model must be a single word of at most {MAX_MODEL} bytes"));
    }
    Ok(model.to_string())
}

/// Validate a display label: one line of at most [`MAX_LABEL`] bytes.
fn validate_label(raw: &str) -> Result<String, String> {
    let label = raw.trim();
    if label.len() > MAX_LABEL || label.chars().any(char::is_control) {
        return Err(format!("the label must be a single line of at most {MAX_LABEL} bytes"));
    }
    Ok(label.to_string())
}

/// Validate a language hint: `""` for none, else a BCP 47 shaped tag
/// (`zh`, `en-US`, `zh-Hant-TW`).
fn validate_language(raw: &str) -> Result<Option<String>, String> {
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
        return Err("the language must be a language code such as zh or en-US, or empty to detect it".into());
    }
    Ok(Some(tag.to_string()))
}

/// Decode stored rows, oldest first; rows this binary cannot parse are left out.
fn decode(rows: std::collections::BTreeMap<String, String>) -> Vec<VoiceProvider> {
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

    /// Every configured provider, oldest first, and the default among them.
    /// A stored default that names no provider reads as none.
    pub fn list(&self) -> Result<(Vec<VoiceProvider>, Option<String>), VoiceStoreError> {
        let db = droppen_instance::db::at(&self.0);
        let rows = db
            .try_list_voice_provider_rows()
            .map_err(|error| VoiceStoreError::Internal(format!("cannot read voice providers: {error}")))?;
        let default = db
            .try_voice_default()
            .map_err(|error| VoiceStoreError::Internal(format!("cannot read the default voice provider: {error}")))?;
        let providers = decode(rows);
        let default = default.filter(|id| providers.iter().any(|provider| &provider.id == id));
        Ok((providers, default))
    }

    /// The client-visible list.
    pub fn list_info(&self) -> Result<VoiceProviderList, VoiceStoreError> {
        let (providers, default) = self.list()?;
        Ok(VoiceProviderList {
            providers: providers.iter().map(VoiceProvider::info).collect(),
            default_id: default.into(),
        })
    }

    /// Create or patch the provider `id`. Returns `(saved, created)`. A new
    /// provider becomes the default when no provider is.
    ///
    /// Refuses with [`VoiceStoreError::Conflict`] (`409`) if an existing row
    /// for `id` cannot be parsed by this binary version.
    pub fn upsert(&self, id: &str, patch: &VoiceProviderUpdate) -> Result<(VoiceProvider, bool), VoiceStoreError> {
        validate_provider_id(id).map_err(VoiceStoreError::Invalid)?;
        let _writing = WRITES.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
        let db = droppen_instance::db::at(&self.0);
        let rows = db
            .try_list_voice_provider_rows()
            .map_err(|error| VoiceStoreError::Internal(format!("cannot read voice providers: {error}")))?;
        let existing = match rows.get(id) {
            Some(raw) => match serde_json::from_str::<Stored>(raw) {
                Ok(stored) => Some(stored),
                Err(_) => {
                    tracing::warn!(provider_id = %id, "voice: refusing to overwrite unparseable voice_providers row");
                    return Err(VoiceStoreError::Conflict(format!(
                        "stored voice provider \"{id}\" uses an unrecognized format; refusing to overwrite"
                    )));
                }
            },
            None => None,
        };
        let created = existing.is_none();
        if created && rows.len() >= MAX_PROVIDERS {
            return Err(VoiceStoreError::Invalid(format!(
                "at most {MAX_PROVIDERS} voice providers can be configured per instance"
            )));
        }

        let now = iso8601(std::time::SystemTime::now());
        let mut next = match existing.clone() {
            Some(stored) => stored,
            None => {
                let Some(kind) = patch.kind.0 else {
                    return Err(VoiceStoreError::Invalid(
                        "kind (\"openai\", \"gemini\" or \"fish\") is required when adding a voice provider".into(),
                    ));
                };
                Stored {
                    kind,
                    label: String::new(),
                    base_url: kind.default_base_url().to_string(),
                    api_key: String::new(),
                    model: kind.default_model().to_string(),
                    language: None,
                    created_at: now.clone(),
                    updated_at: now.clone(),
                }
            }
        };

        if let Some(kind) = patch.kind.0.filter(|kind| *kind != next.kind) {
            // Another API: the address and the model of the one before mean
            // nothing to it, so they start from its own unless given.
            next.kind = kind;
            next.base_url = kind.default_base_url().to_string();
            next.model = kind.default_model().to_string();
        }
        if let Some(label) = patch.label.as_deref() {
            next.label = validate_label(label).map_err(VoiceStoreError::Invalid)?;
        }
        if let Some(base_url) = patch.base_url.as_deref() {
            next.base_url = validate_base_url(base_url).map_err(VoiceStoreError::Invalid)?;
        }
        if let Some(model) = patch.model.as_deref() {
            next.model = validate_model(model).map_err(VoiceStoreError::Invalid)?;
        }
        if let Some(language) = patch.language.as_deref() {
            next.language = validate_language(language).map_err(VoiceStoreError::Invalid)?;
        }
        match patch.api_key.as_deref() {
            Some(key) => next.api_key = validate_api_key(key).map_err(VoiceStoreError::Invalid)?,
            // A stored key goes only where it was saved for: a provider whose
            // API or address changes takes its key again, so a typo or a
            // mistaken edit cannot send it to somebody else.
            None => {
                if let Some(before) = &existing {
                    let moved = before.kind != next.kind || before.base_url != next.base_url;
                    if moved && !before.api_key.is_empty() {
                        return Err(VoiceStoreError::Invalid(
                            "enter the API key again: a stored key is only sent to the provider and address it was saved for".into(),
                        ));
                    }
                }
            }
        }
        if next.created_at.is_empty() {
            next.created_at = now.clone();
        }
        next.updated_at = now;

        let default = db
            .try_voice_default()
            .map_err(|error| VoiceStoreError::Internal(format!("cannot read the default voice provider: {error}")))?;
        let make_default = created && default.is_none_or(|default| !rows.contains_key(&default));
        let encoded = serde_json::to_string(&next).map_err(|error| VoiceStoreError::Internal(error.to_string()))?;
        db.put_voice_provider_row(id, &encoded, make_default)
            .map_err(|error| VoiceStoreError::Internal(format!("cannot save the voice provider: {error}")))?;
        Ok((next.into_provider(id), created))
    }

    /// Delete the provider `id`. When it was the default, the oldest
    /// provider left becomes the default.
    pub fn remove(&self, id: &str) -> Result<(), VoiceStoreError> {
        if validate_provider_id(id).is_err() {
            return Err(VoiceStoreError::NotFound);
        }
        let _writing = WRITES.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
        let db = droppen_instance::db::at(&self.0);
        let rows = db
            .try_list_voice_provider_rows()
            .map_err(|error| VoiceStoreError::Internal(format!("cannot read voice providers: {error}")))?;
        let successor = decode(rows).into_iter().map(|provider| provider.id).find(|other| other != id);
        let removed = db
            .delete_voice_provider_row(id, successor.as_deref())
            .map_err(|error| VoiceStoreError::Internal(format!("cannot remove the voice provider: {error}")))?;
        if removed {
            Ok(())
        } else {
            Err(VoiceStoreError::NotFound)
        }
    }

    /// Make the provider `id` the default.
    pub fn set_default(&self, id: &str) -> Result<(), VoiceStoreError> {
        if validate_provider_id(id).is_err() {
            return Err(VoiceStoreError::NotFound);
        }
        let _writing = WRITES.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
        let found = droppen_instance::db::at(&self.0)
            .set_voice_default(id)
            .map_err(|error| VoiceStoreError::Internal(format!("cannot set the default voice provider: {error}")))?;
        if found {
            Ok(())
        } else {
            Err(VoiceStoreError::NotFound)
        }
    }

    /// Every stored API key, for exact-value redaction. A row this binary
    /// cannot parse still gives up its `apiKey` string, read from the JSON as
    /// it is.
    pub fn try_all_secrets(&self) -> Result<Vec<String>, String> {
        let rows = droppen_instance::db::at(&self.0)
            .try_list_voice_provider_rows()
            .map_err(|error| error.to_string())?;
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
