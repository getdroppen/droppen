use super::*;
use chrono::FixedOffset;

const NOW: i64 = 1_790_000_000_000;
const MINUTE: i64 = 60_000;

/// A database exactly as the release before this one left it: the ladder up
/// to `at`, and `user_version` to match (as in `droppen_instance::db`'s
/// own migration tests).
fn database_at(path: &std::path::Path, at: usize) -> rusqlite::Connection {
    let conn = rusqlite::Connection::open(path).expect("open");
    for step in &droppen_instance::db::SCHEMA[..at] {
        conn.execute_batch(step).expect("a step this binary already shipped");
    }
    conn.pragma_update(None, "user_version", at as i64).expect("version");
    conn
}

/// Step 9 gives the rotation log its trigger, and a row the previous
/// release wrote reads back as the limit it was.
#[test]
fn a_database_at_step_eight_gains_the_rotation_trigger_and_old_rows_read_as_limits() {
    use crate::rotation::RotationLog;
    use droppen_instance::db::{Db, SCHEMA};
    use droppen_sessions::account::RotationTrigger;
    let dir = tempfile::tempdir().expect("tempdir");
    let path = dir.path().join("state.db");
    {
        let conn = database_at(&path, 8);
        conn.execute(
            "INSERT INTO session_rotations
                     (session_id, at_ms, from_account, from_label, to_account, to_label,
                      class, scope, until_ms, interrupted_tasks, outcome)
                 VALUES ('s', 1, 'a', 'A', 'b', 'B', 'session', 'all', NULL, 0, 'switched')",
            [],
        )
        .expect("a rotation the previous release wrote");
    }
    let db = std::sync::Arc::new(Db::open(&path));
    assert_eq!(db.user_version(), SCHEMA.len() as i64);
    let latest = RotationLog::new(db).latest("s").expect("the old row reads back");
    assert_eq!(latest.trigger, RotationTrigger::Limit);
    assert_eq!(latest.used_percent, None);
    assert_eq!(latest.to.label, "B");
}

fn window(label: &str, used: f64, read_ago_min: i64) -> Window {
    Window {
        label: label.to_string(),
        used_percent: used,
        resets_at_ms: Some(NOW + 60 * MINUTE),
        read_at_ms: Some(NOW - read_ago_min * MINUTE),
    }
}

fn account(id: &str, windows: Vec<Window>) -> PoolAccount {
    PoolAccount {
        id: id.to_string(),
        label: format!("{id}@example"),
        kind: crate::store::AccountKind::OauthToken,
        in_pool: true,
        resting: Vec::new(),
        windows,
        unavailable: false,
    }
}

fn fresh(id: &str, five_hour: f64, weekly: f64) -> PoolAccount {
    account(id, vec![window("5h", five_hour, 2), window("weekly", weekly, 2)])
}

#[test]
fn a_whole_account_limit_switches_now_and_a_family_limit_waits() {
    assert_eq!(wait_policy("all"), Wait::Now);
    assert_eq!(wait_policy("fable"), Wait::ForBackground);
    assert_eq!(wait_policy("opus"), Wait::ForBackground);
}

#[test]
fn the_cap_stops_a_chain_after_three_switches() {
    let some = vec!["b".to_string(), "c".to_string()];
    assert_eq!(plan(0, &some), Plan::Switch("b".into()));
    assert_eq!(plan(2, &some), Plan::Switch("b".into()), "the third switch still happens");
    assert_eq!(plan(3, &some), Plan::CapReached, "a fourth does not, however many accounts are free");
    assert_eq!(plan(0, &[]), Plan::NoCandidate);
    assert_eq!(plan(3, &[]), Plan::CapReached, "the cap is the better explanation");
}

/// The ordering, all five groups at once.
#[test]
fn candidates_come_fresh_by_headroom_then_unread_then_spent() {
    let mut resting_all = fresh("resting-all", 1.0, 1.0);
    resting_all.resting = vec!["all".into()];
    let mut resting_fable = fresh("resting-fable", 1.0, 1.0);
    resting_fable.resting = vec!["fable".into()];
    let mut resting_opus = fresh("resting-opus", 50.0, 50.0);
    resting_opus.resting = vec!["opus".into()];
    let mut outside = fresh("outside", 0.0, 0.0);
    outside.in_pool = false;
    let pool = vec![
        fresh("current", 0.0, 0.0),
        account("stale", vec![window("5h", 10.0, 45), window("weekly", 10.0, 45)]),
        fresh("tight", 20.0, 90.0),
        resting_all,
        fresh("spent", 98.0, 10.0),
        account("unread", Vec::new()),
        resting_fable,
        fresh("roomy", 30.0, 40.0),
        outside,
        resting_opus,
    ];
    assert_eq!(
        PoolView::new(&pool, Some("fable"), NOW).candidates("current"),
        vec!["roomy", "resting-opus", "tight", "stale", "unread", "spent"],
        "roomy has 60 % left in its tightest window, resting-opus 50 %, tight 10 %; \
             an opus rest does not stop a fable session; stale and unread keep list order; spent goes last"
    );
    assert_eq!(
        PoolView::new(&pool, Some("opus"), NOW).candidates("current"),
        vec!["resting-fable", "roomy", "tight", "stale", "unread", "spent"],
        "the same pool for an opus session: now the fable rest is the one that does not count, \
             and with 99 % left that account leads"
    );
}

/// The family's own weekly window counts when there is one, and a window
/// whose reset has passed is empty however full it was read.
#[test]
fn the_familys_window_counts_and_a_reset_window_is_empty() {
    let mut fable_spent = fresh("fable-spent", 10.0, 10.0);
    fable_spent.windows.push(window("weekly (Fable)", 99.0, 2));
    let mut reset = fresh("reset", 10.0, 10.0);
    reset.windows[0] = Window {
        resets_at_ms: Some(NOW - MINUTE),
        ..window("5h", 100.0, 2)
    };
    let pool = vec![fable_spent, reset];
    assert_eq!(PoolView::new(&pool, Some("fable"), NOW).candidates("x"), vec!["reset", "fable-spent"]);
    assert_eq!(
        PoolView::new(&pool, Some("sonnet"), NOW).candidates("x"),
        vec!["fable-spent", "reset"],
        "the fable window is nothing to a sonnet session"
    );
}

/// A family nobody can name is kept off every family's rest, and a
/// whole-account rest stays what it was.
#[test]
fn an_unknown_family_is_kept_off_any_family_rest() {
    assert!(rest_covers("fable", None));
    assert!(rest_covers("all", None));
    assert!(rest_covers("fable", Some("fable")));
    assert!(!rest_covers("fable", Some("opus")));

    let mut fable = fresh("fable-resting", 1.0, 1.0);
    fable.resting = vec!["fable".into()];
    let pool = vec![fable, fresh("free", 50.0, 50.0)];
    assert_eq!(
        PoolView::new(&pool, None, NOW).candidates("x"),
        vec!["free"],
        "an unknown model might be the resting one"
    );
    assert_eq!(PoolView::new(&pool, Some("opus"), NOW).candidates("x"), vec!["fable-resting", "free"]);
}

/// A binding set by hand while the process was still on the old account
/// is where the session goes — unless that account is resting too.
#[test]
fn a_manual_binding_wins_unless_it_is_resting_too() {
    let mut spent = fresh("bound-resting", 1.0, 1.0);
    spent.resting = vec!["all".into()];
    let pool = vec![fresh("first", 1.0, 1.0), fresh("bound", 80.0, 80.0), spent];
    let view = PoolView::new(&pool, None, NOW);
    assert_eq!(
        view.choose("from", Some("bound"), 0),
        Plan::Switch("bound".into()),
        "no search: the person already chose"
    );
    assert_eq!(view.choose("from", Some("bound-resting"), 0), Plan::Switch("first".into()));
    assert_eq!(view.choose("from", Some("from"), 0), Plan::Switch("first".into()), "not rebound");
    assert_eq!(view.choose("from", Some("bound"), 3), Plan::CapReached, "and the cap still holds");
}

#[test]
fn a_resting_default_is_swapped_for_the_first_free_account() {
    let mut default = fresh("default", 100.0, 10.0);
    default.resting = vec!["all".into()];
    let pool = vec![default.clone(), fresh("b", 10.0, 10.0)];
    assert_eq!(PoolView::new(&pool, Some("fable"), NOW).default_for_new_session("default", None), "b");

    let mut fable_only = default.clone();
    fable_only.resting = vec!["fable".into()];
    let pool = vec![fable_only, fresh("b", 10.0, 10.0)];
    assert_eq!(PoolView::new(&pool, Some("fable"), NOW).default_for_new_session("default", None), "b");
    assert_eq!(
        PoolView::new(&pool, Some("opus"), NOW).default_for_new_session("default", None),
        "default",
        "a fable rest is no reason to move an opus session"
    );

    let alone = vec![default.clone()];
    assert_eq!(
        PoolView::new(&alone, None, NOW).default_for_new_session("default", None),
        "default",
        "nowhere to go: stay"
    );

    let mut outside = default;
    outside.in_pool = false;
    let pool = vec![outside, fresh("b", 10.0, 10.0)];
    assert_eq!(
        PoolView::new(&pool, None, NOW).default_for_new_session("default", None),
        "default",
        "a default outside the pool is the user's to change"
    );
}

fn tokyo(y: i32, mo: u32, d: u32, h: u32, mi: u32) -> DateTime<FixedOffset> {
    FixedOffset::east_opt(9 * 3600)
        .unwrap()
        .with_ymd_and_hms(y, mo, d, h, mi, 0)
        .single()
        .unwrap()
}

#[test]
fn a_reset_time_reads_as_a_clock_a_tomorrow_or_a_date() {
    let now = tokyo(2026, 9, 29, 18, 0);
    let at = |d, h, mi| Some(tokyo(2026, 9, d, h, mi).timestamp_millis());
    assert_eq!(until_text(at(29, 23, 10), &now).as_deref(), Some("23:10"));
    assert_eq!(until_text(at(30, 7, 0), &now).as_deref(), Some("明天 07:00"));
    assert_eq!(
        until_text(Some(tokyo(2026, 10, 3, 7, 0).timestamp_millis()), &now).as_deref(),
        Some("10月3日 07:00")
    );
    assert_eq!(until_text(None, &now), None);
}

#[test]
fn the_continuation_says_what_happened_and_asks_to_carry_on() {
    let text = continuation_prompt("ada@work", "ada@home", &reason(LimitClass::Session, "all"), Some("23:10"), &[]);
    assert_eq!(
        text,
        "[Droppen] 这个会话已从账号 ada@work 自动切换到 ada@home：ada@work 的 5 小时额度用完，23:10 恢复。上一条消息因此没有完成，请从中断处继续。"
    );

    let text = continuation_prompt("a", "b", &reason(LimitClass::Weekly, "fable"), None, &[]);
    assert_eq!(
        text, "[Droppen] 这个会话已从账号 a 自动切换到 b：a 的 Fable 每周额度用完。上一条消息因此没有完成，请从中断处继续。",
        "no reset time, no clause"
    );
    let text = continuation_prompt("a", "b", &reason(LimitClass::Auth, "all"), None, &[]);
    assert!(text.contains("a 的登录凭据失效。"), "{text}");

    // And when nothing moved, but the account's own limit lifted.
    assert_eq!(
        resumed_prompt("ada@work"),
        "[Droppen] 账号 ada@work 的额度已恢复。上一条消息因额度用完没有完成，请从中断处继续。"
    );
}

#[test]
fn interrupted_tasks_are_listed_one_per_line_with_their_output() {
    let tasks = [
        Interrupted {
            description: "跑完整测试".into(),
            output: Some("/tmp/claude-501/p/s/tasks/b1.output".into()),
        },
        Interrupted {
            description: "Review the diff".into(),
            output: None,
        },
    ];
    let text = continuation_prompt("a", "b", &reason(LimitClass::Session, "all"), Some("23:10"), &tasks);
    let (head, tail) = text.split_once("\n\n").expect("the task list is its own paragraph");
    assert!(head.ends_with("请从中断处继续。"), "{head}");
    assert_eq!(
        tail,
        "以下后台子任务被中断，请检查它们的输出后按需重新派发：\n- 跑完整测试（输出：/tmp/claude-501/p/s/tasks/b1.output）\n- Review the diff"
    );
}

#[test]
fn the_notification_names_both_accounts_or_says_there_was_nowhere_to_go() {
    let why = reason(LimitClass::Session, "all");
    assert_eq!(
        notice(RotationOutcome::Switched, "ada@work", "ada@home", &why, Some("23:10")),
        "已从 ada@work 切到 ada@home（5 小时额度用完，23:10 恢复）"
    );
    assert_eq!(
        notice(RotationOutcome::NoCandidate, "ada@work", "ada@work", &why, Some("23:10")),
        "ada@work 的 5 小时额度用完，没有可切换的账号（23:10 恢复）"
    );
    assert_eq!(
        notice(RotationOutcome::CapReached, "c", "c", &reason(LimitClass::Credit, "all"), None),
        "c 的余额不足，已连续自动切换 3 次，不再切换"
    );
}

fn decision(session: &str, n: i64) -> Decision {
    Decision {
        session_id: session.to_string(),
        at_ms: NOW + n,
        from: AccountRef {
            id: "a".into(),
            label: "A".into(),
        },
        to: AccountRef {
            id: "b".into(),
            label: "B".into(),
        },
        class: LimitClass::Session,
        scope: "all".into(),
        until_ms: Some(NOW + 60 * MINUTE),
        interrupted_tasks: 0,
        outcome: RotationOutcome::Switched,
        trigger: RotationTrigger::Limit,
        used_percent: None,
    }
}

#[test]
fn the_log_reports_the_newest_decision_and_keeps_twenty_per_session() {
    let dir = tempfile::tempdir().expect("tempdir");
    let log = RotationLog::new(Arc::new(Db::open(dir.path().join("state.db"))));
    assert_eq!(log.latest("s1"), None);

    let first = log.record(&decision("s1", 0)).expect("record");
    for n in 1..25 {
        log.record(&decision("s1", n)).expect("record");
    }
    let other = log.record(&decision("s2", 0)).expect("record");
    assert_eq!(log.history("s1", 100).len(), LOG_PER_SESSION as usize);
    assert!(!log.contains(first), "the oldest went first");
    assert!(log.contains(other), "and another session's are its own");

    let newest = log.record(&Decision {
        outcome: RotationOutcome::NoCandidate,
        to: AccountRef {
            id: "a".into(),
            label: "A".into(),
        },
        ..decision("s1", 99)
    });
    let newest = newest.expect("record");
    log.set_interrupted(newest, 2).expect("update");
    let latest = log.latest("s1").expect("a decision");
    assert_eq!(latest.outcome, RotationOutcome::NoCandidate);
    assert_eq!(latest.interrupted_tasks, 2);
    assert_eq!(latest.until_at.0.as_deref(), Some(iso_ms(NOW + 60 * MINUTE).as_str()));
    assert_eq!(latest.to.id, "a", "a decision that moved nothing names the account it stayed on");
}

// ------------------------------------------------------ ahead of a limit

const AHEAD: f64 = AHEAD_DEFAULT_PERCENT;

/// A window read `read_ago_min` minutes ago that resets `resets_in_min`
/// minutes from now.
fn timed(label: &str, used: f64, read_ago_min: i64, resets_in_min: i64) -> Window {
    Window {
        resets_at_ms: Some(NOW + resets_in_min * MINUTE),
        ..window(label, used, read_ago_min)
    }
}

#[test]
fn the_ahead_threshold_defaults_to_ninety_five_and_zero_switches_it_off() {
    assert_eq!(ahead_threshold(None), Some(95.0));
    assert_eq!(ahead_threshold(Some("")), Some(95.0), "empty is unset");
    assert_eq!(ahead_threshold(Some("ninety")), Some(95.0), "and so is nonsense");
    assert_eq!(ahead_threshold(Some(" 90 ")), Some(90.0));
    assert_eq!(ahead_threshold(Some("97.5")), Some(97.5));
    assert_eq!(ahead_threshold(Some("0")), None, "zero is off");
    assert_eq!(ahead_threshold(Some("-5")), None);
}

/// Near is a fresh reading of a relevant window, at or past the threshold,
/// whose reset is still to come — every one of those, or nothing.
#[test]
fn a_window_is_near_only_when_fresh_relevant_full_and_not_yet_reset() {
    let five = |used: f64, read_ago: i64, resets_in: i64| vec![timed("5h", used, read_ago, resets_in)];
    let near = near_window(&five(96.0, 2, 60), None, AHEAD, NOW).expect("near");
    assert_eq!(
        near,
        Near {
            label: "5h".into(),
            class: LimitClass::Session,
            scope: "all".into(),
            used_percent: 96.0,
            resets_at_ms: Some(NOW + 60 * MINUTE),
        }
    );
    assert!(near_window(&five(95.0, 2, 60), None, AHEAD, NOW).is_some(), "at the threshold counts");
    assert!(near_window(&five(94.9, 2, 60), None, AHEAD, NOW).is_none(), "under it does not");
    assert!(
        near_window(&five(96.0, 14, 60), None, AHEAD, NOW).is_some(),
        "read fourteen minutes ago is fresh"
    );
    assert!(near_window(&five(96.0, 16, 60), None, AHEAD, NOW).is_none(), "sixteen is stale");
    assert!(
        near_window(&five(96.0, 2, -1), None, AHEAD, NOW).is_none(),
        "a window that has reset is not the one read"
    );
    let unknown_reset = vec![Window {
        resets_at_ms: None,
        ..window("5h", 99.0, 2)
    }];
    assert!(
        near_window(&unknown_reset, None, AHEAD, NOW).is_none(),
        "nor one whose reset nobody knows"
    );
    assert!(
        near_window(&five(96.0, 2, 60), None, 97.0, NOW).is_none(),
        "the threshold is the setting's"
    );

    // A family's own window speaks for that family only.
    let fable = vec![timed("5h", 10.0, 2, 60), timed("weekly (Fable)", 97.0, 2, 3000)];
    let near = near_window(&fable, Some("fable"), AHEAD, NOW).expect("a fable session is near");
    assert_eq!(
        (near.class, near.scope.as_str(), near.label.as_str()),
        (LimitClass::Weekly, "fable", "weekly (Fable)")
    );
    assert!(near_window(&fable, Some("opus"), AHEAD, NOW).is_none(), "an opus session is not");
    assert!(near_window(&fable, None, AHEAD, NOW).is_none(), "nor one whose family is unknown");
    let opus = vec![timed("weekly (Opus)", 99.0, 2, 3000)];
    assert_eq!(near_window(&opus, Some("opus"), AHEAD, NOW).map(|near| near.scope), Some("opus".into()));

    // Two near windows: the fuller one is the one that runs out.
    let both = vec![timed("5h", 96.0, 2, 60), timed("weekly", 99.0, 2, 3000)];
    let near = near_window(&both, None, AHEAD, NOW).expect("near");
    assert_eq!((near.class, near.scope.as_str(), near.used_percent), (LimitClass::Weekly, "all", 99.0));
}

fn running_out() -> PoolAccount {
    account("from", vec![timed("5h", 96.0, 2, 60), timed("weekly", 40.0, 2, 3000)])
}

/// A move nothing forced needs somewhere known to be well under the line:
/// `threshold − 10` in every relevant window, on a reading recent enough
/// to rank by. Close to the line, unread and stale are all "not known".
#[test]
fn a_move_ahead_needs_a_known_good_account_under_the_hysteresis() {
    let pool = vec![
        running_out(),
        fresh("close", 85.0, 10.0),
        account("stale", vec![window("5h", 1.0, 45), window("weekly", 1.0, 45)]),
        account("unread", Vec::new()),
    ];
    let guards = AheadGuards::default();
    let near = near_window(&pool[0].windows, None, AHEAD, NOW).expect("near");
    assert_eq!(
        PoolView::new(&pool, None, NOW).plan_ahead("from", AHEAD, guards),
        AheadPlan::NoCandidate(near.clone()),
        "85 % is not under 85, and nothing else is known"
    );

    let mut pool = pool;
    pool.push(fresh("just-under", 84.9, 84.9));
    pool.push(fresh("roomy", 30.0, 50.0));
    assert_eq!(
        PoolView::new(&pool, None, NOW).plan_ahead("from", AHEAD, guards),
        AheadPlan::Switch("roomy".into(), near.clone()),
        "the most headroom first"
    );
    pool.retain(|account| account.id != "roomy");
    assert_eq!(
        PoolView::new(&pool, None, NOW).plan_ahead("from", AHEAD, guards),
        AheadPlan::Switch("just-under".into(), near.clone())
    );

    // A family's own window counts against a candidate too.
    let mut fable_full = fresh("fable-full", 10.0, 10.0);
    fable_full.windows.push(window("weekly (Fable)", 90.0, 2));
    let pool = vec![running_out(), fable_full];
    assert!(matches!(
        PoolView::new(&pool, Some("fable"), NOW).plan_ahead("from", AHEAD, guards),
        AheadPlan::NoCandidate(_)
    ));
    assert!(matches!(
        PoolView::new(&pool, Some("opus"), NOW).plan_ahead("from", AHEAD, guards),
        AheadPlan::Switch(ref to, _) if to == "fable-full"
    ));

    // Never off a pool account's own reading of nothing near, nor off an
    // account outside the pool.
    let calm = vec![fresh("from", 50.0, 50.0), fresh("roomy", 1.0, 1.0)];
    assert_eq!(PoolView::new(&calm, None, NOW).plan_ahead("from", AHEAD, guards), AheadPlan::Stay);
    let mut outside = running_out();
    outside.in_pool = false;
    let pool = vec![outside, fresh("roomy", 1.0, 1.0)];
    assert_eq!(PoolView::new(&pool, None, NOW).plan_ahead("from", AHEAD, guards), AheadPlan::Stay);
    // A resting candidate is no candidate, however empty its reading.
    let mut resting = fresh("resting", 1.0, 1.0);
    resting.resting = vec!["all".into()];
    let pool = vec![running_out(), resting];
    assert!(matches!(
        PoolView::new(&pool, None, NOW).plan_ahead("from", AHEAD, guards),
        AheadPlan::NoCandidate(_)
    ));
}

/// Background work, a move in the last half hour and a binding somebody
/// made by hand in the last half hour each put a due move off — and each
/// stops counting once it is over.
#[test]
fn background_work_a_recent_move_and_a_hand_binding_each_defer_a_move_ahead() {
    let pool = vec![running_out(), fresh("roomy", 10.0, 10.0)];
    let plan = |guards: AheadGuards| PoolView::new(&pool, None, NOW).plan_ahead("from", AHEAD, guards);
    let deferred = |plan: AheadPlan| match plan {
        AheadPlan::Defer(_, why) => Some(why),
        _ => None,
    };
    assert!(matches!(plan(AheadGuards::default()), AheadPlan::Switch(ref to, _) if to == "roomy"));

    let busy = AheadGuards {
        background: true,
        ..AheadGuards::default()
    };
    assert_eq!(
        deferred(plan(busy)),
        Some(Deferral::Background),
        "never cut a subagent off for a move nothing forced"
    );

    let moved = |ago: i64| AheadGuards {
        last_ahead_ms: Some(NOW - ago * MINUTE),
        ..AheadGuards::default()
    };
    assert_eq!(deferred(plan(moved(10))), Some(Deferral::RecentlyMoved));
    assert_eq!(deferred(plan(moved(29))), Some(Deferral::RecentlyMoved));
    assert!(matches!(plan(moved(31)), AheadPlan::Switch(..)), "once in thirty minutes, not never");

    let chosen = |ago: i64| AheadGuards {
        bound_by_hand_ms: Some(NOW - ago * MINUTE),
        ..AheadGuards::default()
    };
    assert_eq!(deferred(plan(chosen(5))), Some(Deferral::BoundByHand), "somebody just chose this account");
    assert!(matches!(plan(chosen(31)), AheadPlan::Switch(..)));
}

/// A new session is not started on a default that is about to run out
/// when a known-good account is there to take it — and only then.
#[test]
fn a_default_about_to_run_out_is_swapped_for_a_known_good_account() {
    let default = account("default", vec![timed("5h", 97.0, 2, 60), timed("weekly", 40.0, 2, 3000)]);
    let pool = vec![default.clone(), fresh("b", 10.0, 10.0)];
    let view = PoolView::new(&pool, None, NOW);
    assert_eq!(view.default_for_new_session("default", Some(AHEAD)), "b");
    assert_eq!(view.default_for_new_session("default", None), "default", "switched off");
    assert_eq!(view.default_for_new_session("default", Some(98.0)), "default", "under that line");

    let unknown = vec![default.clone(), account("unread", Vec::new()), fresh("close", 90.0, 10.0)];
    assert_eq!(
        PoolView::new(&unknown, None, NOW).default_for_new_session("default", Some(AHEAD)),
        "default",
        "nothing known to be better: the default after all"
    );

    let fable = account(
        "default",
        vec![
            timed("5h", 10.0, 2, 60),
            timed("weekly", 10.0, 2, 3000),
            timed("weekly (Fable)", 99.0, 2, 3000),
        ],
    );
    let pool = vec![fable, fresh("b", 10.0, 10.0)];
    assert_eq!(
        PoolView::new(&pool, Some("fable"), NOW).default_for_new_session("default", Some(AHEAD)),
        "b"
    );
    assert_eq!(
        PoolView::new(&pool, Some("sonnet"), NOW).default_for_new_session("default", Some(AHEAD)),
        "default"
    );
}

#[test]
fn the_ahead_notice_says_how_full_the_window_is_and_when_it_resets() {
    let near = |class, scope: &str, used| Near {
        label: String::new(),
        class,
        scope: scope.to_string(),
        used_percent: used,
        resets_at_ms: None,
    };
    assert_eq!(
        ahead_notice("A", "B", &near(LimitClass::Session, "all", 96.0), Some("23:10")),
        "已提前从 A 切换到 B（A 的 5 小时额度已用 96%，23:10 重置）"
    );
    assert_eq!(
        ahead_notice("ada@work", "ada@home", &near(LimitClass::Weekly, "all", 97.4), Some("明天 07:00")),
        "已提前从 ada@work 切换到 ada@home（ada@work 的每周额度已用 97%，明天 07:00 重置）"
    );
    assert_eq!(
        ahead_notice("A", "B", &near(LimitClass::Weekly, "fable", 95.6), None),
        "已提前从 A 切换到 B（A 的 Fable 每周额度已用 96%）",
        "no reset time, no clause"
    );
    assert_eq!(percent_text(100.4), "100");
}

/// The trigger and the used percent go into the log and come back out,
/// on the wire as `trigger` and `usedPercent`; only an `ahead` switch
/// counts towards the half-hour limit.
#[test]
fn the_trigger_is_recorded_and_only_an_ahead_switch_counts_towards_the_rate_limit() {
    let dir = tempfile::tempdir().expect("tempdir");
    let log = RotationLog::new(Arc::new(Db::open(dir.path().join("state.db"))));
    log.record(&decision("s", 0)).expect("a limit switch");
    let latest = log.latest("s").expect("a decision");
    assert_eq!((latest.trigger, latest.used_percent), (RotationTrigger::Limit, None));
    let wire = serde_json::to_value(&latest).expect("json");
    assert_eq!(wire["trigger"], "limit");
    assert!(wire["usedPercent"].is_null(), "present and null: {wire}");
    assert_eq!(log.last_ahead_ms("s"), None, "a limit switch is not a move ahead");

    log.record(&Decision {
        trigger: RotationTrigger::Ahead,
        used_percent: Some(96.4),
        ..decision("s", 5)
    })
    .expect("an ahead switch");
    log.record(&Decision {
        trigger: RotationTrigger::Ahead,
        outcome: RotationOutcome::NoCandidate,
        ..decision("s", 9)
    })
    .expect("a row that moved nothing");
    let latest = log.history("s", 2).pop().expect("the switch");
    assert_eq!((latest.trigger, latest.used_percent), (RotationTrigger::Ahead, Some(96.4)));
    let wire = serde_json::to_value(&latest).expect("json");
    assert_eq!((wire["trigger"].as_str(), wire["usedPercent"].as_f64()), (Some("ahead"), Some(96.4)));
    assert_eq!(log.last_ahead_ms("s"), Some(NOW + 5), "the switch, not the row that went nowhere");
    assert_eq!(log.last_ahead_ms("other"), None);
    // A row with no trigger at all — every row an older release wrote —
    // is a limit; see the migration's own test for one read off disk.
    assert_eq!(RotationTrigger::parse(None), RotationTrigger::Limit);
    assert_eq!(RotationTrigger::parse(Some("something-new")), RotationTrigger::Limit);
}

#[test]
fn a_binding_made_by_hand_is_remembered_per_session() {
    let dir = tempfile::tempdir().expect("tempdir");
    let log = RotationLog::new(Arc::new(Db::open(dir.path().join("state.db"))));
    assert_eq!(log.bound_by_hand_ms("s"), None);
    log.note_hand_binding("s", NOW);
    assert_eq!(log.bound_by_hand_ms("s"), Some(NOW));
    log.note_hand_binding("s", NOW + 5);
    assert_eq!(log.bound_by_hand_ms("s"), Some(NOW + 5), "the latest choice");
    assert_eq!(log.bound_by_hand_ms("other"), None);
}

/// A weekly-only account (`five_hour` absent) participates in standing,
/// candidate ranking, rotate-ahead, and new-session defaults normally —
/// never stuck in `Unknown` for lacking a `5h` window.
#[test]
fn weekly_only_accounts_participate_in_ranking_and_rotate_ahead() {
    let weekly_only = |id: &str, weekly: f64| account(id, vec![timed("weekly", weekly, 2, 3000)]);

    // Standing and candidate ranking across a weekly-only pool.
    let pool = vec![
        weekly_only("from", 96.0),
        weekly_only("weekly-tight", 60.0),
        account("unread", Vec::new()),
        weekly_only("weekly-roomy", 25.0),
        weekly_only("weekly-spent", 99.0),
    ];
    assert_eq!(standing(&pool[3], None, NOW), Standing::Ready(75.0));
    assert_eq!(standing(&pool[4], None, NOW), Standing::Spent);
    assert_eq!(standing(&pool[2], None, NOW), Standing::Unknown);
    let view = PoolView::new(&pool, None, NOW);
    assert_eq!(
        view.candidates("from"),
        vec!["weekly-roomy", "weekly-tight", "unread", "weekly-spent"],
        "weekly-only accounts rank ahead of unread accounts by headroom"
    );
    assert!(known_good(&pool[3], None, AHEAD, NOW), "25% used is well under 85% hysteresis");
    assert!(!known_good(&weekly_only("weekly-close", 86.0), None, AHEAD, NOW));

    // Rotate-ahead off a near-limit weekly-only account onto another weekly-only account.
    let near = near_window(&pool[0].windows, None, AHEAD, NOW).expect("weekly near limit");
    assert_eq!((near.label.as_str(), near.class), ("weekly", LimitClass::Weekly));
    assert_eq!(
        view.plan_ahead("from", AHEAD, AheadGuards::default()),
        AheadPlan::Switch("weekly-roomy".into(), near)
    );
    assert_eq!(view.default_for_new_session("from", Some(AHEAD)), "weekly-roomy");
}

/// A pool with both `5h` and `weekly` windows continues to rank by the
/// tighter of its two windows and rotate ahead normally.
#[test]
fn five_hour_and_weekly_pool_ranks_and_rotates_ahead() {
    let both = |id: &str, five: f64, weekly: f64| account(id, vec![timed("5h", five, 2, 120), timed("weekly", weekly, 2, 3000)]);
    let pool = vec![
        both("both-from", 96.0, 40.0),
        both("both-tight-5h", 80.0, 10.0),
        both("both-tight-week", 10.0, 65.0),
        both("both-roomy", 20.0, 30.0),
    ];
    let view = PoolView::new(&pool, None, NOW);
    assert_eq!(
        view.candidates("both-from"),
        vec!["both-roomy", "both-tight-week", "both-tight-5h"],
        "tightest remaining headroom: 70%, 35%, 20%"
    );
    let near = near_window(&pool[0].windows, None, AHEAD, NOW).expect("5h near limit");
    assert_eq!(
        view.plan_ahead("both-from", AHEAD, AheadGuards::default()),
        AheadPlan::Switch("both-roomy".into(), near)
    );
}

/// A mixed pool of five-hour+weekly and weekly-only accounts ranks purely
/// by active reported window headroom and rotates ahead in both directions
/// without hard-coding plan names.
#[test]
fn mixed_pool_ranks_and_rotates_ahead_between_five_hour_and_weekly_only_accounts() {
    let both = |id: &str, five: f64, weekly: f64| account(id, vec![timed("5h", five, 2, 120), timed("weekly", weekly, 2, 3000)]);
    let weekly_only = |id: &str, weekly: f64| account(id, vec![timed("weekly", weekly, 2, 3000)]);

    // Account with 5h+weekly near its 5h limit rotates ahead onto the roomiest weekly-only candidate (80% left).
    let pool = vec![
        both("both-near", 96.0, 30.0),
        both("both-mid", 35.0, 20.0),      // 65% left
        weekly_only("weekly-roomy", 20.0), // 80% left
        weekly_only("weekly-tight", 55.0), // 45% left
        account("idle", Vec::new()),
    ];
    let view = PoolView::new(&pool, None, NOW);
    assert_eq!(view.candidates("both-near"), vec!["weekly-roomy", "both-mid", "weekly-tight", "idle"]);
    assert!(matches!(
        view.plan_ahead("both-near", AHEAD, AheadGuards::default()),
        AheadPlan::Switch(ref to, ref near) if to == "weekly-roomy" && near.label == "5h"
    ));

    // Weekly-only account near its weekly limit rotates ahead onto the roomiest 5h+weekly candidate (85% left).
    let reverse = vec![
        weekly_only("weekly-near", 96.0),
        both("both-roomy", 15.0, 10.0),  // 85% left
        weekly_only("weekly-mid", 40.0), // 60% left
    ];
    let reverse_view = PoolView::new(&reverse, None, NOW);
    assert_eq!(reverse_view.candidates("weekly-near"), vec!["both-roomy", "weekly-mid"]);
    assert!(matches!(
        reverse_view.plan_ahead("weekly-near", AHEAD, AheadGuards::default()),
        AheadPlan::Switch(ref to, ref near) if to == "both-roomy" && near.label == "weekly"
    ));
}
