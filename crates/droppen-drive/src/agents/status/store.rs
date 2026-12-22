//! Persistent watch rows, debounce markers, held receipts, and watcher resolution.

use std::collections::{BTreeMap, BTreeSet, HashSet};
use std::sync::Mutex;

use serde::{Deserialize, Serialize};

use droppen_base::time::now_ms;
use droppen_instance::db::scope::{AGENT_STATUS, AGENT_STATUS_ALL, AGENT_STATUS_LAST, AGENT_STATUS_MUTED, AGENT_STATUS_PENDING};
use droppen_instance::paths::Paths;

use crate::Drive;

use super::super::bus::read_text_as;
use super::super::store::{self, AgentSessionMeta};
use super::super::token::AgentsCaller;
use super::{Drove, StatusEvent, STATUS_SENDER};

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
            .and_then(|raw| serde_json::from_str(&raw).ok())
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
            .filter_map(|(key, raw)| serde_json::from_str(&raw).ok().map(|row| (key, row)))
            .collect()
    }

    /// Set exactly which events `receiver` gets from `subject`. An empty set ends
    /// the subscription, and for the `reportTo` (`keep_empty`) stays on record so
    /// the default does not come back.
    pub(super) fn set_subscription(&self, subject: &str, receiver: &str, events: &BTreeSet<StatusEvent>, keep_empty: bool) {
        self.update_row(subject, |row| {
            if events.is_empty() && !keep_empty {
                row.subscribers.remove(receiver);
            } else {
                row.subscribers.insert(receiver.to_string(), events.clone());
            }
        });
    }

    /// Set which events `receiver` receives across all Droppen-driven sessions
    /// (`target: "*"`). An empty set removes the wildcard subscription.
    pub(super) fn set_wildcard(&self, receiver: &str, events: &BTreeSet<StatusEvent>) {
        let _held = ROW_WRITES.lock().unwrap_or_else(|e| e.into_inner());
        let db = store::db(self.0);
        if events.is_empty() {
            db.kv_remove(AGENT_STATUS_ALL, receiver);
            return;
        }
        match serde_json::to_string(events) {
            Ok(encoded) => db.kv_set(AGENT_STATUS_ALL, receiver, &encoded),
            Err(error) => tracing::warn!(session = %receiver, %error, "agents: cannot encode wildcard status subscriptions"),
        }
    }

    pub(super) fn all_wildcard(&self) -> Wildcard {
        store::db(self.0)
            .kv_scope(AGENT_STATUS_ALL)
            .into_iter()
            .filter_map(|(receiver, raw)| {
                let events: BTreeSet<StatusEvent> = serde_json::from_str(&raw).ok()?;
                (!events.is_empty()).then_some((receiver, events))
            })
            .collect()
    }

    pub(super) fn has_wildcard(&self) -> bool {
        !self.all_wildcard().is_empty()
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

    pub(super) fn watchers_of(&self, subject: &str, include_wildcard: bool) -> Vec<Watcher> {
        let row = self.read_row(subject);
        let meta = row.report_to_receipts.then(|| self.meta_of(subject)).flatten();
        let wildcard = if include_wildcard { self.all_wildcard() } else { Wildcard::new() };
        watchers(subject, meta.as_ref(), &row, &wildcard, &|receiver| self.is_muted(receiver))
    }

    pub(super) fn watching(&self) -> (Watching, Wildcard) {
        let paths = self.0;
        let muted: HashSet<String> = store::db(paths).kv_scope(AGENT_STATUS_MUTED).into_keys().collect();
        let rows = self.all_rows();
        let wildcard = self.all_wildcard();
        let metas = if rows.values().any(|row| row.report_to_receipts) {
            store::all_meta(paths)
        } else {
            Default::default()
        };
        let watching = rows
            .into_iter()
            .filter_map(|(subject, row)| {
                let meta = row.report_to_receipts.then(|| metas.get(&subject)).flatten();
                let found = watchers(&subject, meta, &row, &wildcard, &|r| muted.contains(r));
                (!found.is_empty()).then_some((subject, found))
            })
            .collect();
        (watching, wildcard)
    }

    /// The `reportTo` `subject` reports to by default, when its receipts are on.
    pub(super) fn parent_of(&self, subject: &str) -> Option<String> {
        let row = self.read_row(subject);
        let meta = row.report_to_receipts.then(|| self.meta_of(subject)).flatten();
        default_receiver(subject, meta.as_ref(), &row).map(str::to_owned)
    }
}

// ------------------------------------------------------------------ watchers

/// One session that hears about another's status, and what about.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct Watcher {
    pub(super) receiver: String,
    pub(super) events: BTreeSet<StatusEvent>,
    /// The `reportTo`'s default rather than a subscription: its `turn_end`
    /// waits for the subject's children to settle.
    pub(super) report_to: bool,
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
        by_receiver.insert(
            receiver.clone(),
            Watcher {
                receiver: receiver.clone(),
                events: events.clone(),
                report_to: false,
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
                },
            );
        }
    }
    for (receiver, events) in wildcard {
        if receiver.as_str() == subject || events.is_empty() {
            continue;
        }
        by_receiver
            .entry(receiver.clone())
            .and_modify(|existing| existing.events.extend(events.iter().copied()))
            .or_insert_with(|| Watcher {
                receiver: receiver.clone(),
                events: events.clone(),
                report_to: false,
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

/// Every active wildcard (`target: "*"`) subscriber and the events it watches.
pub(super) type Wildcard = BTreeMap<String, BTreeSet<StatusEvent>>;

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

/// Forget the watch rows (and wildcard subscriptions) of sessions that are gone
/// for good: no summary, no process, and not archived, on [`PRUNE_AFTER_MISSES`]
/// checks in a row. An archived session keeps its row, so unarchiving it finds
/// it watched as before.
pub(super) async fn prune_rows(drive: &Drive) {
    let rows = WatchStore(&drive.paths).all_rows();
    let mut forgot = false;
    for subject in rows.keys() {
        let Some(parsed) = AgentsCaller::parse(subject) else { continue };
        let (source, id) = (parsed.source(), parsed.id());
        let gone = !drive.providers.has_resident(source, id)
            && !drive.transcripts.is_archived(&drive.paths, source, id).await
            && drive.transcripts.find_summary(&drive.paths, source, id).await.is_none();
        let misses = {
            let mut tracker = drive.agent_status.tracker();
            if gone {
                let misses = tracker.misses.entry(subject.clone()).or_default();
                *misses += 1;
                *misses
            } else {
                tracker.misses.remove(subject);
                0
            }
        };
        if misses >= PRUNE_AFTER_MISSES {
            tracing::debug!(session = %subject, "agents: forgetting the status watch of a session that is gone");
            let _held = ROW_WRITES.lock().unwrap_or_else(|e| e.into_inner());
            store::db(&drive.paths).kv_remove(AGENT_STATUS, subject);
            store::db(&drive.paths).kv_remove(AGENT_STATUS_LAST, subject);
            drive.agent_status.tracker().misses.remove(subject);
            forgot = true;
        }
    }
    let wildcard = WatchStore(&drive.paths).all_wildcard();
    for receiver in wildcard.keys() {
        let Some(parsed) = AgentsCaller::parse(receiver) else { continue };
        let (source, id) = (parsed.source(), parsed.id());
        let gone = !drive.providers.has_resident(source, id)
            && !drive.transcripts.is_archived(&drive.paths, source, id).await
            && drive.transcripts.find_summary(&drive.paths, source, id).await.is_none();
        let miss_key = format!("all|{receiver}");
        let misses = {
            let mut tracker = drive.agent_status.tracker();
            if gone {
                let misses = tracker.misses.entry(miss_key.clone()).or_default();
                *misses += 1;
                *misses
            } else {
                tracker.misses.remove(&miss_key);
                0
            }
        };
        if misses >= PRUNE_AFTER_MISSES {
            tracing::debug!(session = %receiver, "agents: forgetting the wildcard status subscription of a session that is gone");
            let _held = ROW_WRITES.lock().unwrap_or_else(|e| e.into_inner());
            store::db(&drive.paths).kv_remove(AGENT_STATUS_ALL, receiver);
            drive.agent_status.tracker().misses.remove(&miss_key);
            forgot = true;
        }
    }
    let db = store::db(&drive.paths);
    let rows = WatchStore(&drive.paths).all_rows();
    let has_wildcard = WatchStore(&drive.paths).has_wildcard();
    for subject in db.kv_scope(AGENT_STATUS_LAST).into_keys() {
        if rows.contains_key(&subject) {
            continue;
        }
        if !has_wildcard {
            db.kv_remove(AGENT_STATUS_LAST, &subject);
            continue;
        }
        // Keep debounce markers for live sessions watched only through a
        // wildcard subscription so the same waiting/turn state is not
        // re-delivered after each prune cycle.
        let Some(parsed) = AgentsCaller::parse(&subject) else {
            db.kv_remove(AGENT_STATUS_LAST, &subject);
            continue;
        };
        let (source, id) = (parsed.source(), parsed.id());
        let gone = !drive.providers.has_resident(source, id)
            && !drive.transcripts.is_archived(&drive.paths, source, id).await
            && drive.transcripts.find_summary(&drive.paths, source, id).await.is_none();
        let miss_key = format!("last|{subject}");
        let misses = {
            let mut tracker = drive.agent_status.tracker();
            if gone {
                let misses = tracker.misses.entry(miss_key.clone()).or_default();
                *misses += 1;
                *misses
            } else {
                tracker.misses.remove(&miss_key);
                0
            }
        };
        if misses >= PRUNE_AFTER_MISSES {
            let _held = ROW_WRITES.lock().unwrap_or_else(|e| e.into_inner());
            db.kv_remove(AGENT_STATUS_LAST, &subject);
            drive.agent_status.tracker().misses.remove(&miss_key);
        }
    }
    if forgot {
        drive.agent_status.invalidate();
    }
}
