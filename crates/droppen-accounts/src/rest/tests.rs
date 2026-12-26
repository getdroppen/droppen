use super::*;

const ACCOUNT: &str = "11111111-2222-3333-4444-555555555555";
const MINUTE: i64 = 60_000;

fn log() -> (tempfile::TempDir, LimitLog) {
    let dir = tempfile::tempdir().expect("tempdir");
    let db = Arc::new(Db::open(dir.path().join("state.db")));
    (dir, LimitLog::new(db))
}

fn seen(account: &str, class: LimitClass, scope: &str, until_ms: Option<i64>) -> Observation {
    Observation {
        account_id: account.to_string(),
        session_id: Some("session-1".into()),
        source: "claude:result",
        model: Some("claude-fable-5-1".into()),
        verdict: Verdict {
            class,
            scope: scope.to_string(),
            until_ms,
        },
        raw: "You've hit your session limit · resets 2:30am (Asia/Tokyo)".into(),
        reason: "You've hit your session limit".into(),
        may_rest: true,
    }
}

#[test]
fn a_limit_rests_the_account_until_it_lifts_and_then_not() {
    let (_dir, log) = log();
    let now = 1_000 * MINUTE;
    let recorded = log.record(&seen(ACCOUNT, LimitClass::Session, "all", None), now).expect("record");
    assert!(recorded.rested);
    assert_eq!(recorded.until_ms, Some(now + 30 * MINUTE), "the session default");

    let rests = log.active_for(ACCOUNT, now + MINUTE);
    assert_eq!(rests.len(), 1);
    assert_eq!(rests[0].class, LimitClass::Session);
    assert_eq!(rests[0].until_at.0.as_deref(), Some(iso_ms(now + 30 * MINUTE).as_str()));
    assert_eq!(rests[0].session_id.0.as_deref(), Some("session-1"));
    assert_eq!(rests[0].source, "claude:result");

    assert!(log.active_for(ACCOUNT, now + 30 * MINUTE).is_empty(), "expired at its end, not after");
    assert!(log.active_rests(now + 31 * MINUTE).is_empty());

    // The event outlives the rest.
    let events = log.events(Some(ACCOUNT), 50);
    assert_eq!(events.len(), 1);
    assert_eq!(events[0].account_id.0.as_deref(), Some(ACCOUNT));
    assert_eq!(events[0].class, LimitClass::Session);
}

#[test]
fn an_explicit_reset_wins_and_a_default_never_shortens_a_known_one() {
    let (_dir, log) = log();
    let now = 1_000 * MINUTE;
    let four_days = now + 4 * 24 * 60 * MINUTE;
    log.record(&seen(ACCOUNT, LimitClass::Rate, "all", Some(four_days)), now).unwrap();
    let later = log.record(&seen(ACCOUNT, LimitClass::Session, "all", None), now + MINUTE).unwrap();
    assert!(!later.rested, "thirty minutes of default must not cut four known days short");
    assert_eq!(log.active_for(ACCOUNT, now + 2 * MINUTE)[0].class, LimitClass::Rate);

    let explicit = log
        .record(&seen(ACCOUNT, LimitClass::Session, "all", Some(now + 10 * MINUTE)), now + 2 * MINUTE)
        .unwrap();
    assert!(explicit.rested, "an explicit reset is the newest fact and wins");
    assert_eq!(log.active_for(ACCOUNT, now + 3 * MINUTE)[0].class, LimitClass::Session);

    // Different scopes are different rests.
    log.record(&seen(ACCOUNT, LimitClass::Weekly, "opus", None), now + 3 * MINUTE).unwrap();
    assert_eq!(log.active_for(ACCOUNT, now + 4 * MINUTE).len(), 2);
}

#[test]
fn auth_rests_until_cleared_and_a_credential_change_clears_it() {
    let (_dir, log) = log();
    let now = 1_000 * MINUTE;
    let recorded = log.record(&seen(ACCOUNT, LimitClass::Auth, "all", None), now).unwrap();
    assert_eq!((recorded.rested, recorded.until_ms), (true, None), "indefinite");
    let far = now + 365 * 24 * 60 * MINUTE;
    assert_eq!(log.active_for(ACCOUNT, far).len(), 1, "still resting a year on");
    assert_eq!(log.active_for(ACCOUNT, far)[0].until_at.0, None);

    log.record(&seen(ACCOUNT, LimitClass::Weekly, "opus", None), now).unwrap();
    assert_eq!(log.clear_class(ACCOUNT, LimitClass::Auth).unwrap(), 1);
    let left = log.active_for(ACCOUNT, now + MINUTE);
    assert_eq!(left.len(), 1, "only the auth rest went");
    assert_eq!(left[0].class, LimitClass::Weekly);

    log.record(&seen(ACCOUNT, LimitClass::Auth, "all", None), now).unwrap();
    assert_eq!(
        log.active_observed_ms(ACCOUNT, LimitClass::Auth, far),
        Some(now),
        "when the login was caught failing"
    );
    assert_eq!(
        log.active_observed_ms(ACCOUNT, LimitClass::Session, far),
        None,
        "a class it is not resting under"
    );
    assert_eq!(log.active_observed_ms(LOCAL_CLAUDE, LimitClass::Auth, far), None, "nor another login");
    assert_eq!(log.clear(ACCOUNT, Some("opus")).unwrap(), 1);
    assert_eq!(log.active_for(ACCOUNT, now + MINUTE).len(), 1);
    assert_eq!(log.clear(ACCOUNT, None).unwrap(), 1);
    assert!(log.active_rests(now + MINUTE).is_empty());
}

/// Evidence that a credential worked at one time ends what was seen before it
/// and nothing seen since.
#[test]
fn clearing_a_class_before_a_time_keeps_what_was_seen_since() {
    let (_dir, log) = log();
    let now = 1_000 * MINUTE;
    let refused = seen(ACCOUNT, LimitClass::Auth, "all", None);
    log.record(&seen(ACCOUNT, LimitClass::Weekly, "opus", None), now).unwrap();
    log.record(&refused, now).unwrap();
    // The same hit again: no second entry, and the rest keeps its first time.
    assert!(log.record(&refused, now + DUPLICATE_WINDOW_MS - 1).unwrap().duplicate);
    let clear = |before_ms| log.clear_class_before(ACCOUNT, LimitClass::Auth, before_ms).unwrap();
    for before_ms in [now - MINUTE, now, now + 1, now + DUPLICATE_WINDOW_MS] {
        assert_eq!(clear(before_ms), 0, "{} ms after it", before_ms - now);
    }

    // Seen once more, by a session that is not repeating itself.
    let again = Observation {
        session_id: Some("session-2".into()),
        ..seen(ACCOUNT, LimitClass::Auth, "all", None)
    };
    log.record(&again, now + MINUTE).unwrap();
    assert_eq!(clear(now + MINUTE), 0, "the newest sighting counts");
    assert_eq!(clear(now + 2 * MINUTE), 1);
    let left: Vec<_> = log.active_for(ACCOUNT, now + 2 * MINUTE).into_iter().map(|rest| rest.class).collect();
    assert_eq!(left, [LimitClass::Weekly], "a limit is not a credential");
}

#[test]
fn other_is_rested_only_once_it_repeats_and_backs_off() {
    let (_dir, log) = log();
    let mut now = 1_000 * MINUTE;
    let other = seen(ACCOUNT, LimitClass::Other, "all", None);

    let first = log.record(&other, now).unwrap();
    assert!(!first.rested, "a one-off is recorded, not rested");
    assert!(log.active_rests(now).is_empty());

    let mut rests = Vec::new();
    for _ in 0..6 {
        now += MINUTE / 2;
        let recorded = log.record(&other, now).unwrap();
        assert!(recorded.rested);
        rests.push((recorded.until_ms.unwrap() - now) / MINUTE);
    }
    assert_eq!(rests, vec![1, 2, 4, 8, 10, 10]);

    // Anything else breaks the run, and so does an hour of quiet.
    log.record(&seen(ACCOUNT, LimitClass::Rate, "all", None), now).unwrap();
    assert!(!log.record(&other, now + MINUTE).unwrap().rested, "the run starts again");
    assert!(
        !log.record(&other, now + 3 * 60 * MINUTE).unwrap().rested,
        "an hour later it is a new one-off"
    );
}

/// claude reports one refused turn twice — the `rate_limit_event` and then
/// the `result` — and the log keeps one event, while the rest keeps the
/// longer of the two ends.
#[test]
fn one_hit_reported_twice_by_a_session_is_one_event_with_the_longer_rest() {
    let (_dir, log) = log();
    let now = 1_000 * MINUTE;
    let hour = now + 60 * MINUTE;

    let first = log.record(&seen(ACCOUNT, LimitClass::Session, "all", Some(hour)), now).unwrap();
    assert!(first.rested && !first.duplicate);
    // The `result` a moment later, its wall-clock reset a minute short.
    let second = log
        .record(&seen(ACCOUNT, LimitClass::Session, "all", Some(hour - MINUTE)), now + 5)
        .unwrap();
    assert!(second.duplicate, "{second:?}");
    assert_eq!(second.id, first.id, "it answers with the event it duplicates");
    assert!(!second.rested, "a shorter reading of the same reset does not shorten the rest");
    assert_eq!(log.events(None, 10).len(), 1);
    assert_eq!(log.active_for(ACCOUNT, now)[0].until_at.0, Some(iso_ms(hour)));

    // A longer one, still inside the window, lengthens it and logs nothing.
    let third = log
        .record(&seen(ACCOUNT, LimitClass::Session, "all", Some(hour + MINUTE)), now + 9_000)
        .unwrap();
    assert!(third.duplicate && third.rested);
    assert_eq!(log.events(None, 10).len(), 1);
    assert_eq!(log.active_for(ACCOUNT, now)[0].until_at.0, Some(iso_ms(hour + MINUTE)));

    // Not duplicates: another session, another class, another scope, and
    // the same hit again once the window has passed.
    let mut elsewhere = seen(ACCOUNT, LimitClass::Session, "all", Some(hour));
    elsewhere.session_id = Some("session-2".into());
    assert!(!log.record(&elsewhere, now + 9_500).unwrap().duplicate);
    assert!(!log.record(&seen(ACCOUNT, LimitClass::Rate, "all", None), now + 9_600).unwrap().duplicate);
    assert!(
        !log.record(&seen(ACCOUNT, LimitClass::Weekly, "opus", None), now + 9_700)
            .unwrap()
            .duplicate
    );
    assert!(
        !log.record(&seen(ACCOUNT, LimitClass::Session, "all", Some(hour)), now + 10_001)
            .unwrap()
            .duplicate
    );
    assert_eq!(log.events(None, 10).len(), 5);

    // A duplicate `other` is the same one-off, not a repeat that earns a rest.
    let other = seen(ACCOUNT, LimitClass::Other, "all", None);
    let later = now + 5 * MINUTE;
    assert!(!log.record(&other, later).unwrap().rested);
    let again = log.record(&other, later + 5).unwrap();
    assert!(again.duplicate && !again.rested);
    assert!(log.active_for(ACCOUNT, later).iter().all(|rest| rest.class != LimitClass::Other));
}

/// The first real Fable weekly hit, replayed through the log the way the
/// claude driver records it: a `rate_limit_event` for a window of unknown
/// scope, then the `result` naming the family a moment later.
#[test]
fn an_unscoped_weekly_event_lends_its_time_to_the_result_that_names_the_family() {
    use std::time::Instant;

    use super::super::limits::{read_rate_limit_event, read_text, with_hint, HintSlot, SCOPE_UNKNOWN};

    let info = serde_json::json!({
        "isUsingOverage": false, "overageDisabledReason": "org_level_disabled", "overageStatus": "rejected",
        "rateLimitType": "seven_day_overage_included", "resetsAt": 1790575200, "status": "rejected",
        "unifiedWindows": {
            "five_hour": {"resetsAt": 1790436000, "utilization": 0.02},
            "seven_day": {"resetsAt": 1790575200, "utilization": 0.82},
            "seven_day_overage_included": {"resetsAt": 1790575200, "utilization": 1},
        },
    });
    let text = "You've reached your Fable limit. Switch to another model, or manage usage credits at claude.ai/settings/usage?from=cc_cli_limit_message, to continue.";
    let now = 1_790_300_000_000; // 2026-09-25, well before the reset
    let observe = |verdict: Verdict, source: &'static str, raw: String, may_rest: bool| Observation {
        source,
        verdict,
        raw,
        reason: String::new(),
        may_rest,
        ..seen(ACCOUNT, LimitClass::Weekly, "all", None)
    };
    // What `note_rate_limit` does with the event.
    let event = |log: &LimitLog, slot: &mut HintSlot, at: Instant| {
        let reading = read_rate_limit_event(&info).expect("a refusal");
        let may_rest = reading.hint.is_none();
        if let Some(hint) = reading.hint {
            slot.hold(hint, at);
        }
        log.record(&observe(reading.verdict, "claude:rate_limit_event", info.to_string(), may_rest), now)
            .unwrap()
    };
    // What `note_result_limit` does with the result.
    let result = |log: &LimitLog, slot: &mut HintSlot, at: Instant| {
        let verdict = with_hint(read_text(text, Some(429)).expect("a limit"), slot.take(at).as_ref());
        log.record(&observe(verdict, "claude:result", text.to_string(), true), now + 400).unwrap()
    };
    let start = Instant::now();

    // Event, then the result within the window: one `fable` rest with the
    // event's time, and both rows in the log.
    let (_dir, log) = self::log();
    let mut slot = HintSlot::default();
    assert!(!event(&log, &mut slot, start).rested, "a window of unknown scope rests nothing");
    let merged = result(&log, &mut slot, start + std::time::Duration::from_millis(400));
    assert!(merged.rested);
    let rests = log.active_for(ACCOUNT, now + 1_000);
    assert_eq!(rests.len(), 1, "{rests:?}");
    assert_eq!((rests[0].class, rests[0].scope.as_str()), (LimitClass::Weekly, "fable"));
    assert_eq!(
        rests[0].until_at.0,
        Some(iso_ms(1_790_575_200_000)),
        "the event's reset, 2026-09-28T06:00Z"
    );
    let events = log.events(None, 10);
    assert_eq!(
        events.iter().map(|e| (e.source.as_str(), e.scope.as_str())).collect::<Vec<_>>(),
        vec![("claude:result", "fable"), ("claude:rate_limit_event", SCOPE_UNKNOWN)]
    );
    assert!(events[1].raw.contains("unifiedWindows"), "the whole payload is kept");

    // The event alone rests nothing.
    let (_dir, log) = self::log();
    let mut slot = HintSlot::default();
    event(&log, &mut slot, start);
    assert!(log.active_rests(now + 1_000).is_empty());
    assert_eq!(log.events(None, 10).len(), 1);

    // The result alone — or too late — rests `fable` for the weekly default.
    let (_dir, log) = self::log();
    let mut slot = HintSlot::default();
    result(&log, &mut slot, start);
    let alone = log.active_for(ACCOUNT, now + 1_000);
    assert_eq!(alone[0].scope, "fable");
    assert_eq!(alone[0].until_at.0, Some(iso_ms(now + 400 + 60 * MINUTE)));
    let (_dir, log) = self::log();
    let mut slot = HintSlot::default();
    event(&log, &mut slot, start);
    result(&log, &mut slot, start + std::time::Duration::from_secs(11));
    assert_eq!(log.active_for(ACCOUNT, now + 1_000)[0].until_at.0, Some(iso_ms(now + 400 + 60 * MINUTE)));
}

#[test]
fn an_event_that_may_not_rest_is_only_an_event() {
    let (_dir, log) = log();
    let mut observation = seen(ACCOUNT, LimitClass::Rate, "all", None);
    observation.may_rest = false;
    observation.source = "codex:rate_limits";
    let recorded = log.record(&observation, 1_000 * MINUTE).unwrap();
    assert!(!recorded.rested);
    assert!(log.active_rests(1_000 * MINUTE).is_empty());
    assert_eq!(log.events(None, 10).len(), 1);
}

#[test]
fn the_log_keeps_the_newest_five_hundred_and_the_local_login_goes_out_as_null() {
    let (_dir, log) = log();
    let now = 1_000 * MINUTE;
    for n in 0..(EVENTS_CAP + 20) {
        let account = if n % 2 == 0 { LOCAL_CLAUDE } else { ACCOUNT };
        // A session each, or they would be one hit reported many times.
        let mut observation = seen(account, LimitClass::Rate, "all", None);
        observation.session_id = Some(format!("session-{n}"));
        log.record(&observation, now + n).unwrap();
    }
    let all = log.events(None, 10_000);
    assert_eq!(all.len(), EVENTS_CAP as usize, "capped, and a limit past the cap is clamped to it");
    assert!(all.windows(2).all(|pair| pair[0].id > pair[1].id), "newest first");
    let total: i64 = log
        .db
        .read(|conn| conn.query_row("SELECT count(*) FROM account_limit_events", [], |row| row.get(0)))
        .unwrap();
    assert_eq!(total, EVENTS_CAP, "the table itself is trimmed, not just the answer");
    let newest_id = all[0].id;
    assert_eq!(all.last().unwrap().id, newest_id - EVENTS_CAP + 1, "the oldest went first");

    let local = log.events(Some(LOCAL_CLAUDE), 5);
    assert_eq!(local.len(), 5);
    assert!(
        local.iter().all(|event| event.account_id.0.is_none()),
        "the local login is null on the wire"
    );
    assert!(log
        .events(Some(ACCOUNT), 5)
        .iter()
        .all(|event| event.account_id.0.as_deref() == Some(ACCOUNT)));

    // The local login rests like anything else.
    assert_eq!(log.active_for(LOCAL_CLAUDE, now + 100).len(), 1);
}

#[test]
fn a_session_on_the_local_login_is_filed_under_its_cli() {
    assert_eq!(account_key(None, AccountProvider::Claude), LOCAL_CLAUDE);
    assert_eq!(account_key(Some(""), AccountProvider::Codex), LOCAL_CODEX);
    assert_eq!(account_key(Some(ACCOUNT), AccountProvider::Claude), ACCOUNT);

    use droppen_instance::paths::ClaudeRoot;
    assert_eq!(claude_limit_account(Some(ACCOUNT), Some(ClaudeRoot::Managed)).as_deref(), Some(ACCOUNT));
    assert_eq!(claude_limit_account(Some(ACCOUNT), None).as_deref(), Some(ACCOUNT));
    assert_eq!(
        claude_limit_account(None, Some(ClaudeRoot::Local)).as_deref(),
        Some(LOCAL_CLAUDE),
        "no account in ~/.claude is the local login"
    );
    assert_eq!(
        claude_limit_account(None, Some(ClaudeRoot::Managed)),
        None,
        "the managed root's own login is not the user's: its refusal must not sign the local login out"
    );
    assert_eq!(claude_limit_account(Some(""), Some(ClaudeRoot::Managed)), None);
    assert_eq!(claude_limit_account(None, None), None, "a root nobody can tell files nothing");
    assert!(is_local(LOCAL_CODEX) && !is_local(ACCOUNT));
}

#[test]
fn raw_and_reason_are_clipped() {
    let (_dir, log) = log();
    let mut observation = seen(ACCOUNT, LimitClass::Rate, "all", None);
    observation.raw = "x".repeat(2_000);
    observation.reason = "y".repeat(2_000);
    log.record(&observation, 1_000 * MINUTE).unwrap();
    assert_eq!(log.events(None, 1)[0].raw.chars().count(), RAW_CAP);
    assert_eq!(log.active_for(ACCOUNT, 1_000 * MINUTE)[0].reason.chars().count(), REASON_CAP);
}
