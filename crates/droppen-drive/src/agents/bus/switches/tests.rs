use super::*;

/// A session's refusals are counted from its first one on, for a minute; then
/// they are kept again, up to the same number.
#[test]
fn a_sessions_refusals_are_kept_again_a_minute_after_its_first() {
    let bus = AgentsBus::default();
    let first = Instant::now();
    let refuse = |after: Duration| bus.note_refusal("claude/a", first + after);
    for window in [Duration::ZERO, REFUSAL_WINDOW] {
        for count in 0..REFUSALS_KEPT {
            assert_eq!(refuse(window), RefusalRecord::Refusal, "refusal {count} of the window at {window:?}");
        }
        assert_eq!(refuse(window), RefusalRecord::LimitReached, "{window:?}");
        // To the end of the minute, however often it asks.
        let last = window + REFUSAL_WINDOW - Duration::from_millis(1);
        assert_eq!(refuse(last), RefusalRecord::Nothing, "{window:?}");
    }
    assert_eq!(
        bus.note_refusal("claude/b", first + REFUSAL_WINDOW),
        RefusalRecord::Refusal,
        "another session's"
    );
}

/// Two requests may be counted in the other order than they came: one from
/// before the window began belongs to it.
#[test]
fn a_refusal_from_before_the_window_began_counts_in_it() {
    let bus = AgentsBus::default();
    let earlier = Instant::now();
    let began = earlier + Duration::from_secs(1);
    for _ in 0..REFUSALS_KEPT {
        assert_eq!(bus.note_refusal("claude/a", began), RefusalRecord::Refusal);
    }
    assert_eq!(bus.note_refusal("claude/a", earlier), RefusalRecord::LimitReached);
    assert_eq!(bus.note_refusal("claude/a", began), RefusalRecord::Nothing);
}
