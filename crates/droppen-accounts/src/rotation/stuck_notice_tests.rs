//! [`super::ahead_stuck_notice`]: what a session is told when its account is
//! about to run out and nothing in the pool has room for it.

use droppen_sessions::account::LimitClass;

use super::{ahead_stuck_notice, Near};

fn near(class: LimitClass, scope: &str, used: f64) -> Near {
    Near {
        label: String::new(),
        class,
        scope: scope.to_string(),
        used_percent: used,
        resets_at_ms: None,
    }
}

#[test]
fn the_stuck_notice_says_how_full_the_window_is_that_it_stays_and_when_it_resets() {
    assert_eq!(
        ahead_stuck_notice("A", &near(LimitClass::Session, "all", 96.0), Some("23:10")),
        "A 的 5 小时额度已用 96%，没有余量足够的账号可以提前切换，继续使用 A（23:10 重置）"
    );
    assert_eq!(
        ahead_stuck_notice("ada@work", &near(LimitClass::Weekly, "gemini", 95.6), Some("12月23日 04:13")),
        "ada@work 的 Gemini 每周额度已用 96%，没有余量足够的账号可以提前切换，继续使用 ada@work（12月23日 04:13 重置）"
    );
    assert_eq!(
        ahead_stuck_notice("A", &near(LimitClass::Weekly, "all", 99.9), None),
        "A 的每周额度已用 100%，没有余量足够的账号可以提前切换，继续使用 A",
        "no reset time, no clause"
    );
}
