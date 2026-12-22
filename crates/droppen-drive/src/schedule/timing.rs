//! When a schedule fires, and what the runner does about a time that came.
//!
//! Pure: two instants and a definition in, an answer out, so every boundary
//! that decides whether a session starts is asserted without a clock, a
//! database or a CLI.
//!
//! # Late, missed and made up
//!
//! A time that came up to [`LATE_GRACE`] ago is on time: the loop ticks every
//! five seconds, and a laptop that slept for half a minute or a machine under a
//! heavy build should not cost anyone their run. Past that the run is being
//! made up rather than made, and the schedule's `missed` rule decides:
//!
//! * `skip` — record that it was missed and wait for the next time. The
//!   default for a recurring schedule, for the reason it always was: a
//!   nine-in-the-morning review that arrives at four in the afternoon answers
//!   a question about a morning that is over, and a machine back from a
//!   weekend would otherwise start a burst of CLIs at once.
//! * `run_once` — run once now, if the time is less than [`CATCH_UP_WINDOW`]
//!   old, and say how late. The default for a one-shot, which has no next
//!   time: a reminder or a check set for a moment the server slept through is
//!   otherwise silently gone. A recurring schedule that asks for it makes up
//!   only its newest missed time, once, and nothing at all once its end has
//!   gone by.
//!
//! The same decision runs at startup and on every tick, so a server that comes
//! back within the grace of a time still honours it. It cannot run it twice:
//! the next time is written down before anything fires.
//!
//! # Jitter
//!
//! A schedule may ask for up to [`MAX_JITTER_SECONDS`]. Each one is moved by a
//! fixed amount within that, read from its id: the same every time, so the
//! next run the routes show is the one that happens, and different from its
//! neighbours', so a dozen schedules on `0 * * * *` do not all start their CLIs
//! in the same second. A one-shot is never moved: its moment was asked for.

use std::time::{Duration, SystemTime};

use super::cron;
use super::model::{ScheduleMissed, ScheduleTrigger};
use droppen_base::time::parse_iso;

/// How late a time may be and still be on time.
pub(crate) const LATE_GRACE: Duration = Duration::from_secs(5 * 60);

/// How old a missed time may be and still be made up, for a `run_once`
/// schedule: a day covers a restart, a machine shut overnight and a lid closed
/// over a weekend's first night, and past it a reminder or a check is more
/// likely to mislead than to help.
pub(crate) const CATCH_UP_WINDOW: Duration = Duration::from_secs(24 * 3600);

/// The largest jitter a schedule may ask for, in seconds.
pub(crate) const MAX_JITTER_SECONDS: u32 = 900;

/// How many occurrences the search for the newest missed one walks, at most.
/// The search starts at the edge of [`CATCH_UP_WINDOW`], and a day of a
/// once-a-minute schedule is 1440, so this is a guard and not a limit.
const MAX_CATCH_UP_STEPS: usize = 2_000;

/// How far a schedule's runs are moved after their time.
pub(crate) fn jitter_offset(id: &str, jitter_seconds: u32) -> Duration {
    let jitter = jitter_seconds.min(MAX_JITTER_SECONDS);
    if jitter == 0 {
        return Duration::ZERO;
    }
    // The first four bytes of a uuid, which are random; anything else that
    // ended up as an id is hashed instead.
    let hex: String = id.chars().filter(|c| c.is_ascii_hexdigit()).take(8).collect();
    let seed = match (hex.len(), u32::from_str_radix(&hex, 16)) {
        (8, Ok(seed)) => seed,
        _ => fnv1a(id),
    };
    Duration::from_secs(u64::from(seed % (jitter + 1)))
}

/// FNV-1a, for an id that is not a uuid: stable across builds and platforms,
/// which `std`'s hasher is not.
fn fnv1a(text: &str) -> u32 {
    text.bytes()
        .fold(0x811c_9dc5_u32, |hash, byte| (hash ^ u32::from(byte)).wrapping_mul(0x0100_0193))
}

/// A one-shot's moment, if it is a readable RFC 3339 time with an offset.
pub(crate) fn moment(at: &str) -> Option<SystemTime> {
    parse_iso(at.trim())
}

/// The first time `trigger` fires strictly after `now`, `offset` included.
///
/// A one-shot's moment when it is still ahead, and `None` once it is not: it
/// has no time after the one it had.
pub(crate) fn next_after(trigger: &ScheduleTrigger, offset: Duration, now: SystemTime) -> Option<SystemTime> {
    match trigger {
        ScheduleTrigger::Cron(expr) => {
            // The first occurrence after `now - offset`, moved by `offset`, is
            // the first moved occurrence after `now`.
            let base = cron::next_occurrence(expr, now.checked_sub(offset)?)?;
            Some(base + offset)
        }
        ScheduleTrigger::At(at) => moment(at).filter(|at| *at > now),
    }
}

/// What a tick does about a schedule whose stored next time is `next_run`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Due {
    /// The time has not come.
    NotYet,
    /// It came within the grace: run, for that time.
    OnTime {
        /// The time it is for.
        scheduled_for: SystemTime,
        /// How late it is.
        late: Duration,
    },
    /// It went by, and is made up once.
    CatchUp {
        /// The newest missed time, which the run is for.
        scheduled_for: SystemTime,
        /// How late it is.
        late: Duration,
    },
    /// It went by and is not made up.
    Missed {
        /// The time that went by.
        scheduled_for: SystemTime,
        /// How late it is.
        late: Duration,
    },
    /// It came after the schedule's end, which it never runs past.
    Expired,
}

/// The tick's whole decision about one schedule, which ends at `expires` if
/// it has an end.
pub(crate) fn decide(
    trigger: &ScheduleTrigger,
    offset: Duration,
    next_run: SystemTime,
    missed: ScheduleMissed,
    expires: Option<SystemTime>,
    now: SystemTime,
) -> Due {
    // `duration_since` errs when the time is still ahead, the common case.
    let Ok(late) = now.duration_since(next_run) else {
        return Due::NotYet;
    };
    if expires.is_some_and(|end| next_run > end) {
        return Due::Expired;
    }
    if late <= LATE_GRACE {
        return Due::OnTime {
            scheduled_for: next_run,
            late,
        };
    }
    // Made up only while the schedule has not ended: one whose end went by
    // while the server was down is over, and a run now would be past it.
    if missed == ScheduleMissed::RunOnce && expires.is_none_or(|end| now <= end) {
        let newest = newest_due(trigger, offset, next_run, now);
        let late = now.duration_since(newest).unwrap_or_default();
        if late <= CATCH_UP_WINDOW {
            return Due::CatchUp { scheduled_for: newest, late };
        }
    }
    Due::Missed {
        scheduled_for: next_run,
        late,
    }
}

/// The newest time `trigger` was due at or before `now`, starting from
/// `first`, which was.
///
/// Only a time inside [`CATCH_UP_WINDOW`] of `now` can be made up, so the walk
/// starts at the window's edge when `first` is older: a once-a-minute schedule
/// a week behind is then a day of steps, not a week of them. The expression is
/// parsed once for the whole walk.
fn newest_due(trigger: &ScheduleTrigger, offset: Duration, first: SystemTime, now: SystemTime) -> SystemTime {
    let ScheduleTrigger::Cron(expr) = trigger else {
        // A one-shot has no time after its own.
        return first;
    };
    let Ok(parsed) = cron::parse(expr) else {
        return first;
    };
    // A second before the edge, so a time on the edge itself is found: the
    // search asks for the time strictly after.
    let edge = now.checked_sub(CATCH_UP_WINDOW + Duration::from_secs(1));
    let mut cursor = edge.map_or(first, |edge| edge.max(first));
    let mut newest = first;
    for _ in 0..MAX_CATCH_UP_STEPS {
        // The first occurrence after `cursor - offset`, moved by `offset`, is
        // the first moved occurrence after `cursor`.
        let next = cursor
            .checked_sub(offset)
            .and_then(|from| cron::next_of(&parsed, from))
            .map(|next| next + offset);
        match next {
            Some(next) if next <= now => {
                newest = next;
                cursor = next;
            }
            _ => break,
        }
    }
    newest
}

#[cfg(test)]
mod tests {
    use super::*;
    use droppen_base::time::iso8601;

    // The numbers as they were agreed, written out rather than read from the
    // constants, so that changing one turns these tests red.
    const FIVE_MINUTES: Duration = Duration::from_secs(5 * 60);
    const A_DAY: Duration = Duration::from_secs(24 * 3600);

    fn cron(expr: &str) -> ScheduleTrigger {
        ScheduleTrigger::Cron(expr.into())
    }

    #[test]
    fn a_time_ahead_is_not_due() {
        let now = SystemTime::now();
        assert_eq!(
            decide(
                &cron("* * * * *"),
                Duration::ZERO,
                now + Duration::from_secs(30),
                ScheduleMissed::Skip,
                None,
                now
            ),
            Due::NotYet
        );
    }

    #[test]
    fn the_grace_is_inside_and_a_second_past_it_is_missed() {
        let now = SystemTime::now();
        let trigger = cron("0 9 * * *");
        let on_time = |at| matches!(decide(&trigger, Duration::ZERO, at, ScheduleMissed::Skip, None, now), Due::OnTime { .. });
        assert!(on_time(now), "exactly due is due");
        assert!(on_time(now - FIVE_MINUTES), "the grace itself is inside");
        assert_eq!(
            decide(
                &trigger,
                Duration::ZERO,
                now - FIVE_MINUTES - Duration::from_secs(1),
                ScheduleMissed::Skip,
                None,
                now
            ),
            Due::Missed {
                scheduled_for: now - FIVE_MINUTES - Duration::from_secs(1),
                late: FIVE_MINUTES + Duration::from_secs(1)
            }
        );
    }

    #[test]
    fn a_one_shot_is_made_up_within_a_day_and_not_after() {
        let now = SystemTime::now();
        let at = now - Duration::from_secs(3 * 3600);
        let trigger = ScheduleTrigger::At(iso8601(at));
        assert_eq!(
            decide(&trigger, Duration::ZERO, at, ScheduleMissed::RunOnce, None, now),
            Due::CatchUp {
                scheduled_for: at,
                late: Duration::from_secs(3 * 3600)
            }
        );
        let at = now - A_DAY;
        assert!(
            matches!(
                decide(&ScheduleTrigger::At(iso8601(at)), Duration::ZERO, at, ScheduleMissed::RunOnce, None, now),
                Due::CatchUp { .. }
            ),
            "the window itself is inside"
        );
        let at = now - A_DAY - Duration::from_secs(1);
        assert!(matches!(
            decide(&ScheduleTrigger::At(iso8601(at)), Duration::ZERO, at, ScheduleMissed::RunOnce, None, now),
            Due::Missed { .. }
        ));
        let at = now - Duration::from_secs(3 * 3600);
        assert!(
            matches!(
                decide(&ScheduleTrigger::At(iso8601(at)), Duration::ZERO, at, ScheduleMissed::Skip, None, now),
                Due::Missed { .. }
            ),
            "`missed=skip` is never made up"
        );
    }

    /// A recurring schedule that makes up a gap makes up only its newest time,
    /// and the lateness it reports is that time's, not the first one's.
    #[test]
    fn a_recurring_catch_up_is_for_the_newest_missed_time() {
        let now = SystemTime::now();
        let first = cron::next_occurrence("*/10 * * * *", now - Duration::from_secs(3 * 3600)).expect("an occurrence");
        let Due::CatchUp { scheduled_for, late } = decide(&cron("*/10 * * * *"), Duration::ZERO, first, ScheduleMissed::RunOnce, None, now) else {
            panic!("a run_once schedule is made up");
        };
        assert!(scheduled_for > first);
        assert!(
            late <= Duration::from_secs(10 * 60),
            "the newest missed time is within one interval of now"
        );
        assert!(scheduled_for <= now);
    }

    /// A schedule whose end went by while the server was down makes nothing
    /// up, and a time that came after its end is not run at all.
    #[test]
    fn a_schedule_past_its_end_makes_nothing_up() {
        let now = SystemTime::now();
        let trigger = cron("*/10 * * * *");
        let first = cron::next_occurrence("*/10 * * * *", now - Duration::from_secs(3 * 3600)).expect("an occurrence");
        let ended = first + Duration::from_secs(3600);
        assert_eq!(
            decide(&trigger, Duration::ZERO, first, ScheduleMissed::RunOnce, Some(ended), now),
            Due::Missed {
                scheduled_for: first,
                late: now.duration_since(first).expect("behind")
            }
        );
        let ahead = now + Duration::from_secs(3600);
        assert!(
            matches!(
                decide(&trigger, Duration::ZERO, first, ScheduleMissed::RunOnce, Some(ahead), now),
                Due::CatchUp { .. }
            ),
            "an end still ahead makes up as any schedule does"
        );
        assert_eq!(
            decide(
                &trigger,
                Duration::ZERO,
                ended + Duration::from_secs(60),
                ScheduleMissed::RunOnce,
                Some(ended),
                now
            ),
            Due::Expired
        );
        assert_eq!(
            decide(
                &trigger,
                Duration::ZERO,
                now - Duration::from_secs(60),
                ScheduleMissed::Skip,
                Some(ended),
                now
            ),
            Due::Expired,
            "nor on time"
        );
    }

    /// The search for the newest missed time starts a day back, so a
    /// schedule that fell a week behind still finds it.
    #[test]
    fn a_catch_up_a_week_behind_finds_the_newest_time() {
        let now = SystemTime::now();
        let first = cron::next_occurrence("* * * * *", now - 7 * A_DAY).expect("an occurrence");
        let Due::CatchUp { late, .. } = decide(&cron("* * * * *"), Duration::ZERO, first, ScheduleMissed::RunOnce, None, now) else {
            panic!("a run_once schedule is made up");
        };
        assert!(late <= Duration::from_secs(60), "{late:?}");
    }

    #[test]
    fn a_jitter_offset_is_fixed_within_its_bound_and_differs_between_ids() {
        let a = "3f2a9c10-0000-4000-8000-000000000000";
        let b = "9b01e7c4-0000-4000-8000-000000000000";
        assert_eq!(jitter_offset(a, 0), Duration::ZERO);
        assert_eq!(jitter_offset(a, 300), jitter_offset(a, 300), "the same every time");
        assert_ne!(jitter_offset(a, 900), jitter_offset(b, 900));
        for id in [a, b, "not-a-uuid", ""] {
            assert!(jitter_offset(id, 300) <= Duration::from_secs(300), "{id}");
        }
        assert!(jitter_offset(a, 5_000) <= Duration::from_secs(u64::from(MAX_JITTER_SECONDS)), "capped");
        assert_eq!(
            jitter_offset(a, 300),
            Duration::from_secs(u64::from(0x3f2a_9c10_u32 % 301)),
            "the first four bytes of the id"
        );
    }

    #[test]
    fn a_moved_occurrence_is_after_now_and_moved_by_the_offset() {
        let now = SystemTime::now();
        let offset = Duration::from_secs(137);
        let next = next_after(&cron("* * * * *"), offset, now).expect("a next time");
        assert!(next > now);
        assert!(next <= now + Duration::from_secs(60) + offset);
        let base = next - offset;
        let secs = base.duration_since(SystemTime::UNIX_EPOCH).expect("after the epoch").as_secs();
        assert_eq!(secs % 60, 0, "the unmoved time is on a minute");
    }

    #[test]
    fn a_one_shot_has_its_moment_while_it_is_ahead_and_none_after() {
        let now = SystemTime::now();
        let ahead = ScheduleTrigger::At(iso8601(now + Duration::from_secs(60)));
        assert!(next_after(&ahead, Duration::ZERO, now).is_some());
        let gone = ScheduleTrigger::At(iso8601(now - Duration::from_secs(60)));
        assert_eq!(next_after(&gone, Duration::ZERO, now), None);
        assert_eq!(moment("2027-03-12 09:00"), None, "a time with no offset is not a moment");
        assert!(moment("2027-03-12T09:00:00+08:00").is_some());
    }
}
