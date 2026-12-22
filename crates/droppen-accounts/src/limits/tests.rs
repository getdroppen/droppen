use std::time::Instant;

use super::*;
use chrono::FixedOffset;
use serde_json::{json, Value};

/// Tokyo has no daylight saving, so a fixed +09:00 *is* Asia/Tokyo — which
/// is what lets these tests run the same on any machine in any zone.
fn tokyo(y: i32, mo: u32, d: u32, h: u32, mi: u32) -> DateTime<FixedOffset> {
    FixedOffset::east_opt(9 * 3600)
        .unwrap()
        .with_ymd_and_hms(y, mo, d, h, mi, 0)
        .single()
        .unwrap()
}

const ZONE: Option<&str> = Some("Asia/Tokyo");

fn read(text: &str, now: &DateTime<FixedOffset>) -> Option<Verdict> {
    read_text_at(text, None, now, ZONE)
}

#[test]
fn the_session_limit_wording_is_a_session_limit_with_its_reset_read_in_tokyo() {
    let now = tokyo(2026, 9, 25, 23, 0);
    let verdict = read("You've hit your session limit · resets 2:30am (Asia/Tokyo)", &now).expect("a limit");
    assert_eq!(verdict.class, LimitClass::Session);
    assert_eq!(verdict.scope, "all", "the five-hour window covers every model");
    assert_eq!(
        verdict.until_ms,
        Some(tokyo(2026, 9, 26, 2, 30).timestamp_millis()),
        "2:30am after 11pm is tomorrow's"
    );

    // The same wording earlier in the day is today's, and it matches the
    // epoch the matching `rate_limit_event` carried (1789534200).
    let morning = tokyo(2026, 9, 16, 12, 0);
    let verdict = read("You've hit your session limit · resets 1:50pm (Asia/Tokyo)", &morning).unwrap();
    assert_eq!(verdict.until_ms, Some(1_789_534_200_000));

    for (text, hour, minute) in [
        ("You've hit your session limit · resets 9pm (Asia/Tokyo)", 21, 0),
        ("You've hit your session limit · resets 12am (Asia/Tokyo)", 0, 0),
        ("You've hit your session limit · resets 12:40am (Asia/Tokyo)", 0, 40),
        ("You've hit your session limit · resets 12pm (Asia/Tokyo)", 12, 0),
    ] {
        let at = read(text, &morning).unwrap().until_ms.expect(text);
        let expected = next_occurrence(&morning, None, NaiveTime::from_hms_opt(hour, minute, 0).unwrap()).unwrap();
        assert_eq!(at, expected.timestamp_millis(), "{text}");
    }
}

#[test]
fn the_weekly_wording_is_weekly_for_the_whole_account_and_reads_its_date() {
    let now = tokyo(2026, 9, 16, 12, 0);
    let verdict = read("You've hit your weekly limit · resets Sep 20 at 7am (Asia/Tokyo)", &now).unwrap();
    assert_eq!(verdict.class, LimitClass::Weekly);
    assert_eq!(verdict.scope, "all", "no family named: the seven-day window every model shares");
    // 1789855200 is what the matching `rate_limit_event` said.
    assert_eq!(verdict.until_ms, Some(1_789_855_200_000));

    // A family in the words wins over the model's.
    let opus = read("You've hit your Opus weekly limit · resets Oct 3 at 2pm (Asia/Tokyo)", &now).unwrap();
    assert_eq!((opus.class, opus.scope.as_str()), (LimitClass::Weekly, "opus"));
    let sonnet = read("You've hit your Sonnet limit", &now).unwrap();
    assert_eq!((sonnet.class, sonnet.scope.as_str()), (LimitClass::Weekly, "sonnet"));

    let fable = read("You've hit your weekly Fable limit", &now).unwrap();
    assert_eq!(fable.scope, "fable");
    let haiku = read("Haiku weekly limit reached", &now).unwrap();
    assert_eq!(haiku.scope, "haiku");
    // A family mentioned somewhere else in the text does not scope it.
    let elsewhere = read("You've hit your weekly limit. Try Sonnet instead.", &now).unwrap();
    assert_eq!((elsewhere.class, elsewhere.scope.as_str()), (LimitClass::Weekly, "all"));

    // A date that has just passed is this year's, not next year's; one
    // across the new year is next year's, not last January's.
    let late = tokyo(2026, 12, 30, 10, 0);
    let wrapped = read("You've hit your weekly limit · resets Jan 2 at 9am (Asia/Tokyo)", &late).unwrap();
    assert_eq!(wrapped.until_ms, Some(tokyo(2027, 1, 2, 9, 0).timestamp_millis()));
}

#[test]
fn a_reset_in_another_zone_is_left_unparsed() {
    let now = tokyo(2026, 9, 16, 12, 0);
    let verdict = read("You've hit your session limit · resets 2:30am (America/New_York)", &now).unwrap();
    assert_eq!(verdict.class, LimitClass::Session, "still a limit");
    assert_eq!(verdict.until_ms, None, "but its time is somebody else's clock");

    // No zone in the text, or no zone known here: the CLI printed this
    // machine's time, so it is read as such.
    assert!(read("session limit · resets 2:30am", &now).unwrap().until_ms.is_some());
    let unknown_zone = read_text_at("session limit · resets 2:30am (Asia/Tokyo)", None, &now, None).unwrap();
    assert!(unknown_zone.until_ms.is_some());

    // A bare hour is not a time.
    assert_eq!(read("usage limit, resets 5 hours from now", &now).unwrap().until_ms, None);
    // A 24-hour time with minutes is.
    assert_eq!(
        read("usage limit · resets 14:30", &now).unwrap().until_ms,
        Some(tokyo(2026, 9, 16, 14, 30).timestamp_millis())
    );
}

#[test]
fn the_epoch_marker_wins_over_a_reset_time() {
    let now = tokyo(2026, 9, 16, 12, 0);
    let verdict = read("Claude AI usage limit reached|1790157600", &now).unwrap();
    assert_eq!(verdict.class, LimitClass::Session);
    assert_eq!(verdict.until_ms, Some(1_790_157_600_000));

    let both = read("Claude AI usage limit reached|1790157600 · resets 2:30am (Asia/Tokyo)", &now).unwrap();
    assert_eq!(both.until_ms, Some(1_790_157_600_000), "the epoch is exact; the wall clock is rounded");
    assert!(is_definitive("Claude AI usage limit reached|1790157600"));
}

#[test]
fn auth_wordings_are_auth() {
    for text in [
        "401 OAuth access token is invalid.",
        "API Error: 401 Invalid bearer token",
        "OAuth session expired and could not be refreshed",
        "Not logged in · Please run /login",
        "Invalid API key · Please run /login",
        r#"API Error: 401 {"type":"error","error":{"type":"authentication_error","message":"invalid x-api-key"}}"#,
    ] {
        let verdict = read(text, &tokyo(2026, 9, 16, 12, 0)).expect(text);
        assert_eq!((verdict.class, verdict.scope.as_str()), (LimitClass::Auth, "all"), "{text}");
    }
    // A longer number with 401 inside it is not a status.
    assert_eq!(classify("request 14012 finished", None), None);
}

#[test]
fn credit_and_rate_wordings() {
    for text in [
        "Your credit balance is too low to access the Anthropic API. Please go to Plans & Billing.",
        "insufficient_quota: You exceeded your current quota, please check your plan and billing details.",
        "账户余额不足",
        "账号已欠费",
    ] {
        assert_eq!(classify(text, None), Some(LimitClass::Credit), "{text}");
    }
    for text in [
        "API Error: 429 Too Many Requests",
        "This request would exceed the rate limit for your organization",
        r#"{"type":"error","error":{"type":"rate_limit_error"}}"#,
        "API Error: 529 Overloaded. This is a server-side issue, usually temporary",
    ] {
        assert_eq!(classify(text, None), Some(LimitClass::Rate), "{text}");
    }
}

#[test]
fn what_is_not_a_limit_is_not_one() {
    // Real claude 2.1.266 failures that are nobody's quota, with the status
    // each one actually carried.
    for (text, status) in [
        (
            "There's an issue with the selected model (claude-fable-5-1). It may not exist or you may not have access to it. Run /model to pick a different model.",
            Some(404),
        ),
        ("[claude-code:unrecognized_model] claude-fable-9", None),
        ("API Error: Server error mid-response. The response above may be incomplete.", None),
        ("", None),
    ] {
        assert_eq!(classify(text, status), None, "{text}");
    }
    // Context-length failures say "limit", and must still not count — even
    // when a 429 or "rate limit" rides along.
    for text in [
        "Prompt is too long · automatic compaction failed: API Error: 429 rate limit",
        "input length and max_tokens exceed context limit: 190000 + 32000 > 200000",
        "This model's maximum context window is exceeded",
        "token limit exceeded for this request",
    ] {
        assert_eq!(classify(text, None), None, "{text}");
        assert_eq!(classify(text, Some(429)), None, "a status does not override an exclusion: {text}");
    }
}

#[test]
fn a_status_breaks_a_tie_the_words_could_not() {
    assert_eq!(classify("something new happened", Some(429)), Some(LimitClass::Rate));
    assert_eq!(classify("something new happened", Some(401)), Some(LimitClass::Auth));
    assert_eq!(classify("something new happened", Some(402)), Some(LimitClass::Credit));
    assert_eq!(classify("something new happened", Some(500)), None);
    // Limit-shaped wording nothing more specific matches is `other`.
    assert_eq!(classify("You've reached your limit for today", None), Some(LimitClass::Other));
    assert_eq!(classify("quota exhausted", None), Some(LimitClass::Other));
    // …unless it says when it resets, which makes it a usage window.
    assert_eq!(classify("Limit reached · resets 5pm", None), Some(LimitClass::Session));
}

#[test]
fn the_defaults_and_the_other_backoff() {
    assert_eq!(default_rest(LimitClass::Session, 0), Rest::For(Duration::from_secs(30 * 60)));
    assert_eq!(default_rest(LimitClass::Weekly, 0), Rest::For(Duration::from_secs(60 * 60)));
    assert_eq!(default_rest(LimitClass::Rate, 0), Rest::For(Duration::from_secs(60)));
    assert_eq!(default_rest(LimitClass::Credit, 0), Rest::For(Duration::from_secs(30 * 60)));
    assert_eq!(default_rest(LimitClass::Auth, 0), Rest::Indefinite);

    assert_eq!(default_rest(LimitClass::Other, 0), Rest::Skip, "a one-off is recorded, not rested");
    let minutes = |streak| match default_rest(LimitClass::Other, streak) {
        Rest::For(duration) => duration.as_secs() / 60,
        other => panic!("{other:?}"),
    };
    assert_eq!(
        (1..=7).map(minutes).collect::<Vec<_>>(),
        vec![1, 2, 4, 8, 10, 10, 10],
        "doubling from one minute, capped at ten"
    );
    assert_eq!(minutes(u32::MAX), 10, "a very long streak neither overflows nor escapes the cap");
}

#[test]
fn only_the_clis_own_sentence_makes_a_success_a_limit() {
    assert!(is_definitive("You've hit your session limit · resets 2:30am (Asia/Tokyo)"));
    assert!(is_definitive("Error: You've hit your session limit · resets 2:30am (Asia/Tokyo)"));
    assert!(is_definitive("You’ve hit your weekly limit · resets Sep 20 at 7am (Asia/Tokyo)"));
    assert!(is_definitive("You've reached your Fable limit. Switch to another model, or manage usage credits at claude.ai/settings/usage?from=cc_cli_limit_message, to continue."));
    // A reply that talks about limits is a reply.
    assert!(!is_definitive("The API returned 429 Too Many Requests, so I added a retry."));
    assert!(!is_definitive("If you've hit your session limit, the CLI says so and the turn fails."));
    assert!(!is_definitive(&format!("You've hit your session limit {}", "x".repeat(400))));
}

#[test]
fn a_rejected_rate_limit_event_names_its_window() {
    let session = json!({
        "status": "rejected", "resetsAt": 1789534200, "rateLimitType": "five_hour",
        "overageStatus": "rejected", "isUsingOverage": false,
        "unifiedWindows": {"five_hour": {"utilization": 1, "resetsAt": 1789534200}},
    });
    let reading = read_rate_limit_event(&session).unwrap();
    assert_eq!(
        reading.verdict,
        Verdict {
            class: LimitClass::Session,
            scope: "all".into(),
            until_ms: Some(1_789_534_200_000)
        }
    );
    assert_eq!(reading.hint, None);

    let weekly = json!({"status": "rejected", "resetsAt": 1789855200, "rateLimitType": "seven_day"});
    let verdict = read_rate_limit_event(&weekly).unwrap().verdict;
    assert_eq!(
        (verdict.class, verdict.scope.as_str()),
        (LimitClass::Weekly, "all"),
        "`seven_day` is the window every model shares"
    );
    let opus = json!({"status": "rejected", "rateLimitType": "seven_day_opus"});
    let reading = read_rate_limit_event(&opus).unwrap();
    assert_eq!(
        (reading.verdict.class, reading.verdict.scope.as_str(), reading.verdict.until_ms),
        (LimitClass::Weekly, "opus", None)
    );
    assert_eq!(reading.hint, None, "a family in the window's name is a scope");
    let sonnet = json!({"status": "rejected", "rateLimitType": "seven_day_sonnet"});
    assert_eq!(read_rate_limit_event(&sonnet).unwrap().verdict.scope, "sonnet");
    let novel = json!({"status": "rejected", "rateLimitType": "per_minute"});
    assert_eq!(read_rate_limit_event(&novel).unwrap().verdict.class, LimitClass::Rate);

    // The line claude writes before nearly every turn is not a limit.
    for status in ["allowed", "allowed_warning"] {
        let info = json!({"status": status, "resetsAt": 1790157600, "rateLimitType": "five_hour"});
        assert_eq!(read_rate_limit_event(&info), None, "{status}");
    }
    assert_eq!(read_rate_limit_event(&json!({})), None, "no status, no verdict");
}

/// The first real Fable weekly hit, verbatim: the event names a window that
/// does not say whose it is, and the result names the family but no time.
#[test]
fn a_weekly_window_of_unknown_scope_is_a_hint_and_the_result_supplies_the_family() {
    let event = json!({
        "isUsingOverage": false, "overageDisabledReason": "org_level_disabled", "overageStatus": "rejected",
        "rateLimitType": "seven_day_overage_included", "resetsAt": 1790575200, "status": "rejected",
        "unifiedWindows": {
            "five_hour": {"resetsAt": 1790436000, "utilization": 0.02},
            "seven_day": {"resetsAt": 1790575200, "utilization": 0.82},
            "seven_day_overage_included": {"resetsAt": 1790575200, "utilization": 1},
        },
    });
    let reading = read_rate_limit_event(&event).unwrap();
    assert_eq!(
        (reading.verdict.class, reading.verdict.scope.as_str()),
        (LimitClass::Weekly, SCOPE_UNKNOWN),
        "the general seven-day window was at 82 % and still usable: this is not `all`"
    );
    let hint = reading.hint.expect("a window of unknown scope is a hint");
    assert_eq!(
        hint,
        WindowHint {
            window: "seven_day_overage_included".into(),
            resets_at_ms: Some(1_790_575_200_000)
        }
    );

    let now = tokyo(2026, 9, 25, 12, 0);
    let text = "You've reached your Fable limit. Switch to another model, or manage usage credits at claude.ai/settings/usage?from=cc_cli_limit_message, to continue.";
    let result = read_text_at(text, Some(429), &now, ZONE).expect("a limit");
    assert_eq!(
        result,
        Verdict {
            class: LimitClass::Weekly,
            scope: "fable".into(),
            until_ms: None
        },
        "\"credits\" in the sentence does not make it a credit limit"
    );
    assert!(is_definitive(text), "the CLI's own sentence, even labelled a success");

    // Merged: the result's family, the event's time.
    assert_eq!(
        with_hint(result.clone(), Some(&hint)),
        Verdict {
            class: LimitClass::Weekly,
            scope: "fable".into(),
            until_ms: Some(1_790_575_200_000)
        }
    );
    // No hint: the class default applies downstream.
    assert_eq!(with_hint(result, None).until_ms, None);

    // A result that names no family takes the whole account, with the time.
    let plain = read_text_at("You've hit your weekly limit", None, &now, ZONE).unwrap();
    let merged = with_hint(plain, Some(&hint));
    assert_eq!((merged.scope.as_str(), merged.until_ms), ("all", Some(1_790_575_200_000)));
    // The result's own reset time beats the hint's.
    let timed = read_text_at("You've reached your Fable limit · resets Sep 26 at 9am (Asia/Tokyo)", None, &now, ZONE).unwrap();
    assert_eq!(with_hint(timed, Some(&hint)).until_ms, Some(tokyo(2026, 9, 26, 9, 0).timestamp_millis()));
    // A result of another class borrows nothing.
    let session = read_text_at("You've hit your session limit", None, &now, ZONE).unwrap();
    assert_eq!(with_hint(session, Some(&hint)).until_ms, None);
}

#[test]
fn a_hint_explains_one_result_within_ten_seconds() {
    let hint = WindowHint {
        window: "seven_day_overage_included".into(),
        resets_at_ms: Some(1_790_575_200_000),
    };
    let start = Instant::now();
    let mut slot = HintSlot::default();
    assert_eq!(slot.take(start), None);

    slot.hold(hint.clone(), start);
    assert_eq!(slot.take(start + Duration::from_secs(10)), Some(hint.clone()), "ten seconds is inside");
    assert_eq!(slot.take(start + Duration::from_secs(10)), None, "and it is used up");

    slot.hold(hint, start);
    assert_eq!(slot.take(start + Duration::from_millis(10_001)), None, "a stale hint is dropped");
    assert_eq!(slot.take(start), None, "and does not come back");
}

#[test]
fn a_codex_turn_error_is_read_by_its_code_first() {
    let now = tokyo(2026, 9, 16, 12, 0);
    let read = |error: Value| read_codex_turn_error_at(&error, &now, ZONE);

    let usage = read(json!({
        "message": "You've hit your usage limit. Upgrade to Pro or try again in 4 days.",
        "codexErrorInfo": "usageLimitExceeded",
    }))
    .unwrap();
    assert_eq!((usage.class, usage.scope.as_str()), (LimitClass::Session, "all"));
    let rate = read(json!({"message": "slow down", "codexErrorInfo": "rateLimitExceeded"})).unwrap();
    assert_eq!(rate.class, LimitClass::Rate);
    let auth = read(json!({"message": "nope", "codexErrorInfo": "unauthorized"})).unwrap();
    assert_eq!(auth.class, LimitClass::Auth);
    assert_eq!(
        read(json!({"message": "rate limit", "codexErrorInfo": "contextWindowExceeded"})),
        None,
        "the context window is excluded by name, whatever the words say"
    );
    let http = read(json!({
        "message": "stream failed",
        "codexErrorInfo": {"responseStreamConnectionFailed": {"httpStatusCode": 429}},
    }))
    .unwrap();
    assert_eq!(http.class, LimitClass::Rate, "the upstream status breaks the tie");
    assert_eq!(read(json!({"message": "stream disconnected", "codexErrorInfo": "other"})), None);
    assert_eq!(read(json!("401 Unauthorized")).unwrap().class, LimitClass::Auth, "a bare string error");
}

#[test]
fn a_codex_rate_limit_update_counts_only_at_a_full_window() {
    let reading = json!({"rateLimits": {
        "primary": {"usedPercent": 40, "windowDurationMins": 300, "resetsAt": 1790000000},
        "secondary": {"usedPercent": 83, "windowDurationMins": 10080, "resetsAt": 1790500000},
    }});
    assert_eq!(read_codex_rate_limits(&reading), None, "a reading is not an event");

    let full = json!({"rateLimits": {
        "primary": {"usedPercent": 100, "windowDurationMins": 300, "resetsAt": 1790000000},
        "secondary": {"usedPercent": 100, "windowDurationMins": 10080, "resetsAt": 1790500000},
    }});
    assert_eq!(
        read_codex_rate_limits(&full),
        Some(Verdict {
            class: LimitClass::Rate,
            scope: "all".into(),
            until_ms: Some(1_790_000_000_000)
        }),
        "the earliest reset among the full windows"
    );

    let no_reset = json!({"rateLimits": {"primary": {"usedPercent": 100}}});
    assert_eq!(read_codex_rate_limits(&no_reset).unwrap().until_ms, None, "an event without a rest");

    let credits = json!({"rateLimits": {"rateLimitReachedType": "workspace_member_credits_depleted"}});
    assert_eq!(read_codex_rate_limits(&credits).unwrap().class, LimitClass::Credit);
    assert_eq!(read_codex_rate_limits(&json!({})), None);
}

#[test]
fn a_reason_is_the_line_that_says_why() {
    let tail = "claude exited with code 1\nstarting up\n401 OAuth access token is invalid.";
    assert_eq!(reason_line(tail, LimitClass::Auth), "401 OAuth access token is invalid.");
    assert_eq!(reason_line("\n  first\nsecond", LimitClass::Rate), "first");
}
