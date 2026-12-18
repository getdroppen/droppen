//! [`super::StuckNotices`]: a session is told once a window, whatever the
//! readings in between say of its reset, and the record stays bounded
//! without forgetting the windows still running.

use droppen_accounts::rotation::Near;
use droppen_sessions::account::LimitClass;

use super::{StuckNotices, STUCK_NOTICES_MAX};

const H: i64 = 3_600_000;
const NOW: i64 = 1_000 * H;

fn near(label: &str, resets_at_ms: Option<i64>) -> Near {
    Near {
        label: label.to_string(),
        class: LimitClass::Session,
        scope: "all".to_string(),
        used_percent: 96.0,
        resets_at_ms,
    }
}

#[test]
fn a_session_is_told_once_a_window() {
    let told = StuckNotices::default();
    let weekly = near("weekly", Some(NOW + 30 * H));
    assert!(told.first("s1", "acct-a", &weekly, NOW), "the first time");
    assert!(!told.first("s1", "acct-a", &weekly, NOW + 60_000), "the same window, a minute on");
    // A probe's reset time drifts by a second, and by minutes over a day.
    assert!(!told.first("s1", "acct-a", &near("weekly", Some(NOW + 30 * H + 1_000)), NOW));
    assert!(!told.first("s1", "acct-a", &near("weekly", Some(NOW + 30 * H - 10 * 60_000)), NOW));
    let drifted = near("weekly", Some(NOW + 30 * H - 20 * 60_000));
    assert!(!told.first("s1", "acct-a", &drifted, NOW), "drifting on, followed");

    // Two windows filling at once, the fuller one changing from reading to
    // reading: each is told once.
    let five = near("5h", Some(NOW + 2 * H));
    assert!(told.first("s1", "acct-a", &five, NOW), "the other window");
    for _ in 0..3 {
        assert!(!told.first("s1", "acct-a", &drifted, NOW));
        assert!(!told.first("s1", "acct-a", &five, NOW));
    }

    assert!(
        told.first("s1", "acct-a", &near("5h", Some(NOW + 7 * H)), NOW + 5 * H),
        "the next five-hour window"
    );
    assert!(told.first("s1", "acct-b", &weekly, NOW), "another account");
    assert!(told.first("s2", "acct-a", &weekly, NOW), "another session");
    let unknown = near("weekly (Gemini)", None);
    assert!(told.first("s1", "acct-a", &unknown, NOW));
    assert!(!told.first("s1", "acct-a", &unknown, NOW), "no reset either time");
}

/// Full, it lets go of windows that reset already, and only then of the one
/// told longest ago: never of everything at once.
#[test]
fn a_full_record_forgets_reset_windows_then_the_oldest() {
    let told = StuckNotices::default();
    let later = near("weekly", Some(NOW + 100 * H));
    assert!(told.first("kept", "acct", &later, NOW));
    for i in 1..STUCK_NOTICES_MAX as i64 {
        assert!(told.first(&format!("soon-{i}"), "acct", &near("5h", Some(NOW + H)), NOW + i));
    }
    // Past those resets: room is made from them alone.
    assert!(told.first("new", "acct", &later, NOW + 2 * H));
    assert!(!told.first("kept", "acct", &later, NOW + 2 * H), "a window still running is remembered");
    assert!(!told.first("new", "acct", &later, NOW + 2 * H));

    for i in 1..STUCK_NOTICES_MAX as i64 - 1 {
        assert!(told.first(&format!("late-{i}"), "acct", &later, NOW + 2 * H + i));
    }
    // Nothing reset: the one told longest ago goes, and it alone.
    assert!(told.first("newest", "acct", &later, NOW + 3 * H));
    assert!(told.first("kept", "acct", &later, NOW + 3 * H), "the oldest was let go");
    assert!(!told.first("late-5", "acct", &later, NOW + 3 * H), "the rest are still there");
    assert!(!told.first("newest", "acct", &later, NOW + 3 * H));
}
