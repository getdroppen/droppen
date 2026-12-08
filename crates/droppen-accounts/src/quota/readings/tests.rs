use super::*;
use serde_json::Value;

const MINUTE: i64 = 60_000;

fn stored(label: &str, minutes: i64, used: f64, at_ms: i64, source: QuotaReadingSource) -> StoredWindow {
    StoredWindow::new(QuotaWindow::new(label.to_string(), minutes, used, None), at_ms, source)
}

fn labels(windows: &[StoredWindow]) -> Vec<&str> {
    windows.iter().map(|w| w.label.as_str()).collect()
}

#[test]
fn a_merge_replaces_the_windows_it_names_and_keeps_the_rest_with_their_own_instants() {
    let t0 = 1_790_000_000_000;
    let mut reading = SharedReading::default();
    reading.merge(
        vec![
            QuotaWindow::new("5h".into(), 300, 10.0, None),
            QuotaWindow::new("weekly".into(), 10080, 40.0, None),
            QuotaWindow::new("weekly (Fable)".into(), 10080, 80.0, None),
        ],
        t0,
        QuotaReadingSource::Probe,
    );
    // A session event names two of the three.
    reading.merge(
        vec![
            QuotaWindow::new("5h".into(), 300, 19.0, None),
            QuotaWindow::new("weekly".into(), 10080, 46.0, None),
        ],
        t0 + 20 * MINUTE,
        QuotaReadingSource::Session,
    );

    assert_eq!(labels(&reading.windows), ["5h", "weekly", "weekly (Fable)"]);
    let by = |label: &str| reading.windows.iter().find(|w| w.label == label).expect(label).clone();
    assert_eq!(by("5h").used_percent, 19.0);
    assert_eq!(by("5h").read_at_ms, t0 + 20 * MINUTE);
    assert_eq!(by("5h").source, QuotaReadingSource::Session);
    assert_eq!(by("weekly").read_at_ms, t0 + 20 * MINUTE);
    assert_eq!(by("weekly (Fable)").used_percent, 80.0, "a window the event does not name is kept");
    assert_eq!(by("weekly (Fable)").read_at_ms, t0, "with its own, older, instant");
    assert_eq!(by("weekly (Fable)").source, QuotaReadingSource::Probe);

    let newest = reading.newest().expect("a newest window");
    assert_eq!(newest.read_at_ms, t0 + 20 * MINUTE, "the login's instant is its newest window's");
    assert_eq!(newest.source, QuotaReadingSource::Session);

    // A reading older than what is held cannot wind a window back.
    reading.merge(
        vec![QuotaWindow::new("5h".into(), 300, 99.0, None)],
        t0 + MINUTE,
        QuotaReadingSource::Probe,
    );
    assert_eq!(by_label(&reading, "5h").used_percent, 19.0);

    // Stamped on the way out.
    let shown = by_label(&reading, "weekly (Fable)").to_window();
    assert_eq!(shown.updated_at.0, Some(iso_ms(t0)));
}

fn by_label(reading: &SharedReading, label: &str) -> StoredWindow {
    reading.windows.iter().find(|w| w.label == label).expect(label).clone()
}

#[test]
fn a_failed_probe_keeps_the_windows_and_records_its_verdict() {
    let t0 = 1_790_000_000_000;
    let mut reading = SharedReading::default();
    reading.record_probe(
        UsageProbe {
            windows: vec![QuotaWindow::new("5h".into(), 300, 10.0, None)],
            error: None,
            rate_limited: false,
        },
        t0,
    );
    assert_eq!(reading.windows.len(), 1);
    assert_eq!(reading.probe_error, None);

    reading.record_probe(
        UsageProbe {
            windows: vec![],
            error: Some(QuotaProbeError::NotLoggedIn),
            rate_limited: false,
        },
        t0 + MINUTE,
    );
    assert_eq!(reading.windows.len(), 1, "a failure must not blank the panel");
    assert_eq!(reading.windows[0].read_at_ms, t0, "and must not claim to be fresh");
    assert_eq!(reading.probe_error, Some(QuotaProbeError::NotLoggedIn));
    assert_eq!(reading.probe_error_at_ms, Some(t0 + MINUTE));
    assert_eq!(reading.probed_at_ms, Some(t0 + MINUTE));

    // A clean probe clears the verdict.
    reading.record_probe(
        UsageProbe {
            windows: vec![QuotaWindow::new("5h".into(), 300, 12.0, None)],
            error: None,
            rate_limited: false,
        },
        t0 + 40 * MINUTE,
    );
    assert_eq!(reading.probe_error, None);
    assert_eq!(reading.probe_error_at_ms, None);
}

#[test]
fn the_fallback_probes_only_a_stale_login_with_no_recent_failure() {
    let after = DEFAULT_FALLBACK_AFTER;
    let t0 = 1_790_000_000_000;

    // Never read at all: probe it.
    assert_eq!(SharedReading::default().fallback(t0, after), Fallback::Due);

    let mut reading = SharedReading::default();
    reading.merge(vec![QuotaWindow::new("5h".into(), 300, 10.0, None)], t0, QuotaReadingSource::Session);
    assert_eq!(reading.fallback(t0 + 14 * MINUTE, after), Fallback::Fresh, "a session read it lately");
    assert_eq!(reading.fallback(t0 + 15 * MINUTE, after), Fallback::Due, "nothing has run for 15 minutes");

    // A transient probe failure holds off for half an hour and then retries.
    let mut failed = reading.clone();
    failed.record_probe(
        UsageProbe {
            windows: vec![],
            error: Some(QuotaProbeError::ProbeFailed),
            rate_limited: false,
        },
        t0 + 20 * MINUTE,
    );
    assert_eq!(
        failed.fallback(t0 + 49 * MINUTE, after),
        Fallback::BackingOff { until_ms: t0 + 50 * MINUTE },
        "ProbeFailed backs off for 30 minutes"
    );
    assert_eq!(
        failed.fallback(t0 + 50 * MINUTE, after),
        Fallback::Due,
        "ProbeFailed is forgiven after 30 minutes"
    );

    // NotLoggedIn backs off for 12 hours instead of hammering every 30
    // minutes, while still allowing a future probe to self-heal if a parser
    // or format change caused a false verdict.
    let mut dead = reading.clone();
    let dead_at = t0 + 20 * MINUTE;
    dead.record_probe(
        UsageProbe {
            windows: vec![],
            error: Some(QuotaProbeError::NotLoggedIn),
            rate_limited: false,
        },
        dead_at,
    );
    let dead_until = dead_at + NOT_LOGGED_IN_BACKOFF.as_millis() as i64;
    assert_eq!(dead.fallback(t0 + 49 * MINUTE, after), Fallback::BackingOff { until_ms: dead_until });
    assert_eq!(
        dead.fallback(t0 + 50 * MINUTE, after),
        Fallback::BackingOff { until_ms: dead_until },
        "must not retry after 30 minutes"
    );
    assert_eq!(
        dead.fallback(dead_until - 1, after),
        Fallback::BackingOff { until_ms: dead_until },
        "stays backed off for the full 12 hours"
    );
    assert_eq!(
        dead.fallback(dead_until, after),
        Fallback::Due,
        "eventually probes again so a parser fix can self-heal without re-login"
    );
    dead.clear_probe_error();
    assert_eq!(dead.probe_error, None);
    assert_eq!(dead.probe_error_at_ms, None);
    assert!(!dead.probe_rate_limited);
    assert_eq!(
        dead.fallback(t0 + 50 * MINUTE, after),
        Fallback::Due,
        "clearing the error re-enables probing immediately"
    );

    // A 429 keeps its own backoff.
    let mut limited = reading.clone();
    limited.record_probe(
        UsageProbe {
            windows: vec![],
            error: Some(QuotaProbeError::ProbeFailed),
            rate_limited: true,
        },
        t0 + 20 * MINUTE,
    );
    assert!(limited.probe_rate_limited);
    let until_ms = t0 + 20 * MINUTE + RATE_LIMIT_BACKOFF.as_millis() as i64;
    assert_eq!(limited.fallback(t0 + 21 * MINUTE, after), Fallback::BackingOff { until_ms });

    // A fresh session reading beats a stale failure: nothing to probe for.
    let mut revived = limited.clone();
    revived.merge(
        vec![QuotaWindow::new("5h".into(), 300, 30.0, None)],
        t0 + 60 * MINUTE,
        QuotaReadingSource::Session,
    );
    assert_eq!(revived.fallback(t0 + 61 * MINUTE, after), Fallback::Fresh);
}

#[test]
fn a_held_probe_lock_turns_the_second_prober_away() {
    let dir = tempfile::tempdir().expect("tempdir");
    let path = dir.path().join("claude").join(PROBE_LOCK_NAME);

    // Two handles, opened separately, stand in for two instances.
    let first = ProbeLock::try_acquire(&path).expect("lockable").expect("the first prober gets it");
    assert!(path.exists(), "the lock creates its own directory");
    assert!(
        ProbeLock::try_acquire(&path).expect("lockable").is_none(),
        "a second prober skips rather than waits"
    );
    drop(first);
    assert!(
        ProbeLock::try_acquire(&path).expect("lockable").is_some(),
        "and gets it once the first is done"
    );
}

#[test]
fn the_shared_file_round_trips_and_is_replaced_whole() {
    let dir = tempfile::tempdir().expect("tempdir");
    let path = dir.path().join("accounts").join("x").join("usage.json");
    assert_eq!(load(&path), SharedReading::default(), "no file is an empty reading");

    let t0 = 1_790_000_000_000;
    let written = update(&path, |r| {
        r.merge(
            vec![QuotaWindow::new("5h".into(), 300, 19.0, Some("2026-09-26T15:20:00.000Z".into()))],
            t0,
            QuotaReadingSource::Session,
        );
        r.record_probe(
            UsageProbe {
                windows: vec![],
                error: Some(QuotaProbeError::NotLoggedIn),
                rate_limited: false,
            },
            t0 + MINUTE,
        );
    })
    .expect("written");
    assert_eq!(load(&path), written, "what is read back is what was written");

    let raw: Value = serde_json::from_slice(&std::fs::read(&path).expect("file")).expect("json");
    assert_eq!(raw["windows"][0]["source"], "session");
    assert_eq!(raw["windows"][0]["readAtMs"], t0);
    assert_eq!(raw["probeError"], "not_logged_in");
    assert_eq!(raw["probeErrorAtMs"], t0 + MINUTE);

    // Nothing is left beside it but the lock.
    let mut names: Vec<String> = std::fs::read_dir(path.parent().expect("dir"))
        .expect("dir")
        .map(|entry| entry.expect("entry").file_name().to_string_lossy().into_owned())
        .collect();
    names.sort();
    assert_eq!(names, ["usage.json", "usage.json.lock"]);

    // Garbage on disk is a fresh start, not a failure.
    std::fs::write(&path, b"{ not json").expect("garbage");
    assert_eq!(load(&path), SharedReading::default());
    update(&path, |r| {
        r.merge(vec![QuotaWindow::new("weekly".into(), 10080, 1.0, None)], t0, QuotaReadingSource::Probe)
    })
    .expect("rewritten");
    assert_eq!(labels(&load(&path).windows), ["weekly"]);
}

/// Writers that race lose nothing: each one's read-modify-write happens
/// under the lock, so every label lands.
#[test]
fn concurrent_writers_serialize_on_the_file_lock() {
    let dir = tempfile::tempdir().expect("tempdir");
    let path = dir.path().join("usage.json");
    let threads: Vec<_> = (0..8)
        .map(|n| {
            let path = path.clone();
            std::thread::spawn(move || {
                update(&path, |r| {
                    r.merge(
                        vec![QuotaWindow::new(format!("w{n}"), 60, n as f64, None)],
                        1,
                        QuotaReadingSource::Session,
                    )
                })
                .expect("written");
            })
        })
        .collect();
    for thread in threads {
        thread.join().expect("writer");
    }
    assert_eq!(load(&path).windows.len(), 8);
}

#[test]
fn session_readings_are_written_at_most_once_per_interval() {
    let start = Instant::now();
    let reading = |used: f64, at: i64| vec![stored("5h", 300, used, at, QuotaReadingSource::Session)];
    let mut throttle = Throttle::default();

    // The first goes straight through.
    assert_eq!(throttle.offer(start, reading(1.0, 1)), Offer::Write(reading(1.0, 1)));
    assert!(throttle.pending().is_empty());

    // Inside the interval: held, and a flush is asked for when it is up.
    let five = Duration::from_secs(5);
    assert_eq!(
        throttle.offer(start + five, reading(2.0, 2)),
        Offer::Hold(Some(SESSION_FLUSH_EVERY - five))
    );
    // Another: held too, newest kept, no second flush asked for.
    assert_eq!(throttle.offer(start + five * 2, reading(3.0, 3)), Offer::Hold(None));
    assert_eq!(throttle.pending(), reading(3.0, 3).as_slice(), "the newest reading is what is held");

    // The interval is not up yet, so a periodic sweep leaves it...
    assert_eq!(throttle.due(start + five * 2), None);
    // ...and once it is, the held reading goes out.
    assert_eq!(throttle.due(start + SESSION_FLUSH_EVERY), Some(reading(3.0, 3)));
    assert_eq!(throttle.due(start + SESSION_FLUSH_EVERY * 3), None, "nothing held, nothing to write");

    // The next offer after a flush is measured from that flush.
    assert_eq!(
        throttle.offer(start + SESSION_FLUSH_EVERY + five, reading(4.0, 4)),
        Offer::Hold(Some(SESSION_FLUSH_EVERY - five))
    );
    assert_eq!(
        throttle.take(start + SESSION_FLUSH_EVERY + five),
        Some(reading(4.0, 4)),
        "a scheduled flush takes it whatever the clock says"
    );
    assert_eq!(throttle.take(start + SESSION_FLUSH_EVERY + five), None);
}

#[test]
fn the_files_sit_where_both_instances_look() {
    let paths = Paths::for_instance(PathBuf::from("/home/me"), "bob");
    let id = "0b6f7a7e-2f7a-4d8e-9d0c-1a2b3c4d5e6f";
    let account = UsageLogin::Account(id.into());
    assert_eq!(
        account.reading_file(&paths),
        Some(PathBuf::from(format!("/home/me/.local/share/remote-hand/accounts/{id}/usage.json"))),
        "machine-level, beside the usage login rather than in an instance"
    );
    let target = account.probe_target(&paths).expect("a target");
    assert_eq!(
        target.config_dir,
        Some(PathBuf::from(format!("/home/me/.local/share/remote-hand/accounts/{id}/claude")))
    );
    assert_eq!(
        target.lock,
        PathBuf::from(format!("/home/me/.local/share/remote-hand/accounts/{id}/claude/.rh-probe.lock"))
    );

    let local = UsageLogin::Local.probe_target(&paths).expect("a target");
    assert_eq!(local.reading_file, PathBuf::from("/home/me/.local/share/remote-hand/local-usage.json"));
    assert_eq!(local.config_dir, None);
    assert!(!local.lock.starts_with("/home/me/.claude"), "nothing is written into the user's own root");

    assert_eq!(
        UsageLogin::Account("../../etc".into()).reading_file(&paths),
        None,
        "only a uuid names a directory"
    );
}

/// A clean `/usage` probe is a complete snapshot stamped with its **start**
/// instant: obsolete windows from before the probe started are dropped,
/// while any session window recorded at or after the probe start (during
/// the 1.5–20 s probe run) survives and wins over the probe's older values.
#[test]
fn a_full_probe_snapshot_replaces_stored_windows_keeping_mid_probe_session_windows() {
    let t0 = 1_790_000_000_000;
    let probe_started = t0 + 20 * MINUTE;
    let mut reading = SharedReading::default();
    reading.merge(
        vec![
            QuotaWindow::new("5h".into(), 300, 28.0, Some(iso_ms(t0 + 180 * MINUTE))),
            QuotaWindow::new("weekly".into(), 10080, 40.0, Some(iso_ms(t0 + 7 * 24 * 60 * MINUTE))),
            QuotaWindow::new("weekly (Fable)".into(), 10080, 100.0, Some(iso_ms(t0 + 7 * 24 * 60 * MINUTE))),
        ],
        t0,
        QuotaReadingSource::Probe,
    );
    // While the probe (started at `probe_started`) is still running, a live
    // session reports an extra family window (at `probe_started + 2 s`) and
    // an updated `weekly` (at `probe_started`), flushed before the probe
    // completes at `probe_started + 5 s`.
    reading.merge(
        vec![QuotaWindow::new("weekly".into(), 10080, 45.0, Some(iso_ms(t0 + 7 * 24 * 60 * MINUTE)))],
        probe_started,
        QuotaReadingSource::Session,
    );
    reading.merge(
        vec![QuotaWindow::new(
            "weekly (Opus)".into(),
            10080,
            97.0,
            Some(iso_ms(t0 + 7 * 24 * 60 * MINUTE)),
        )],
        probe_started + 2_000,
        QuotaReadingSource::Session,
    );

    // The probe completes later and records its snapshot against `probe_started`,
    // reporting only `weekly` (33%) without `5h`, `weekly (Fable)`, or `weekly (Opus)`.
    reading.record_probe(
        UsageProbe {
            windows: vec![QuotaWindow::new("weekly".into(), 10080, 33.0, Some(iso_ms(t0 + 7 * 24 * 60 * MINUTE)))],
            error: None,
            rate_limited: false,
        },
        probe_started,
    );

    assert_eq!(
        labels(&reading.windows),
        ["weekly", "weekly (Opus)"],
        "obsolete pre-probe 5h and weekly (Fable) are dropped; mid-probe session windows survive"
    );
    assert_eq!(
        by_label(&reading, "weekly").used_percent,
        45.0,
        "session reading at >= probe_started wins over the probe's older value"
    );
    assert_eq!(by_label(&reading, "weekly").source, QuotaReadingSource::Session);
    assert_eq!(by_label(&reading, "weekly (Opus)").used_percent, 97.0);
    assert_eq!(by_label(&reading, "weekly (Opus)").source, QuotaReadingSource::Session);
}

/// Session ingest prunes windows whose reset has already passed and that
/// are absent from the new reading, while retaining unexpired windows.
#[test]
fn session_ingest_prunes_past_reset_absent_windows_and_keeps_unexpired_ones() {
    let t0 = 1_790_000_000_000;
    let t1 = t0 + 5 * 24 * 60 * MINUTE;
    let mut reading = SharedReading::default();
    reading.merge(
        vec![
            // Reset already passed before t1.
            QuotaWindow::new("5h".into(), 300, 28.0, Some(iso_ms(t0 + 300 * MINUTE))),
            // Reset still in the future at t1.
            QuotaWindow::new("weekly (Fable)".into(), 10080, 60.0, Some(iso_ms(t1 + 2 * 24 * 60 * MINUTE))),
            QuotaWindow::new("weekly".into(), 10080, 40.0, Some(iso_ms(t1 + 2 * 24 * 60 * MINUTE))),
        ],
        t0,
        QuotaReadingSource::Probe,
    );

    // New session reading reports only `weekly` (five_hour is null on this plan).
    reading.merge(
        vec![QuotaWindow::new("weekly".into(), 10080, 52.0, Some(iso_ms(t1 + 2 * 24 * 60 * MINUTE)))],
        t1,
        QuotaReadingSource::Session,
    );

    assert_eq!(
        labels(&reading.windows),
        ["weekly", "weekly (Fable)"],
        "past-reset 5h is pruned; active weekly (Fable) is kept"
    );
    assert_eq!(by_label(&reading, "weekly").used_percent, 52.0);
}

/// Past-reset windows are excluded from `active_windows`: a session-only
/// login whose windows have all reset becomes due, while a clean probe
/// whose returned windows have already reset still stays `Fresh` for
/// `fallback_after` (15 m) so the 60 s sweep respects the ≤4 probes/h cap.
#[test]
fn past_reset_windows_are_never_active_and_clean_probe_respects_fallback_budget() {
    let t0 = 1_790_000_000_000;
    let mut reading = SharedReading::default();
    reading.merge(
        vec![
            QuotaWindow::new("5h".into(), 300, 70.0, Some(iso_ms(t0 + 2 * MINUTE))),
            QuotaWindow::new("weekly".into(), 10080, 40.0, Some(iso_ms(t0 + 60 * MINUTE))),
        ],
        t0,
        QuotaReadingSource::Session,
    );

    // At t0 + 3m: 5h has reset, weekly is still active.
    let active: Vec<&str> = reading.active_windows(t0 + 3 * MINUTE).iter().map(|w| w.label.as_str()).collect();
    assert_eq!(active, ["weekly"]);
    assert_eq!(reading.fallback(t0 + 3 * MINUTE, DEFAULT_FALLBACK_AFTER), Fallback::Fresh);

    // Session-only login whose windows all reset becomes Due once.
    let mut all_expired = SharedReading::default();
    all_expired.merge(
        vec![QuotaWindow::new("5h".into(), 300, 70.0, Some(iso_ms(t0 + 2 * MINUTE)))],
        t0,
        QuotaReadingSource::Session,
    );
    assert!(all_expired.active_windows(t0 + 3 * MINUTE).is_empty());
    assert_eq!(all_expired.fallback(t0 + 3 * MINUTE, DEFAULT_FALLBACK_AFTER), Fallback::Due);

    // Once a clean probe runs and returns only already-reset windows,
    // `probed_at_ms` keeps the login Fresh for `DEFAULT_FALLBACK_AFTER`
    // (15 min) instead of re-probing on every 60 s sweep.
    let probed_at = t0 + 3 * MINUTE;
    all_expired.record_probe(
        UsageProbe {
            windows: vec![QuotaWindow::new("5h".into(), 300, 0.0, Some(iso_ms(probed_at - 1_000)))],
            error: None,
            rate_limited: false,
        },
        probed_at,
    );
    assert!(all_expired.active_windows(probed_at + 1_000).is_empty());
    assert_eq!(
        all_expired.fallback(probed_at + 1_000, DEFAULT_FALLBACK_AFTER),
        Fallback::Fresh,
        "1 s after clean probe must stay Fresh"
    );
    assert_eq!(
        all_expired.fallback(probed_at + MINUTE, DEFAULT_FALLBACK_AFTER),
        Fallback::Fresh,
        "60 s sweep after clean probe must stay Fresh"
    );
    assert_eq!(
        all_expired.fallback(probed_at + 14 * MINUTE, DEFAULT_FALLBACK_AFTER),
        Fallback::Fresh,
        "still inside 15-minute fallback budget"
    );
    assert_eq!(
        all_expired.fallback(probed_at + 15 * MINUTE, DEFAULT_FALLBACK_AFTER),
        Fallback::Due,
        "becomes Due once 15-minute fallback budget elapses"
    );
}
