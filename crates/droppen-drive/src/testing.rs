//! What the server's tests reach of the drive that production code does not:
//! two of the routes' helpers, as [`Drive`] methods, for the tests that read a
//! session the providers the entry registers wrote, the list feed's
//! broadcast capacity, for the test of a list client that never reads, a
//! recording of the shape voice input sends ([`voice_wav`]), and which
//! permission modes a session may start another in while `[agents] approvals`
//! is off ([`starts_with_approvals_off`]), for the test over the CLIs' own
//! lists. Only built for tests and with the `test-support` feature.

use droppen_http::error::ApiError;
use droppen_provider::ProviderRegistry;
use droppen_sessions::attention::FirstUnread;
use droppen_sessions::Source;

use crate::feed::search::SessionSearchResult;
use crate::routes::SearchQuery;
use crate::Drive;

/// How many frames the list feed's broadcast holds: a test that fills it
/// hands a client that never reads every one.
pub const LIST_CHANNEL_CAPACITY: usize = crate::feed::global::CHANNEL_CAPACITY;

impl Drive {
    /// Search session `id` of `source` as `GET /api/sessions/{source}/{id}/search`
    /// does, in the feed's numbering.
    pub async fn search_session(&self, source: Source, id: &str, query: &SearchQuery) -> Result<SessionSearchResult, ApiError> {
        crate::routes::search_session(self, source, id, query).await
    }

    /// The first item of session `id` of `source` after `after`, as the session
    /// detail's unread marker is found.
    pub async fn first_unread_of(&self, source: Source, id: &str, after: Option<&str>) -> Result<FirstUnread, ApiError> {
        let query = crate::routes::FirstUnreadQuery {
            after: after.map(str::to_owned),
            ..Default::default()
        };
        crate::routes::first_unread_of(self, source, id, &query).await
    }
}

/// Register a one-shot waiter that fires when the detached `unarchive_agent_session`
/// task for `target_ref` under `home` exits.
pub fn register_unarchive_task_done_waiter(home: &std::path::Path, target_ref: &str) -> tokio::sync::oneshot::Receiver<()> {
    crate::agents::routes::register_unarchive_task_done_waiter(home, target_ref)
}

/// Whether a session may start one of `source` in `permission` while
/// `[agents] approvals` is off.
pub fn starts_with_approvals_off(providers: &ProviderRegistry, source: Source, permission: &str) -> bool {
    crate::agents::routes::approvals::keeps_checks(providers, source, permission)
}

/// A recording as voice input sends one: `millis` milliseconds of 16 kHz
/// mono 16-bit PCM (a quiet tone) in a WAV file.
pub fn voice_wav(millis: u64) -> Vec<u8> {
    let samples = (millis * 16) as usize;
    let data_len = (samples * 2) as u32;
    let mut wav = Vec::with_capacity(44 + samples * 2);
    wav.extend_from_slice(b"RIFF");
    wav.extend_from_slice(&(36 + data_len).to_le_bytes());
    wav.extend_from_slice(b"WAVEfmt ");
    wav.extend_from_slice(&16u32.to_le_bytes());
    wav.extend_from_slice(&1u16.to_le_bytes()); // PCM
    wav.extend_from_slice(&1u16.to_le_bytes()); // mono
    wav.extend_from_slice(&16_000u32.to_le_bytes());
    wav.extend_from_slice(&32_000u32.to_le_bytes());
    wav.extend_from_slice(&2u16.to_le_bytes());
    wav.extend_from_slice(&16u16.to_le_bytes());
    wav.extend_from_slice(b"data");
    wav.extend_from_slice(&data_len.to_le_bytes());
    for i in 0..samples {
        let sample: i16 = if (i / 20) % 2 == 0 { 600 } else { -600 };
        wav.extend_from_slice(&sample.to_le_bytes());
    }
    wav
}
