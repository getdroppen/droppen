use super::*;
use droppen_accounts::quota::QuotaProbeError;

/// An `allowed` event, the kind claude writes before nearly every turn.
const ALLOWED: &str = r#"{"type":"rate_limit_event","rate_limit_info":{"isUsingOverage":false,"overageDisabledReason":"org_level_disabled","overageStatus":"rejected","rateLimitType":"five_hour","resetsAt":1790436000,"status":"allowed","unifiedWindows":{"five_hour":{"resetsAt":1790436000,"utilization":0.19},"seven_day":{"resetsAt":1790460000,"utilization":0.46}}}}"#;
/// The `rate_limit_info` of a Fable weekly hit.
const REJECTED_FABLE: &str = r#"{"isUsingOverage":false,"overageDisabledReason":"org_level_disabled","overageStatus":"rejected","rateLimitType":"seven_day_overage_included","resetsAt":1790575200,"status":"rejected","unifiedWindows":{"five_hour":{"resetsAt":1790436000,"utilization":0.02},"seven_day":{"resetsAt":1790575200,"utilization":0.82},"seven_day_overage_included":{"resetsAt":1790575200,"utilization":1}}}"#;

#[test]
fn an_allowed_event_is_a_reading_of_every_window_it_names() {
    let line: Value = serde_json::from_str(ALLOWED).expect("json");
    let windows = line["rate_limit_info"].windows_from_rate_limit_info();
    assert_eq!(windows.len(), 2);

    assert_eq!(windows[0].label, "5h");
    assert_eq!(windows[0].window_minutes, 300);
    assert_eq!(windows[0].used_percent, 19.0, "0.19 is 19 %, rounded to one decimal");
    assert_eq!(windows[0].remaining_percent, 81.0);
    assert_eq!(windows[0].resets_at.0.as_deref(), Some("2026-09-26T15:20:00.000Z"));

    assert_eq!(windows[1].label, "weekly");
    assert_eq!(windows[1].window_minutes, 10080);
    assert_eq!(windows[1].used_percent, 46.0);
    assert_eq!(windows[1].resets_at.0.as_deref(), Some("2026-09-26T22:00:00.000Z"));
}

#[test]
fn the_fable_weekly_hit_maps_its_overage_window_to_weekly_fable() {
    let info: Value = serde_json::from_str(REJECTED_FABLE).expect("json");
    let windows = info.windows_from_rate_limit_info();
    let named: Vec<(&str, f64)> = windows.iter().map(|w| (w.label.as_str(), w.used_percent)).collect();
    assert_eq!(named, [("5h", 2.0), ("weekly", 82.0), ("weekly (Fable)", 100.0)]);
    assert_eq!(windows[2].remaining_percent, 0.0);
    assert_eq!(windows[2].window_minutes, 10080);
    assert_eq!(windows[2].resets_at.0.as_deref(), Some("2026-09-28T06:00:00.000Z"));
}

#[test]
fn window_keys_are_named_the_way_the_probe_names_them() {
    let label = |key: &str| unified_window_label(key).map(|(label, _)| label);
    assert_eq!(label("seven_day_opus").as_deref(), Some("weekly (Opus)"));
    // `/usage` prints `Current week (Sonnet only)` for this window.
    assert_eq!(label("seven_day_sonnet").as_deref(), Some("weekly (Sonnet only)"));
    assert_eq!(label("seven_day_haiku").as_deref(), Some("weekly (Haiku)"));
    assert_eq!(label("seven_day_fable").as_deref(), Some("weekly (Fable)"));
    assert_eq!(
        label("seven_day_cowork").as_deref(),
        Some("weekly (cowork)"),
        "an unknown scope comes as it is"
    );
    assert_eq!(label("overage"), None, "no length to claim, so no window");
    assert_eq!(label("seven_day_"), None);

    // Both Fable keys in one event: the family's own name wins.
    let info = serde_json::json!({"unifiedWindows": {
        "seven_day_fable": {"utilization": 0.5},
        "seven_day_overage_included": {"utilization": 0.9},
    }});
    let windows = info.windows_from_rate_limit_info();
    assert_eq!(windows.len(), 1);
    assert_eq!(windows[0].used_percent, 50.0);

    // No `unifiedWindows`, or a window with no utilization: nothing to read.
    assert!(serde_json::json!({"status": "allowed"}).windows_from_rate_limit_info().is_empty());
    let partial = serde_json::json!({"unifiedWindows": {"five_hour": {"resetsAt": 1790436000}}});
    assert!(partial.windows_from_rate_limit_info().is_empty());
}
#[test]
fn a_session_reading_goes_to_the_login_the_session_bills() {
    let id = "0b6f7a7e-2f7a-4d8e-9d0c-1a2b3c4d5e6f";
    assert_eq!(session_login(Some(id), Some(ClaudeRoot::Managed)), Some(UsageLogin::Account(id.into())));
    assert_eq!(
        session_login(Some(id), None),
        Some(UsageLogin::Account(id.into())),
        "the account decides, not the root"
    );
    assert_eq!(
        session_login(None, Some(ClaudeRoot::Local)),
        Some(UsageLogin::Local),
        "the user's own ~/.claude"
    );
    assert_eq!(
        session_login(None, Some(ClaudeRoot::Managed)),
        None,
        "the managed root's own login is nobody's here"
    );
    assert_eq!(session_login(None, None), None, "a root that cannot be told is skipped");
}

/// `2024-08-01T00:00:00Z`, so the reset-year rule has something to bite on.
const NOW_MS: i64 = 1_722_470_400_000;

#[test]
fn usage_lines_become_named_windows() {
    let text = concat!(
        "Current session: 12% used · resets Aug 11, 7:30am (UTC)\n",
        "Current week (all models): 40% used · resets Aug 5, 3pm (UTC)\n",
        "Current week (Opus): 99.5% used\n",
        "not a usage line at all\n"
    );
    let windows = parse_claude_usage(text, NOW_MS);
    assert_eq!(windows.len(), 3);

    assert_eq!(windows[0].label, "5h");
    assert_eq!(windows[0].window_minutes, 300);
    assert_eq!(windows[0].used_percent, 12.0);
    assert_eq!(windows[0].remaining_percent, 88.0);
    assert_eq!(windows[0].resets_at.as_ref().map(String::as_str), Some("2024-08-11T07:30:00.000Z"));

    assert_eq!(windows[1].label, "weekly", "\"all models\" is the plain weekly window");
    assert_eq!(windows[1].window_minutes, 10080);
    assert_eq!(windows[1].resets_at.as_ref().map(String::as_str), Some("2024-08-05T15:00:00.000Z"));

    assert_eq!(windows[2].label, "weekly (Opus)");
    assert_eq!(windows[2].used_percent, 99.5);
    assert_eq!(windows[2].resets_at.as_ref(), None, "no reset clause, no reset time");
}

#[test]
fn a_reset_that_would_land_in_the_past_rolls_to_next_year() {
    // Late December, read on 1 August: the label means *this* year.
    assert_eq!(
        parse_resets_at(Some("Dec 31, 11pm (UTC)"), NOW_MS).as_deref(),
        Some("2024-12-31T23:00:00.000Z")
    );
    // January, read on 1 August: more than a day in the past, so next year.
    assert_eq!(
        parse_resets_at(Some("Jan 2, 12am (UTC)"), NOW_MS).as_deref(),
        Some("2025-01-02T00:00:00.000Z")
    );
    assert_eq!(parse_resets_at(Some("Aug 11, 7:30am (CEST)"), NOW_MS), None, "only UTC labels parse");
    assert_eq!(parse_resets_at(None, NOW_MS), None);
}

/// The CLI drops the minutes at the top of the hour and adds the year when
/// the reset lands outside the current one, so both forms have to parse.
#[test]
fn a_reset_the_cli_qualified_with_a_year_is_taken_at_its_word() {
    // Guessing would have put this in 2024, which is precisely the case the
    // CLI prints the year for.
    assert_eq!(
        parse_resets_at(Some("Jan 2, 2025, 12am (UTC)"), NOW_MS).as_deref(),
        Some("2025-01-02T00:00:00.000Z")
    );
    // A stated year is used even when it is behind us: the CLI knows the
    // reset it is describing better than the roll-forward rule does.
    assert_eq!(
        parse_resets_at(Some("Dec 31, 2023, 11pm (UTC)"), NOW_MS).as_deref(),
        Some("2023-12-31T23:00:00.000Z")
    );
    // `minute: undefined` on the hour — the label carries no `:00`.
    assert_eq!(
        parse_resets_at(Some("Aug 11, 7am (UTC)"), NOW_MS).as_deref(),
        Some("2024-08-11T07:00:00.000Z")
    );
    assert_eq!(
        parse_resets_at(Some("Aug 11, 12pm (UTC)"), NOW_MS).as_deref(),
        Some("2024-08-11T12:00:00.000Z")
    );
}

/// `2026-09-10T00:00:00Z`: the fixed "now" for the CLI fixtures below, so
/// their reset instants are absolute.
const SEP_2026_MS: i64 = 1_788_998_400_000;

/// The CLI moved the date/time separator from `,` to ` at `, which turns
/// every Claude window's `resetsAt` into `null` if unhandled; Codex reports
/// a numeric timestamp and is unaffected. Both separators are asserted
/// here: ` at ` is what the CLI prints, the comma is what readings cached
/// earlier still carry.
#[test]
fn the_at_separator_the_cli_prints_today_parses_like_the_comma_did() {
    assert_eq!(
        parse_resets_at(Some("Sep 10 at 11:59am (UTC)"), SEP_2026_MS).as_deref(),
        Some("2026-09-10T11:59:00.000Z")
    );
    assert_eq!(
        parse_resets_at(Some("Sep 12 at 9:59pm (UTC)"), SEP_2026_MS).as_deref(),
        Some("2026-09-12T21:59:00.000Z")
    );
    // On the hour, the CLI drops the minutes with this separator too.
    assert_eq!(
        parse_resets_at(Some("Sep 12 at 9pm (UTC)"), SEP_2026_MS).as_deref(),
        Some("2026-09-12T21:00:00.000Z")
    );
    // Year-bearing, in whichever separator the CLI pairs it with.
    assert_eq!(
        parse_resets_at(Some("Jan 2, 2027 at 12am (UTC)"), SEP_2026_MS).as_deref(),
        Some("2027-01-02T00:00:00.000Z")
    );
    assert_eq!(
        parse_resets_at(Some("Jan 2, 2027, 12am (UTC)"), SEP_2026_MS).as_deref(),
        Some("2027-01-02T00:00:00.000Z")
    );
    // The zone is still the gate: `TZ=UTC` on the probe is what earns it.
    assert_eq!(parse_resets_at(Some("Sep 10 at 11:59am (Asia/Shanghai)"), SEP_2026_MS), None);
    // ` at ` is a separator, not a filler word: no time still means no reset.
    assert_eq!(parse_resets_at(Some("Sep 10 at (UTC)"), SEP_2026_MS), None);
}

/// A real `claude -p /usage --output-format json` reading from `2026-09-10`,
/// spawned exactly as [`ClaudeUsageProbeExt::claude_usage`] spawns it.
#[test]
fn a_live_usage_reading_keeps_its_reset_instants() {
    let text = concat!(
        "You are currently using your subscription to power your Claude Code usage\n",
        "\n",
        "Current session: 42% used \u{b7} resets Sep 10 at 11:59am (UTC)\n",
        "Current week (all models): 83% used \u{b7} resets Sep 12 at 9:59pm (UTC)\n",
        "Current week (Fable): 82% used \u{b7} resets Sep 12 at 9:59pm (UTC)",
    );
    let windows = parse_claude_usage(text, SEP_2026_MS);
    assert_eq!(windows.len(), 3);

    assert_eq!(windows[0].label, "5h");
    assert_eq!(windows[0].used_percent, 42.0);
    assert_eq!(
        windows[0].resets_at.as_ref().map(String::as_str),
        Some("2026-09-10T11:59:00.000Z"),
        "the bug this fixture exists for: every window came back with a null reset"
    );

    assert_eq!(windows[1].label, "weekly");
    assert_eq!(windows[1].resets_at.as_ref().map(String::as_str), Some("2026-09-12T21:59:00.000Z"));

    assert_eq!(windows[2].label, "weekly (Fable)");
    assert_eq!(windows[2].resets_at.as_ref().map(String::as_str), Some("2026-09-12T21:59:00.000Z"));
}

/// The shape `claude -p /usage` really prints on a logged-in Max plan.
///
/// Captured from the CLI's own formatter: a lead-in sentence, one line per
/// window with the utilization floored to an integer, a model-scoped weekly
/// window, server-named per-model windows, and the "what's contributing"
/// block. Only the window lines may become windows — the prose around them
/// must not.
#[test]
fn the_current_cli_usage_report_parses_to_windows_and_nothing_else() {
    let text = concat!(
        "You are currently using your subscription to power your Claude Code usage\n",
        "Current session: 12% used \u{b7} resets Aug 11, 7:30am (UTC)\n",
        "Current week (all models): 40% used \u{b7} resets Aug 5, 3pm (UTC)\n",
        "Current week (Sonnet only): 8% used \u{b7} resets Aug 5, 3pm (UTC)\n",
        "Fable: 3% used \u{b7} resets Aug 5, 3pm (UTC)\n",
        "What's contributing to your limits usage?\n",
        "Approximate, based on local sessions on this machine \u{2014} does not include other devices or claude.ai. \
             Behaviors are independent characteristics, not a breakdown.\n",
        "\n",
        "Last 24h \u{b7} 120 requests \u{b7} 8 sessions\n",
        "  30% of your usage hit a >100k-token cache miss\n",
        "  Top skills: /dataviz 30%, /code-review 20%\n",
        "  Top MCP servers: linear 12%\n",
    );
    let windows = parse_claude_usage(text, NOW_MS);
    let labels: Vec<&str> = windows.iter().map(|w| w.label.as_str()).collect();
    assert_eq!(labels, ["5h", "weekly", "weekly (Sonnet only)", "Fable"]);
    assert_eq!(windows[2].window_minutes, 10080, "a model-scoped weekly window is still a week");
    assert_eq!(windows[3].window_minutes, 0, "a server-named window has no length we can claim to know");
    assert_eq!(windows[0].used_percent, 12.0);
    assert_eq!(windows[0].resets_at.as_ref().map(String::as_str), Some("2024-08-11T07:30:00.000Z"));
}

/// What a probe reads when the CLI has no usable login.
///
/// `/usage` is one command with two answers: the window report when a
/// subscription login is readable, and the session cost summary when it is
/// not. The fallback exits 0 and says nothing about percentages, so the only
/// thing that must never happen is a line of it being read as a window.
#[test]
fn the_cost_summary_fallback_yields_no_windows() {
    let text = concat!(
        "Total cost:            $0.0000\n",
        "Total duration (API):  0s\n",
        "Total duration (wall): 0s\n",
        "Total code changes:    0 lines added, 0 lines removed\n",
        "Usage:                 0 input, 0 output, 0 cache read, 0 cache write",
    );
    assert!(parse_claude_usage(text, NOW_MS).is_empty());
    assert!(!text.is_rate_limited(), "an unauthenticated probe is not a rate-limited one");
}

/// A timed-out `/usage` probe sends `SIGTERM` and grants a grace window
/// before `SIGKILL`, rather than dropping `Command::output()` straight into
/// `SIGKILL` mid-refresh.
#[tokio::test]
async fn a_timed_out_usage_probe_exits_gracefully_with_sigterm() {
    use std::os::unix::fs::PermissionsExt;

    let home = tempfile::tempdir().expect("tempdir");
    let flushed = home.path().join("flushed.txt");
    let fake = home.path().join("fake-claude-usage.sh");
    let script = format!(
        "#!/bin/sh\ntrap 'sleep 0.1; echo saved > \"{flushed}\"; exit 0' TERM\nwhile true; do sleep 0.05; done\n",
        flushed = flushed.display(),
    );
    std::fs::write(&fake, script).expect("write script");
    std::fs::set_permissions(&fake, std::fs::Permissions::from_mode(0o755)).expect("chmod");

    let roots = ProbeRoots::of(&droppen_instance::paths::Paths::new(home.path().to_path_buf()));
    let result = claude_usage_with(&roots, &fake, None, Duration::from_millis(250)).await;
    assert_eq!(result.error, Some(QuotaProbeError::ProbeFailed));
    assert!(result.windows.is_empty());
    assert_eq!(std::fs::read_to_string(&flushed).expect("SIGTERM flush marker").trim(), "saved");
}
