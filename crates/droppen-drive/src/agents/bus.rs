//! Anti-loop guardrails: rate limits and consecutive hop counting.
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
    AgentApprovals, AgentSchedules, AgentsSettings, DEFAULT_AGENT_MAX_ACTIVE_SPAWNED, DEFAULT_AGENT_MAX_ANSWERS_PER_MINUTE,
    DEFAULT_AGENT_MAX_SCHEDULED_MESSAGES_PER_HOUR, DEFAULT_AGENT_MAX_SCHEDULED_STARTS_PER_HOUR, DEFAULT_AGENT_MAX_STARTS_PER_HOUR,
};
use droppen_sessions::attention::seen::key_of;
use droppen_sessions::Source;

mod envelope;
mod schedule_envelope;
mod scheduled_messages;
mod switches;

use envelope::neutralize_closing_tags;
pub(crate) use envelope::{combining_mark, ignorable};
pub(super) use envelope::{escape_attr, neutralize_receipt_text, read_text_as};
pub use envelope::{wrap_cross_session_message, wrap_initial_agent_prompt};
pub use schedule_envelope::{wrap_schedule_failure, wrap_schedule_prompt, wrap_scheduled_message, ScheduleEnvelope, ScheduledRun};
pub(super) use scheduled_messages::ScheduledMessageReservation;
pub(super) use switches::RefusalRecord;
#[cfg(test)]
pub(super) use switches::REFUSALS_KEPT;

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
    /// Maximum messages all schedules together send to one session per hour (`None` = unlimited).
    pub max_scheduled_messages_per_hour: Option<usize>,
    /// What sessions may do with schedules.
    pub schedules: AgentSchedules,
    /// Whether sessions may approve for a person.
    pub approvals: AgentApprovals,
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
            max_scheduled_messages_per_hour: (DEFAULT_AGENT_MAX_SCHEDULED_MESSAGES_PER_HOUR > 0)
                .then_some(DEFAULT_AGENT_MAX_SCHEDULED_MESSAGES_PER_HOUR as usize),
            schedules: AgentSchedules::Manage,
            approvals: AgentApprovals::On,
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
            max_scheduled_messages_per_hour: settings.max_scheduled_messages_per_hour(),
            schedules: settings.schedules(),
            approvals: settings.approvals(),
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
    scheduled_messages: scheduled_messages::ScheduledMessages,
    refusals: switches::Refusals,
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
    /// Schedules together sent one session too many messages inside the hourly
    /// window ([`AgentsLimits::max_scheduled_messages_per_hour`]).
    ScheduledMessageRateLimited,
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
        switches::log(settings);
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

#[cfg(test)]
mod tests;
