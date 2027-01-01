//! Persistent watch rows, debounce markers, held receipts, and watcher resolution.

use std::collections::{BTreeMap, BTreeSet, HashSet};
use std::sync::Mutex;
use std::time::Duration;

use serde::{Deserialize, Serialize};

use droppen_base::time::now_ms;
use droppen_instance::db::scope::{AGENT_STATUS, AGENT_STATUS_ALL, AGENT_STATUS_LAST, AGENT_STATUS_MUTED, AGENT_STATUS_PENDING};
use droppen_instance::paths::Paths;
use droppen_sessions::Source;

use crate::Drive;

use super::super::bus::read_text_as;
use super::super::routes::is_driven_readable_session;
use super::super::store::{self, AgentSessionMeta};
use super::super::token::AgentsCaller;
use super::{Drove, StatusEvent, MAX_WAITING_AFTER_SECONDS, MIN_WAITING_AFTER_SECONDS, STATUS_SENDER};

/// [`AGENT_STATUS_PENDING`]'s key for a held `turn_end`, ahead of its subject.
pub(super) const HELD_PREFIX: &str = "held/";
/// How many checks in a row must find a session gone before its watch goes.
const PRUNE_AFTER_MISSES: u32 = 3;
// ------------------------------------------------------------------ store

/// The persisted watch settings of one session: whether its `reportTo` gets
/// receipts, and who subscribed to what.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct WatchRow {
    /// Set by `start_session` for a session it started without
    /// `statusReceipts: false`. Lineage written before receipts existed has no
    /// row, and its `reportTo` is not watched unless it subscribes.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub(super) report_to_receipts: bool,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub(super) subscribers: BTreeMap<String, BTreeSet<StatusEvent>>,
    /// Optional per-subscriber `waiting` threshold overrides in seconds. Kept
    /// in a sibling map so rows without custom times serialize byte-for-byte
    /// identically to older versions.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub(super) waiting_after_seconds: BTreeMap<String, u32>,
}

/// One receiver's persisted `target: "*"` subscription.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(super) struct WildcardSub {
    pub(super) events: BTreeSet<StatusEvent>,
    pub(super) waiting_after_seconds: Option<u32>,
}

#[derive(Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct WildcardRowWithWait {
    events: BTreeSet<StatusEvent>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    waiting_after_seconds: Option<u32>,
}

#[derive(Deserialize)]
#[serde(untagged)]
enum StoredWildcard {
    Legacy(BTreeSet<StatusEvent>),
    Detailed(WildcardRowWithWait),
}

fn valid_waiting_after(events: &BTreeSet<StatusEvent>, seconds: Option<u32>) -> Option<u32> {
    seconds.filter(|secs| events.contains(&StatusEvent::Waiting) && (MIN_WAITING_AFTER_SECONDS..=MAX_WAITING_AFTER_SECONDS).contains(secs))
}

fn parse_watch_row(raw: &str) -> Option<WatchRow> {
    let mut row: WatchRow = serde_json::from_str(raw).ok()?;
    row.waiting_after_seconds.retain(|receiver, secs| {
        row.subscribers
            .get(receiver)
            .is_some_and(|events| valid_waiting_after(events, Some(*secs)).is_some())
    });
    Some(row)
}

fn parse_wildcard_row(raw: &str) -> Option<WildcardSub> {
    let (mut events, waiting_after_seconds) = match serde_json::from_str::<StoredWildcard>(raw).ok()? {
        StoredWildcard::Legacy(events) => (events, None),
        StoredWildcard::Detailed(row) => (row.events, row.waiting_after_seconds),
    };
    events.retain(|event| event.allowed_for_wildcard());
    if events.is_empty() {
        return None;
    }
    let waiting_after_seconds = valid_waiting_after(&events, waiting_after_seconds);
    Some(WildcardSub {
        events,
        waiting_after_seconds,
    })
}

/// The last receipt a session's state produced.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct LastReceipt {
    /// `<event>|<kind>|<transcript length>` of the last turn reported.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) turn: Option<String>,
    /// When that turn ended, epoch milliseconds: a key only ever moves forward.
    #[serde(default)]
    pub(super) turn_at: i64,
    /// The request id of the last pending prompt reported.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) waiting: Option<String>,
    /// When that prompt was opened, epoch milliseconds.
    #[serde(default)]
    pub(super) waiting_at: i64,
    /// Receivers already settled for `waiting`. `None` when `waiting` is
    /// `Some(...)` denotes a legacy marker written before per-receiver
    /// tracking, which counts as every receiver notified.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) waiting_receivers: Option<BTreeSet<String>>,
}

impl LastReceipt {
    /// Whether `receiver` has already been settled for pending prompt `request_id`.
    pub(super) fn waiting_notified(&self, request_id: &str, receiver: &str) -> bool {
        if self.waiting.as_deref() != Some(request_id) {
            return false;
        }
        match &self.waiting_receivers {
            None => true,
            Some(receivers) => receivers.contains(receiver),
        }
    }

    /// Whether `(at, request_id)` precedes the currently recorded waiting prompt
    /// in `all_pending`'s `(created_ms ASC, request_id ASC)` order.
    fn is_older_waiting(&self, request_id: &str, at: i64) -> bool {
        // Legacy markers (`waiting_receivers` is `None`) came from versions that
        // picked permission prompts ahead of questions at the same millisecond,
        // so compare only `created_ms` to avoid looping on a lexicographically
        // smaller still-open question after upgrade.
        match (self.waiting.as_deref(), &self.waiting_receivers) {
            (Some(current), Some(_)) => (at, request_id) < (self.waiting_at, current),
            _ => at < self.waiting_at,
        }
    }

    /// Mark `receiver` settled for pending prompt `request_id` opened at `at`,
    /// never overwriting a newer prompt in `(created_ms, request_id)` order.
    pub(super) fn record_waiting_receiver(&mut self, request_id: &str, at: i64, receiver: &str) {
        if self.is_older_waiting(request_id, at) {
            return;
        }
        if self.waiting.as_deref() == Some(request_id) {
            self.waiting_at = self.waiting_at.max(at);
            if let Some(receivers) = self.waiting_receivers.as_mut() {
                receivers.insert(receiver.to_string());
            }
            return;
        }
        self.waiting = Some(request_id.to_string());
        self.waiting_at = at;
        self.waiting_receivers = Some(BTreeSet::from([receiver.to_string()]));
    }

    /// Legacy whole-prompt settlement (used only when finishing a pre-upgrade
    /// `Slot::Waiting` record restored from disk).
    pub(super) fn record_waiting_all(&mut self, request_id: &str, at: i64) {
        if self.is_older_waiting(request_id, at) {
            return;
        }
        self.waiting = Some(request_id.to_string());
        self.waiting_at = at;
        self.waiting_receivers = None;
    }
}

/// Serialises the read-modify-writes of a [`WatchRow`] and a [`LastReceipt`]:
/// two writes landing together must not lose one.
static ROW_WRITES: Mutex<()> = Mutex::new(());

/// Turn the automatic `reportTo` receipts of `subject` on or off.
pub fn set_receipts(paths: &Paths, subject: &str, on: bool) {
    WatchStore(paths).update_row(subject, |row| row.report_to_receipts = on);
}

/// Instance-scoped store over [`Paths`] for persisted watch rows, mute flags,
/// debounce markers, and watcher lookups.
#[derive(Clone, Copy)]
pub(super) struct WatchStore<'a>(pub(super) &'a Paths);

impl WatchStore<'_> {
    fn read_row(&self, subject: &str) -> WatchRow {
        let paths = self.0;
        store::db(paths)
            .kv_get(AGENT_STATUS, subject)
            .and_then(|raw| parse_watch_row(&raw))
            .unwrap_or_default()
    }

    fn write_row(&self, subject: &str, row: &WatchRow) {
        let paths = self.0;
        let db = store::db(paths);
        if *row == WatchRow::default() {
            db.kv_remove(AGENT_STATUS, subject);
            return;
        }
        match serde_json::to_string(row) {
            Ok(encoded) => db.kv_set(AGENT_STATUS, subject, &encoded),
            Err(error) => tracing::warn!(session = %subject, %error, "agents: cannot encode status subscriptions"),
        }
    }

    fn update_row(&self, subject: &str, change: impl FnOnce(&mut WatchRow)) {
        let _held = ROW_WRITES.lock().unwrap_or_else(|e| e.into_inner());
        let mut row = self.read_row(subject);
        change(&mut row);
        self.write_row(subject, &row);
    }

    fn all_rows(&self) -> BTreeMap<String, WatchRow> {
        let paths = self.0;
        store::db(paths)
            .kv_scope(AGENT_STATUS)
            .into_iter()
            .filter_map(|(key, raw)| parse_watch_row(&raw).map(|row| (key, row)))
            .collect()
    }

    /// Set exactly which events `receiver` gets from `subject`. An empty set ends
    /// the subscription, and for the `reportTo` (`keep_empty`) stays on record so
    /// the default does not come back.
    pub(super) fn set_subscription(
        &self,
        subject: &str,
        receiver: &str,
        events: &BTreeSet<StatusEvent>,
        waiting_after_seconds: Option<u32>,
        keep_empty: bool,
    ) {
        self.update_row(subject, |row| {
            if events.is_empty() && !keep_empty {
                row.subscribers.remove(receiver);
                row.waiting_after_seconds.remove(receiver);
            } else {
                row.subscribers.insert(receiver.to_string(), events.clone());
                match waiting_after_seconds {
                    Some(secs) => {
                        row.waiting_after_seconds.insert(receiver.to_string(), secs);
                    }
                    None => {
                        row.waiting_after_seconds.remove(receiver);
                    }
                }
            }
        });
    }

    /// Set which events `receiver` receives across all Droppen-driven sessions
    /// (`target: "*"`). An empty set removes the wildcard subscription.
    pub(super) fn set_wildcard(&self, receiver: &str, events: &BTreeSet<StatusEvent>, waiting_after_seconds: Option<u32>) {
        let _held = ROW_WRITES.lock().unwrap_or_else(|e| e.into_inner());
        let db = store::db(self.0);
        if events.is_empty() {
            db.kv_remove(AGENT_STATUS_ALL, receiver);
            return;
        }
        let encoded = match waiting_after_seconds {
            None => serde_json::to_string(events),
            Some(secs) => serde_json::to_string(&WildcardRowWithWait {
                events: events.clone(),
                waiting_after_seconds: Some(secs),
            }),
        };
        match encoded {
            Ok(encoded) => db.kv_set(AGENT_STATUS_ALL, receiver, &encoded),
            Err(error) => tracing::warn!(session = %receiver, %error, "agents: cannot encode wildcard status subscriptions"),
        }
    }

    pub(super) fn wildcard_of(&self, receiver: &str) -> Option<WildcardSub> {
        store::db(self.0)
            .kv_get(AGENT_STATUS_ALL, receiver)
            .and_then(|raw| parse_wildcard_row(&raw))
    }

    pub(super) fn all_wildcard(&self) -> Wildcard {
        store::db(self.0)
            .kv_scope(AGENT_STATUS_ALL)
            .into_iter()
            .filter_map(|(receiver, raw)| parse_wildcard_row(&raw).map(|sub| (receiver, sub)))
            .collect()
    }

    /// Keep only non-archived wildcard subscribers. Archived subscribers keep
    /// their row in [`AGENT_STATUS_ALL`] so unarchiving resumes delivery, but
    /// receive no delivery attempts while archived.
    pub(super) async fn filter_active_wildcard(drive: &Drive, raw: &Wildcard) -> Wildcard {
        if raw.is_empty() {
            return Wildcard::new();
        }
        let mut active = Wildcard::new();
        for (receiver, sub) in raw {
            let Some(parsed) = AgentsCaller::parse(receiver) else {
                continue;
            };
            if drive.transcripts.is_archived(&drive.paths, parsed.source(), parsed.id()).await {
                continue;
            }
            active.insert(receiver.clone(), sub.clone());
        }
        active
    }

    /// Active wildcard subscribers eligible to hear about `(source, id)`.
    /// Reads [`AGENT_STATUS_ALL`] once and skips the session eligibility check
    /// when no active wildcard subscriber exists.
    pub(super) async fn wildcard_for_subject(&self, drive: &Drive, source: Source, id: &str) -> Wildcard {
        let raw = self.all_wildcard();
        let active = Self::filter_active_wildcard(drive, &raw).await;
        if active.is_empty() || !is_driven_readable_session(drive, source, id).await {
            return Wildcard::new();
        }
        active
    }

    pub(super) fn set_muted(&self, receiver: &str, muted: bool) {
        let paths = self.0;
        let db = store::db(paths);
        if muted {
            db.kv_set(AGENT_STATUS_MUTED, receiver, &now_ms().to_string());
        } else {
            db.kv_remove(AGENT_STATUS_MUTED, receiver);
        }
    }

    fn is_muted(&self, receiver: &str) -> bool {
        let paths = self.0;
        store::db(paths).kv_get(AGENT_STATUS_MUTED, receiver).is_some()
    }

    pub(super) fn read_last(&self, subject: &str) -> LastReceipt {
        let paths = self.0;
        store::db(paths)
            .kv_get(AGENT_STATUS_LAST, subject)
            .and_then(|raw| serde_json::from_str(&raw).ok())
            .unwrap_or_default()
    }

    pub(super) fn update_last(&self, subject: &str, change: impl FnOnce(&mut LastReceipt)) {
        let paths = self.0;
        let _held = ROW_WRITES.lock().unwrap_or_else(|e| e.into_inner());
        let mut last = self.read_last(subject);
        change(&mut last);
        if let Ok(encoded) = serde_json::to_string(&last) {
            store::db(paths).kv_set(AGENT_STATUS_LAST, subject, &encoded);
        }
    }

    fn meta_of(&self, subject: &str) -> Option<AgentSessionMeta> {
        let paths = self.0;
        AgentsCaller::parse(subject).and_then(|parsed| store::get_meta(paths, parsed.source(), parsed.id()))
    }

    pub(super) fn watchers_of(&self, subject: &str, wildcard: &Wildcard) -> Vec<Watcher> {
        let row = self.read_row(subject);
        let meta = row.report_to_receipts.then(|| self.meta_of(subject)).flatten();
        watchers(subject, meta.as_ref(), &row, wildcard, &|receiver| self.is_muted(receiver))
    }

    pub(super) fn watching_with(&self, wildcard: &Wildcard) -> Watching {
        let paths = self.0;
        let muted: HashSet<String> = store::db(paths).kv_scope(AGENT_STATUS_MUTED).into_keys().collect();
        let rows = self.all_rows();
        let metas = if rows.values().any(|row| row.report_to_receipts) {
            store::all_meta(paths)
        } else {
            Default::default()
        };
        rows.into_iter()
            .filter_map(|(subject, row)| {
                let meta = row.report_to_receipts.then(|| metas.get(&subject)).flatten();
                let found = watchers(&subject, meta, &row, wildcard, &|r| muted.contains(r));
                (!found.is_empty()).then_some((subject, found))
            })
            .collect()
    }

    /// The `reportTo` `subject` reports to by default, when its receipts are on.
    pub(super) fn parent_of(&self, subject: &str) -> Option<String> {
        let row = self.read_row(subject);
        let meta = row.report_to_receipts.then(|| self.meta_of(subject)).flatten();
        default_receiver(subject, meta.as_ref(), &row).map(str::to_owned)
    }
}

// ------------------------------------------------------------------ watchers

/// Precedence for explicit `waiting` overrides: per-session beats `"*"`.
pub(super) fn resolve_waiting_override(per_session: Option<u32>, wildcard: Option<u32>) -> Option<u32> {
    per_session.or(wildcard)
}

/// Effective `waiting` threshold in seconds:
/// per-session override → `"*"` override → server default.
pub(super) fn effective_waiting_after(per_session: Option<u32>, wildcard: Option<u32>, default_after: Option<Duration>) -> Option<u32> {
    resolve_waiting_override(per_session, wildcard).or_else(|| default_after.and_then(|d| u32::try_from(d.as_secs()).ok()).filter(|&s| s > 0))
}

/// One session that hears about another's status, and what about.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct Watcher {
    pub(super) receiver: String,
    pub(super) events: BTreeSet<StatusEvent>,
    /// The `reportTo`'s default rather than a subscription: its `turn_end`
    /// waits for the subject's children to settle.
    pub(super) report_to: bool,
    /// Explicit `waiting` threshold override in seconds (per-session, else
    /// wildcard); `None` falls back to the server default.
    pub(super) waiting_after_seconds: Option<u32>,
}

impl Watcher {
    /// Effective `waiting` threshold for this watcher in milliseconds, or
    /// `None` if this watcher does not receive `waiting` receipts.
    pub(super) fn waiting_after_ms(&self, default_after: Option<Duration>) -> Option<i64> {
        if !self.events.contains(&StatusEvent::Waiting) {
            return None;
        }
        effective_waiting_after(self.waiting_after_seconds, None, default_after).map(|secs| i64::from(secs) * 1_000)
    }
}

/// Who watches `subject`, from its lineage, its per-session watch row, and any
/// active wildcard (`target: "*"`) subscriptions.
///
/// Per-session subscriptions replace the `reportTo` default for that receiver
/// (an empty set mutes the `reportTo` default for `subject`). Wildcard
/// subscriptions combine additively and are deduplicated per receiver so a
/// session matching through `reportTo`, a single-session subscription, and a
/// wildcard subscription receives at most one receipt per event. Never the
/// session itself: its own turn's end would wake it for ever.
pub(super) fn watchers(
    subject: &str,
    meta: Option<&AgentSessionMeta>,
    row: &WatchRow,
    wildcard: &Wildcard,
    muted: &dyn Fn(&str) -> bool,
) -> Vec<Watcher> {
    let mut by_receiver: BTreeMap<String, Watcher> = BTreeMap::new();
    for (receiver, events) in &row.subscribers {
        if receiver.as_str() == subject || events.is_empty() {
            continue;
        }
        let waiting_after_seconds = row.waiting_after_seconds.get(receiver).copied();
        by_receiver.insert(
            receiver.clone(),
            Watcher {
                receiver: receiver.clone(),
                events: events.clone(),
                report_to: false,
                waiting_after_seconds,
            },
        );
    }
    if let Some(report_to) = default_receiver(subject, meta, row) {
        if !muted(report_to) {
            by_receiver.insert(
                report_to.to_string(),
                Watcher {
                    receiver: report_to.to_string(),
                    events: StatusEvent::ALL.into_iter().collect(),
                    report_to: true,
                    waiting_after_seconds: None,
                },
            );
        }
    }
    for (receiver, sub) in wildcard {
        if receiver.as_str() == subject || sub.events.is_empty() {
            continue;
        }
        let wc_wait = sub.waiting_after_seconds;
        by_receiver
            .entry(receiver.clone())
            .and_modify(|existing| {
                existing.events.extend(sub.events.iter().copied());
                existing.waiting_after_seconds = resolve_waiting_override(existing.waiting_after_seconds, wc_wait);
            })
            .or_insert_with(|| Watcher {
                receiver: receiver.clone(),
                events: sub.events.clone(),
                report_to: false,
                waiting_after_seconds: wc_wait,
            });
    }
    by_receiver.into_values().collect()
}

/// The `reportTo` that gets `subject`'s receipts by default, mute aside.
fn default_receiver<'a>(subject: &str, meta: Option<&'a AgentSessionMeta>, row: &WatchRow) -> Option<&'a str> {
    if !row.report_to_receipts {
        return None;
    }
    let report_to = meta.map(|m| m.report_to.trim()).filter(|r| !r.is_empty())?;
    (report_to != subject && !row.subscribers.contains_key(report_to)).then_some(report_to)
}

/// Every watched session and who watches it: the watch rows alone, with one
/// lineage read for each row whose `reportTo` is on. Kept in
/// [`super::Tracker::index`] between writes.
pub(super) type Watching = BTreeMap<String, Vec<Watcher>>;

/// Every active wildcard (`target: "*"`) subscriber, the events it watches,
/// and its optional `waiting` threshold override.
pub(super) type Wildcard = BTreeMap<String, WildcardSub>;

/// Whether `name` would pass for Droppen's own, which no session may use as
/// its `from-name`: "Droppen" in any case, spacing, punctuation or lookalike
/// letters, read as the envelope-tag neutralizer reads text ([`read_text_as`]).
pub(in crate::agents) fn is_reserved_name(name: &str) -> bool {
    let folded: String = read_text_as(name).chars().filter(char::is_ascii_alphanumeric).collect();
    folded == STATUS_SENDER
}

/// A `turn_end` held for the `reportTo`, as it is kept on disk too.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct Held {
    /// The turn's state key, written once the held receipt is settled.
    pub(super) key: String,
    /// When the turn ended, epoch milliseconds.
    pub(super) at_ms: i64,
    /// When the first of the turn_ends this one replaced was held: the hold
    /// cap runs from there.
    pub(super) since_ms: i64,
    pub(super) drove: Drove,
    /// Background tasks still running when the turn ended.
    pub(super) background: u32,
    /// Taken up from disk after a restart, which forgot which sessions it
    /// waited for: when it goes, it says so ([`super::delivery::HeldFor::restored`]).
    #[serde(skip)]
    pub(super) restored: bool,
}

pub(super) fn persist_held(drive: &Drive, subject: &str, held: &Held) {
    if let Ok(encoded) = serde_json::to_string(held) {
        store::db(&drive.paths).kv_set(AGENT_STATUS_PENDING, &format!("{HELD_PREFIX}{subject}"), &encoded);
    }
}

pub(super) fn forget_held(drive: &Drive, subject: &str) {
    store::db(&drive.paths).kv_remove(AGENT_STATUS_PENDING, &format!("{HELD_PREFIX}{subject}"));
}

async fn is_gone(drive: &Drive, source: Source, id: &str) -> bool {
    !drive.providers.has_resident(source, id)
        && !drive.transcripts.is_archived(&drive.paths, source, id).await
        && drive.transcripts.find_summary(&drive.paths, source, id).await.is_none()
}

async fn prune_if_gone(drive: &Drive, session: &str, miss_key: &str) -> bool {
    let Some(parsed) = AgentsCaller::parse(session) else {
        return false;
    };
    let gone = is_gone(drive, parsed.source(), parsed.id()).await;
    let misses = drive.agent_status.tracker().count_miss(miss_key, gone);
    if misses >= PRUNE_AFTER_MISSES {
        drive.agent_status.tracker().misses.remove(miss_key);
        true
    } else {
        false
    }
}

/// Forget the watch rows (and wildcard subscriptions) of sessions that are gone
/// for good: no summary, no process, and not archived, on [`PRUNE_AFTER_MISSES`]
/// checks in a row. An archived session keeps its row, so unarchiving it finds
/// it watched as before.
pub(super) async fn prune_rows(drive: &Drive) {
    let store = WatchStore(&drive.paths);
    let mut forgot = false;
    for subject in store.all_rows().keys() {
        if prune_if_gone(drive, subject, subject).await {
            tracing::debug!(session = %subject, "agents: forgetting the status watch of a session that is gone");
            let _held = ROW_WRITES.lock().unwrap_or_else(|e| e.into_inner());
            let db = store::db(&drive.paths);
            db.kv_remove(AGENT_STATUS, subject);
            db.kv_remove(AGENT_STATUS_LAST, subject);
            forgot = true;
        }
    }
    for receiver in store.all_wildcard().keys() {
        let miss_key = format!("all|{receiver}");
        if prune_if_gone(drive, receiver, &miss_key).await {
            tracing::debug!(session = %receiver, "agents: forgetting the wildcard status subscription of a session that is gone");
            let _held = ROW_WRITES.lock().unwrap_or_else(|e| e.into_inner());
            store::db(&drive.paths).kv_remove(AGENT_STATUS_ALL, receiver);
            forgot = true;
        }
    }
    let db = store::db(&drive.paths);
    let rows = store.all_rows();
    let has_wildcard = !store.all_wildcard().is_empty();
    for subject in db.kv_scope(AGENT_STATUS_LAST).into_keys() {
        if rows.contains_key(&subject) {
            continue;
        }
        let remove = if !has_wildcard || AgentsCaller::parse(&subject).is_none() {
            true
        } else {
            // Keep debounce markers for live sessions watched only through a
            // wildcard subscription so the same waiting/turn state is not
            // re-delivered after each prune cycle.
            prune_if_gone(drive, &subject, &format!("last|{subject}")).await
        };
        if remove {
            let _held = ROW_WRITES.lock().unwrap_or_else(|e| e.into_inner());
            db.kv_remove(AGENT_STATUS_LAST, &subject);
        }
    }
    if forgot {
        drive.agent_status.invalidate();
    }
}
