//! A reset said as a time from now: `Resets in 115h46m36s`.

use chrono::{FixedOffset, TimeZone};

use super::*;

fn now() -> DateTime<FixedOffset> {
    FixedOffset::east_opt(9 * 3600)
        .unwrap()
        .with_ymd_and_hms(2026, 12, 18, 8, 26, 40)
        .single()
        .unwrap()
}

fn until(text: &str) -> Option<i64> {
    read_text_at(text, None, &now(), Some("Asia/Tokyo")).and_then(|verdict| verdict.until_ms)
}

const H: i64 = 3_600_000;
const M: i64 = 60_000;
const S: i64 = 1_000;

#[test]
fn every_shape_of_a_duration_is_counted_from_now() {
    let at = now().timestamp_millis();
    for (text, after) in [
        ("Individual quota reached. Resets in 115h46m36s.", 115 * H + 46 * M + 36 * S),
        ("Individual quota reached. Resets in 45m12s.", 45 * M + 12 * S),
        ("Individual quota reached. Resets in 2h5m.", 2 * H + 5 * M),
        ("Individual quota reached. Resets in 2h5m0s", 2 * H + 5 * M),
        ("Individual quota reached. Resets in 30s.", 30 * S),
        ("Individual quota reached. Resets in 1.5s.", 1_500),
        ("Individual quota reached. Resets in 500ms.", 500),
        ("Individual quota reached. Resets in 1d2h.", 26 * H),
        ("Quota reached; resets in 2 hours 5 minutes", 2 * H + 5 * M),
        ("Quota reached; resets in 3 hrs, 4 mins and 5 secs", 3 * H + 4 * M + 5 * S),
    ] {
        assert_eq!(until(text), Some(at + after), "{text}");
    }
}

#[test]
fn a_duration_it_cannot_read_reads_as_none() {
    for text in [
        "Individual quota reached. Resets in 3 months.",
        "Individual quota reached. Resets in a while.",
        "Individual quota reached. Resets in 5.",
        "Individual quota reached.",
    ] {
        assert_eq!(until(text), None, "{text}");
    }
    // `resets in` is not `resets <time>`, nor the other way round.
    assert_eq!(
        until("You've hit your session limit · resets 2:30am (Asia/Tokyo)"),
        Some(
            FixedOffset::east_opt(9 * 3600)
                .unwrap()
                .with_ymd_and_hms(2026, 12, 19, 2, 30, 0)
                .single()
                .unwrap()
                .timestamp_millis()
        )
    );
}

/// A limit-shaped sentence that says when it resets, in so many hours, is a
/// usage window, as one that names the clock time is; without one it stays
/// `other`, which rotates nothing.
#[test]
fn a_limit_with_a_reset_in_is_a_usage_window() {
    assert_eq!(
        classify(
            "⚠ Individual quota reached. Please upgrade your subscription to increase your limits. Resets in 115h46m36s.",
            None
        ),
        Some(LimitClass::Session)
    );
    assert_eq!(classify("Limit reached · resets in 2h", None), Some(LimitClass::Session));
    assert_eq!(classify("quota exhausted", None), Some(LimitClass::Other));
    assert_eq!(classify("context window: 429 tokens used, resets in 5h", None), None, "exclusions first");
}
