//! Turn-end reporting, child settling, held receipts, and periodic exit/wait polling.

use std::collections::{BTreeSet, HashMap, HashSet};
use std::sync::Arc;
use std::time::{Duration, Instant};

use droppen_base::time::now_ms;
use droppen_instance::db::scope::AGENT_STATUS_PENDING;
use droppen_provider::{has_work_in_flight, Phase};
use droppen_sessions::account::LimitClass;
use droppen_sessions::attention::seen::key_of;
use droppen_sessions::{InjectionRunState, ResidentInfo, Source};

use crate::Drive;

use super::super::routes::is_driven_readable_session;
use super::super::store;
use super::super::token::AgentsCaller;
use super::delivery::{flight_subject, one_line, receivers_of, send_receipts, settle, Facts, HeldFor, Notice, Slot, SEND_PREFIX};
use super::store::{effective_waiting_after, forget_held, persist_held, prune_rows, Held, WatchStore, Watcher, Watching, Wildcard, HELD_PREFIX};
use super::{
    classify_error, Drove, ErrorKind, Rotated, StatusEvent, TurnEnded, WatchIndex, ANCESTORS_MAX, DEPTH_FADES_AFTER, DETAIL_CHARS,
    EXIT_ECHO_WINDOW_MS, INDEX_REFRESH_TICKS, PRUNE_EVERY_TICKS, ROTATION_POLL, STALE_INPUT,
};

/// Whether [`StatusPoller::report_turn`] should check the last-turn debounce key.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Repeat {
    Check,
    Skip,
}

/// The ids still queued at session `subject`'s resident.
pub(super) fn queued_of(drive: &Drive, subject: &str) -> HashSet<String> {
    AgentsCaller::parse(subject)
        .and_then(|parsed| drive.providers.resident_info(parsed.source(), parsed.id()))
        .map(|info| queued_ids(&info))
        .unwrap_or_default()
}

fn queued_ids(info: &ResidentInfo) -> HashSet<String> {
    info.queued_messages.iter().map(|message| message.id.clone()).collect()
}

/// A session's turn ended: tell whoever watches it.
pub async fn turn_ended(
    drive: &Arc<Drive>,
    source: Source,
    id: &str,
    outcome: InjectionRunState,
    error: Option<String>,
    interrupted: bool,
    resident: Option<ResidentInfo>,
) {
    let ended = TurnEnded {
        outcome,
        error,
        interrupted,
        resident,
        at: Instant::now(),
        at_ms: now_ms(),
        drove: Drove::default(),
    };
    turn_ended_as(drive, source, id, ended).await;
}

pub(super) async fn turn_ended_as(drive: &Arc<Drive>, source: Source, id: &str, mut ended: TurnEnded) {
    let relevant = match ended.outcome {
        InjectionRunState::Running => return,
        InjectionRunState::Ok => StatusEvent::TurnEnd,
        InjectionRunState::Failed => StatusEvent::Error,
    };
    let subject = key_of(source, id);
    let queued = ended.resident.as_ref().map(queued_ids).unwrap_or_default();
    // Query provider residency and wildcard eligibility BEFORE acquiring
    // `agent_status.tracker()` so tracker and provider/transcript locks are
    // never nested (N1).
    let has_resident = drive.providers.has_resident(source, id);
    let wildcard = if relevant.allowed_for_wildcard() {
        WatchStore(&drive.paths).wildcard_for_subject(drive, source, id).await
    } else {
        Wildcard::new()
    };
    let found = {
        // Every session's turn is read for what drove it, watched or not: a
        // depth is carried by whoever the session messages next. The look and
        // the stash go under one hold, against `adopt`'s: a turn is either seen
        // with its lineage or kept until the lineage lands.
        let mut tracker = drive.agent_status.tracker();
        ended.drove = tracker.close_turn(&subject, &queued, ended.at);
        let store = WatchStore(&drive.paths);
        let per_session = store.watchers_of(&subject, &Wildcard::new());
        let found = if wildcard.is_empty() {
            per_session.clone()
        } else {
            store.watchers_of(&subject, &wildcard)
        };
        if per_session.is_empty() {
            let notified: HashSet<String> = found
                .iter()
                .filter(|w| w.events.contains(&relevant))
                .map(|w| w.receiver.clone())
                .collect();
            let wants_now = !notified.is_empty();
            tracker.stash(subject.clone(), ended.clone(), notified, Instant::now());
            if wants_now {
                tracker.note_turn_ended(subject.clone(), has_resident, busy_after(&ended), false);
                Some((found, ended))
            } else {
                None
            }
        } else {
            // Update `alive`, clearing any stale `alive = true` entry if the
            // resident already exited cleanly before this async handler ran.
            tracker.note_turn_ended(subject.clone(), has_resident, busy_after(&ended), false);
            Some((found, ended))
        }
    };
    let poller = StatusPoller(drive);
    if let Some((found, ended)) = found {
        poller.report_turn(source, id, &found, ended, Repeat::Check).await;
    }
    poller.flush_ancestors(&subject).await;
}

/// Whether a session still has work in hand once its turn closed.
pub(super) fn busy_after(ended: &TurnEnded) -> bool {
    ended
        .resident
        .as_ref()
        .is_some_and(|r| r.queued > 0 || r.background > 0 || r.awaiting_background)
}

/// `start_session` wrote the lineage of `(source, id)`: report a turn of its
/// that ended before it did. That turn took the opening prompt, recorded
/// after it ended, which is forgotten with it.
pub(in crate::agents) async fn adopt(drive: &Arc<Drive>, source: Source, id: &str) {
    let subject = key_of(source, id);
    let has_resident = drive.providers.has_resident(source, id);
    let wildcard = WatchStore(&drive.paths).wildcard_for_subject(drive, source, id).await;
    let (found, ended, repeat) = {
        let mut tracker = drive.agent_status.tracker();
        let Some((_, mut ended, notified)) = tracker.unclaimed.remove(&subject) else {
            return;
        };
        if let Some(track) = tracker.sessions.get_mut(&subject) {
            let opening = track.inputs.iter().map(|input| input.depth).max().unwrap_or(0);
            ended.drove.depth = ended.drove.depth.max(opening);
            track.inputs.clear();
        }
        let found: Vec<Watcher> = WatchStore(&drive.paths)
            .watchers_of(&subject, &wildcard)
            .into_iter()
            .filter(|w| !notified.contains(&w.receiver))
            .collect();
        if found.is_empty() {
            return;
        }
        tracker.note_turn_ended(subject.clone(), has_resident, busy_after(&ended), false);
        let repeat = if notified.is_empty() { Repeat::Check } else { Repeat::Skip };
        (found, ended, repeat)
    };
    let poller = StatusPoller(drive);
    poller.report_turn(source, id, &found, ended, repeat).await;
    poller.flush_ancestors(&subject).await;
}

pub(super) fn turn_notice(
    subject: &str,
    event: StatusEvent,
    kind: Option<ErrorKind>,
    at_ms: i64,
    error: Option<&str>,
    facts: Facts,
    background: u32,
) -> Notice {
    Notice {
        status: if kind.is_some() { "error" } else { "idle" }.to_string(),
        error_kind: kind,
        detail: error.filter(|_| kind.is_some()).map(|text| one_line(text, DETAIL_CHARS)),
        background,
        ..Notice::new(event, subject, facts, at_ms, at_ms)
    }
}

/// `subject` was archived: refresh cached watchers and hand on any `turn_end`
/// held for it now rather than waiting for the next look.
pub(in crate::agents) async fn archived(drive: &Arc<Drive>, subject: &str) {
    drive.agent_status.invalidate();
    StatusPoller(drive).flush_ancestors(subject).await;
}

// ------------------------------------------------------------- outstanding

/// Why nobody should archive `subject` yet although it is idle: news of it has
/// not reached its `reportTo`, or sessions that report to it, directly or
/// through one another, are not finished. `None` when nothing is outstanding.
///
/// This asks whether anything may still come back to `subject`, and an archived
/// session takes nothing in, so it is stricter than what a `turn_end` is held
/// for ([`StatusPoller::settled`]): a session waiting on a person goes on once
/// answered, one with background work once that ends, and one whose receipts
/// are off may answer with a message of its own. Who reports to whom is read
/// from the lineage on disk: [`Tracker::links`](super::Tracker::links) fade,
/// and a restart forgets them.
pub(crate) async fn outstanding(drive: &Arc<Drive>, subject: &str) -> Option<String> {
    let poller = StatusPoller(drive);
    let untold = poller.untold();
    if untold.contains(subject) {
        return Some("how its turn ended has not reached its reportTo yet".to_string());
    }
    let mut waited_for = Vec::new();
    for session in poller.unfinished(untold) {
        if session != subject && poller.reports_up_to(&session, subject).await {
            waited_for.push(session);
        }
    }
    (!waited_for.is_empty()).then(|| format!("sessions that report to it have not finished: {}", waited_for.join(", ")))
}

// ------------------------------------------------------------------ the look

/// Look once at every watched session: who lost its process with work in
/// flight, who has been waiting on a prompt past the threshold, and which held
/// `turn_end` may go now or has been held to the cap. [`super::watch`] calls it every
/// [`super::POLL_INTERVAL`]; `now` is epoch milliseconds.
pub async fn tick(drive: &Arc<Drive>, now: i64) {
    let (cached, prune) = {
        let mut tracker = drive.agent_status.tracker();
        tracker.ticks += 1;
        let ticks = tracker.ticks;
        let instant = Instant::now();
        tracker.sessions.retain(|_, track| {
            !track.inputs.is_empty()
                || track.faded_depth(instant) > 0
                || track
                    .loop_limited
                    .is_some_and(|at| instant.saturating_duration_since(at) < DEPTH_FADES_AFTER)
        });
        let fresh_since = now_ms().saturating_sub(fade_ms());
        tracker.links.retain(|_, children| {
            children.retain(|_, at| *at > fresh_since);
            !children.is_empty()
        });
        let cached = tracker
            .index
            .as_ref()
            .filter(|index| ticks.saturating_sub(index.built) < INDEX_REFRESH_TICKS)
            .cloned();
        (cached, ticks.is_multiple_of(PRUNE_EVERY_TICKS))
    };
    if prune {
        prune_rows(drive).await;
    }
    let poller = StatusPoller(drive);
    let (watched, wildcard) = poller.load_index(cached.filter(|_| !prune)).await;
    let exit_subjects = poller.exit_subjects(&watched, &wildcard).await;
    let seq_before = drive.agent_status.tracker().turn_seq;
    let pending = Prompts::pending(drive);
    let looks: Vec<(String, Option<bool>)> = exit_subjects
        .iter()
        .filter_map(|subject| {
            let parsed = AgentsCaller::parse(subject)?;
            let state = drive.providers.resident_state(parsed.source(), parsed.id());
            let busy = state
                .as_ref()
                .map(|state| has_work_in_flight(Some(state)) || pending.oldest(drive, parsed.source(), parsed.id()).is_some());
            Some((subject.clone(), busy))
        })
        .collect();
    let exited: Vec<String> = {
        let mut tracker = drive.agent_status.tracker();
        tracker.alive.retain(|subject, _| exit_subjects.contains(subject));
        tracker.last_settled.retain(|subject, _| exit_subjects.contains(subject));
        looks
            .into_iter()
            .filter_map(|(subject, look)| match look {
                Some(busy) => {
                    // If a turn settled cleanly after `seq_before` was captured,
                    // a `busy = true` reading from `looks` is stale and must not
                    // overwrite the settled state back to `true`.
                    // Trade-off: if a brand-new turn opens and crashes within this
                    // same poll tick before the next tick observes it, its exit
                    // receipt would be skipped (its synchronous turn-failure
                    // receipt still fires via `Alerts::turn`).
                    let stale_busy = busy
                        && tracker
                            .last_settled
                            .get(&subject)
                            .is_some_and(|&seq| seq != seq_before && seq.wrapping_sub(seq_before) < u64::MAX / 2);
                    if !stale_busy {
                        tracker.alive.insert(subject, busy);
                    }
                    None
                }
                // An idle process that went — closed for being idle, or dead
                // with nothing in hand — lost nothing: the next message starts
                // it again.
                None => (tracker.alive.remove(&subject) == Some(true)).then_some(subject),
            })
            .collect()
    };
    for subject in exited {
        if let Some(found) = watched.get(&subject) {
            poller.report_exit(&subject, found, now).await;
        } else {
            let found = WatchStore(&drive.paths).watchers_of(&subject, &wildcard);
            poller.report_exit(&subject, &found, now).await;
        }
    }
    if !pending.is_empty() {
        let default_after = drive.agent_status.settings().waiting_after;
        poller.report_waits(&watched, &wildcard, &pending, default_after, now).await;
    }
    poller.flush_held(now).await;
}

// ------------------------------------------------------------------ poller

/// Context borrowing a [`Drive`] for status-polling, settling, and receipt-reporting helpers.
struct StatusPoller<'a>(&'a Arc<Drive>);

impl StatusPoller<'_> {
    async fn load_index(&self, cached: Option<WatchIndex>) -> (Arc<Watching>, Arc<Wildcard>) {
        let drive = self.0;
        let store = WatchStore(&drive.paths);
        if let Some(index) = cached {
            if index.raw_wildcard.is_empty() {
                return (index.watching, index.active_wildcard);
            }
            let active = WatchStore::filter_active_wildcard(drive, &index.raw_wildcard).await;
            if active == *index.active_wildcard {
                return (index.watching, index.active_wildcard);
            }
            let watching = Arc::new(store.watching_with(&active));
            let active_wildcard = Arc::new(active);
            let mut tracker = drive.agent_status.tracker();
            let built = tracker.ticks;
            tracker.index = Some(WatchIndex {
                watching: watching.clone(),
                raw_wildcard: index.raw_wildcard,
                active_wildcard: active_wildcard.clone(),
                built,
            });
            return (watching, active_wildcard);
        }
        let raw_wildcard = store.all_wildcard();
        let active = WatchStore::filter_active_wildcard(drive, &raw_wildcard).await;
        let watching = Arc::new(store.watching_with(&active));
        let active_wildcard = Arc::new(active);
        let mut tracker = drive.agent_status.tracker();
        let built = tracker.ticks;
        tracker.index = Some(WatchIndex {
            watching: watching.clone(),
            raw_wildcard,
            active_wildcard: active_wildcard.clone(),
            built,
        });
        (watching, active_wildcard)
    }

    async fn exit_subjects(&self, watched: &Watching, wildcard: &Wildcard) -> BTreeSet<String> {
        let drive = self.0;
        let mut subjects: BTreeSet<String> = watched.keys().cloned().collect();
        if !wildcard.values().any(|sub| sub.events.contains(&StatusEvent::Exit)) {
            return subjects;
        }
        let previously_alive: Vec<String> = drive.agent_status.tracker().alive.keys().cloned().collect();
        subjects.extend(previously_alive);
        for subject in drive.providers.driver_states().local_resident_keys() {
            if subjects.contains(&subject) {
                continue;
            }
            if let Some(parsed) = AgentsCaller::parse(&subject) {
                if is_driven_readable_session(drive, parsed.source(), parsed.id()).await {
                    subjects.insert(subject);
                }
            }
        }
        subjects
    }

    async fn report_turn(&self, source: Source, id: &str, found: &[Watcher], ended: TurnEnded, repeat: Repeat) {
        let drive = self.0;
        let subject = key_of(source, id);
        let queued = ended.resident.as_ref().is_some_and(|r| r.queued > 0);
        let (event, kind, class) = match ended.outcome {
            InjectionRunState::Running => return,
            // Not idle: the turn queued behind this one is about to start, and its
            // end is the one to report.
            InjectionRunState::Ok if queued => return,
            InjectionRunState::Ok => (StatusEvent::TurnEnd, None, None),
            InjectionRunState::Failed => {
                // The driver's word first: a cancelled ACP turn and an interrupted
                // Codex one end with no text to read it from, and a failure with
                // no text is no interruption.
                let (kind, class) = if ended.interrupted {
                    (ErrorKind::Interrupted, None)
                } else {
                    classify_error(ended.error.as_deref().unwrap_or_default())
                };
                // A stop that hands the session straight to the message queued
                // behind it — `send_message`'s `interrupt` — is no stop.
                if kind == ErrorKind::Interrupted && queued {
                    return;
                }
                (StatusEvent::Error, Some(kind), class)
            }
        };
        let background = ended.resident.as_ref().map_or(0, |r| r.background);
        let mut rotation = None;
        // A limit the rotation acts on is followed by its decision: a session moved
        // to another account carries on there and has not stopped.
        if let Some(class) = class {
            if self.rotation_possible(source, id, class).await {
                match self.rotation_after(&subject, ended.at).await {
                    Some(rotated) if rotated.switched => {
                        tracing::debug!(session = %subject, "agents: the limit moved the session to another account; no receipt");
                        return;
                    }
                    Some(rotated) => rotation = Some(one_line(&rotated.text, DETAIL_CHARS)),
                    None => {}
                }
            }
        }
        let facts = Facts::read(drive, source, id).await;
        let length = facts
            .length
            .map(|n| n.to_string())
            .or_else(|| drive.providers.injection_for(source, id).and_then(|injection| injection.finished_at.0))
            .unwrap_or_else(|| format!("@{}", ended.at_ms));
        let key = format!("{}|{}|{length}", event.as_str(), kind.map(ErrorKind::as_str).unwrap_or("-"));
        let repeated = repeat == Repeat::Check
            && (WatchStore(&drive.paths).read_last(&subject).turn.as_deref() == Some(key.as_str())
                || drive.agent_status.tracker().held.get(&subject).is_some_and(|held| held.key == key));
        if repeated {
            tracing::debug!(session = %subject, %key, "agents: status unchanged; no receipt");
            return;
        }
        // A new turn replaces a `turn_end` still held for the reportTo; the hold
        // cap keeps running from the first.
        let replaced = drive.agent_status.tracker().held.remove(&subject);
        if ended.drove.loop_limit && !ended.drove.user {
            tracing::debug!(session = %subject, "agents: a turn the loop limit drove sends no receipts");
            forget_held(drive, &subject);
            settle(drive, &Slot::Turn(key, ended.at_ms), &subject);
            return;
        }
        let mut notice = turn_notice(&subject, event, kind, ended.at_ms, ended.error.as_deref(), facts, background);
        notice.rotation = rotation;
        let wants = |w: &&Watcher| w.events.contains(&event);
        let hold = event == StatusEvent::TurnEnd && found.iter().filter(wants).any(|w| w.report_to) && !self.report_up_ready(&subject).await;
        // A forced `archive_session` interrupted this turn: no news to whoever asked.
        let archiver = (kind == Some(ErrorKind::Interrupted))
            .then(|| drive.agent_status.archived_by(&subject))
            .flatten();
        let mut receivers = Vec::new();
        for watcher in found.iter().filter(wants) {
            if (hold && watcher.report_to) || archiver.as_deref() == Some(watcher.receiver.as_str()) {
                continue;
            }
            receivers.push(watcher.receiver.clone());
        }
        if hold {
            let held = Held {
                key,
                at_ms: ended.at_ms,
                since_ms: replaced.map_or(ended.at_ms, |previous| previous.since_ms),
                drove: ended.drove.clone(),
                background,
                restored: false,
            };
            tracing::debug!(session = %subject, since = held.since_ms, "agents: holding a turn_end until what the session started settles");
            persist_held(drive, &subject, &held);
            drive.agent_status.tracker().held.insert(subject, held);
            // The rest of this turn's receipts go now; its key waits for the held one.
            send_receipts(drive, Slot::Sent(ended.at_ms), notice, receivers, &ended.drove).await;
            return;
        }
        forget_held(drive, &subject);
        send_receipts(drive, Slot::Turn(key, ended.at_ms), notice, receivers, &ended.drove).await;
    }

    // -------------------------------------------------------------- settling

    /// The sessions `parent` waits for: those reporting to it that it started,
    /// messaged, or heard a receipt from within [`DEPTH_FADES_AFTER`]. One it has
    /// not touched since is stale and does not count.
    fn children_of(&self, parent: &str) -> Vec<String> {
        let drive = self.0;
        let linked: Vec<String> = {
            let mut tracker = drive.agent_status.tracker();
            let Some(children) = tracker.links.get_mut(parent) else {
                return Vec::new();
            };
            let fresh_since = now_ms().saturating_sub(fade_ms());
            children.retain(|_, at| *at > fresh_since);
            children.keys().cloned().collect()
        };
        linked
            .into_iter()
            .filter(|child| WatchStore(&drive.paths).parent_of(child).as_deref() == Some(parent))
            .collect()
    }

    /// How many of `subject`'s children have not settled.
    async fn busy_children(&self, subject: &str) -> usize {
        let mut busy = 0;
        for child in self.children_of(subject) {
            if !self.settled(&child).await {
                busy += 1;
            }
        }
        busy
    }

    /// Whether `subject`'s `turn_end` may go to its `reportTo` now: it is idle,
    /// and every session it waits for has settled.
    async fn report_up_ready(&self, subject: &str) -> bool {
        self.idle(subject) && self.busy_children(subject).await == 0
    }

    /// Out of a turn, nothing queued, no input on its way, and no `turn_end` of
    /// its own held — or blocked on a person, which no amount of waiting by its
    /// parent changes. Background work alone does not count: a dev server or a
    /// background shell may run for ever. An archived session is settled.
    async fn settled(&self, subject: &str) -> bool {
        let drive = self.0;
        let Some(parsed) = AgentsCaller::parse(subject) else { return true };
        if drive.transcripts.is_archived(&drive.paths, parsed.source(), parsed.id()).await {
            return true;
        }
        if self.pending_prompt(parsed.source(), parsed.id()) {
            return true;
        }
        self.idle(subject) && !drive.agent_status.tracker().held.contains_key(subject)
    }

    /// Every session a receipt about is held, being handed over or between its
    /// retries. Read from disk, where each is from before the first try until it
    /// is settled, whichever way: what a restart left is known to the tracker
    /// only once [`super::restore`] has come to it, one receipt after another.
    fn untold(&self) -> BTreeSet<String> {
        store::db(&self.0.paths)
            .kv_scope(AGENT_STATUS_PENDING)
            .keys()
            .filter_map(|key| {
                key.strip_prefix(HELD_PREFIX)
                    .or_else(|| key.strip_prefix(SEND_PREFIX).and_then(flight_subject))
            })
            .map(str::to_owned)
            .collect()
    }

    /// Every session with something still to do or to tell: a turn under way,
    /// a message queued or on its way, background work, a prompt a person has
    /// yet to answer, or news of it not handed over yet (`untold`).
    fn unfinished(&self, untold: BTreeSet<String>) -> BTreeSet<String> {
        let drive = self.0;
        let mut found: BTreeSet<String> = drive.providers.driver_states().local_resident_keys().into_iter().collect();
        found.retain(|session| {
            AgentsCaller::parse(session).is_some_and(|parsed| {
                drive.providers.is_running(parsed.source(), parsed.id())
                    || has_work_in_flight(drive.providers.resident_state(parsed.source(), parsed.id()).as_ref())
            })
        });
        let prompts = Prompts::pending(drive);
        for id in prompts.permissions.keys().chain(prompts.questions.keys()) {
            for source in drive.providers.sources() {
                if prompts.oldest(drive, source, id).is_some() {
                    found.insert(key_of(source, id));
                }
            }
        }
        found.extend(untold);
        let tracker = drive.agent_status.tracker();
        let now = Instant::now();
        found.extend(
            tracker
                .sessions
                .iter()
                .filter(|(_, track)| track.stirring(now))
                .map(|(session, _)| session.clone()),
        );
        found
    }

    /// Whether what `session` ends with comes to `to`: following `reportTo`
    /// from it leads there, past no archived session, which passes nothing on.
    async fn reports_up_to(&self, session: &str, to: &str) -> bool {
        let drive = self.0;
        let mut passed = Vec::new();
        let mut next = session.to_string();
        while next != to {
            let Some(parsed) = AgentsCaller::parse(&next).filter(|_| passed.len() < ANCESTORS_MAX) else {
                return false;
            };
            let Some(meta) = store::get_meta(&drive.paths, parsed.source(), parsed.id()) else {
                return false;
            };
            passed.push(parsed);
            next = meta.report_to.trim().to_string();
        }
        for parsed in passed {
            if drive.transcripts.is_archived(&drive.paths, parsed.source(), parsed.id()).await {
                return false;
            }
        }
        true
    }

    /// Whether `(source, id)` waits on a permission prompt or a question.
    fn pending_prompt(&self, source: Source, id: &str) -> bool {
        let drive = self.0;
        let caps = drive.providers.capabilities(source);
        (caps.permissions && !drive.injections.host.permissions().pending_for(id).is_empty())
            || (caps.questions && !drive.injections.host.questions().pending_for(id).is_empty())
    }

    /// No turn in flight at the session's process, nothing queued but what waits
    /// on background work, and no input on its way to it. Background tasks alone
    /// leave a session idle.
    ///
    /// An input a session with no work has not taken within [`STALE_INPUT`] is
    /// taken as consumed: the record is the hint, the process the authority.
    fn idle(&self, subject: &str) -> bool {
        let drive = self.0;
        let state = AgentsCaller::parse(subject).and_then(|parsed| drive.providers.resident_state(parsed.source(), parsed.id()));
        if let Some(state) = &state {
            if state.awaiting_background {
                return true;
            }
            if state.phase != Phase::Idle || state.queued > 0 {
                return false;
            }
        }
        let mut tracker = drive.agent_status.tracker();
        let Some(track) = tracker.sessions.get_mut(subject) else {
            return true;
        };
        let now = Instant::now();
        track.inputs.retain(|input| now.saturating_duration_since(input.at) < STALE_INPUT);
        track.inputs.is_empty()
    }

    /// `subject` changed: hand on its parent's held `turn_end` if it may go now,
    /// and so on up while each one sent settles the next.
    async fn flush_ancestors(&self, subject: &str) {
        let drive = self.0;
        let mut current = subject.to_string();
        for _ in 0..ANCESTORS_MAX {
            let Some(parent) = WatchStore(&drive.paths).parent_of(&current) else {
                return;
            };
            if !drive.agent_status.tracker().held.contains_key(&parent) || !self.report_up_ready(&parent).await {
                return;
            }
            let Some(held) = drive.agent_status.tracker().held.remove(&parent) else {
                return;
            };
            self.fire_held(&parent, held, None).await;
            current = parent;
        }
    }

    /// Every held `turn_end` that may go now, and every one held past the cap.
    async fn flush_held(&self, now: i64) {
        let drive = self.0;
        let cap_ms = i64::try_from(drive.agent_status.hold_cap().as_millis()).unwrap_or(i64::MAX);
        for _ in 0..8 {
            let held: Vec<(String, i64)> = drive
                .agent_status
                .tracker()
                .held
                .iter()
                .map(|(subject, held)| (subject.clone(), held.since_ms))
                .collect();
            let mut fired = false;
            for (subject, since_ms) in held {
                let ready = self.report_up_ready(&subject).await;
                let waited = now.saturating_sub(since_ms);
                if !ready && waited < cap_ms {
                    continue;
                }
                let capped = if ready {
                    None
                } else {
                    Some(HeldFor {
                        ms: waited,
                        busy: self.busy_children(&subject).await,
                        restored: false,
                    })
                };
                let Some(held) = drive.agent_status.tracker().held.remove(&subject) else {
                    continue;
                };
                self.fire_held(&subject, held, capped).await;
                fired = true;
            }
            if !fired {
                return;
            }
        }
    }

    /// The held `turn_end` of `subject`, to its `reportTo`; `capped` when the hold
    /// cap sent it while the sessions it waited for were still at work.
    async fn fire_held(&self, subject: &str, held: Held, capped: Option<HeldFor>) {
        let drive = self.0;
        let Some(parsed) = AgentsCaller::parse(subject) else { return };
        let receivers: Vec<String> = WatchStore(&drive.paths)
            .watchers_of(subject, &Wildcard::new())
            .into_iter()
            .filter(|w| w.report_to && w.events.contains(&StatusEvent::TurnEnd))
            .map(|w| w.receiver)
            .collect();
        let facts = Facts::read(drive, parsed.source(), parsed.id()).await;
        let mut notice = turn_notice(subject, StatusEvent::TurnEnd, None, held.at_ms, None, facts, held.background);
        notice.held = if held.restored {
            Some(HeldFor {
                ms: now_ms().saturating_sub(held.since_ms),
                busy: 0,
                restored: true,
            })
        } else {
            capped
        };
        send_receipts(drive, Slot::Turn(held.key.clone(), held.at_ms), notice, receivers, &held.drove).await;
        forget_held(drive, subject);
    }

    /// Whether a limit of `class` on this session's turn may move it to another
    /// account, so that a decision follows: the provider rotates, the class is one
    /// that rotates, and the session is bound to an account in the pool.
    async fn rotation_possible(&self, source: Source, id: &str, class: LimitClass) -> bool {
        let drive = self.0;
        if !drive.providers.capabilities(source).rotations || !droppen_accounts::rotation::rotates_on(class) {
            return false;
        }
        let Some(bound) = drive.accounts.session_account_id(id).await else {
            return false;
        };
        drive.accounts.get(&bound).await.is_some_and(|account| account.rotation)
    }

    /// The account decision that answered a limit at `since`, waited for up to
    /// the rotation's grace.
    async fn rotation_after(&self, subject: &str, since: Instant) -> Option<Rotated> {
        let drive = self.0;
        let deadline = since + drive.agent_status.settings().rotation_grace;
        loop {
            let decided = drive.agent_status.tracker().rotations.get(subject).filter(|r| r.at >= since).cloned();
            if decided.is_some() {
                return decided;
            }
            let now = Instant::now();
            if now >= deadline {
                return None;
            }
            tokio::time::sleep(ROTATION_POLL.min(deadline - now)).await;
        }
    }

    // -------------------------------------------------------------- the look

    /// What drove nothing: a polled state's receipts carry the session's last depth.
    fn polled_drove(&self, subject: &str) -> Drove {
        let drive = self.0;
        let depth = drive
            .agent_status
            .tracker()
            .sessions
            .get(subject)
            .map_or(0, |track| track.faded_depth(Instant::now()));
        Drove { depth, ..Drove::default() }
    }

    async fn report_exit(&self, subject: &str, found: &[Watcher], now: i64) {
        let drive = self.0;
        let Some(parsed) = AgentsCaller::parse(subject) else { return };
        let last = WatchStore(&drive.paths).read_last(subject);
        let reported_death = last.turn.as_deref().is_some_and(|key| key.starts_with("error|process_exit|"));
        if reported_death && now.saturating_sub(last.turn_at) < EXIT_ECHO_WINDOW_MS {
            tracing::debug!(session = %subject, "agents: the failed turn already reported this exit");
            return;
        }
        let receivers = receivers_of(found, StatusEvent::Exit);
        if receivers.is_empty() {
            return;
        }
        // Archiving — `archive_session`, or a person — ends the process on
        // purpose; a forced archive's interrupted turn has already said so.
        if drive.transcripts.is_archived(&drive.paths, parsed.source(), parsed.id()).await {
            tracing::debug!(session = %subject, "agents: an archived session's process went; no exit receipt");
            return;
        }
        let facts = Facts::read(drive, parsed.source(), parsed.id()).await;
        let notice = Notice {
            status: "exited".to_string(),
            ..Notice::new(StatusEvent::Exit, subject, facts, now, now)
        };
        let drove = self.polled_drove(subject);
        send_receipts(drive, Slot::Exit(now), notice, receivers, &drove).await;
    }

    async fn report_wait(&self, source: Source, id: &str, subject: &str, due: &[String], pending: &Pending, now: i64) {
        let drive = self.0;
        let legacy_flight = Slot::Waiting(pending.request_id.clone(), pending.created_ms).flight(subject);
        // Check `in_flight` before `read_last`: `finish_sending` settles `LastReceipt`
        // before removing the flight, so checking in the reverse order ensures a
        // completing retry never leaves both unset between the two reads.
        let not_in_flight: Vec<String> = {
            let tracker = drive.agent_status.tracker();
            if tracker.in_flight.contains(&legacy_flight) {
                return;
            }
            due.iter()
                .filter(|receiver| {
                    let flight = Slot::WaitingFor(pending.request_id.clone(), pending.created_ms, (*receiver).clone()).flight(subject);
                    !tracker.in_flight.contains(&flight)
                })
                .cloned()
                .collect()
        };
        if not_in_flight.is_empty() {
            return;
        }
        let last = WatchStore(&drive.paths).read_last(subject);
        let to_send: Vec<String> = not_in_flight
            .into_iter()
            .filter(|receiver| !last.waiting_notified(&pending.request_id, receiver))
            .collect();
        if to_send.is_empty() {
            return;
        }
        let facts = Facts::read(drive, source, id).await;
        let notice = Notice {
            status: if pending.question { "waiting_question" } else { "waiting_permission" }.to_string(),
            detail: Some(one_line(&pending.what, DETAIL_CHARS)),
            request_id: Some(pending.request_id.clone()),
            ..Notice::new(StatusEvent::Waiting, subject, facts, pending.created_ms, now)
        };
        let drove = self.polled_drove(subject);
        for receiver in to_send {
            let slot = Slot::WaitingFor(pending.request_id.clone(), pending.created_ms, receiver.clone());
            send_receipts(drive, slot, notice.clone(), vec![receiver], &drove).await;
        }
    }

    async fn report_waits(&self, watched: &Watching, wildcard: &Wildcard, prompts: &Prompts, default_after: Option<Duration>, now: i64) {
        let drive = self.0;
        for (subject, found) in watched {
            let Some(parsed) = AgentsCaller::parse(subject) else { continue };
            let Some(pending) = prompts.oldest(drive, parsed.source(), parsed.id()) else {
                continue;
            };
            let elapsed_ms = now.saturating_sub(pending.created_ms);
            let due = due_waiting_receivers(found, default_after, elapsed_ms);
            if due.is_empty() || drive.transcripts.is_archived(&drive.paths, parsed.source(), parsed.id()).await {
                continue;
            }
            self.report_wait(parsed.source(), parsed.id(), subject, &due, pending, now).await;
        }
        let min_wildcard_ms = wildcard
            .values()
            .filter(|sub| sub.events.contains(&StatusEvent::Waiting))
            .filter_map(|sub| effective_waiting_after(None, sub.waiting_after_seconds, default_after))
            .map(|secs| i64::from(secs) * 1_000)
            .min();
        let Some(min_wildcard_ms) = min_wildcard_ms else {
            return;
        };
        let pending_ids: BTreeSet<&str> = prompts.permissions.keys().chain(prompts.questions.keys()).map(String::as_str).collect();
        for id in pending_ids {
            for source in drive.providers.sources() {
                let Some(pending) = prompts.oldest(drive, source, id) else {
                    continue;
                };
                let elapsed_ms = now.saturating_sub(pending.created_ms);
                if elapsed_ms < min_wildcard_ms {
                    continue;
                }
                let subject = key_of(source, id);
                if watched.contains_key(&subject) || !is_driven_readable_session(drive, source, id).await {
                    continue;
                }
                let found = WatchStore(&drive.paths).watchers_of(&subject, wildcard);
                let due = due_waiting_receivers(&found, default_after, elapsed_ms);
                if !due.is_empty() {
                    self.report_wait(source, id, &subject, &due, pending, now).await;
                }
            }
        }
    }
}

fn due_waiting_receivers(found: &[Watcher], default_after: Option<Duration>, elapsed_ms: i64) -> Vec<String> {
    found
        .iter()
        .filter(|w| w.waiting_after_ms(default_after).is_some_and(|after_ms| elapsed_ms >= after_ms))
        .map(|w| w.receiver.clone())
        .collect()
}

/// [`DEPTH_FADES_AFTER`] in milliseconds.
fn fade_ms() -> i64 {
    i64::try_from(DEPTH_FADES_AFTER.as_millis()).unwrap_or(i64::MAX)
}

/// The oldest prompt a session is waiting on.
struct Pending {
    request_id: String,
    created_ms: i64,
    question: bool,
    what: String,
}

/// Every pending permission prompt and question, oldest per session.
#[derive(Default)]
struct Prompts {
    permissions: HashMap<String, Pending>,
    questions: HashMap<String, Pending>,
}

impl Prompts {
    fn is_empty(&self) -> bool {
        self.permissions.is_empty() && self.questions.is_empty()
    }

    fn pending(drive: &Drive) -> Prompts {
        let mut prompts = Prompts::default();
        for prompt in drive.injections.host.permissions().all_pending() {
            let pending = Pending {
                request_id: prompt.request_id,
                created_ms: prompt.created_ms,
                question: false,
                what: prompt.title,
            };
            keep_oldest(&mut prompts.permissions, prompt.session_id, pending);
        }
        for asked in drive.injections.host.questions().all_pending() {
            let what = asked
                .questions
                .as_array()
                .and_then(|list| list.first())
                .and_then(|first| first.get("question"))
                .and_then(serde_json::Value::as_str)
                .unwrap_or("a question")
                .to_string();
            let pending = Pending {
                request_id: asked.request_id,
                created_ms: asked.created_ms,
                question: true,
                what,
            };
            keep_oldest(&mut prompts.questions, asked.session_id, pending);
        }
        prompts
    }

    /// The oldest prompt `(source, id)` waits on, of the kinds its provider asks.
    fn oldest(&self, drive: &Drive, source: Source, id: &str) -> Option<&Pending> {
        let caps = drive.providers.capabilities(source);
        [
            caps.permissions.then(|| self.permissions.get(id)).flatten(),
            caps.questions.then(|| self.questions.get(id)).flatten(),
        ]
        .into_iter()
        .flatten()
        .min_by_key(|p| (p.created_ms, p.request_id.as_str()))
    }
}

fn keep_oldest(map: &mut HashMap<String, Pending>, session: String, pending: Pending) {
    match map.get(&session) {
        Some(held) if (held.created_ms, held.request_id.as_str()) <= (pending.created_ms, pending.request_id.as_str()) => {}
        _ => {
            map.insert(session, pending);
        }
    }
}
