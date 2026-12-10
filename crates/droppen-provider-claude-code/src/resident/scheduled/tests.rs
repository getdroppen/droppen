use super::*;
use serde_json::json;

#[test]
fn cron_create_blocks_until_cron_delete_or_seven_day_cap() {
    let mut sched = ScheduledTasks::default();
    let now = Instant::now();
    let wall = SystemTime::now();
    assert!(!sched.has_active(now));

    sched.observe_at(
        &json!({
            "type": "assistant",
            "message": {
                "content": [{
                    "type": "tool_use",
                    "id": "toolu_cron1",
                    "name": "CronCreate",
                    "input": { "cron": "*/5 * * * *", "prompt": "check", "recurring": true }
                }]
            }
        }),
        now,
        wall,
    );
    // Not active until tool_result confirms creation succeeded.
    assert!(!sched.has_active(now));

    sched.observe_at(
        &json!({
            "type": "user",
            "message": {
                "content": [{
                    "type": "tool_result",
                    "tool_use_id": "toolu_cron1",
                    "is_error": false,
                    "content": "Scheduled recurring job cron_ab12cd (*/5 * * * *). Session-only (not written to disk, dies when Claude exits)."
                }]
            }
        }),
        now,
        wall,
    );
    assert!(sched.has_active(now));
    assert_eq!(sched.cron_count(now), 1);
    assert!(
        sched.next_expiry(now).is_some(),
        "recurring crons have a bounded 7-day + jitter auto-expiry"
    );
    assert!(
        sched.has_active(now + Duration::from_secs(7 * 24 * 60 * 60 + 25 * 60)),
        "L-a: recurring cron must remain active past 7d + 25m to cover its final firing and jitter"
    );
    assert!(sched.has_active(now + MAX_RECURRING_CRON_LIFETIME - Duration::from_secs(1)));
    assert!(!sched.has_active(now + MAX_RECURRING_CRON_LIFETIME + Duration::from_secs(1)));

    // Deleting the job clears it immediately.
    sched.observe_at(
        &json!({
            "type": "assistant",
            "message": {
                "content": [{
                    "type": "tool_use",
                    "id": "toolu_del1",
                    "name": "CronDelete",
                    "input": { "id": "cron_ab12cd" }
                }]
            }
        }),
        now,
        wall,
    );
    sched.observe_at(
        &json!({
            "type": "user",
            "message": {
                "content": [{
                    "type": "tool_result",
                    "tool_use_id": "toolu_del1",
                    "is_error": false,
                    "content": "Deleted job cron_ab12cd"
                }]
            }
        }),
        now,
        wall,
    );
    assert!(!sched.has_active(now));
    assert_eq!(sched.cron_count(now), 0);
}

#[test]
fn m4_one_shot_cron_expires_after_scheduled_fire_plus_slack() {
    let mut sched = ScheduledTasks::default();
    let now = Instant::now();
    // Fixed wall clock: pick a timestamp and schedule a one-shot 5 minutes ahead.
    let base_local = Local.with_ymd_and_hms(2026, 6, 15, 10, 0, 0).single().expect("valid local time");
    let base_wall: SystemTime = base_local.into();
    let expr = format!("{} {} {} {} *", 5, 10, 15, 6);

    sched.observe_at(
        &json!({
            "type": "assistant",
            "message": {
                "content": [{
                    "type": "tool_use",
                    "id": "toolu_once",
                    "name": "CronCreate",
                    "input": { "cron": expr, "prompt": "remind me", "recurring": false }
                }]
            }
        }),
        now,
        base_wall,
    );
    sched.observe_at(
        &json!({
            "type": "user",
            "message": {
                "content": [{
                    "type": "tool_result",
                    "tool_use_id": "toolu_once",
                    "is_error": false,
                    "content": "{\"id\":\"once_1234\"}"
                }]
            }
        }),
        now,
        base_wall,
    );

    assert!(sched.has_active(now));
    assert!(sched.has_active(now + Duration::from_secs(5 * 60)), "still active at scheduled minute");
    assert!(
        !sched.has_active(now + Duration::from_secs(5 * 60) + ONE_SHOT_CRON_SLACK + Duration::from_secs(1)),
        "one-shot cron must auto-expire after scheduled fire + slack"
    );
    assert!(sched.next_expiry(now).is_some());
}

#[test]
fn errored_cron_create_does_not_activate() {
    let mut sched = ScheduledTasks::default();
    let now = Instant::now();
    sched.observe(&json!({
        "type": "assistant",
        "message": { "content": [{ "type": "tool_use", "id": "toolu_bad", "name": "CronCreate", "input": { "cron": "invalid" } }] }
    }));
    sched.observe(&json!({
        "type": "user",
        "message": { "content": [{ "type": "tool_result", "tool_use_id": "toolu_bad", "is_error": true, "content": "invalid cron" }] }
    }));
    assert!(!sched.has_active(now));
}

#[test]
fn cron_create_fallback_id_and_cron_list_empty_reset() {
    let mut sched = ScheduledTasks::default();
    let now = Instant::now();
    sched.observe(&json!({
        "type": "assistant",
        "message": { "content": [{ "type": "tool_use", "id": "toolu_anon", "name": "CronCreate", "input": { "cron": "0 * * * *" } }] }
    }));
    sched.observe(&json!({
        "type": "user",
        "message": { "content": [{ "type": "tool_result", "tool_use_id": "toolu_anon", "is_error": false, "content": "ok" }] }
    }));
    assert!(sched.has_active(now));

    // Empty CronList clears any tracked crons.
    sched.observe(&json!({
        "type": "assistant",
        "message": { "content": [{ "type": "tool_use", "id": "toolu_list", "name": "CronList", "input": {} }] }
    }));
    sched.observe(&json!({
        "type": "user",
        "message": { "content": [{ "type": "tool_result", "tool_use_id": "toolu_list", "is_error": false, "content": "No scheduled jobs." }] }
    }));
    assert!(!sched.has_active(now));
}

#[test]
fn h2_and_l5_schedule_wakeup_clamps_to_cli_bounds_and_expires_only_at_deadline() {
    let mut sched = ScheduledTasks::default();
    let now = Instant::now();
    let wall = SystemTime::now();

    // L5: small delay (10s) is clamped up to Claude Code's 60s minimum.
    sched.observe_at(
        &json!({
            "type": "assistant",
            "message": { "content": [{ "type": "tool_use", "id": "toolu_w_small", "name": "ScheduleWakeup", "input": { "delaySeconds": 10, "reason": "poll" } }] }
        }),
        now,
        wall,
    );
    sched.observe_at(
        &json!({
            "type": "user",
            "message": { "content": [{ "type": "tool_result", "tool_use_id": "toolu_w_small", "is_error": false, "content": "Next wakeup scheduled (in 60s)" }] }
        }),
        now,
        wall,
    );
    assert!(sched.has_active(now + Duration::from_secs(60)));
    assert!(!sched.has_active(now + Duration::from_secs(60) + WAKEUP_SLACK + Duration::from_secs(1)));

    // Upper clamp: delay above 3600s is clamped to 3600s.
    sched.observe_at(
        &json!({
            "type": "assistant",
            "message": { "content": [{ "type": "tool_use", "id": "toolu_w_big", "name": "ScheduleWakeup", "input": { "delaySeconds": 99_999 } }] }
        }),
        now,
        wall,
    );
    sched.observe_at(
        &json!({
            "type": "user",
            "message": { "content": [{ "type": "tool_result", "tool_use_id": "toolu_w_big", "is_error": false, "content": "Next wakeup scheduled" }] }
        }),
        now,
        wall,
    );
    assert!(sched.has_active(now + Duration::from_secs(3600)));
    assert!(!sched.has_active(now + Duration::from_secs(3600) + WAKEUP_SLACK + Duration::from_secs(1)));
}

#[test]
fn replayed_expired_schedule_wakeup_is_ignored() {
    let mut sched = ScheduledTasks::default();
    let now = Instant::now();
    let wall = SystemTime::now();
    sched.observe_at(
        &json!({
            "type": "assistant",
            "message": { "content": [{ "type": "tool_use", "id": "toolu_old", "name": "ScheduleWakeup", "input": { "delaySeconds": 60 } }] }
        }),
        now,
        wall,
    );
    sched.observe_at(
        &json!({
            "type": "user",
            "timestamp": "2020-01-01T00:00:00Z",
            "message": { "content": [{ "type": "tool_result", "tool_use_id": "toolu_old", "is_error": false, "content": "Next wakeup scheduled" }] }
        }),
        now,
        wall,
    );
    assert!(!sched.has_active(now), "wakeup whose timestamp + delay already elapsed must not block");
}

#[test]
fn n2_and_ld_one_shot_cron_beyond_7d_named_fields_dow_range_7_and_unparseable_fail_safe() {
    let now = Instant::now();
    let base_local = Local.with_ymd_and_hms(2026, 6, 1, 10, 0, 0).single().expect("valid local time");
    let base_wall: SystemTime = base_local.into();

    // 1. One-shot scheduled 8 days in the future (June 9 at 14:30) MUST stay active
    //    past 24h AND past 7 days, expiring only after June 9 14:30 + slack!
    let mut sched = ScheduledTasks::default();
    sched.observe_at(
        &json!({
            "type": "assistant",
            "message": { "content": [{ "type": "tool_use", "id": "tu-8d", "name": "CronCreate", "input": { "cron": "30 14 9 JUN *", "recurring": false } }] }
        }),
        now,
        base_wall,
    );
    sched.observe_at(
        &json!({
            "type": "user",
            "message": { "content": [{ "type": "tool_result", "tool_use_id": "tu-8d", "is_error": false, "content": "{\"id\":\"cron_8d\"}" }] }
        }),
        now,
        base_wall,
    );
    assert!(sched.has_active(now + Duration::from_secs(25 * 3600)), "N2: must NOT expire at 24h");
    assert!(
        sched.has_active(now + Duration::from_secs(8 * 24 * 3600)),
        "N2: must stay active past 7d until day 8 14:30"
    );
    assert!(
        !sched.has_active(now + Duration::from_secs(8 * 24 * 3600 + 5 * 3600)),
        "N2: must expire after the real day-8 firing time + slack"
    );

    // 2. L-d: named weekday (`0 9 * * MON`) and dow range ending in 7 (`0 9 * * 1-7`) parse cleanly.
    assert!(next_cron_fire("0 9 * * MON", base_local).is_some(), "MON must parse");
    assert!(next_cron_fire("0 9 * * 1-7", base_local).is_some(), "L-d: 1-7 dow range must parse");
    assert!(next_cron_fire("0 9 * * 5-7", base_local).is_some(), "L-d: 5-7 dow range must parse");
    assert!(next_cron_fire("@daily", base_local).is_some(), "@daily macro must parse");

    // 3. Explicit RFC3339 nextRun in tool_result is honoured directly (e.g. 45 days ahead).
    let mut explicit = ScheduledTasks::default();
    explicit.observe_at(
        &json!({
            "type": "assistant",
            "message": { "content": [{ "type": "tool_use", "id": "tu-exp", "name": "CronCreate", "input": { "cron": "custom-future", "recurring": false } }] }
        }),
        now,
        base_wall,
    );
    let forty_five_days = base_wall + Duration::from_secs(45 * 24 * 3600);
    let iso_45 = chrono::DateTime::<chrono::Utc>::from(forty_five_days).to_rfc3339();
    explicit.observe_at(
        &json!({
            "type": "user",
            "message": { "content": [{ "type": "tool_result", "tool_use_id": "tu-exp", "is_error": false, "content": format!("Scheduled cron_exp (next run {iso_45})") }] }
        }),
        now,
        base_wall,
    );
    assert!(explicit.has_active(now + Duration::from_secs(44 * 24 * 3600)));
    assert!(!explicit.has_active(now + Duration::from_secs(45 * 24 * 3600) + ONE_SHOT_CRON_SLACK + Duration::from_secs(2)));

    // 4. N2 fail-safe: completely unparseable one-shot cron with no nextRun stays active
    //    indefinitely (NOT dropped at 24h) until CronDelete or empty CronList.
    let mut unparseable = ScheduledTasks::default();
    unparseable.observe_at(
        &json!({
            "type": "assistant",
            "message": { "content": [{ "type": "tool_use", "id": "tu-unk", "name": "CronCreate", "input": { "cron": "every full moon", "recurring": false } }] }
        }),
        now,
        base_wall,
    );
    unparseable.observe_at(
        &json!({
            "type": "user",
            "message": { "content": [{ "type": "tool_result", "tool_use_id": "tu-unk", "is_error": false, "content": "{\"id\":\"cron_unk\"}" }] }
        }),
        now,
        base_wall,
    );
    assert!(
        unparseable.has_active(now + Duration::from_secs(30 * 24 * 3600)),
        "N2: unparseable one-shot cron must fail safe and NEVER expire at 24h"
    );
    assert_eq!(unparseable.next_expiry(now), None);
    assert_eq!(unparseable.active_descriptions(now), vec!["cron_unk (every full moon)".to_string()]);

    // 5. L-1 & L-6: real Claude Code CLI `tool_use_result` with numeric
    //    epoch-ms float `nextFireAt` and `humanSchedule` (plus `max(explicit, computed)`).
    let mut real_cli = ScheduledTasks::default();
    real_cli.observe_at(
        &json!({
            "type": "assistant",
            "message": { "content": [{ "type": "tool_use", "id": "tu-real", "name": "CronCreate", "input": { "cron": "*/3 * * * *", "recurring": false } }] }
        }),
        now,
        base_wall,
    );
    let thirty_days_ms = (base_wall + Duration::from_secs(30 * 24 * 3600))
        .duration_since(SystemTime::UNIX_EPOCH)
        .unwrap()
        .as_secs_f64()
        * 1000.0;
    real_cli.observe_at(
        &json!({
            "type": "user",
            "tool_use_result": {
                "durable": false,
                "humanSchedule": "Every 3 minutes",
                "id": "c7a04183",
                "nextFireAt": thirty_days_ms,
                "recurring": false
            },
            "message": { "content": [{ "type": "tool_result", "tool_use_id": "tu-real", "is_error": false, "content": "Scheduled job c7a04183 (Every 3 minutes). Next run: Dec 1 11:49pm." }] }
        }),
        now,
        base_wall,
    );
    assert!(
        real_cli.has_active(now + Duration::from_secs(29 * 24 * 3600)),
        "L-1: numeric epoch-ms nextFireAt must be parsed and honoured via max(explicit, computed)"
    );
    assert!(!real_cli.has_active(now + Duration::from_secs(30 * 24 * 3600) + ONE_SHOT_CRON_SLACK + Duration::from_secs(2)));
    assert_eq!(
        real_cli.active_descriptions(now),
        vec!["c7a04183 (Every 3 minutes)".to_string()],
        "L-6: active_descriptions must include humanSchedule"
    );
}

/// A one-shot cron this module cannot read is logged by its length: the
/// expression is whatever the model wrote, and the log is a file people
/// paste into bug reports.
#[test]
fn an_unreadable_one_shot_cron_is_logged_by_its_length_only() {
    const CRON: &str = "a synthetic sentence where a cron belongs";
    let capture = crate::resident::tests::Capture::start();
    let mut sched = ScheduledTasks::default();
    let now = Instant::now();
    let wall = SystemTime::now();

    sched.observe_at(
        &json!({
            "type": "assistant",
            "message": {
                "content": [{
                    "type": "tool_use",
                    "id": "toolu_odd1",
                    "name": "CronCreate",
                    "input": { "cron": CRON, "prompt": "check", "recurring": false }
                }]
            }
        }),
        now,
        wall,
    );
    sched.observe_at(
        &json!({
            "type": "user",
            "message": {
                "content": [{
                    "type": "tool_result",
                    "tool_use_id": "toolu_odd1",
                    "is_error": false,
                    "content": "Scheduled one-shot job cron_odd1."
                }]
            }
        }),
        now,
        wall,
    );

    let text = capture.logs.text();
    assert!(!text.contains("synthetic"), "{text}");
    assert!(
        text.lines()
            .any(|line| line.contains("cannot compute one-shot CronCreate firing time") && line.contains(&format!("cron_bytes={}", CRON.len()))),
        "{text}"
    );
}
