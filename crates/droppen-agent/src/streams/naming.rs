//! Stream names per key epoch (`docs/relay-and-plans.md` §5).
//!
//! A stream's id is `HMAC(HKDF(MK_e, "rh/v1 stream-id"), source ‖ 0 ‖ id)`
//! with `e` the machine-key epoch it was created or migrated in (its
//! `name_epoch` in `streams.db`; none, a stream from before `streams/2`, is
//! the first epoch's). So a rotation moves the
//! streams to names derived from a key a removed device never had: it cannot
//! compute the ids written after it, even with the hub's help.
//!
//! - **Who reads it.** Only once a device said it reads such names
//!   ([`droppen_proto::stream::STREAMS_FEATURE`] in its channel hello, remembered in
//!   `streams.db`) does the agent name streams this way; until then every
//!   name is the first epoch's, and a rotation's re-encryption is a
//!   same-name rebase.
//! - **Index and status** are always under the newest epoch's name: a reader
//!   tries the newest epoch it holds first, then older ones (a machine that
//!   is off and has not moved yet).
//! - **Sessions** keep their name until migrated; each index entry says
//!   which epoch names its session's stream (`"se"`; absent: the first).
//! - **A rotation** names the index and status anew at once, and migrates the
//!   sessions at one random moment within [`MIGRATE_WITHIN`] (at once when the
//!   rotation re-encrypts: a device was removed), in shuffled order: each is
//!   rebuilt under its new name from the local transcript (manifest and
//!   pages from seq 0), and the old stream is deleted only once the new one's
//!   checkpoint is acknowledged *and* the acknowledged index points at it.
//!   Re-encryption is that migration; the hub sees a batch of streams stop
//!   and a batch start — the random moment, the order and the padding make
//!   that an anonymity set, no more.
//! - **Nothing goes for being missing from a list.** The session list
//!   a round is made from can come back short — a transcript unreadable for
//!   a moment, an archived session, a session index still loading at boot, a
//!   listing that failed — and the hub's copy may be the only one left to
//!   read offline. So a migration ([`migration_fate`]) or a re-encryption
//!   ([`reencrypt_fate`]) deletes a stream only once it is positively
//!   superseded ([`retire`]); a session the list does not name is kept, for
//!   the window round to delete once the list says it is out of the window or
//!   its copy has not been written for the whole window. A stream the hub
//!   holds that this agent does not know goes only when it is an older name
//!   of one it does know ([`strays`]); anything else is left for the hub's
//!   retention sweep. An unreadable `streams.db` deletes nothing.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::time::Duration;

use droppen_proto::record::StreamId;
use serde_json::Value;

use super::store::{Kind, Row};

/// A rotation's session migration starts at a random moment within this
/// (`DROPPEN_AGENT_MIGRATE_WITHIN_SECS`).
pub(crate) const MIGRATE_WITHIN: Duration = Duration::from_secs(6 * 60 * 60);
/// Where `streams.db` remembers that a device reads epoch names.
pub(crate) const STREAMS2_KEY: &str = "streams2";
/// Where `streams.db` keeps when the pending session migration starts (ms).
pub(crate) const MIGRATE_AT_KEY: &str = "migrate_at";

/// The epoch `row`'s name derives from (`first`: the first epoch held).
pub(crate) fn name_epoch(row: &Row, first: u32) -> u32 {
    row.name_epoch.unwrap_or(first)
}

/// Whether the hub holds anything of the stream (an append or checkpoint was acknowledged).
pub(crate) fn acked(row: &Row) -> bool {
    row.next_seq > 0 || row.manifest_upto.is_some()
}

/// Whether `row` is a name from before epoch `current` the hub never held:
/// nothing acknowledged, nothing written ahead. A newer epoch overtaking a
/// migration skips such a name (host identity renewal right after a
/// removal: two epochs in a row) instead of filling it only to move it again.
pub(crate) fn never_written(row: &Row, first: u32, current: u32) -> bool {
    name_epoch(row, first) < current && !acked(row) && row.pending.is_none()
}

/// The session streams by `source/id`: one, or an old name and its successor while one migrates.
pub(crate) fn by_session(rows: &[Row]) -> HashMap<String, Vec<&Row>> {
    let mut out: HashMap<String, Vec<&Row>> = HashMap::new();
    for row in rows.iter().filter(|r| r.kind == Kind::Session) {
        out.entry(format!("{}/{}", row.source, row.id)).or_default().push(row);
    }
    out
}

/// Of one session's streams, the one its changes go to: the newest name.
pub(crate) fn current<'a>(rows: &[&'a Row], first: u32) -> Option<&'a Row> {
    rows.iter().copied().max_by_key(|r| name_epoch(r, first))
}

/// The epoch an index entry gives for a session's stream (`se`): the newest
/// name the hub holds something under — a reader must find it there — else
/// the newest name, else `target` (where it will be created).
pub(crate) fn entry_epoch(rows: &[&Row], first: u32, target: u32) -> u32 {
    rows.iter()
        .filter(|r| acked(r))
        .map(|r| name_epoch(r, first))
        .max()
        .or_else(|| rows.iter().map(|r| name_epoch(r, first)).max())
        .unwrap_or(target)
}

/// An index entry (a session row's JSON object) with `"se": se` added.
pub(crate) fn with_se(json: &str, se: u32) -> String {
    let Ok(Value::Object(mut map)) = serde_json::from_str::<Value>(json) else {
        return json.to_string();
    };
    map.insert("se".into(), Value::from(se));
    serde_json::to_string(&Value::Object(map)).unwrap_or_else(|_| json.to_string())
}

/// The `se` an index entry carries, if any.
pub(crate) fn se_of(json: &str) -> Option<u32> {
    serde_json::from_str::<Value>(json)
        .ok()?
        .get("se")?
        .as_u64()
        .and_then(|v| u32::try_from(v).ok())
}

/// Whether `old`, named before `target`, may be deleted: a stream of the same
/// session (or the index, or the status) named at `target` or later is on the
/// hub, and — for a session — the acknowledged index entry (`entry`) already
/// points readers at it (or the session is not in the index at all).
pub(crate) fn retire(old: &Row, all: &[Row], first: u32, target: u32, entry: Option<&str>) -> bool {
    let successor = all.iter().any(|r| {
        r.stream != old.stream && r.kind == old.kind && r.source == old.source && r.id == old.id && name_epoch(r, first) >= target && acked(r)
    });
    successor && (old.kind != Kind::Session || entry.is_none_or(|e| se_of(e).is_some_and(|se| se >= target)))
}

/// What a round does with a stream marked to move to a newer name (or,
/// before epoch names, to be re-encrypted in place).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Fate {
    /// Nothing left to move (it is named there already): drop the mark.
    Unmark,
    /// Positively superseded ([`retire`]): delete it on the hub.
    Retire,
    /// Rebuild it now from the listed session's transcript: under its new
    /// name, or — before epoch names — in place, past its head.
    Rebuild,
    /// Leave it on the hub as it is, still marked, for a later round.
    Keep,
}

/// What one migration round knows.
pub(crate) struct Round<'a> {
    /// Every stream in `streams.db` (read in full: an unreadable store makes no round at all).
    pub all: &'a [Row],
    /// The first epoch held.
    pub first: u32,
    /// The acknowledged index rows; `None` when they could not be read — no
    /// session is retired on them then, as "not in the index" is not known.
    pub entries: Option<&'a BTreeMap<String, String>>,
    /// The sessions the copy wants this round — made from the local session
    /// list, which may have come back short.
    pub wanted: &'a BTreeMap<String, String>,
    /// The migration's random moment has come.
    pub due: bool,
}

/// What a migration does with `old`, marked to move to a name of epoch `to`
/// (`idle`: no request of its own in flight or written ahead). It goes only
/// once positively superseded ([`retire`]); a session missing from this
/// round's list is kept — the list may be short — and left to the window
/// round, whose rule for an unlisted session is that its copy has not been
/// written for the whole window.
pub(crate) fn migration_fate(round: &Round, old: &Row, to: u32, idle: bool) -> Fate {
    if name_epoch(old, round.first) >= to {
        return Fate::Unmark;
    }
    let key = format!("{}/{}", old.source, old.id);
    let entry = match (old.kind, round.entries) {
        (Kind::Session, None) => None,
        (_, entries) => Some(entries.and_then(|e| e.get(&key)).map(String::as_str)),
    };
    if let (true, Some(entry)) = (idle, entry) {
        if retire(old, round.all, round.first, to, entry) {
            return Fate::Retire;
        }
    }
    if old.kind != Kind::Session || !round.wanted.contains_key(&key) {
        return Fate::Keep;
    }
    let moving = round
        .all
        .iter()
        .any(|r| r.kind == Kind::Session && r.source == old.source && r.id == old.id && name_epoch(r, round.first) >= to);
    if moving || !round.due {
        Fate::Keep
    } else {
        Fate::Rebuild
    }
}

/// Before epoch names, re-encryption rebuilds a stream in place from this
/// machine's truth. A session this round's list (`listed`: `source/id`) does
/// not name has nothing to rebuild it from *now*: it is kept, still marked —
/// never deleted for it — and the window round deletes it once its copy has
/// not been written for the whole window.
pub(crate) fn reencrypt_fate(row: &Row, listed: &HashSet<String>) -> Fate {
    if row.kind == Kind::Session && !listed.contains(&format!("{}/{}", row.source, row.id)) {
        Fate::Keep
    } else {
        Fate::Rebuild
    }
}

/// Of the streams the hub lists for this machine (`held`), those to delete:
/// none this agent knows, and of the rest only one that is positively an
/// older name — under a key it holds (`keys`) — of a stream it knows whose
/// newer name is on the hub and, for a session, that the acknowledged index
/// does not point readers at: a migration's delete that never reached the
/// hub. One it cannot place (a store reset, a session it no longer lists) is
/// kept for the hub's retention sweep. `known` and `entries` are `None` when
/// `streams.db` could not be read: nothing goes then. The hub's list
/// may be capped; only what it names is ever considered.
pub(crate) fn strays(
    held: &[StreamId],
    known: Option<&[Row]>,
    entries: Option<&BTreeMap<String, String>>,
    keys: &[(u32, &[u8; 32])],
    first: u32,
) -> Vec<StreamId> {
    let (Some(known), Some(entries)) = (known, entries) else {
        return Vec::new();
    };
    let mine: HashSet<StreamId> = known.iter().map(|r| r.stream).collect();
    let mut older: HashSet<StreamId> = HashSet::new();
    for row in known.iter().filter(|r| acked(r)) {
        let newer = name_epoch(row, first);
        let entry = if row.kind == Kind::Session {
            entries.get(&format!("{}/{}", row.source, row.id))
        } else {
            None
        };
        for (epoch, mk) in keys.iter().filter(|(e, _)| *e < newer) {
            let readers_elsewhere = entry.is_none_or(|e| se_of(e).is_some_and(|se| se > *epoch));
            if readers_elsewhere {
                if let Ok(stream) = droppen_proto::record::stream_id(mk, &row.source, &row.id) {
                    older.insert(stream);
                }
            }
        }
    }
    held.iter().filter(|s| !mine.contains(s) && older.contains(s)).copied().collect()
}

/// When a rotation's session migration starts: at once, or at a random moment
/// within `within` — never later than one already set.
pub(crate) fn migrate_at(now_ms: u64, immediate: bool, prior: Option<u64>, within: Duration, rng: &mut impl rand::Rng) -> u64 {
    if immediate {
        return now_ms;
    }
    let at = now_ms + rng.gen_range(0..=within.as_millis() as u64);
    prior.map_or(at, |p| p.min(at))
}

#[cfg(test)]
mod tests;
