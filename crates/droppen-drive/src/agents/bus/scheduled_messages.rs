//! What bounds the messages schedules send to sessions that are there.
//!
//! Three things, and none of them is a hop: a timer is neither a person nor a
//! session, so it neither reads nor moves a streak.
//!
//! * the pair's rate, as for any sender: [`RATE_LIMIT_MAX`] a minute from one
//!   schedule to one session, which a person pressing "run now" can reach;
//! * the hour's messages to one session from all schedules together
//!   ([`super::AgentsLimits::max_scheduled_messages_per_hour`]). A session may
//!   make itself a schedule that wakes it at once, and do it again when it
//!   wakes; no depth of receipts sees that. Counted by the session they go to,
//!   it slows that one down and takes nothing from the others. A notice that
//!   a schedule's run failed is one of these messages;
//! * one message of a schedule on its way at a time ([`AgentsBus::sending`]):
//!   its time and a person's "run now" can come together, and each would see
//!   that no message of it waits yet.

use std::collections::{HashMap, HashSet, VecDeque};
use std::sync::{Mutex, MutexGuard};
use std::time::Instant;

use super::{prune_window_map, AgentsBus, ThrottleError, RATE_LIMIT_MAX, START_WINDOW};

/// The state behind it, beside [`super::BusState`].
#[derive(Default)]
pub(super) struct ScheduledMessages {
    state: Mutex<Sent>,
}

#[derive(Default)]
struct Sent {
    /// When the hour's messages went, by the session they went to.
    windows: HashMap<String, VecDeque<Instant>>,
    /// The schedules with a message on its way.
    sending: HashSet<String>,
}

impl ScheduledMessages {
    fn lock(&self) -> MutexGuard<'_, Sent> {
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }
}

/// Take the newest `at` out of the window `key` has in `windows`.
fn give_back<K: Eq + std::hash::Hash>(windows: &mut HashMap<K, VecDeque<Instant>>, key: &K, at: Instant) {
    let Some(slot) = windows.get_mut(key) else { return };
    if let Some(index) = slot.iter().rposition(|sent| *sent == at) {
        slot.remove(index);
    }
    if slot.is_empty() {
        windows.remove(key);
    }
}

/// A place taken for one scheduled message, in the pair's minute and in the
/// receiver's hour. Dropped or rolled back, both are given back; committed,
/// they stay spent.
pub(in crate::agents) struct ScheduledMessageReservation<'a> {
    bus: &'a AgentsBus,
    /// The schedule's ref and the session's.
    pair: (String, String),
    reserved_at: Instant,
    active: bool,
}

impl ScheduledMessageReservation<'_> {
    /// Keep the place: the message was handed over.
    pub(in crate::agents) fn commit(mut self) {
        self.active = false;
    }

    /// Give the place back: the message was not handed over.
    pub(in crate::agents) fn rollback(mut self) {
        self.rollback_inner();
    }

    fn rollback_inner(&mut self) {
        if !std::mem::take(&mut self.active) {
            return;
        }
        let mut state = self.bus.state.lock().unwrap_or_else(|e| e.into_inner());
        give_back(&mut state.rate_windows, &self.pair, self.reserved_at);
        drop(state);
        give_back(&mut self.bus.scheduled_messages.lock().windows, &self.pair.1, self.reserved_at);
    }
}

impl Drop for ScheduledMessageReservation<'_> {
    fn drop(&mut self) {
        self.rollback_inner();
    }
}

/// A schedule's message on its way ([`AgentsBus::sending`]), until dropped.
pub(crate) struct Sending<'a> {
    bus: &'a AgentsBus,
    schedule_ref: String,
}

impl Drop for Sending<'_> {
    fn drop(&mut self) {
        self.bus.scheduled_messages.lock().sending.remove(&self.schedule_ref);
    }
}

impl AgentsBus {
    /// Take a place for a message from the schedule `schedule_ref`
    /// (`schedule/<id>`) to the session `to_key`.
    pub(in crate::agents) fn reserve_scheduled_message(
        &self,
        schedule_ref: &str,
        to_key: &str,
        now: Instant,
    ) -> Result<ScheduledMessageReservation<'_>, ThrottleError> {
        let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        state.prune(now);
        let cap = state.limits.max_scheduled_messages_per_hour;
        let pair = (schedule_ref.to_string(), to_key.to_string());
        if state.rate_windows.get(&pair).is_some_and(|sent| sent.len() >= RATE_LIMIT_MAX) {
            return Err(ThrottleError::RateLimited);
        }
        let mut sent = self.scheduled_messages.lock();
        prune_window_map(&mut sent.windows, now, START_WINDOW);
        let hour = sent.windows.entry(to_key.to_string()).or_default();
        if cap.is_some_and(|cap| hour.len() >= cap) {
            return Err(ThrottleError::ScheduledMessageRateLimited);
        }
        hour.push_back(now);
        state.rate_windows.entry(pair.clone()).or_default().push_back(now);
        Ok(ScheduledMessageReservation {
            bus: self,
            pair,
            reserved_at: now,
            active: true,
        })
    }

    /// Note that the schedule `schedule_ref` is about to send its message, or
    /// say that it already is.
    pub(crate) fn sending(&self, schedule_ref: &str) -> Option<Sending<'_>> {
        self.scheduled_messages.lock().sending.insert(schedule_ref.to_string()).then(|| Sending {
            bus: self,
            schedule_ref: schedule_ref.to_string(),
        })
    }
}
