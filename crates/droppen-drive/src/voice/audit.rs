//! Audit rows for the changes to the speech-to-text providers, written as
//! the extra MCP servers write theirs: `agent_audit_log` in `instance_db`,
//! sharing its retention (10,000 rows / 30 days).
//!
//! A row holds the provider's id, its kind, the origin of its address
//! (scheme, host and port, never the path) and whether it has a key. Never
//! the key, the label or the model.

use droppen_base::outbound::endpoint_origin;
use droppen_base::text::sha256_hex;
use droppen_base::time::now_ms;
use droppen_instance::db::NewAgentAudit;

use crate::Drive;
use crate::credential_settings::PrimaryCaller;

use super::store::VoiceProvider;

/// Which change a row records.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum VoiceChange {
    /// A provider was added.
    Create,
    /// A provider was changed.
    Update,
    /// A provider and its key were removed.
    Delete,
    /// A provider was made the default.
    Default,
}

impl VoiceChange {
    /// The `agent_audit_log.action` it is recorded under.
    const fn action(self) -> &'static str {
        match self {
            Self::Create => "voice_provider_create",
            Self::Update => "voice_provider_update",
            Self::Delete => "voice_provider_delete",
            Self::Default => "voice_provider_default",
        }
    }
}

/// Write the row for `change` to the provider `id` by `caller`. `provider`
/// is what it is (or was, for a removal); `None` for a removed row this
/// binary could not read, or a new default whose list could not be read
/// back, recorded by id alone.
pub(super) fn record_voice_audit(drive: &Drive, caller: &PrimaryCaller, change: VoiceChange, id: &str, provider: Option<&VoiceProvider>) {
    let caller_ref = caller.audit_ref();
    let target_ref = format!("voice/{id}");
    let action = change.action();
    let (summary, canonical) = match provider {
        Some(provider) => {
            let kind = provider.kind.as_str();
            let origin = endpoint_origin(&provider.base_url);
            let has_key = provider.api_key.is_set();
            (
                format!("{action} {kind} voice provider {id} (origin={origin}, has_key={has_key})"),
                format!("action={action}\nid={id}\nkind={kind}\norigin={origin}\nhas_key={has_key}"),
            )
        }
        None => (format!("{action} voice provider {id}"), format!("action={action}\nid={id}")),
    };
    let digest = sha256_hex(canonical.as_bytes());
    droppen_instance::db::at(drive.paths.instance_db()).record_agent_audit(&NewAgentAudit {
        created_ms: now_ms(),
        caller_ref: &caller_ref,
        action,
        target_ref: Some(&target_ref),
        request_id: None,
        summary: &summary,
        reason: None,
        content_sha256: &digest,
    });
    tracing::info!(caller = %caller_ref, action, provider_id = %id, sha256 = %digest, "voice: audit");
}
