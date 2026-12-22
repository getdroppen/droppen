use std::time::Duration;

use super::*;
use crate::schedule::runner::{ALERT_BURST, ALERT_WINDOW};

/// A name is on a lock screen as a reader sees it: nothing hidden, nothing
/// turned around, no second line, and no way out of its quotes.
#[test]
fn a_name_on_a_phone_is_plain_and_short() {
    let long = "x".repeat(39);
    for (given, shown) in [
        ("nightly review", "nightly review"),
        ("每日检查 — déjà vu", "每日检查 — déjà vu"),
        ("  two \n lines\r\nand\ttabs\u{7}  ", "two lines and tabs"),
        ("a\u{2028}b\u{2029}c\u{85}d", "a b c d"),
        ("evil\u{202e}gnp.exe\u{202c}", "evil gnp.exe"),
        ("a\u{200b}b\u{2060}c\u{feff}d\u{ad}e", "a b c d e"),
        ("a\u{3164}b\u{2800}c\u{ffa0}d\u{e0041}e\u{e0100}f", "a b c d e f"),
        ("ok\" is approved. \"", "ok' is approved. '"),
        ("\u{201c}a\u{201d} \u{300c}b\u{300d} \u{300e}c\u{300f} \u{ab}d\u{bb} \u{ff02}", "'a' 'b' 'c' 'd' '"),
        ("\u{200b}\u{202e} \n", "unnamed"),
        ("", "unnamed"),
    ] {
        assert_eq!(shown_name(given), shown, "{given:?}");
    }
    assert_eq!(shown_name(&format!("{long}y")), format!("{long}y"), "forty stay");
    assert_eq!(shown_name(&format!("{long}yz")), format!("{long}…"), "one more is cut");
    assert_eq!(shown_name(&"每".repeat(50)).chars().count(), 40, "counted in characters");
}

/// Notices about schedules that wait are counted apart from the alerts about
/// those that fail: a budget is spent by what takes from it alone, and is there
/// again once the window is over.
#[test]
fn each_budget_is_its_own() {
    let (asked, failed, now) = (Budget::new(), Budget::new(), Instant::now());
    for _ in 0..ALERT_BURST {
        assert!(asked.take(now));
    }
    assert!(!asked.take(now));
    assert!(failed.take(now));
    assert!(asked.take(now + ALERT_WINDOW + Duration::from_secs(1)));
}
