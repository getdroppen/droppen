//! Crash-recovery rows for accepted non-shim messages until settled via
//! [`RunHost::note_sent`] or [`RunHost::note_failed`].

use std::collections::BTreeMap;
use std::sync::Arc;

use droppen_base::text::clip;
use droppen_base::time::now_ms;
use droppen_instance::db::{kv_get_in, kv_set_in, scope, Db};
use droppen_sessions::Source;
use serde::{Deserialize, Serialize};

use crate::receipts::{StoredReceipt, KEEP_FOR_MS};
use crate::{ProviderRuns, RunHost};

const PREVIEW_CAP: usize = 200;
const MAX_LISTED: usize = 5;

/// One accepted message waiting in a provider queue or being prepared (`taken`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PendingMessage {
    /// Owning provider source.
    pub source: Source,
    /// Session id within `source`.
    pub session_id: String,
    /// Epoch milliseconds when accepted.
    pub received_ms: i64,
    /// Leading preview (~200 chars).
    pub preview: String,
    /// Whether the driver popped it to prepare.
    #[serde(default)]
    pub taken: bool,
}

/// Persistent store of unsettled accepted messages in the instance database.
#[derive(Debug)]
pub struct PendingMessages(Arc<Db>);

impl PendingMessages {
    /// Open the pending-message store over an instance database.
    pub fn new(db: Arc<Db>) -> Self {
        Self(db)
    }

    /// Record an accepted message's already-prepared preview (idempotent per `qid`).
    pub(crate) fn record(&self, qid: &str, source: Source, session_id: &str, preview: String) {
        let entry = PendingMessage {
            source,
            session_id: session_id.to_owned(),
            received_ms: now_ms(),
            preview,
            taken: false,
        };
        if let Ok(encoded) = serde_json::to_string(&entry) {
            self.0.kv_set_if_absent(scope::PENDING_MESSAGES, qid, &encoded);
        }
    }

    /// Mark an accepted message as popped from the queue and being prepared.
    pub fn mark_taken(&self, qid: &str) {
        self.set_taken(qid, true);
    }

    /// Mark a message that was taken as waiting in the queue again: the agent
    /// did not get it.
    pub fn mark_waiting(&self, qid: &str) {
        self.set_taken(qid, false);
    }

    fn set_taken(&self, qid: &str, taken: bool) {
        self.0.commit("mark a pending message", |tx| {
            let Some(raw) = kv_get_in(tx, scope::PENDING_MESSAGES, qid)? else {
                return Ok(());
            };
            let Ok(mut entry) = serde_json::from_str::<PendingMessage>(&raw) else {
                return Ok(());
            };
            if entry.taken != taken {
                entry.taken = taken;
                if let Ok(encoded) = serde_json::to_string(&entry) {
                    kv_set_in(tx, scope::PENDING_MESSAGES, qid, &encoded)?;
                }
            }
            Ok(())
        });
    }

    /// Remove a settled message's pending row.
    pub fn remove(&self, qid: &str) {
        self.0.kv_remove(scope::PENDING_MESSAGES, qid);
    }

    /// Read all valid pending rows, skipping malformed ones.
    pub fn all(&self) -> Vec<(String, PendingMessage)> {
        self.0
            .kv_scope(scope::PENDING_MESSAGES)
            .into_iter()
            .filter_map(|(qid, raw)| serde_json::from_str(&raw).ok().map(|entry| (qid, entry)))
            .collect()
    }
}

/// Build a safe, concise preview for a waiting message: strip any
/// `<cross-session-message>` envelope, redact secrets over the full body,
/// collapse whitespace, and clip to [`PREVIEW_CAP`].
pub(crate) fn build_preview(host: &RunHost, text: &str) -> String {
    let body = droppen_sessions::util::cross_session_body(text);
    // Redact the full body before clipping: stored credentials without a fixed
    // prefix only match intact, so clipping first would cut across a secret at
    // the 200-char boundary and store its prefix unredacted.
    let redacted = host.redact(body);
    let collapsed = redacted.split_whitespace().collect::<Vec<_>>().join(" ");
    clip(&collapsed, PREVIEW_CAP)
}

/// Report and fail any unsettled non-shim messages left by a prior server exit.
pub(crate) async fn recover(host: &RunHost, by_source: &BTreeMap<Source, Arc<dyn ProviderRuns>>) {
    let cutoff = now_ms().saturating_sub(KEEP_FOR_MS);
    let mut by_session: BTreeMap<(Source, String), Vec<_>> = BTreeMap::new();
    let (mut malformed, mut expired) = (0usize, 0usize);
    for (qid, raw) in host.pending().0.kv_scope(scope::PENDING_MESSAGES) {
        let Ok(mut entry) = serde_json::from_str::<PendingMessage>(&raw) else {
            host.pending().remove(&qid);
            malformed += 1;
            continue;
        };
        if entry.received_ms < cutoff {
            host.pending().remove(&qid);
            expired += 1;
            continue;
        }
        let receipt = host.receipts().stored_status(&qid);
        if receipt == Some(StoredReceipt::Sent) {
            entry.taken = true;
        }
        by_session
            .entry((entry.source, entry.session_id.clone()))
            .or_default()
            .push((qid, entry, receipt));
    }
    if malformed > 0 {
        tracing::warn!(count = malformed, "removed malformed pending message rows");
    }
    if expired > 0 {
        tracing::info!(count = expired, "removed expired pending message rows");
    }
    for ((source, session_id), mut items) in by_session {
        let Some(runs) = by_source.get(&source) else {
            tracing::warn!(%source, session = %session_id, count = items.len(), "no provider for pending messages");
            continue;
        };
        items.sort_by(|(aq, a, _), (bq, b, _)| a.received_ms.cmp(&b.received_ms).then_with(|| aq.cmp(bq)));
        let entries: Vec<&PendingMessage> = items.iter().map(|(_, m, _)| m).collect();
        if !runs.record_lost_messages(&session_id, &format_recovery_message(&entries)).await {
            continue;
        }
        for (qid, _, receipt) in &items {
            if *receipt == Some(StoredReceipt::Queued) {
                host.note_failed(source, &session_id, qid, true);
            } else {
                host.pending().remove(qid);
            }
        }
        tracing::info!(%source, session = %session_id, count = items.len(), "recovered pending messages after restart");
    }
}

pub(crate) fn format_recovery_message(items: &[&PendingMessage]) -> String {
    let (taken, waiting): (Vec<_>, Vec<_>) = items.iter().copied().partition(|m| m.taken);
    [format_section(&taken, true), format_section(&waiting, false)]
        .into_iter()
        .flatten()
        .collect::<Vec<_>>()
        .join("\n\n")
}

fn format_section(items: &[&PendingMessage], taken: bool) -> Option<String> {
    let n = items.len();
    let mut out = match (taken, n) {
        (_, 0) => return None,
        (true, 1) => "After a restart, Droppen found 1 message that may have already started. Check what was done before sending it again:".into(),
        (true, n) => {
            format!("After a restart, Droppen found {n} messages that may have already started. Check what was done before sending them again:")
        }
        (false, 1) => "After a restart, Droppen found 1 message that was never sent. Send it again if you still need it:".into(),
        (false, n) => format!("After a restart, Droppen found {n} messages that were never sent. Send them again if you still need them:"),
    };
    for item in items.iter().take(MAX_LISTED) {
        let preview = if item.preview.is_empty() { "(empty message)" } else { &item.preview };
        out.push_str(&format!("\n- {}: {preview}", format_received_utc(item.received_ms)));
    }
    if let Some(extra) = n.checked_sub(MAX_LISTED).filter(|&e| e > 0) {
        out.push_str(&format!("\n- ...and {extra} more {}", if extra == 1 { "message" } else { "messages" }));
    }
    Some(out)
}

fn format_received_utc(received_ms: i64) -> String {
    let ms = u64::try_from(received_ms).unwrap_or(0);
    let iso = droppen_base::time::iso8601(std::time::UNIX_EPOCH + std::time::Duration::from_millis(ms));
    match iso.split_once('T') {
        Some((date, time)) if time.len() >= 5 => format!("{date} {} UTC", &time[..5]),
        _ => iso,
    }
}

#[cfg(test)]
mod tests;
