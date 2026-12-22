//! Anti-loop guardrails and `<cross-session-message>` envelope formatting.
//!
//! Two autonomous sessions allowed to reply to each other without a ceiling
//! will burn tokens until one hits a rate limit. Each `(caller, target)` pair
//! is therefore bounded to [`RATE_LIMIT_MAX`] messages inside [`RATE_WINDOW`],
//! and that rate is the only bound on agent messages. Consecutive
//! cross-session hops are counted for the record — on the envelope, the send's
//! response and the audit log — until either a person sends a message directly
//! to the session ([`AgentsBus::reset_hops`]) or the chain goes quiet for
//! [`HOP_RESET_AFTER`], but no count is refused: a coordinator, its leads and
//! their workers go back and forth for as long as the work takes.

use std::collections::{HashMap, VecDeque};
use std::sync::Mutex;
use std::time::{Duration, Instant};

use droppen_http::config::{
    AgentsSettings, DEFAULT_AGENT_MAX_ACTIVE_SPAWNED, DEFAULT_AGENT_MAX_ANSWERS_PER_MINUTE, DEFAULT_AGENT_MAX_SCHEDULED_STARTS_PER_HOUR,
    DEFAULT_AGENT_MAX_STARTS_PER_HOUR,
};
use droppen_sessions::attention::seen::key_of;
use droppen_sessions::Source;

use super::store::{AgentAccount, LOCAL_LOGIN_MARKER};

/// Maximum messages one caller may send to the same target inside [`RATE_WINDOW`].
const RATE_LIMIT_MAX: usize = 6;
/// Sliding window for per-pair rate limiting.
const RATE_WINDOW: Duration = Duration::from_secs(60);
/// What a status receipt's rate window is keyed by, ahead of its subject.
const STATUS_RATE_PREFIX: &str = "droppen-status:";
/// Idle interval after which consecutive hop counts reset automatically.
const HOP_RESET_AFTER: Duration = Duration::from_secs(10 * 60);
/// Sliding window for per-caller `start_session` rate limiting.
const START_WINDOW: Duration = Duration::from_secs(60 * 60);
/// The start bucket every schedule shares. Not a session ref (those are
/// `source/id`), so no caller's own bucket can be it.
const SCHEDULED_STARTS_KEY: &str = "schedules";

/// Sliding window for per-caller answer rate limiting.
const ANSWER_WINDOW: Duration = Duration::from_secs(60);

/// Runtime quota limits for the local agent bus (`None` = unlimited).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AgentsLimits {
    /// Maximum `start_session` calls per caller per hour (`None` = unlimited).
    pub max_starts_per_hour: Option<usize>,
    /// Maximum simultaneously active sessions spawned by one caller (`None` = unlimited).
    pub max_active_spawned: Option<usize>,
    /// Maximum `answer_permission` / `answer_question` calls per caller per minute (`None` = unlimited).
    pub max_answers_per_minute: Option<usize>,
    /// Maximum sessions all schedules together start per hour (`None` = unlimited).
    pub max_scheduled_starts_per_hour: Option<usize>,
}

impl Default for AgentsLimits {
    fn default() -> Self {
        Self {
            max_starts_per_hour: (DEFAULT_AGENT_MAX_STARTS_PER_HOUR > 0)
                .then_some(DEFAULT_AGENT_MAX_STARTS_PER_HOUR as usize),
            max_active_spawned: (DEFAULT_AGENT_MAX_ACTIVE_SPAWNED > 0)
                .then_some(DEFAULT_AGENT_MAX_ACTIVE_SPAWNED as usize),
            max_answers_per_minute: (DEFAULT_AGENT_MAX_ANSWERS_PER_MINUTE > 0)
                .then_some(DEFAULT_AGENT_MAX_ANSWERS_PER_MINUTE as usize),
            max_scheduled_starts_per_hour: (DEFAULT_AGENT_MAX_SCHEDULED_STARTS_PER_HOUR > 0)
                .then_some(DEFAULT_AGENT_MAX_SCHEDULED_STARTS_PER_HOUR as usize),
        }
    }
}

impl From<&AgentsSettings> for AgentsLimits {
    fn from(settings: &AgentsSettings) -> Self {
        Self {
            max_starts_per_hour: settings.max_starts_per_hour(),
            max_active_spawned: settings.max_active_spawned(),
            max_answers_per_minute: settings.max_answers_per_minute(),
            max_scheduled_starts_per_hour: settings.max_scheduled_starts_per_hour(),
        }
    }
}

#[derive(Default)]
struct BusState {
    limits: AgentsLimits,
    rate_windows: HashMap<(String, String), VecDeque<Instant>>,
    hop_state: HashMap<String, (u32, Instant)>,
    start_windows: HashMap<String, VecDeque<Instant>>,
    in_flight_starts: HashMap<String, usize>,
    answer_windows: HashMap<String, VecDeque<Instant>>,
}

fn prune_window_map<K: Eq + std::hash::Hash>(map: &mut HashMap<K, VecDeque<Instant>>, now: Instant, window: Duration) {
    map.retain(|_, slot| {
        while let Some(&front) = slot.front() {
            if now.saturating_duration_since(front) >= window {
                slot.pop_front();
            } else {
                break;
            }
        }
        !slot.is_empty()
    });
}

impl BusState {
    fn prune(&mut self, now: Instant) {
        self.hop_state
            .retain(|_, (_, at)| now.saturating_duration_since(*at) <= HOP_RESET_AFTER);
        prune_window_map(&mut self.rate_windows, now, RATE_WINDOW);
        prune_window_map(&mut self.start_windows, now, START_WINDOW);
        prune_window_map(&mut self.answer_windows, now, ANSWER_WINDOW);
    }
}

/// In-memory anti-loop and rate-limit state for the local agent bus.
#[derive(Default)]
pub struct AgentsBus {
    state: Mutex<BusState>,
    /// Sends made under an idempotency key.
    pub(crate) keyed: super::routes::KeyedSends,
}

/// A reserved rate-limit slot and hop count awaiting provider delivery.
///
/// Call [`Self::commit`] once the target accepts the message, or
/// [`Self::rollback`] (also invoked automatically on drop) if delivery fails so
/// failed sends neither burn rate quota nor advance the target's hop streak.
pub(super) struct DeliveryReservation<'a> {
    bus: &'a AgentsBus,
    from_key: String,
    to_key: String,
    reserved_at: Instant,
    hop: u32,
    active: bool,
}

impl DeliveryReservation<'_> {
    /// Consecutive hop count to stamp on the `<cross-session-message>` envelope.
    pub(super) fn hop(&self) -> u32 {
        self.hop
    }

    /// Finalize the delivery, monotonically advancing the target's hop streak.
    pub(super) fn commit(self) {
        self.commit_at(Instant::now());
    }

    /// Finalize the delivery using an explicit timestamp.
    pub(super) fn commit_at(mut self, now: Instant) {
        if !self.active {
            return;
        }
        self.active = false;
        let mut state = self.bus.state.lock().unwrap_or_else(|e| e.into_inner());
        state.prune(now);
        let existing = state
            .hop_state
            .get(&self.to_key)
            .filter(|(_, at)| now.saturating_duration_since(*at) <= HOP_RESET_AFTER)
            .map(|(h, _)| *h)
            .unwrap_or(0);
        state.hop_state.insert(self.to_key.clone(), (existing.max(self.hop), now));
    }

    /// Release the reserved rate-limit slot without advancing target hop state.
    pub(super) fn rollback(mut self) {
        self.rollback_inner();
    }

    fn rollback_inner(&mut self) {
        if !self.active {
            return;
        }
        self.active = false;
        let mut state = self.bus.state.lock().unwrap_or_else(|e| e.into_inner());
        let key = (self.from_key.clone(), self.to_key.clone());
        let empty = if let Some(slot) = state.rate_windows.get_mut(&key) {
            if let Some(idx) = slot.iter().rposition(|&t| t == self.reserved_at) {
                slot.remove(idx);
            }
            slot.is_empty()
        } else {
            false
        };
        if empty {
            state.rate_windows.remove(&key);
        }
    }
}

impl Drop for DeliveryReservation<'_> {
    fn drop(&mut self) {
        self.rollback_inner();
    }
}

/// A reserved `start_session` rate-limit and in-flight concurrency slot
/// awaiting provider spawn and lineage persistence.
pub(super) struct StartReservation<'a> {
    bus: &'a AgentsBus,
    caller_key: String,
    reserved_at: Instant,
    spawned: bool,
    active: bool,
}

impl StartReservation<'_> {
    /// Mark that the provider has launched the session so dropping the
    /// reservation before `commit` releases only the in-flight counter while
    /// keeping the hourly start quota consumed.
    pub(super) fn mark_spawned(&mut self) {
        self.spawned = true;
    }

    /// Finalize the start quota reservation once lineage metadata is persisted.
    pub(super) fn commit(mut self) {
        if !self.active {
            return;
        }
        self.active = false;
        self.release_in_flight();
    }

    /// Release the reserved start slot when launch fails.
    pub(super) fn rollback(mut self) {
        self.rollback_inner();
    }

    fn release_in_flight(&self) {
        let mut state = self.bus.state.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(count) = state.in_flight_starts.get_mut(&self.caller_key) {
            *count = count.saturating_sub(1);
            if *count == 0 {
                state.in_flight_starts.remove(&self.caller_key);
            }
        }
    }

    fn rollback_inner(&mut self) {
        if !self.active {
            return;
        }
        self.active = false;
        let mut state = self.bus.state.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(count) = state.in_flight_starts.get_mut(&self.caller_key) {
            *count = count.saturating_sub(1);
            if *count == 0 {
                state.in_flight_starts.remove(&self.caller_key);
            }
        }
        if self.spawned {
            return;
        }
        let empty = if let Some(slot) = state.start_windows.get_mut(&self.caller_key) {
            if let Some(idx) = slot.iter().rposition(|&t| t == self.reserved_at) {
                slot.remove(idx);
            }
            slot.is_empty()
        } else {
            false
        };
        if empty {
            state.start_windows.remove(&self.caller_key);
        }
    }
}

impl Drop for StartReservation<'_> {
    fn drop(&mut self) {
        self.rollback_inner();
    }
}

/// A reserved `answer_permission` / `answer_question` rate-limit slot.
pub(super) struct AnswerReservation<'a> {
    bus: &'a AgentsBus,
    caller_key: String,
    reserved_at: Instant,
    active: bool,
}

impl AnswerReservation<'_> {
    /// Finalize the answer quota reservation once delivery succeeds.
    pub(super) fn commit(mut self) {
        self.active = false;
    }

    /// Release the reserved answer slot when delivery fails.
    pub(super) fn rollback(mut self) {
        self.rollback_inner();
    }

    fn rollback_inner(&mut self) {
        if !self.active {
            return;
        }
        self.active = false;
        let mut state = self.bus.state.lock().unwrap_or_else(|e| e.into_inner());
        let empty = if let Some(slot) = state.answer_windows.get_mut(&self.caller_key) {
            if let Some(idx) = slot.iter().rposition(|&t| t == self.reserved_at) {
                slot.remove(idx);
            }
            slot.is_empty()
        } else {
            false
        };
        if empty {
            state.answer_windows.remove(&self.caller_key);
        }
    }
}

impl Drop for AnswerReservation<'_> {
    fn drop(&mut self) {
        self.rollback_inner();
    }
}

/// A reserved status receipt slot in a pair's rate window
/// ([`AgentsBus::reserve_receipt`]). Dropped or rolled back, the slot is
/// given back; committed, it stays spent. No hop is involved either way.
pub(super) struct ReceiptReservation<'a> {
    bus: &'a AgentsBus,
    key: (String, String),
    reserved_at: Instant,
    active: bool,
}

impl ReceiptReservation<'_> {
    /// Keep the slot: the receipt was handed over.
    pub(super) fn commit(mut self) {
        self.active = false;
    }

    /// Give the slot back: the receipt was not handed over.
    pub(super) fn rollback(mut self) {
        self.rollback_inner();
    }

    fn rollback_inner(&mut self) {
        if !self.active {
            return;
        }
        self.active = false;
        let mut state = self.bus.state.lock().unwrap_or_else(|e| e.into_inner());
        let empty = if let Some(slot) = state.rate_windows.get_mut(&self.key) {
            if let Some(idx) = slot.iter().rposition(|&t| t == self.reserved_at) {
                slot.remove(idx);
            }
            slot.is_empty()
        } else {
            false
        };
        if empty {
            state.rate_windows.remove(&self.key);
        }
    }
}

impl Drop for ReceiptReservation<'_> {
    fn drop(&mut self) {
        self.rollback_inner();
    }
}

/// Why an agent-bus operation was throttled.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ThrottleError {
    /// The caller sent too many messages to this target inside the window.
    RateLimited,
    /// The caller spawned too many sessions inside the hourly window.
    StartRateLimited,
    /// The caller already reached the configured active spawned sessions limit
    /// ([`AgentsLimits::max_active_spawned`]).
    ActiveSpawnLimitExceeded,
    /// The caller answered too many permissions/questions inside the minute window.
    AnswerRateLimited,
    /// Schedules together started too many sessions inside the hourly window
    /// ([`AgentsLimits::max_scheduled_starts_per_hour`]).
    ScheduledStartRateLimited,
}

impl AgentsBus {
    /// Clear the consecutive hop count when a person sends a message directly
    /// to `(source, id)`.
    pub fn reset_hops(&self, source: Source, id: &str) {
        let key = key_of(source, id);
        let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        state.hop_state.remove(&key);
    }

    /// Validate the rate budget for `from_key -> to_key` and reserve a
    /// rate-limit slot without holding any lock across an async delivery. The
    /// hop it stamps is one past the caller's own streak, counted and never
    /// refused.
    pub(super) fn reserve<'a>(
        &'a self,
        from_key: &str,
        to_key: &str,
        now: Instant,
    ) -> Result<DeliveryReservation<'a>, ThrottleError> {
        let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        state.prune(now);

        let caller_hop = state
            .hop_state
            .get(from_key)
            .filter(|(_, at)| now.saturating_duration_since(*at) <= HOP_RESET_AFTER)
            .map(|(h, _)| *h)
            .unwrap_or(0);

        let slot = state
            .rate_windows
            .entry((from_key.to_string(), to_key.to_string()))
            .or_default();
        if slot.len() >= RATE_LIMIT_MAX {
            return Err(ThrottleError::RateLimited);
        }
        slot.push_back(now);

        Ok(DeliveryReservation {
            bus: self,
            from_key: from_key.to_string(),
            to_key: to_key.to_string(),
            reserved_at: now,
            hop: caller_hop.saturating_add(1),
            active: true,
        })
    }

    /// Apply configurable quota settings from `[agents]` / `APP_AGENTS__*`.
    pub fn configure(&self, settings: &AgentsSettings) {
        let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        state.limits = AgentsLimits::from(settings);
    }

    /// Update runtime quota limits directly.
    pub fn set_limits(&self, limits: AgentsLimits) {
        let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        state.limits = limits;
    }

    /// Snapshot the currently configured quota limits.
    pub fn limits(&self) -> AgentsLimits {
        let state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        state.limits
    }

    /// Validate hourly and active-session start quotas for `caller_key` and
    /// reserve a start slot without holding any lock across an async spawn.
    pub(super) fn reserve_start<'a>(
        &'a self,
        caller_key: &str,
        active_created_count: usize,
        now: Instant,
    ) -> Result<StartReservation<'a>, ThrottleError> {
        let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        state.prune(now);

        let limits = state.limits;
        let in_flight = state.in_flight_starts.get(caller_key).copied().unwrap_or(0);
        if let Some(cap) = limits.max_active_spawned {
            if active_created_count.saturating_add(in_flight) >= cap {
                return Err(ThrottleError::ActiveSpawnLimitExceeded);
            }
        }
        let slot = state.start_windows.entry(caller_key.to_string()).or_default();
        if let Some(cap) = limits.max_starts_per_hour {
            if slot.len() >= cap {
                return Err(ThrottleError::StartRateLimited);
            }
        }
        slot.push_back(now);
        *state.in_flight_starts.entry(caller_key.to_string()).or_insert(0) += 1;

        Ok(StartReservation {
            bus: self,
            caller_key: caller_key.to_string(),
            reserved_at: now,
            spawned: false,
            active: true,
        })
    }

    /// Reserve a start in the hourly bucket every schedule shares. A session's
    /// own start limits never apply to a schedule, and a schedule's starts
    /// never spend a session's.
    pub(super) fn reserve_scheduled_start(&self, now: Instant) -> Result<StartReservation<'_>, ThrottleError> {
        let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        state.prune(now);
        let cap = state.limits.max_scheduled_starts_per_hour;
        let slot = state.start_windows.entry(SCHEDULED_STARTS_KEY.to_string()).or_default();
        if cap.is_some_and(|cap| slot.len() >= cap) {
            return Err(ThrottleError::ScheduledStartRateLimited);
        }
        slot.push_back(now);
        *state.in_flight_starts.entry(SCHEDULED_STARTS_KEY.to_string()).or_insert(0) += 1;
        Ok(StartReservation {
            bus: self,
            caller_key: SCHEDULED_STARTS_KEY.to_string(),
            reserved_at: now,
            spawned: false,
            active: true,
        })
    }

    /// Validate the per-minute answer quota for `caller_key` and reserve a slot.
    pub(super) fn reserve_answer<'a>(
        &'a self,
        caller_key: &str,
        now: Instant,
    ) -> Result<AnswerReservation<'a>, ThrottleError> {
        let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        state.prune(now);

        let limits = state.limits;
        let slot = state.answer_windows.entry(caller_key.to_string()).or_default();
        if let Some(cap) = limits.max_answers_per_minute {
            if slot.len() >= cap {
                return Err(ThrottleError::AnswerRateLimited);
            }
        }
        slot.push_back(now);

        Ok(AnswerReservation {
            bus: self,
            caller_key: caller_key.to_string(),
            reserved_at: now,
            active: true,
        })
    }

    /// Reserve a status receipt about `subject_key` for `receiver_key`: the
    /// pair's rate window, and nothing else.
    ///
    /// A receipt is Droppen's, not a hop of any session's. It neither reads nor
    /// moves a streak: a receiver woken by receipts sends at the hop its own
    /// messages earned, and a streak never stays fresh on receipts alone. What
    /// keeps receipts from looping is in [`super::status`]: a turn they alone
    /// drove, in which the session sent nothing, reports no `turn_end`. The
    /// window is the pair's own, apart from the subject's messages to the same
    /// receiver.
    pub(super) fn reserve_receipt<'a>(
        &'a self,
        subject_key: &str,
        receiver_key: &str,
        now: Instant,
    ) -> Result<ReceiptReservation<'a>, ThrottleError> {
        let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        state.prune(now);
        let key = (format!("{STATUS_RATE_PREFIX}{subject_key}"), receiver_key.to_string());
        let slot = state.rate_windows.entry(key.clone()).or_default();
        if slot.len() >= RATE_LIMIT_MAX {
            return Err(ThrottleError::RateLimited);
        }
        slot.push_back(now);
        Ok(ReceiptReservation {
            bus: self,
            key,
            reserved_at: now,
            active: true,
        })
    }

    #[cfg(test)]
    pub(crate) fn hop_for(&self, key: &str) -> Option<u32> {
        let state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        state.hop_state.get(key).map(|(h, _)| *h)
    }

    /// How many of the minute's sends from `from_key` to `to_key` are spent,
    /// those still on their way included.
    #[cfg(test)]
    pub(crate) fn rate_spent(&self, from_key: &str, to_key: &str) -> usize {
        let state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        state
            .rate_windows
            .get(&(from_key.to_string(), to_key.to_string()))
            .map_or(0, VecDeque::len)
    }

    #[cfg(test)]
    pub(crate) fn record_hop_for_test(&self, source: Source, id: &str, hop: u32, at: Instant) {
        let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        state.hop_state.insert(key_of(source, id), (hop, at));
    }
}

pub(super) fn escape_attr(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    for ch in raw.chars() {
        match ch {
            '&' => out.push_str("&amp;"),
            '"' => out.push_str("&quot;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '\r' | '\n' => out.push(' '),
            _ => out.push(ch),
        }
    }
    out
}

/// Neutralize every `<cross-session-message` and `</cross-session-message`
/// inside a peer body — opening tags as well as closing ones — so a message can
/// neither break out of the outer XML envelope nor open a lookalike of its own:
/// one that says `from="droppen"`, say, and would read as Droppen's status
/// receipt. A status receipt's own `<status-receipt>` is neutralized the same
/// way, so no body carries a lookalike of one ([`ENVELOPE_TAGS`]). The name
/// predates the opening half.
///
/// A tag is matched the way a reader sees it, not byte for byte. It may open
/// with any `<`-like character ([`opener`]); whitespace and invisible format
/// characters may stand anywhere up to the end of the name, in any number
/// ([`ignorable`]); and every other character is read through NFKD without its
/// combining marks and then [`fold_char`] ([`read_text_as`]), so fullwidth,
/// mathematical and compatibility letters, accented letters, dotless `ı`, small
/// capitals, Cyrillic, Greek and Armenian lookalikes, and `_` for `-` all read
/// as the ASCII they pass for. A match becomes `&lt;` and the plain name,
/// whatever it was written with, and whatever follows the name: an opener and
/// the name are enough. That also rewrites an identifier that only starts
/// with one of the names (`x < status_receipt_max_depth` becomes
/// `x &lt;status-receipt_max_depth`), the cost of leaving no spelling of an
/// envelope tag through. Everything else — code, and text
/// in any script — is left exactly as it was. What this does not cover, the
/// residual limit: a lookalike outside NFKD and that table (letters of other
/// scripts that happen to look Latin), and anything only a renderer would make
/// of the text (entities, markup). The outer envelope's `from` is the
/// authority on who sent a message, and no session's is `droppen`.
pub(super) fn neutralize_closing_tags(raw: &str) -> String {
    neutralize(raw, &[])
}

/// [`neutralize_closing_tags`] for text a session wrote that goes inside a
/// status receipt's body, where the receipt's own child elements
/// ([`RECEIPT_CHILD_TAGS`]) are neutralized as well. Their ASCII forms never
/// get here — the receipt escapes `<` first. A lookalike closing one is
/// neutralized whatever follows its name, so no field can be closed early. An
/// opening one is neutralized when its name ends ([`boundary_at`]) or
/// attributes follow it ([`attributes_follow`]), and a guillemet opens none,
/// so `«note»` and `＜notes＞` in prose stay as they were written.
pub(super) fn neutralize_receipt_text(raw: &str) -> String {
    neutralize(raw, &RECEIPT_CHILD_TAGS)
}

/// Neutralize the [`ENVELOPE_TAGS`] in `raw`, and the `children` too: opened
/// by an angle-bracket lookalike, or closed by any opener.
fn neutralize(raw: &str, children: &[&'static str]) -> String {
    let chars: Vec<(usize, char)> = raw.char_indices().collect();
    let mut out = String::with_capacity(raw.len());
    let mut cursor = 0;
    let mut i = 0;
    while i < chars.len() {
        if opener(chars[i].1) {
            let quoting = guillemet(chars[i].1);
            let found = tag_among(&chars, i, &ENVELOPE_TAGS, Match::Prefix)
                .or_else(|| tag_among(&chars, i, children, Match::Tag).filter(|(_, closing, _)| *closing || !quoting));
            if let Some((end, closing, tag)) = found {
                out.push_str(&raw[cursor..chars[i].0]);
                out.push_str(if closing { "&lt;/" } else { "&lt;" });
                out.push_str(tag);
                cursor = chars.get(end).map_or(raw.len(), |(at, _)| *at);
                i = end;
                continue;
            }
        }
        i += 1;
    }
    out.push_str(&raw[cursor..]);
    out
}

/// The element names no body may carry: the envelope's, and that of the one
/// element a status receipt's body is.
const ENVELOPE_TAGS: [&str; 2] = ["cross-session-message", "status-receipt"];

/// The child elements of a status receipt's body.
pub(super) const RECEIPT_CHILD_TAGS: [&str; 8] = ["session", "state", "held", "waiting-on", "error", "note", "loop-limit", "last-line"];

/// A guillemet, which opens a quotation in many languages as often as it
/// stands for `<`.
fn guillemet(c: char) -> bool {
    matches!(c, '\u{00AB}' | '\u{2039}')
}

/// A character a reader would take for `<`.
fn opener(c: char) -> bool {
    matches!(
        c,
        '<' | '\u{FF1C}'
            | '\u{FE64}'
            | '\u{2039}'
            | '\u{2329}'
            | '\u{3008}'
            | '\u{27E8}'
            | '\u{276C}'
            | '\u{276E}'
            | '\u{29FC}'
            | '\u{02C2}'
            | '\u{1438}'
            | '\u{00AB}'
            | '\u{22D6}'
    )
}

/// How much of a tag an opener and a name must make to be neutralized.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Match {
    /// The name, whatever follows it: the envelope's tags.
    Prefix,
    /// A closing tag whatever follows its name; an opening one whose name ends
    /// or that attributes follow: a receipt's field tags.
    Tag,
}

/// Whether `chars[at]`, an opener, starts one of `tags`: where the name ends,
/// whether it closes the element, and which name it is.
fn tag_among(chars: &[(usize, char)], at: usize, tags: &[&'static str], how: Match) -> Option<(usize, bool, &'static str)> {
    tags.iter()
        .find_map(|tag| tag_at(chars, at, tag, how).map(|(end, closing)| (end, closing, *tag)))
}

/// Whether `chars[at]`, an opener, starts the tag `tag`, and where the name
/// ends and whether it closes one. The name is matched in visible characters:
/// ignorable ones are skipped however many there are, and the match ends at
/// the first visible character that does not fit, so no scan reaches past the
/// next one that is not part of the name. What has to follow the name is as
/// `how` says ([`Match`]).
fn tag_at(chars: &[(usize, char)], at: usize, tag: &str, how: Match) -> Option<(usize, bool)> {
    let mut name = tag.chars().peekable();
    let mut closing: Option<bool> = None;
    let mut j = at + 1;
    while j < chars.len() {
        let c = chars[j].1;
        j += 1;
        if ignorable(c) {
            continue;
        }
        let reads = read_as(c);
        for (k, read) in reads.iter().copied().enumerate() {
            if closing.is_none() {
                closing = Some(read == '/');
                if read == '/' {
                    continue;
                }
            }
            if name.next() != Some(read) {
                return None;
            }
            if name.peek().is_none() {
                let closing = closing == Some(true);
                // A character that reads as more than the name's last letter
                // goes on past it: the name does not end there.
                if how == Match::Prefix || closing {
                    return Some((j, closing));
                }
                let ends = k + 1 == reads.len() && boundary_at(chars, j);
                return (ends || attributes_follow(chars, j)).then_some((j, closing));
            }
        }
    }
    None
}

/// Whether a tag name ends just before `chars[at]`: unless what follows, past
/// any mark that attaches to its last letter, reads as more of an identifier
/// — a letter or a digit, or a run of `_`, `-`, `.` and `:` (and the dashes
/// that pass for `-`) going on into one — it does. Whitespace ends it, and so
/// does an invisible or blank character: a reader takes the one for a space
/// and does not see the other at all.
fn boundary_at(chars: &[(usize, char)], at: usize) -> bool {
    for &(_, c) in &chars[at..] {
        if c.is_whitespace() {
            return true;
        }
        if attaches(c) {
            continue;
        }
        if ignorable(c) {
            return true;
        }
        let Some(first) = read_as(c).first().copied() else { continue };
        if first.is_ascii_alphanumeric() {
            return false;
        }
        if !matches!(first, '-' | '.' | ':') {
            return true;
        }
        // A connector: the identifier goes on only if a letter or a digit does.
    }
    true
}

/// Whether attributes follow an opening tag's name that goes on from
/// `chars[at]`: the rest of the name, a separator (whitespace, or a blank or
/// invisible character), then an attribute's name and, past any separator,
/// `=` — as `＜error-2 kind=auth＞` has, and no code does.
fn attributes_follow(chars: &[(usize, char)], at: usize) -> bool {
    let identifier = |c: char| {
        attaches(c) || (!ignorable(c) && read_as(c).first().is_some_and(|r| r.is_ascii_alphanumeric() || matches!(r, '-' | '.' | ':')))
    };
    let separator = |c: char| ignorable(c) && !attaches(c);
    let mut i = at;
    while i < chars.len() && identifier(chars[i].1) {
        i += 1;
    }
    let spaced = i;
    while i < chars.len() && separator(chars[i].1) {
        i += 1;
    }
    let named = i;
    while i < chars.len() && identifier(chars[i].1) {
        i += 1;
    }
    if spaced == named || named == i {
        return false;
    }
    while i < chars.len() && separator(chars[i].1) {
        i += 1;
    }
    chars.get(i).is_some_and(|(_, c)| read_as(*c) == ['='])
}

/// A character drawn on the one before it: a combining mark, the combining
/// grapheme joiner, a variation selector.
fn attaches(c: char) -> bool {
    combining_mark(c) || matches!(c, '\u{034F}' | '\u{FE00}'..='\u{FE0F}' | '\u{E0100}'..='\u{E01EF}')
}

/// What `c` reads as, after NFKD, without combining marks, and through
/// [`fold_char`]: usually one character, several for a compatibility
/// ligature, none for a mark of its own.
fn read_as(c: char) -> Vec<char> {
    let mut buf = [0u8; 4];
    read_text_as(c.encode_utf8(&mut buf)).chars().collect()
}

/// NFKD, from the data compiled into `icu_normalizer`.
static NFKD: icu_normalizer::DecomposingNormalizerBorrowed<'static> = icu_normalizer::DecomposingNormalizerBorrowed::new_nfkd();

/// `text` as a reader takes it: NFKD — compatibility forms to their letters,
/// accented letters to letter and mark — with the combining marks dropped,
/// then [`fold_char`] on every character.
pub(super) fn read_text_as(text: &str) -> String {
    NFKD.normalize(text).chars().filter(|c| !combining_mark(*c)).map(fold_char).collect()
}

/// The combining marks drawn over or under a letter.
fn combining_mark(c: char) -> bool {
    matches!(
        c,
        '\u{0300}'..='\u{036F}' | '\u{1AB0}'..='\u{1AFF}' | '\u{1DC0}'..='\u{1DFF}' | '\u{20D0}'..='\u{20FF}' | '\u{FE20}'..='\u{FE2F}'
    )
}

/// Whitespace, and the Unicode format characters a reader does not see:
/// zero-width spaces and joiners, bidirectional marks and embeddings, the soft
/// hyphen, variation selectors and tag characters.
pub(super) fn ignorable(c: char) -> bool {
    c.is_whitespace()
        || matches!(
            c,
            '\u{00AD}'
                | '\u{034F}'
                | '\u{061C}'
                | '\u{115F}'
                | '\u{1160}'
                | '\u{17B4}'
                | '\u{17B5}'
                | '\u{180B}'..='\u{180F}'
                | '\u{200B}'..='\u{200F}'
                | '\u{202A}'..='\u{202E}'
                | '\u{2060}'..='\u{206F}'
                | '\u{3164}'
                | '\u{FE00}'..='\u{FE0F}'
                | '\u{FEFF}'
                | '\u{FFA0}'
                | '\u{E0000}'..='\u{E007F}'
        )
}

/// `c` as the ASCII it passes for, lower-cased: the Cyrillic, Greek and
/// Armenian letters and the small capitals that look Latin, fullwidth forms,
/// and the dashes — and `_` — that pass for `-`.
/// Anything else is only lower-cased.
pub(super) fn fold_char(c: char) -> char {
    let folded = match c {
        'а' | 'А' | 'α' | 'Α' | 'ᴀ' => 'a',
        'В' | 'Β' | 'ь' | 'ʙ' => 'b',
        'с' | 'С' | 'ϲ' | 'Ϲ' | 'ᴄ' => 'c',
        'ԁ' | 'ᴅ' => 'd',
        'е' | 'Е' | 'ε' | 'Ε' | 'ᴇ' => 'e',
        'ɡ' | 'ɢ' => 'g',
        'Н' | 'Η' | 'һ' | 'ʜ' => 'h',
        'і' | 'І' | 'ι' | 'Ι' | 'ӏ' | 'ı' | 'ɩ' | 'ɪ' => 'i',
        'ј' | 'Ј' | 'ϳ' | 'ᴊ' => 'j',
        'к' | 'К' | 'κ' | 'Κ' | 'ᴋ' => 'k',
        'ʟ' => 'l',
        'М' | 'Μ' | 'ᴍ' => 'm',
        'Ν' | 'ո' | 'ɴ' => 'n',
        'о' | 'О' | 'ο' | 'Ο' | 'σ' | 'օ' | 'ᴏ' => 'o',
        'р' | 'Р' | 'ρ' | 'Ρ' | 'ᴘ' => 'p',
        'ʀ' => 'r',
        'ѕ' | 'Ѕ' | 'ꜱ' => 's',
        'т' | 'Т' | 'τ' | 'Τ' | 'ᴛ' => 't',
        'υ' | 'ᴜ' => 'u',
        'ν' | 'ᴠ' => 'v',
        'ᴡ' => 'w',
        'х' | 'Х' | 'χ' | 'Χ' => 'x',
        'у' | 'У' | 'γ' | 'ʏ' => 'y',
        'Ζ' | 'ᴢ' => 'z',
        '‐' | '‑' | '‒' | '–' | '—' | '―' | '−' | '﹣' | '－' | '⁃' | '_' => '-',
        '⁄' | '∕' | '⧸' | '／' => '/',
        '\u{FF01}'..='\u{FF5E}' => char::from_u32(c as u32 - 0xFEE0).unwrap_or(c),
        other => other,
    };
    folded.to_ascii_lowercase()
}

/// Wrap `message` in the `<cross-session-message>` envelope that Droppen's
/// transcript title picker and web renderer already recognise.
pub fn wrap_cross_session_message(from_ref: &str, from_name: &str, hop: u32, message: &str) -> String {
    let from = escape_attr(from_ref);
    let name = escape_attr(from_name);
    let body = neutralize_closing_tags(message.trim());
    format!(
        "<cross-session-message from=\"{from}\" from-name=\"{name}\" hop=\"{hop}\">\n\n{body}\n</cross-session-message>",
    )
}

/// Wrap `start_session`'s `initialPrompt` in a `<cross-session-message>` envelope
/// carrying explicit `created-by`, `report-to`, optional `account` and
/// `permission`, and `permission-source` (`explicit` or `default`) provenance so
/// a spawned session is never mistaken for human-initiated input and clearly
/// records the login it was launched under and how its permission mode was
/// chosen.
pub fn wrap_initial_agent_prompt(
    from_ref: &str,
    from_name: &str,
    report_to: &str,
    account: Option<&AgentAccount>,
    permission: Option<&str>,
    permission_source: &str,
    message: &str,
) -> String {
    let from = escape_attr(from_ref);
    let name = escape_attr(from_name);
    let report = escape_attr(report_to);
    // A stored account always by its own label and id; the CLI's own login by
    // a marker no label is mistaken for.
    let account_attr = account
        .map(|account| match account.id.as_deref() {
            Some(id) => format!(" account=\"{}\" account-id=\"{}\"", escape_attr(&account.name), escape_attr(id)),
            None => format!(" account=\"{LOCAL_LOGIN_MARKER}\""),
        })
        .unwrap_or_default();
    let perm_attr = permission
        .map(str::trim)
        .filter(|p| !p.is_empty())
        .map(|p| format!(" permission=\"{}\"", escape_attr(p)))
        .unwrap_or_default();
    let perm_source_attr = format!(" permission-source=\"{}\"", escape_attr(permission_source));
    let body = neutralize_closing_tags(message.trim());
    format!(
        "<cross-session-message from=\"{from}\" from-name=\"{name}\" created-by=\"{from}\" report-to=\"{report}\"{account_attr}{perm_attr}{perm_source_attr} hop=\"1\">\n\n{body}\n</cross-session-message>",
    )
}

/// What the envelope of a schedule's first message says.
pub struct ScheduleEnvelope<'a> {
    /// The schedule's id; the envelope's `created-by` is `schedule/<id>`.
    pub schedule_id: &'a str,
    /// Its name.
    pub schedule_name: &'a str,
    /// The run's id.
    pub run_id: &'a str,
    /// How the run came about: `timer`, `manual` or `catch_up`.
    pub trigger: &'a str,
    /// The time the run is for.
    pub scheduled_for: &'a str,
    /// How late it is.
    pub late_by: Duration,
    /// The session status receipts go to, when there is one.
    pub report_to: Option<&'a str>,
    /// The login the session runs under, when its CLI has logins.
    pub account: Option<&'a AgentAccount>,
    /// Its permission or sandbox mode.
    pub permission: Option<&'a str>,
    /// Whether the mode was asked for (`explicit`) or is the safe default (`default`).
    pub permission_source: &'a str,
}

/// The first message of a session a schedule started: the prompt in the
/// envelope the server signs as itself (`from="droppen"`, as a status receipt
/// is), `kind="schedule"`, naming the schedule and the run, how the run came
/// about, the time it was for and how late it is. The session can tell a
/// timer from a person and from another session, and a run made up after
/// downtime says so in `trigger` and `late-by`. Like `start_session`'s
/// envelope it carries `created-by`, the `report-to` when there is one, the
/// login and the permission mode with where that came from.
pub fn wrap_schedule_prompt(envelope: &ScheduleEnvelope<'_>, prompt: &str) -> String {
    let report_attr = envelope
        .report_to
        .map(|to| format!(" report-to=\"{}\"", escape_attr(to)))
        .unwrap_or_default();
    let account_attr = envelope
        .account
        .map(|account| match account.id.as_deref() {
            Some(id) => format!(" account=\"{}\" account-id=\"{}\"", escape_attr(&account.name), escape_attr(id)),
            None => format!(" account=\"{LOCAL_LOGIN_MARKER}\""),
        })
        .unwrap_or_default();
    let perm_attr = envelope
        .permission
        .map(str::trim)
        .filter(|p| !p.is_empty())
        .map(|p| format!(" permission=\"{}\"", escape_attr(p)))
        .unwrap_or_default();
    let body = neutralize_closing_tags(prompt.trim());
    format!(
        "<cross-session-message from=\"{}\" from-name=\"Droppen\" kind=\"schedule\" created-by=\"schedule/{}\" schedule=\"{}\" schedule-name=\"{}\" run=\"{}\" trigger=\"{}\" scheduled-for=\"{}\" late-by=\"{}s\"{report_attr}{account_attr}{perm_attr} permission-source=\"{}\">\n\n{body}\n</cross-session-message>",
        super::status::STATUS_SENDER,
        escape_attr(envelope.schedule_id),
        escape_attr(envelope.schedule_id),
        escape_attr(envelope.schedule_name),
        escape_attr(envelope.run_id),
        escape_attr(envelope.trigger),
        escape_attr(envelope.scheduled_for),
        envelope.late_by.as_secs(),
        escape_attr(envelope.permission_source),
    )
}

#[cfg(test)]
mod tests;
