//! What the agent's streams say: the bodies of records and pages, cut from the
//! same things the live API serves — the session list's rows, the feed's
//! normalised transcript items — so a browser reading them renders exactly
//! what it would have been sent live. Pure functions; the sync task feeds
//! them and the writer seals what they return.
//!
//! | stream | body |
//! |---|---|
//! | index | `{"reset"?: true, "upserts": [SessionSummary…], "removed": ["source/id"…], "asOf"}`, or just `{"asOf"}` ([`as_of_body`]) |
//! | status | `{"asOf", "displayName", "mkEpoch", "settings", "accounts", "quota", "cli", "os", "agentVersion", "alarms"?, "changes"?, "controllers"}` ([`StatusBody`]), whole each time |
//! | session | `{"fromIndex", "items", "endIndex", "fp", "prefixFp"}`, replace-from; a trimmed copy's first page adds `"base"`, `"before"` ([`window_body`]) |
//!
//! Every body fits one record ([`BODY_BUDGET`]); a transcript item too big for
//! one on its own is cut down (its longest strings halved until it fits) and
//! marked `"truncated": true, "rhOfflineTruncated": true` — the offline copy is
//! for reading back, and the machine keeps the original.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};
use serde_json::Value;

use super::source::{Fingerprints, Items, SessionRow};
use crate::state::{Alarm, Controllers};
use crate::system::Os;

/// The most a body may be: under a record's and a page's largest body
/// (`droppen_proto::stream::MAX_PAGE_BODY`, a few hundred bytes more), with room for
/// the envelope around the items.
pub(crate) const BODY_BUDGET: usize = 60_000;
/// How many fingerprints behind its end a session cursor keeps: how far back
/// an in-place rewrite (a tool result attaching to its call) can reach and
/// still be sent as a delta rather than a rebuild.
pub(crate) const CURSOR_FPS: usize = 8;
/// The most items an offline copy of a session holds: the newest ones, past
/// this. About the same as 1024 full pages would allow, far more than anything
/// reads at once.
pub(crate) const MAX_ITEMS: usize = 20_000;

/// Which sessions are copied to the hub.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Scope {
    /// Only sessions updated in this many days.
    pub days: u64,
    /// Also sessions this server only found (the user's own `~/.claude`).
    pub external: bool,
}

impl Default for Scope {
    fn default() -> Self {
        Self { days: 30, external: false }
    }
}

impl Scope {
    /// From the environment: `DROPPEN_AGENT_SYNC_DAYS`, `DROPPEN_AGENT_SYNC_EXTERNAL=1`.
    pub(crate) fn from_env() -> Self {
        let mut scope = Self::default();
        if let Some(days) = droppen_base::env::var("DROPPEN_AGENT_SYNC_DAYS").and_then(|d| d.parse().ok()) {
            scope.days = days;
        }
        scope.external = droppen_base::env::var("DROPPEN_AGENT_SYNC_EXTERNAL").as_deref() == Some("1");
        scope
    }

    /// Whether `row` is copied: its own (unless external ones are asked for)
    /// and updated recently enough. A row whose time does not parse is not.
    pub(crate) fn admits<R: SessionRow + ?Sized>(&self, row: &R, now_ms: u64) -> bool {
        if !row.owned() && !self.external {
            return false;
        }
        let Some(updated) = droppen_base::time::parse_iso(row.updated_at()) else {
            return false;
        };
        let updated_ms = updated.duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_millis() as u64);
        now_ms.saturating_sub(updated_ms) <= self.days * 24 * 60 * 60 * 1000
    }
}

// ------------------------------------------------------------------ sessions

/// Where a session stream stands in its transcript.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct SessionCursor {
    /// The first item the copy holds (0 unless a long session was capped).
    #[serde(default)]
    pub start: usize,
    /// How many items, from 0, the copy holds through.
    pub end: usize,
    /// The fingerprints of `[0, i)` for the last few `i` up to `end`.
    pub fps: Vec<(usize, String)>,
    /// The transcript file's signature when the cursor was taken.
    #[serde(default)]
    pub sig: String,
}

impl SessionCursor {
    pub(crate) fn parse(text: &str) -> Option<Self> {
        serde_json::from_str(text).ok()
    }

    pub(crate) fn encode(&self) -> String {
        serde_json::to_string(self).unwrap_or_default()
    }

    /// The cursor of a copy holding `[start, end)` of a transcript with `chain`.
    pub(crate) fn at(start: usize, end: usize, chain: &dyn Fingerprints, sig: &str) -> Self {
        let from = end.saturating_sub(CURSOR_FPS).max(start);
        Self {
            start,
            end,
            fps: (from..=end).filter_map(|i| chain.at(i).map(|fp| (i, fp))).collect(),
            sig: sig.to_string(),
        }
    }

    /// The fingerprint at `end`.
    pub(crate) fn end_fp(&self) -> Option<&str> {
        self.fps.iter().find(|(i, _)| *i == self.end).map(|(_, fp)| fp.as_str())
    }
}

/// What to send for a session, given what the copy holds and the transcript now.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Delta {
    /// Nothing changed.
    None,
    /// Replace from this item to the end.
    From(usize),
    /// What the copy holds is no longer a prefix of the transcript (rewritten,
    /// replaced, adopted): rebuild it.
    Rebuild,
}

impl SessionCursor {
    /// The newest position whose fingerprint the copy and the transcript agree
    /// on decides: from there to the end is the delta.
    pub(crate) fn delta(&self, chain: &dyn Fingerprints) -> Delta {
        let len = chain.len().saturating_sub(1);
        for (at, fp) in self.fps.iter().rev() {
            if chain.at(*at).is_some_and(|ours| ours == *fp) {
                if *at == self.end && len == self.end {
                    return Delta::None;
                }
                return Delta::From(*at);
            }
        }
        Delta::Rebuild
    }
}

/// Cut `item` (an item's JSON) down to `max` bytes: halve its longest strings
/// until it fits, and say so on it.
pub(crate) fn fit_item(item: Value, max: usize) -> Value {
    let len = |v: &Value| serde_json::to_vec(v).map_or(usize::MAX, |b| b.len());
    if len(&item) <= max {
        return item;
    }
    let mut item = item;
    if let Value::Object(map) = &mut item {
        map.insert("truncated".into(), Value::Bool(true));
        map.insert("rhOfflineTruncated".into(), Value::Bool(true));
    }
    for _ in 0..64 {
        if len(&item) <= max {
            return item;
        }
        let Some(longest) = longest_string(&mut item) else { break };
        let keep = longest.len() / 2;
        let cut = (0..=keep).rev().find(|i| longest.is_char_boundary(*i)).unwrap_or(0);
        longest.truncate(cut);
        longest.push_str("\n… [cut short in the offline copy]");
    }
    if len(&item) <= max {
        return item;
    }
    let stand_in = StandIn {
        role: item.get("role").cloned().unwrap_or(Value::String("system".into())),
        kind: item.get("kind").cloned().unwrap_or(Value::String("text".into())),
        text: "[too large for the offline copy]",
        detail: (),
        tool_name: (),
        meta: (),
        is_error: false,
        question: (),
        timestamp: item.get("timestamp").cloned().unwrap_or(Value::Null),
        truncated: true,
        rh_offline_truncated: true,
    };
    serde_json::to_value(stand_in).unwrap_or(Value::Null)
}

/// What an offline copy holds in place of an item no halving brings under its
/// limit: an item of the same role, kind and time that says so. The unit
/// fields are written as `null`.
#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct StandIn {
    role: Value,
    kind: Value,
    text: &'static str,
    detail: (),
    tool_name: (),
    meta: (),
    is_error: bool,
    question: (),
    timestamp: Value,
    truncated: bool,
    rh_offline_truncated: bool,
}

fn longest_string(v: &mut Value) -> Option<&mut String> {
    fn walk<'a>(v: &'a mut Value, best: &mut Option<&'a mut String>) {
        match v {
            Value::String(s) => {
                if best.as_ref().is_none_or(|b| s.len() > b.len()) {
                    *best = Some(s);
                }
            }
            Value::Array(a) => a.iter_mut().for_each(|x| walk(x, best)),
            Value::Object(o) => o.values_mut().for_each(|x| walk(x, best)),
            _ => {}
        }
    }
    let mut best = None;
    walk(v, &mut best);
    best.filter(|s| s.len() > 64)
}

/// One session body: items `[from, to)` (already serialised, in order).
fn session_body(from: usize, items: &[String], chain: &dyn Fingerprints) -> Vec<u8> {
    let to = from + items.len();
    let fp = chain.at(to).unwrap_or_default();
    let prefix = chain.resume(to).unwrap_or_default();
    let mut out = format!("{{\"fromIndex\":{from},\"items\":[");
    for (i, item) in items.iter().enumerate() {
        if i > 0 {
            out.push(',');
        }
        out.push_str(item);
    }
    out.push_str(&format!("],\"endIndex\":{to},\"fp\":\"{fp}\",\"prefixFp\":\"{prefix}\"}}"));
    out.into_bytes()
}

/// Items `[from, to)` of `items` as bodies, each under [`BODY_BUDGET`], with
/// the position each one ends at.
pub(crate) fn session_bodies(items: &dyn Items, from: usize, to: usize, chain: &dyn Fingerprints) -> Vec<(usize, Vec<u8>)> {
    const ENVELOPE: usize = 200;
    let item_max = BODY_BUDGET - ENVELOPE;
    let mut out = Vec::new();
    let mut batch: Vec<String> = Vec::new();
    let mut batch_from = from;
    let mut size = ENVELOPE;
    for i in (0..items.len()).take(to).skip(from) {
        let value = items.json(i);
        let text = serde_json::to_string(&fit_item(value, item_max)).unwrap_or_else(|_| "null".into());
        if !batch.is_empty() && size + text.len() + 1 > BODY_BUDGET {
            let end = batch_from + batch.len();
            out.push((end, session_body(batch_from, &batch, chain)));
            batch.clear();
            batch_from = i;
            size = ENVELOPE;
        }
        size += text.len() + 1;
        batch.push(text);
    }
    if !batch.is_empty() || out.is_empty() {
        let end = batch_from + batch.len();
        out.push((end, session_body(batch_from, &batch, chain)));
    }
    out
}

/// Where a long session's copy starts: the newest [`MAX_ITEMS`].
pub(crate) fn session_start(len: usize) -> usize {
    len.saturating_sub(MAX_ITEMS)
}

/// Each item's time (ms since the epoch), `None` where it has none that parses.
pub(crate) fn item_times(items: &dyn Items) -> Vec<Option<u64>> {
    (0..items.len())
        .map(|i| {
            items
                .timestamp(i)
                .and_then(droppen_base::time::parse_iso)
                .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
                .map(|d| d.as_millis() as u64)
        })
        .collect()
}

/// The window-start page of a session copy the retention window trimmed
/// (relay-and-plans §3.4): the copy holds items from `base` on, and the
/// newest entry it leaves out is from `before` (ms; RFC 3339 in the body).
///
/// It is a session body like any other — an empty replace-from at `base`,
/// `{"fromIndex": base, "items": [], "endIndex": base, "fp", "prefixFp"}` —
/// with `"base": base, "before": "<RFC 3339>"` added (`before` is `null`
/// when no entry left out is dated). Placed first in the manifest, before the
/// first page kept: a reader from before it (`fmt 1` as it was) takes it for
/// a copy that starts at `base` and the next page replaces from there, so it
/// reads the trimmed copy as one that simply starts later; a reader that knows
/// it also tells its user that the `base` earlier entries are only on the
/// machine. Records never carry it.
pub(crate) fn window_body(base: usize, before: Option<u64>, chain: &dyn Fingerprints) -> Vec<u8> {
    let mut body: Value = serde_json::from_slice(&session_body(base, &[], chain)).unwrap_or_else(|_| Value::Object(serde_json::Map::new()));
    body["base"] = Value::from(base);
    body["before"] = before.map_or(Value::Null, |ms| {
        Value::String(droppen_base::time::iso8601(std::time::UNIX_EPOCH + std::time::Duration::from_millis(ms)))
    });
    serde_json::to_vec(&body).unwrap_or_default()
}

// ------------------------------------------------------------------ index

/// The rows to send: in-scope rows as `key → JSON`.
pub(crate) fn index_rows<R: SessionRow>(rows: &[R], scope: &Scope, now_ms: u64) -> BTreeMap<String, String> {
    rows.iter()
        .filter(|r| scope.admits(r, now_ms))
        .filter_map(|r| r.json().map(|json| (r.row_key(), json)))
        .collect()
}

/// What changed between the rows the hub holds and the rows now.
pub(crate) fn index_diff(held: &BTreeMap<String, String>, now: &BTreeMap<String, String>) -> (Vec<(String, String)>, Vec<String>) {
    let upserts = now
        .iter()
        .filter(|(k, v)| held.get(*k) != Some(*v))
        .map(|(k, v)| (k.clone(), v.clone()))
        .collect();
    let removed = held.keys().filter(|k| !now.contains_key(*k)).cloned().collect();
    (upserts, removed)
}

/// One index body, with the rows it upserts and the keys it removes.
pub(crate) type IndexBody = (Vec<u8>, Vec<(String, String)>, Vec<String>);

/// Index bodies for `upserts` and `removed`, each under [`BODY_BUDGET`]; the
/// first says `reset` when `reset` is set (a page set, or a rebuild). Each
/// comes with the rows it carries, for the cursor.
pub(crate) fn index_bodies(upserts: &[(String, String)], removed: &[String], reset: bool, as_of: u64) -> Vec<IndexBody> {
    let mut out = Vec::new();
    let mut ups: Vec<(String, String)> = Vec::new();
    let mut gone: Vec<String> = Vec::new();
    let mut size = 100;
    let flush = |ups: &mut Vec<(String, String)>, gone: &mut Vec<String>, first: bool, out: &mut Vec<_>| {
        let mut body = String::from("{");
        if first && reset {
            body.push_str("\"reset\":true,");
        }
        body.push_str("\"upserts\":[");
        body.push_str(&ups.iter().map(|(_, v)| v.as_str()).collect::<Vec<_>>().join(","));
        body.push_str("],\"removed\":");
        body.push_str(&serde_json::to_string(&gone).unwrap_or_else(|_| "[]".into()));
        body.push_str(&format!(",\"asOf\":{as_of}}}"));
        out.push((body.into_bytes(), std::mem::take(ups), std::mem::take(gone)));
    };
    for key in removed {
        if size + key.len() + 3 > BODY_BUDGET {
            let first = out.is_empty();
            flush(&mut ups, &mut gone, first, &mut out);
            size = 100;
        }
        size += key.len() + 3;
        gone.push(key.clone());
    }
    for (key, json) in upserts {
        // A row on its own past the budget cannot be sent; rows are a few KiB.
        if json.len() + 100 > BODY_BUDGET {
            continue;
        }
        if size + json.len() + 1 > BODY_BUDGET {
            let first = out.is_empty();
            flush(&mut ups, &mut gone, first, &mut out);
            size = 100;
        }
        size += json.len() + 1;
        ups.push((key.clone(), json.clone()));
    }
    if !ups.is_empty() || !gone.is_empty() || out.is_empty() {
        let first = out.is_empty();
        flush(&mut ups, &mut gone, first, &mut out);
    }
    out
}

/// An index record that changes nothing: `{"asOf": <ms>}`, the daily content
/// write that keeps a quiet machine's index on the hub (relay-and-plans §3.4).
/// Every reader folds it as a no-op but for the time it moves.
pub(crate) fn as_of_body(as_of: u64) -> Vec<u8> {
    format!("{{\"asOf\":{as_of}}}").into_bytes()
}

// ------------------------------------------------------------------ status

/// The machine status body: what the UI shows about the machine, never a
/// credential. [`StatusBody::new`] makes it, the `with_*` steps add what the
/// machine knows besides, and [`StatusBody::encode`] writes it.
#[derive(Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct StatusBody<'a> {
    #[serde(flatten)]
    head: StatusHead<'a>,
    #[serde(skip_serializing_if = "Option::is_none")]
    os: Option<&'a Os>,
    #[serde(skip_serializing_if = "Option::is_none")]
    agent_version: Option<&'a str>,
    #[serde(skip_serializing_if = "<[Alarm]>::is_empty")]
    alarms: &'a [Alarm],
    #[serde(skip_serializing_if = "<[Alarm]>::is_empty")]
    changes: &'a [Alarm],
    #[serde(skip_serializing_if = "Option::is_none")]
    controllers: Option<Option<&'a Controllers>>,
}

/// What [`BODY_BUDGET`] is measured on: the body but for what the `with_*`
/// steps add.
#[derive(Clone, Serialize)]
#[serde(rename_all = "camelCase")]
struct StatusHead<'a> {
    as_of: u64,
    display_name: Option<String>,
    mk_epoch: Option<u32>,
    settings: Option<Value>,
    accounts: Option<AccountsDigest<'a>>,
    quota: Option<Value>,
    cli: Option<CliVersions>,
}

/// The status's `cli`: the first line each CLI prints for `--version`, `null`
/// for one that is not there or prints nothing usable.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub(crate) struct CliVersions {
    /// `claude --version`.
    pub claude: Option<String>,
    /// `codex --version`.
    pub codex: Option<String>,
}

/// What the status keeps of `/api/accounts`: what names each account, the
/// defaults, and the local logins. Every field is the answer's own value, or
/// `null` where the answer has none.
#[derive(Clone, Serialize)]
#[serde(rename_all = "camelCase")]
struct AccountsDigest<'a> {
    accounts: Vec<AccountDigest<'a>>,
    default_account_id: &'a Value,
    default_codex_account_id: &'a Value,
    #[serde(skip_serializing_if = "Value::is_null")]
    default_agy_account_id: &'a Value,
    local: Option<LocalLogins<'a>>,
}

impl<'a> AccountsDigest<'a> {
    fn of(answer: &'a Value) -> Self {
        let local = &answer["local"];
        Self {
            accounts: answer["accounts"].as_array().into_iter().flatten().map(AccountDigest::of).collect(),
            default_account_id: &answer["defaultAccountId"],
            default_codex_account_id: &answer["defaultCodexAccountId"],
            default_agy_account_id: &answer["defaultAgyAccountId"],
            local: local.is_object().then(|| LocalLogins {
                claude: LocalLogin::of(&local["claude"]),
                codex: LocalLogin::of(&local["codex"]),
                agy: LocalLogin::of(&local["agy"]),
            }),
        }
    }
}

/// One account as the status names it: no secret, env key or rest.
#[derive(Clone, Serialize)]
#[serde(rename_all = "camelCase")]
struct AccountDigest<'a> {
    id: &'a Value,
    label: &'a Value,
    kind: &'a Value,
    provider: &'a Value,
    email: &'a Value,
    usage_enabled: &'a Value,
    /// Whether it may stand in for a signed-out local login: an offline page
    /// that cannot tell says so wrongly.
    rotation: &'a Value,
}

impl<'a> AccountDigest<'a> {
    fn of(account: &'a Value) -> Self {
        Self {
            id: &account["id"],
            label: &account["label"],
            kind: &account["kind"],
            provider: &account["provider"],
            email: &account["email"],
            usage_enabled: &account["usageEnabled"],
            rotation: &account["rotation"],
        }
    }
}

/// Each local login's state and whether somebody chose it as the default —
/// what an offline Settings needs to show which default is set — but not its
/// rests: their reasons are a CLI's own words, and the body has a budget.
#[derive(Clone, Serialize)]
struct LocalLogins<'a> {
    claude: Option<LocalLogin<'a>>,
    codex: Option<LocalLogin<'a>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    agy: Option<LocalLogin<'a>>,
}

/// One local login in [`LocalLogins`].
#[derive(Clone, Serialize)]
#[serde(rename_all = "camelCase")]
struct LocalLogin<'a> {
    state: &'a Value,
    is_default: &'a Value,
}

impl<'a> LocalLogin<'a> {
    fn of(login: &'a Value) -> Option<Self> {
        login.is_object().then(|| Self {
            state: &login["state"],
            is_default: &login["isDefault"],
        })
    }
}

impl<'a> StatusBody<'a> {
    /// The status body as far as the server's own answers go. `accounts` is
    /// `/api/accounts`, of which only what names an account is kept. When the
    /// head is over [`BODY_BUDGET`] the quota goes, then the accounts.
    pub(crate) fn new(
        as_of: u64,
        display_name: Option<String>,
        mk_epoch: Option<u32>,
        settings: Option<Value>,
        accounts: Option<&'a Value>,
        quota: Option<Value>,
        cli: Option<CliVersions>,
    ) -> Self {
        let mut head = StatusHead {
            as_of,
            display_name,
            mk_epoch,
            settings,
            accounts: accounts.map(AccountsDigest::of),
            quota,
            cli,
        };
        let len = |head: &StatusHead| serde_json::to_vec(head).map_or(0, |b| b.len());
        if len(&head) > BODY_BUDGET {
            head.quota = None;
        }
        if len(&head) > BODY_BUDGET {
            head.accounts = None;
        }
        StatusBody {
            head,
            os: None,
            agent_version: None,
            alarms: &[],
            changes: &[],
            controllers: None,
        }
    }

    /// With what this computer runs: `os` (`{name, version, arch}`,
    /// [`crate::system::os`]) and `agentVersion` (this server's
    /// version). Older readers ignore both; the web app falls back to
    /// `settings.platform` and `settings.serverVersion` without them.
    pub(crate) fn with_system(self, os: &'a Os, agent_version: &'a str) -> Self {
        Self {
            os: Some(os),
            agent_version: Some(agent_version),
            ..self
        }
    }

    /// With the machine's chain alarms (`alarms`: `[{atMs, what}]`, oldest
    /// first; left out when there are none). Every device of the account reads
    /// the status stream, so this is how a fork this machine saw reaches all of
    /// them — the hub can withhold the record, but not forge or alter it, and
    /// the machine-signed head says when it is behind.
    pub(crate) fn with_alarms(self, alarms: &'a [Alarm]) -> Self {
        Self { alarms, ..self }
    }

    /// With the account changes this machine saw (`changes`: `[{atMs, what}]`,
    /// oldest first, at most [`crate::state::MAX_CHANGES`]; left out when
    /// there are none): machines and devices added or removed, recovery joins —
    /// every device of the account reads them, whoever made the change.
    pub(crate) fn with_changes(self, changes: &'a [Alarm]) -> Self {
        Self { changes, ..self }
    }

    /// With which devices ever opened a channel to this machine (`controllers`:
    /// `{from, fromMs, seq, devices: [{id, firstMs}]}`, [`Controllers`]),
    /// always — an empty list included, `null` before the agent has a chain; a
    /// body without the field is from an agent that does not keep the record.
    /// When a device that could control this machine no longer can, the page
    /// says whether it ever connected. A new device, or the chain moving on, is
    /// a new record.
    pub(crate) fn with_controllers(self, controllers: Option<&'a Controllers>) -> Self {
        Self {
            controllers: Some(controllers),
            ..self
        }
    }

    /// The body as it is written.
    pub(crate) fn encode(&self) -> Vec<u8> {
        serde_json::to_vec(self).unwrap_or_default()
    }
}

/// The part of a status body that changing means a new record (not `asOf`).
pub(crate) fn status_fingerprint(body: &[u8]) -> String {
    use sha2::{Digest, Sha256};
    let mut v: Value = serde_json::from_slice(body).unwrap_or(Value::Null);
    if let Value::Object(map) = &mut v {
        map.remove("asOf");
    }
    let digest = Sha256::digest(serde_json::to_vec(&v).unwrap_or_default());
    digest[..16].iter().map(|b| format!("{b:02x}")).collect()
}

#[cfg(test)]
mod tests;

/// Today's status bodies, byte for byte, with their fingerprints: the status
/// stream writes a new record whenever the fingerprint moves, so a change to
/// how the body is built must leave both alone.
#[cfg(test)]
mod status_pins {
    use super::*;
    use crate::state::{Alarm, Controller, Controllers};
    use serde_json::json;
    use sha2::{Digest, Sha256};

    const AGENT: &str = "0.2.134";
    const OS_RELEASE: &str = "NAME=\"Ubuntu\"\nVERSION_ID=\"24.04\"\nID=ubuntu\n";

    fn cli() -> Option<CliVersions> {
        Some(CliVersions {
            claude: Some("2.1.3 (Claude Code)".into()),
            codex: None,
        })
    }

    fn sha(bytes: &[u8]) -> String {
        Sha256::digest(bytes).iter().map(|b| format!("{b:02x}")).collect()
    }

    fn text(bytes: &[u8]) -> &str {
        std::str::from_utf8(bytes).unwrap()
    }

    /// Nothing known: no name, no epoch, no CLI versions, no chain yet.
    fn minimal() -> Vec<u8> {
        let os = crate::system::detect("macos", "aarch64", |_| None);
        StatusBody::new(1, None, None, None, None, None, None)
            .with_system(&os, AGENT)
            .with_alarms(&[])
            .with_changes(&[])
            .with_controllers(None)
            .encode()
    }

    /// The `/api/accounts` answer the full fixture digests: credentials,
    /// rests and a malformed entry the digest must not carry or choke on.
    fn accounts() -> Value {
        json!({
            "accounts": [
                {"id": "a1", "label": "work", "kind": "oauth", "provider": "anthropic", "email": "w@example.com",
                 "usageEnabled": true, "rotation": true, "token": "SECRET-TOKEN", "secretSha256": "SECRET-HASH",
                 "envKeys": ["ANTHROPIC_API_KEY"], "rest": [{"scope": "all", "reason": "weekly limit"}],
                 "createdAt": "2026-10-01T00:00:00.000Z"},
                {"id": "a2", "kind": "env", "provider": "openai"},
                "not an account"
            ],
            "defaultAccountId": "a1",
            "local": {
                "claude": {"state": "signed_in", "isDefault": false, "email": "me@example.com",
                           "rest": [{"scope": "all", "reason": "OAuth session expired"}]},
                "codex": null
            }
        })
    }

    fn alarms() -> [Alarm; 1] {
        [Alarm {
            at_ms: 4,
            what: "the hub served a device chain that conflicts with this device's".into(),
        }]
    }

    fn changes() -> [Alarm; 2] {
        [
            Alarm {
                at_ms: 7,
                what: "device m-2 (runs AI) was added by d-1".into(),
            },
            Alarm {
                at_ms: 9,
                what: "device d-3 was removed by d-1".into(),
            },
        ]
    }

    fn controllers() -> Controllers {
        Controllers {
            from: 2,
            from_ms: 1_000,
            seq: 9,
            devices: vec![Controller {
                id: "d-1".into(),
                first_ms: 2_000,
            }],
        }
    }

    /// Every field set, as a linked machine with a chain writes it.
    fn full(settings: Value, quota: Value) -> Vec<u8> {
        let os = crate::system::detect("linux", "x86_64", |_| Some(OS_RELEASE.into()));
        let accounts = accounts();
        StatusBody::new(1_761_700_000_000, Some("studio".into()), Some(3), Some(settings), Some(&accounts), Some(quota), cli())
            .with_system(&os, AGENT)
            .with_alarms(&alarms())
            .with_changes(&changes())
            .with_controllers(Some(&controllers()))
            .encode()
    }

    fn settings() -> Value {
        json!({"hostname": "studio", "platform": "linux", "serverVersion": "0.2.134",
               "plugins": [{"id": "tasks", "switchedOn": true}], "load": 0.1, "note": "é \"quoted\"\n"})
    }

    fn quota() -> Value {
        json!({"claude": {"windows": [{"label": "5h", "usedPercent": 12.5, "resetsAt": "2026-10-29T10:00:00.000Z"}], "plan": "max"},
               "codex": null})
    }

    /// A body whose head (what the budget is measured on) is `under` bytes
    /// short of [`BODY_BUDGET`], with `alarms` added after.
    fn near_budget(under: usize, alarms: &[Alarm]) -> (usize, Vec<u8>) {
        let os = crate::system::detect("linux", "x86_64", |_| Some(OS_RELEASE.into()));
        let accounts = accounts();
        let head = |note: usize| {
            let mut settings = settings();
            settings["note"] = json!("s".repeat(note));
            StatusBody::new(9, Some("studio".into()), Some(3), Some(settings), Some(&accounts), Some(quota()), cli())
        };
        let note = BODY_BUDGET - under - head(0).encode().len();
        let len = head(note).encode().len();
        let controllers = controllers();
        (len, head(note).with_system(&os, AGENT).with_alarms(alarms).with_controllers(Some(&controllers)).encode())
    }

    #[test]
    fn a_body_with_nothing_known() {
        let body = minimal();
        assert_eq!(
            text(&body),
            r#"{"asOf":1,"displayName":null,"mkEpoch":null,"settings":null,"accounts":null,"quota":null,"cli":null,"os":{"name":"macos","version":null,"arch":"aarch64"},"agentVersion":"0.2.134","controllers":null}"#
        );
        assert_eq!(status_fingerprint(&body), "9cdc04650e2700c0d1df7a0c0ea2f9be");
    }

    #[test]
    fn a_body_with_every_field_and_no_credential() {
        let body = full(settings(), quota());
        assert_eq!(
            text(&body),
            concat!(
                r#"{"asOf":1761700000000,"displayName":"studio","mkEpoch":3,"#,
                r#""settings":{"hostname":"studio","platform":"linux","serverVersion":"0.2.134","plugins":[{"id":"tasks","switchedOn":true}],"load":0.1,"note":"é \"quoted\"\n"},"#,
                r#""accounts":{"accounts":[{"id":"a1","label":"work","kind":"oauth","provider":"anthropic","email":"w@example.com","usageEnabled":true,"rotation":true},"#,
                r#"{"id":"a2","label":null,"kind":"env","provider":"openai","email":null,"usageEnabled":null,"rotation":null},"#,
                r#"{"id":null,"label":null,"kind":null,"provider":null,"email":null,"usageEnabled":null,"rotation":null}],"#,
                r#""defaultAccountId":"a1","defaultCodexAccountId":null,"local":{"claude":{"state":"signed_in","isDefault":false},"codex":null}},"#,
                r#""quota":{"claude":{"windows":[{"label":"5h","usedPercent":12.5,"resetsAt":"2026-10-29T10:00:00.000Z"}],"plan":"max"},"codex":null},"#,
                r#""cli":{"claude":"2.1.3 (Claude Code)","codex":null},"#,
                r#""os":{"name":"linux","version":"24.04","distro":"ubuntu","arch":"x86_64"},"agentVersion":"0.2.134","#,
                r#""alarms":[{"atMs":4,"what":"the hub served a device chain that conflicts with this device's"}],"#,
                r#""changes":[{"atMs":7,"what":"device m-2 (runs AI) was added by d-1"},{"atMs":9,"what":"device d-3 was removed by d-1"}],"#,
                r#""controllers":{"from":2,"fromMs":1000,"seq":9,"devices":[{"id":"d-1","firstMs":2000}]}}"#,
            )
        );
        assert_eq!(status_fingerprint(&body), "8a6cbd4466e55af3e5a60c556785087c");
        for secret in ["SECRET", "ANTHROPIC_API_KEY", "envKeys", "weekly limit", "OAuth session expired", "me@example.com", "createdAt"] {
            assert!(!text(&body).contains(secret), "{secret}");
        }
    }

    #[test]
    fn a_quota_over_the_budget_is_left_out() {
        let body = full(settings(), json!({"claude": {"note": "q".repeat(BODY_BUDGET)}}));
        assert_eq!(
            text(&body),
            concat!(
                r#"{"asOf":1761700000000,"displayName":"studio","mkEpoch":3,"#,
                r#""settings":{"hostname":"studio","platform":"linux","serverVersion":"0.2.134","plugins":[{"id":"tasks","switchedOn":true}],"load":0.1,"note":"é \"quoted\"\n"},"#,
                r#""accounts":{"accounts":[{"id":"a1","label":"work","kind":"oauth","provider":"anthropic","email":"w@example.com","usageEnabled":true,"rotation":true},"#,
                r#"{"id":"a2","label":null,"kind":"env","provider":"openai","email":null,"usageEnabled":null,"rotation":null},"#,
                r#"{"id":null,"label":null,"kind":null,"provider":null,"email":null,"usageEnabled":null,"rotation":null}],"#,
                r#""defaultAccountId":"a1","defaultCodexAccountId":null,"local":{"claude":{"state":"signed_in","isDefault":false},"codex":null}},"#,
                r#""quota":null,"#,
                r#""cli":{"claude":"2.1.3 (Claude Code)","codex":null},"#,
                r#""os":{"name":"linux","version":"24.04","distro":"ubuntu","arch":"x86_64"},"agentVersion":"0.2.134","#,
                r#""alarms":[{"atMs":4,"what":"the hub served a device chain that conflicts with this device's"}],"#,
                r#""changes":[{"atMs":7,"what":"device m-2 (runs AI) was added by d-1"},{"atMs":9,"what":"device d-3 was removed by d-1"}],"#,
                r#""controllers":{"from":2,"fromMs":1000,"seq":9,"devices":[{"id":"d-1","firstMs":2000}]}}"#,
            )
        );
        assert_eq!(status_fingerprint(&body), "b907b9b11e3a05b0724d34374544b764");
    }

    /// Over the budget without the quota too: the accounts go as well.
    #[test]
    fn accounts_over_the_budget_go_after_the_quota() {
        let mut accounts = accounts();
        accounts["accounts"][1]["label"] = json!("l".repeat(2_000));
        let mut settings = settings();
        settings["note"] = json!("s".repeat(BODY_BUDGET - 1_000));
        let os = crate::system::detect("linux", "x86_64", |_| Some(OS_RELEASE.into()));
        let controllers = controllers();
        let body = StatusBody::new(9, Some("studio".into()), Some(3), Some(settings), Some(&accounts), Some(quota()), cli())
            .with_system(&os, AGENT)
            .with_controllers(Some(&controllers))
            .encode();
        let v: Value = serde_json::from_slice(&body).unwrap();
        assert_eq!((v["quota"].is_null(), v["accounts"].is_null()), (true, true));
        assert_eq!(
            (body.len(), sha(&body).as_str(), status_fingerprint(&body).as_str()),
            (59_456, "4388154ae7ac05a6ee1fbf23103d9b94343cdfa6c5fbb3e08233d9059bbedc25", "88d900500dde7d30cb2d330a1e48ed26")
        );
    }

    /// The budget is measured on the head alone: what the system, the alarms,
    /// the changes and the controllers add after it may take the body past
    /// [`BODY_BUDGET`] without costing the quota or the accounts.
    #[test]
    fn the_budget_is_measured_before_the_system_and_the_alarms() {
        let alarms: Vec<Alarm> = (0..5).map(|i| Alarm { at_ms: i, what: "a".repeat(200) }).collect();
        let (head, body) = near_budget(40, &alarms);
        assert!(head <= BODY_BUDGET && body.len() > BODY_BUDGET, "{head} {}", body.len());
        let v: Value = serde_json::from_slice(&body).unwrap();
        assert_eq!((v["quota"]["claude"]["plan"].as_str(), v["accounts"]["defaultAccountId"].as_str()), (Some("max"), Some("a1")));
        assert_eq!(
            (body.len(), sha(&body).as_str(), status_fingerprint(&body).as_str()),
            (61_262, "569b1357a399cd6f2812bbabef0776241e3d457952b2b0685eab60060a45d9d9", "baf957ef260af6950017edc65111d451")
        );
    }

    /// An item no halving brings under the limit is replaced by a stand-in
    /// that keeps its role, kind and time.
    #[test]
    fn an_item_too_big_to_cut_becomes_a_stand_in() {
        let numbers: Vec<u32> = (0..400).collect();
        let item = json!({"role": "assistant", "kind": "tool_result", "text": "short", "detail": numbers, "timestamp": "2026-10-29T05:00:00.000Z"});
        assert_eq!(
            serde_json::to_string(&fit_item(item, 200)).unwrap(),
            r#"{"role":"assistant","kind":"tool_result","text":"[too large for the offline copy]","detail":null,"toolName":null,"meta":null,"isError":false,"question":null,"timestamp":"2026-10-29T05:00:00.000Z","truncated":true,"rhOfflineTruncated":true}"#
        );
        assert_eq!(
            serde_json::to_string(&fit_item(json!(numbers), 200)).unwrap(),
            r#"{"role":"system","kind":"text","text":"[too large for the offline copy]","detail":null,"toolName":null,"meta":null,"isError":false,"question":null,"timestamp":null,"truncated":true,"rhOfflineTruncated":true}"#
        );
    }
}
