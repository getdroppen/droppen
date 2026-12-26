use super::*;
use crate::rest::iso_ms;

const ACCOUNT: &str = "0b6f7a7e-2f7a-4d8e-9d0c-1a2b3c4d5e6f";

/// A cache over a home of its own, so its shared files are the test's.
fn cache_in(home: &Path) -> Arc<QuotaCache> {
    Arc::new(QuotaCache::new(Arc::new(Paths::new(home.to_path_buf())), Logins::stand_ins()))
}

fn account(id: &str, kind: AccountKind, usage_enabled: bool) -> Account {
    Account {
        id: id.into(),
        label: "Account".into(),
        kind,
        email: Optional(None),
        usage_enabled,
        created_at: String::new(),
        updated_at: String::new(),
        unverified: Optional(None),
        provider: crate::store::AccountProvider::Claude,
        env_keys: Optional(None),
        rest: Vec::new(),
        rotation: kind == AccountKind::OauthToken,
        auto_compact_window: Optional(None),
    }
}

/// The windows an `allowed` event names: 19 % of the 5 h window and 46 %
/// of the week, as a session hands them over, with reset instants in the
/// future so they are active at the current wall clock.
fn allowed_windows() -> Vec<QuotaWindow> {
    let base = now_ms();
    vec![
        QuotaWindow::new("5h".into(), 300, 19.0, Some(iso_ms(base + 3 * 3_600_000))),
        QuotaWindow::new("weekly".into(), 10080, 46.0, Some(iso_ms(base + 4 * 86_400_000))),
    ]
}

/// The poll budget, stated as the arithmetic that produces it.
///
/// 429 is keyed by account, so the panel is spending the same allowance the
/// user's real work needs. Codex still reuses a reading for [`USAGE_TTL`],
/// which caps it at 20 an hour. A Claude login is probed only once its
/// newest window is older than the fallback threshold — at most four an hour
/// at the default, machine wide, and none while a session is reading it — and
/// any failure takes it down to two.
#[test]
fn the_poll_budget_is_the_fallback_threshold_and_the_backoffs() {
    assert_eq!(3600 / USAGE_TTL.as_secs(), 20, "Codex: the TTL is the poll budget");
    assert_eq!(
        3600 / readings::DEFAULT_FALLBACK_AFTER.as_secs(),
        4,
        "a Claude login nothing has read lately"
    );
    assert!(
        readings::DEFAULT_FALLBACK_AFTER >= USAGE_TTL * 5,
        "the fallback is far rarer than the old 3-minute cycle"
    );

    // The backoff has to be a real reduction, not a rounding of the same
    // number, or a rate-limited account keeps spending its allowance.
    assert!(
        RATE_LIMIT_BACKOFF > readings::DEFAULT_FALLBACK_AFTER,
        "a 429 must cost more than one skipped poll"
    );
    assert_eq!(3600 / RATE_LIMIT_BACKOFF.as_secs(), 2, "a backed-off login is probed twice an hour");
    assert_eq!(3600 / readings::PROBE_FAILURE_BACKOFF.as_secs(), 2, "and so is one whose probe failed");
}

/// A reading is on the panel the moment the event arrives; the file — which
/// the other instance reads — is written at most once per interval.
#[test]
fn a_session_reading_is_seen_at_once_and_written_at_most_once_per_interval() {
    let home = tempfile::tempdir().expect("tempdir");
    let ours = cache_in(home.path());
    let theirs = cache_in(home.path());
    let login = UsageLogin::Account(ACCOUNT.into());
    let start = Instant::now();
    let t0 = 1_790_000_000_000;

    ours.ingest_session_at(login.clone(), false, allowed_windows(), t0, start);
    let file = login.reading_file(&ours.paths).expect("a file");
    assert!(file.is_file(), "the first reading is written straight away");
    for cache in [&ours, &theirs] {
        let reading = cache.cached(&login);
        assert_eq!(reading.windows.len(), 2);
        assert_eq!(reading.source, Some(QuotaReadingSource::Session));
        assert_eq!(reading.updated_at.as_deref(), Some(crate::rest::iso_ms(t0).as_str()));
        assert_eq!(reading.windows[0].updated_at.0, reading.updated_at, "each window says when it was read");
    }

    // Five seconds on: held here, visible here, not yet on file.
    let mut newer = allowed_windows();
    newer[0] = QuotaWindow::new("5h".into(), 300, 25.0, None);
    ours.ingest_session_at(login.clone(), false, newer, t0 + 5_000, start + Duration::from_secs(5));
    assert_eq!(ours.cached(&login).windows[0].used_percent, 25.0, "this instance shows it at once");
    assert_eq!(theirs.cached(&login).windows[0].used_percent, 19.0, "the file still has the last write");

    // The flush the throttle asked for.
    ours.flush(&login, true);
    assert_eq!(
        theirs.cached(&login).windows[0].used_percent,
        25.0,
        "and now the other instance sees it too"
    );
    assert_eq!(
        theirs.cached(&login).updated_at.as_deref(),
        Some(crate::rest::iso_ms(t0 + 5_000).as_str())
    );
}

/// The user's own login is filed beside the accounts, never in `~/.claude`.
#[test]
fn a_local_session_reading_lands_in_the_local_file() {
    let home = tempfile::tempdir().expect("tempdir");
    let cache = cache_in(home.path());
    cache.ingest_session(UsageLogin::Local, allowed_windows());
    assert!(cache.paths.data_dir().join("local-usage.json").is_file());
    assert!(!home.path().join(".claude").exists(), "nothing is written into the user's own root");
    assert_eq!(cache.cached(&UsageLogin::Local).windows.len(), 2);
}

/// Every account shows what its sessions read — an OAuth account with its
/// probe off and an env account included — while only the probeable ones
/// are ever probed or carry a probe's verdict.
#[test]
fn an_account_with_its_probe_off_still_shows_what_its_sessions_read() {
    let home = tempfile::tempdir().expect("tempdir");
    let cache = cache_in(home.path());
    let off = account(ACCOUNT, AccountKind::OauthToken, false);
    let env = account("1b6f7a7e-2f7a-4d8e-9d0c-1a2b3c4d5e6f", AccountKind::Env, false);
    let on = account("2b6f7a7e-2f7a-4d8e-9d0c-1a2b3c4d5e6f", AccountKind::OauthToken, true);
    let accounts = vec![off.clone(), env.clone(), on.clone()];

    cache.ingest_session(UsageLogin::Account(off.id.clone()), allowed_windows());
    cache.ingest_session(UsageLogin::Account(env.id.clone()), allowed_windows());
    // A verdict left on file from when the probe was on is not reported.
    let file = UsageLogin::Account(off.id.clone()).reading_file(&cache.paths).expect("a file");
    readings::update(&file, |shared| {
        shared.record_probe(
            UsageProbe {
                windows: vec![],
                error: Some(QuotaProbeError::NotLoggedIn),
                rate_limited: false,
            },
            now_ms(),
        )
    })
    .expect("written");

    let quotas = cache.account_quotas(&accounts, None, &LocalPlan::default());
    for quota in &quotas[..2] {
        assert_eq!(
            quota.windows.len(),
            2,
            "{}: a session reading is shown whatever the probe setting",
            quota.id
        );
        assert_eq!(quota.source.0, Some(QuotaReadingSource::Session));
        assert!(quota.updated_at.0.is_some());
        assert_eq!(quota.error.0, None, "no probe runs for it, so there is no verdict to show");
    }
    assert!(quotas[2].windows.is_empty(), "nothing has read the third yet");
    assert_eq!(quotas[2].source.0, None);

    // The fallback looks after the opted-in probeable account only (no bare
    // hardcoded local logins when no `Local` account row is present).
    assert_eq!(
        probe_logins(&accounts),
        [(UsageLogin::Account(on.id.clone()), AccountProvider::Claude, AccountKind::OauthToken)]
    );
    assert!(cache.in_flight.lock().expect("lock").is_empty());
}

#[tokio::test]
async fn a_fresh_reading_is_not_re_probed() {
    let home = tempfile::tempdir().expect("tempdir");
    let cache = cache_in(home.path());
    let login = UsageLogin::Account(ACCOUNT.into());
    cache.ingest_session(login.clone(), allowed_windows());
    assert!(cache.fallback(&login).is_none(), "a session read it moments ago");
    assert!(cache.in_flight.lock().expect("lock").is_empty());
}

/// The other instance holds the probe lock: this one skips, spawns nothing
/// and writes nothing, because the other's result will land in the file.
#[tokio::test]
async fn a_probe_another_process_is_running_is_skipped() {
    let home = tempfile::tempdir().expect("tempdir");
    let cache = cache_in(home.path());
    let login = UsageLogin::Account(ACCOUNT.into());
    let target = login.probe_target(&cache.paths).expect("a target");
    // Stale, so the probe would otherwise be due.
    readings::update(&target.reading_file, |shared| {
        shared.merge(allowed_windows(), now_ms() - 60 * 60 * 1000, QuotaReadingSource::Session)
    })
    .expect("written");
    assert!(cache.fallback_due(&login));
    let before = std::fs::read(&target.reading_file).expect("file");

    let held = readings::ProbeLock::try_acquire(&target.lock).expect("lockable").expect("free");
    cache.probe(&login, &target).await;
    assert_eq!(
        std::fs::read(&target.reading_file).expect("file"),
        before,
        "no probe ran, so nothing was recorded"
    );
    drop(held);
}

/// Under the lock the decision is asked again: a reading that arrived while
/// this probe queued means there is nothing left to probe for.
#[tokio::test]
async fn a_probe_that_finds_a_fresh_reading_under_the_lock_does_not_run() {
    let home = tempfile::tempdir().expect("tempdir");
    let cache = cache_in(home.path());
    let login = UsageLogin::Account(ACCOUNT.into());
    let target = login.probe_target(&cache.paths).expect("a target");
    cache.ingest_session(login.clone(), allowed_windows());
    let before = std::fs::read(&target.reading_file).expect("file");
    cache.probe(&login, &target).await;
    assert_eq!(std::fs::read(&target.reading_file).expect("file"), before);
    assert!(target.lock.exists(), "the lock was taken, and the decision asked again under it");
}

/// Evidence that a login worked at one time ends an older `NotLoggedIn` and
/// nothing else: a verdict since then stays, and so does the wait after a 429,
/// also one written while the evidence is being filed.
#[test]
fn a_login_that_worked_ends_only_an_older_not_logged_in() {
    let home = tempfile::tempdir().expect("tempdir");
    let cache = cache_in(home.path());
    let login = UsageLogin::Local;
    let file = login.reading_file(&cache.paths).expect("file");
    let at = now_ms();
    let write = |probe: UsageProbe| {
        readings::update(&file, |shared| {
            shared.merge(allowed_windows(), at - 60_000, QuotaReadingSource::Session);
            shared.record_probe(probe, at);
        })
        .expect("written")
    };

    let signed_out = write(UsageProbe::not_logged_in());
    for before_ms in [at - 1, at] {
        cache.clear_not_logged_in_before(&login, before_ms);
        assert_eq!(readings::load(&file), signed_out, "a verdict {} ms newer", at - before_ms);
    }
    cache.clear_not_logged_in_before(&login, at + 1);
    let cleared = readings::load(&file);
    assert_eq!((cleared.probe_error, cleared.windows.len()), (None, 2));

    let limited = write(UsageProbe::failed(true));
    cache.clear_not_logged_in_before(&login, at + 1);
    assert_eq!(readings::load(&file), limited, "a 429 keeps its wait");

    write(UsageProbe::not_logged_in());
    let mut clearing = None;
    let limited = readings::update(&file, |shared| {
        // The file still says `NotLoggedIn` until this closure returns, and its
        // lock is held: the other thread reads the one and waits for the other.
        let (cache, login) = (cache.clone(), login.clone());
        clearing = Some(std::thread::spawn(move || cache.clear_not_logged_in_before(&login, at + 1)));
        std::thread::sleep(Duration::from_millis(300));
        shared.record_probe(UsageProbe::failed(true), at);
    })
    .expect("written");
    clearing.expect("started").join().expect("cleared");
    assert_eq!(readings::load(&file), limited, "a 429 written in between keeps its wait");
}

/// `NotLoggedIn` backs off for 12 hours instead of retrying every 30
/// minutes, and eventually becomes due again so a parser fix can self-heal;
/// `clear_probe_error` clears the verdict immediately while keeping any
/// previously stored windows.
///
/// A newer session reading heals `NotLoggedIn` for `UsageLogin::Local` (same
/// `~/.claude` credential), but NOT for a stored account (whose sessions run
/// on a `setup-token` rather than the `/usage` login).
#[test]
fn not_logged_in_stops_retries_until_cleared_or_healed_on_local() {
    let home = tempfile::tempdir().expect("tempdir");
    let cache = cache_in(home.path());
    let account = UsageLogin::Account(ACCOUNT.into());
    let account_file = account.reading_file(&cache.paths).expect("account file");
    let hours_ago = now_ms() - 4 * 60 * 60 * 1000;

    readings::update(&account_file, |shared| {
        shared.merge(allowed_windows(), hours_ago - 60_000, QuotaReadingSource::Session);
        shared.record_probe(
            UsageProbe {
                windows: vec![],
                error: Some(QuotaProbeError::NotLoggedIn),
                rate_limited: false,
            },
            hours_ago,
        );
    })
    .expect("written");

    assert!(!cache.fallback_due(&account), "NotLoggedIn stops the 30-minute retry loop");
    assert_eq!(cache.cached(&account).error, Some(QuotaProbeError::NotLoggedIn));

    // A fresh session reading on the stored account uses setup-token, so it
    // updates the windows without claiming the /usage login healed.
    cache.ingest_session(account.clone(), allowed_windows());
    assert_eq!(cache.cached(&account).error, Some(QuotaProbeError::NotLoggedIn));
    assert!(!cache.fallback_due(&account));

    // Re-verifying the usage login clears the error while keeping the windows.
    cache.clear_probe_error(&account);
    let cleared = cache.cached(&account);
    assert_eq!(cleared.error, None);
    assert_eq!(cleared.windows.len(), 2, "windows survive clearing probeError");

    // After the 12-hour backoff elapses, a stale account becomes due again
    // so a Droppen upgrade fixing a `/usage` parser change can self-heal.
    let thirteen_hours_ago = now_ms() - 13 * 60 * 60 * 1000;
    let aged_account = UsageLogin::Account("cccccccc-dddd-eeee-ffff-000000000000".into());
    let aged_file = aged_account.reading_file(&cache.paths).expect("aged file");
    readings::update(&aged_file, |shared| {
        shared.record_probe(
            UsageProbe {
                windows: vec![],
                error: Some(QuotaProbeError::NotLoggedIn),
                rate_limited: false,
            },
            thirteen_hours_ago,
        );
    })
    .expect("written");
    assert!(cache.fallback_due(&aged_account), "NotLoggedIn becomes due again after 12h backoff");

    // On the local login, a newer session reading proves `~/.claude` works again.
    let local_file = UsageLogin::Local.reading_file(&cache.paths).expect("local file");
    readings::update(&local_file, |shared| {
        shared.record_probe(
            UsageProbe {
                windows: vec![],
                error: Some(QuotaProbeError::NotLoggedIn),
                rate_limited: false,
            },
            hours_ago,
        );
    })
    .expect("written");
    assert!(!cache.fallback_due(&UsageLogin::Local));
    cache.ingest_session(UsageLogin::Local, allowed_windows());
    assert_eq!(cache.cached(&UsageLogin::Local).error, None, "local session heals local NotLoggedIn");
}

/// Past-reset windows are never returned by `cached()`, and session ingest
/// prunes absent expired windows from the shared reading file.
#[test]
fn past_reset_windows_are_never_returned_and_pruned_on_session_ingest() {
    let home = tempfile::tempdir().expect("tempdir");
    let cache = cache_in(home.path());
    let login = UsageLogin::Account(ACCOUNT.into());
    let file = login.reading_file(&cache.paths).expect("file");
    let now = now_ms();

    // Seed a past-reset 5h window and an active weekly window.
    readings::update(&file, |shared| {
        shared.merge(
            vec![
                QuotaWindow::new("5h".into(), 300, 72.0, Some(iso_ms(now - 60 * 60 * 1000))),
                QuotaWindow::new("weekly".into(), 10080, 33.0, Some(iso_ms(now + 4 * 86_400_000))),
            ],
            now - 2 * 60 * 60 * 1000,
            QuotaReadingSource::Probe,
        );
    })
    .expect("written");

    // `cached()` never surfaces the past-reset 5h window.
    let reading = cache.cached(&login);
    let labels: Vec<&str> = reading.windows.iter().map(|w| w.label.as_str()).collect();
    assert_eq!(labels, ["weekly"]);

    // A weekly-only session reading prunes the expired absent 5h window on disk.
    cache.ingest_session(
        login.clone(),
        vec![QuotaWindow::new("weekly".into(), 10080, 35.0, Some(iso_ms(now + 4 * 86_400_000)))],
    );
    let on_disk = readings::load(&file);
    let disk_labels: Vec<&str> = on_disk.windows.iter().map(|w| w.label.as_str()).collect();
    assert_eq!(disk_labels, ["weekly"]);

    // When every stored window has passed reset, `cached()` returns zero
    // windows while keeping `updated_at` so the UI shows idle/no current data.
    let idle = UsageLogin::Account("3b6f7a7e-2f7a-4d8e-9d0c-1a2b3c4d5e6f".into());
    let idle_file = idle.reading_file(&cache.paths).expect("idle file");
    readings::update(&idle_file, |shared| {
        shared.merge(
            vec![QuotaWindow::new("5h".into(), 300, 50.0, Some(iso_ms(now - 10 * 60 * 1000)))],
            now - 60 * 60 * 1000,
            QuotaReadingSource::Probe,
        );
    })
    .expect("written");
    let idle_reading = cache.cached(&idle);
    assert!(idle_reading.windows.is_empty(), "expired windows must never be shown");
    assert!(idle_reading.updated_at.is_some());
}

/// Real production interleaving (M2): while a `/usage` probe is in flight,
/// a session reports a window the probe omits (e.g. `weekly (Opus)` at 97%)
/// and flushes it to disk. Because `QuotaCache::probe` stamps the snapshot
/// with the probe's **start** instant, the mid-probe session window survives
/// while obsolete pre-probe windows (`5h`, `weekly (Fable)`) are dropped.
#[tokio::test]
async fn a_session_window_recorded_while_a_probe_is_in_flight_survives_the_snapshot() {
    use tokio::sync::Notify;

    struct BarrierProbe {
        inner: Arc<dyn crate::login::Login>,
        started: Arc<Notify>,
        release: Arc<Notify>,
        reply: UsageProbe,
    }
    impl crate::login::Login for BarrierProbe {
        fn spawn_env(
            &self,
            kind: crate::store::AccountKind,
            secret: &str,
            env: &[droppen_base::env_block::EnvVar],
        ) -> Result<crate::store::AccountLaunch, crate::store::AccountError> {
            self.inner.spawn_env(kind, secret, env)
        }
        fn verify<'a>(
            &'a self,
            paths: &'a Paths,
            launch: &'a crate::store::AccountLaunch,
            secrets: &'a [&'a str],
        ) -> BoxFuture<'a, crate::verify::Verdict> {
            self.inner.verify(paths, launch, secrets)
        }
        fn local_state(&self, refused_at: Option<i64>, local_reading: &readings::SharedReading) -> crate::local_login::LocalLoginState {
            self.inner.local_state(refused_at, local_reading)
        }
        fn probe<'a>(&'a self, _roots: &'a ProbeRoots, _config_dir: Option<&'a Path>) -> Option<BoxFuture<'a, UsageProbe>> {
            let started = self.started.clone();
            let release = self.release.clone();
            let reply = self.reply.clone();
            Some(Box::pin(async move {
                started.notify_one();
                release.notified().await;
                reply
            }))
        }
        fn local_plan<'a>(&'a self, _paths: &'a Paths) -> Option<BoxFuture<'a, crate::login::LocalPlan>> {
            None
        }
        fn plan_label(&self, _subscription: Option<&str>, _tier: Option<&str>) -> Option<String> {
            None
        }
        fn local_quota<'a>(&'a self, _roots: &'a ProbeRoots) -> Option<BoxFuture<'a, Option<CodexQuota>>> {
            None
        }
        fn app_server_call<'a>(
            &'a self,
            _program: &'a Path,
            _cwd: &'a Path,
            _env: &'a droppen_base::process_env::Env,
            _method: &'a str,
            _timeout: Duration,
        ) -> Option<BoxFuture<'a, Option<serde_json::Value>>> {
            None
        }
        fn rotates(&self) -> bool {
            true
        }
        fn model_family(&self, _model: Option<&str>) -> Option<&'static str> {
            None
        }
        fn reads_per_login(&self) -> bool {
            true
        }
    }

    let home = tempfile::tempdir().expect("tempdir");
    let now = now_ms();
    let future_reset = Some(iso_ms(now + 4 * 86_400_000));
    let started = Arc::new(Notify::new());
    let release = Arc::new(Notify::new());
    let logins = Logins {
        claude: Arc::new(BarrierProbe {
            inner: Logins::stand_ins().claude,
            started: started.clone(),
            release: release.clone(),
            reply: UsageProbe {
                windows: vec![QuotaWindow::new("weekly".into(), 10080, 33.0, future_reset.clone())],
                error: None,
                rate_limited: false,
            },
        }),
        codex: Logins::stand_ins().codex,
        agy: Logins::stand_ins().agy,
    };
    let paths = Arc::new(Paths::new(home.path().to_path_buf()));
    let cache = Arc::new(QuotaCache::new(paths.clone(), logins));
    let login = UsageLogin::Account(ACCOUNT.into());
    let target = login.probe_target(&paths).expect("target");

    // Pre-probe stale reading with obsolete 5h and weekly (Fable) windows.
    readings::update(&target.reading_file, |shared| {
        shared.merge(
            vec![
                QuotaWindow::new("5h".into(), 300, 28.0, future_reset.clone()),
                QuotaWindow::new("weekly".into(), 10080, 40.0, future_reset.clone()),
                QuotaWindow::new("weekly (Fable)".into(), 10080, 100.0, future_reset.clone()),
            ],
            now - 30 * 60 * 1000,
            QuotaReadingSource::Probe,
        );
    })
    .expect("seeded");

    let cache_for_probe = cache.clone();
    let login_for_probe = login.clone();
    let target_for_probe = target.clone();
    let probe_task = tokio::spawn(async move {
        cache_for_probe.probe(&login_for_probe, &target_for_probe).await;
    });

    // Wait until the probe is genuinely in flight (past `started_at = now_ms()`).
    started.notified().await;
    tokio::time::sleep(Duration::from_millis(20)).await;

    // While the probe runs, a live session reports `weekly (Opus)` at 97%
    // (absent from the probe output) and flushes to the shared file.
    let mid_probe_at = now_ms();
    readings::update(&target.reading_file, |shared| {
        shared.merge(
            vec![QuotaWindow::new("weekly (Opus)".into(), 10080, 97.0, future_reset.clone())],
            mid_probe_at,
            QuotaReadingSource::Session,
        );
    })
    .expect("mid-probe session flushed");

    // Let the probe complete and record its snapshot against `started_at`.
    release.notify_one();
    probe_task.await.expect("probe finished");

    let after = cache.cached(&login);
    let labels: Vec<&str> = after.windows.iter().map(|w| w.label.as_str()).collect();
    assert_eq!(
        labels,
        ["weekly", "weekly (Opus)"],
        "obsolete pre-probe 5h & Fable are replaced while mid-probe weekly (Opus) survives"
    );
    let opus = after.windows.iter().find(|w| w.label == "weekly (Opus)").expect("opus window");
    assert_eq!(opus.used_percent, 97.0);
}

// --------------------------------------------------------- the codex cache

fn codex_cache() -> (tempfile::TempDir, Arc<CodexQuotaCache>) {
    let home = tempfile::tempdir().expect("tempdir");
    let cache = Arc::new(CodexQuotaCache::new(
        ProbeRoots::of(&Paths::new(home.path().to_path_buf())),
        Logins::stand_ins().codex,
    ));
    (home, cache)
}

/// A reading as the app server gives one: the week spent, on `pro`.
fn codex_reading() -> CodexQuota {
    CodexQuota {
        plan: Nullable(Some("pro".into())),
        updated_at: Nullable(Some(iso_ms(1_790_000_000_000))),
        windows: vec![QuotaWindow::new("weekly".into(), 10080, 100.0, Some(iso_ms(1_790_128_010_000)))],
        source: CodexQuotaSource::AppServer,
        blocked: Nullable(Some(true)),
    }
}

#[tokio::test]
async fn a_fresh_reading_is_not_re_probed_and_a_failure_keeps_the_last_one() {
    let (_home, cache) = codex_cache();
    let good = codex_reading();

    // Planted rather than probed: nothing is spawned in a unit test.
    cache.store(Some(good.clone()));
    assert_eq!(cache.cached(), Some(good.clone()));
    assert!(cache.refresh().is_none(), "inside the TTL there is nothing to do");
    assert!(cache.in_flight.lock().expect("lock").is_none());

    cache.store(None);
    assert_eq!(cache.cached(), Some(good), "a failed probe must not blank the panel");
    assert!(cache.refresh().is_none(), "and a failure is cached too, so it costs one probe per TTL");
}

#[tokio::test]
async fn an_unprobed_cache_holds_nothing() {
    let (_home, cache) = codex_cache();
    assert_eq!(cache.cached(), None);
}

#[test]
fn only_an_unambiguous_429_counts_as_rate_limited() {
    // A 429 as a status code, beside "rate limit" / "http" / the reason phrase.
    assert!("API Error: 429 rate limit exceeded".is_rate_limited());
    assert!("HTTP/1.1 429 Too Many Requests".is_rate_limited());
    assert!("too many requests, retry after 600".is_rate_limited());

    // The false positive that matters: `/usage` is *about* rate limits, and
    // the credentials beside it carry a tier by that name. Neither is a 429.
    assert!(!r#"{"rateLimitTier": "default_max_20x"}"#.is_rate_limited());
    assert!(!"Current session: 12% used · resets Aug 11, 7:30am (UTC)".is_rate_limited());
    assert!(!"Current week (all models): 40% used".is_rate_limited());

    // Incidental 429s that must NOT trip: a standalone token count and a path
    // segment, neither near a status marker...
    assert!(!"context window: 429 tokens used, resets in 5h".is_rate_limited());
    assert!(!"wrote /home/me/.cache/claude-429/usage.json".is_rate_limited());
    // ...and a longer number that merely contains the digits.
    assert!(!"processed 4290000 tokens across the week".is_rate_limited());
}

/// Codex `Local` quota lives exclusively in the in-memory `CodexQuotaCache` and
/// never writes `<data>/accounts/<id>/usage.json`, keeping file-backed usage
/// directories exclusive to Claude and Antigravity.
#[tokio::test]
async fn codex_local_quota_stays_in_memory_and_never_writes_account_usage_json() {
    use crate::store::{AccountKind, AccountProvider, AccountsStore, Credential};

    let home = tempfile::tempdir().expect("tempdir");
    let paths = Arc::new(Paths::new(home.path().to_path_buf()));
    let store = AccountsStore::new(paths.clone(), Logins::stand_ins());
    let codex_local = store
        .create("Local Codex", AccountProvider::Codex, Credential::Local)
        .await
        .expect("create codex local");
    let login = UsageLogin::Account(codex_local.id.clone());

    // 1. probe_target_for_kind must decline Codex Local.
    assert!(
        login.probe_target_for_kind(&paths, AccountProvider::Codex, AccountKind::Local).is_none(),
        "Codex Local has no file-backed probe target"
    );

    // 2. Populating CodexQuotaCache surfaces Codex Local in Quota.accounts[]
    //    AND Quota.codex without touching `<data>/accounts/<id>/usage.json`.
    let cache = Arc::new(QuotaCache::new(paths.clone(), Logins::stand_ins()));
    cache.codex.store(Some(codex_reading()));
    let quota = cache.collect(&store).await;
    let entry = quota
        .accounts
        .iter()
        .find(|a| a.id == codex_local.id)
        .expect("codex local in Quota.accounts");
    assert_eq!(entry.plan.0.as_deref(), Some("pro"));
    assert_eq!(entry.blocked.0, Some(true));
    assert_eq!(entry.windows.len(), 1);
    assert!(quota.codex.0.is_some());

    // 3. Also exercise sweep & fallback_for_kind — none may create usage.json.
    cache.sweep(&store).await;
    assert!(
        cache.fallback_for_kind(&login, AccountProvider::Codex, AccountKind::Local).is_none(),
        "Codex Local fallback never schedules a file-backed probe"
    );
    assert!(
        !paths.data_dir().join("accounts").join(&codex_local.id).join("usage.json").exists(),
        "Codex Local MUST NEVER write accounts/<id>/usage.json"
    );
}

/// `AccountKind::Local` probes pass `config_dir: None`, share machine-wide
/// `local-usage.probe.lock` / `local-agy-usage.probe.lock`, and
/// `ingest_session_for_kind` heals a remembered `NotLoggedIn` verdict.
#[tokio::test]
async fn local_probes_use_machine_lock_none_config_dir_and_self_heal_not_logged_in() {
    use crate::store::{AccountKind, AccountProvider, AccountsStore, Credential};

    let home = tempfile::tempdir().expect("tempdir");
    let paths = Arc::new(Paths::new(home.path().to_path_buf()));
    let store = AccountsStore::new(paths.clone(), Logins::stand_ins());
    let claude_local = store
        .create("Local Claude", AccountProvider::Claude, Credential::Local)
        .await
        .expect("claude local");
    let agy_local = store
        .create("Local AGY", AccountProvider::Agy, Credential::Local)
        .await
        .expect("agy local");
    let claude_login = UsageLogin::Account(claude_local.id.clone());
    let agy_login = UsageLogin::Account(agy_local.id.clone());

    let claude_target = claude_login
        .probe_target_for_kind(&paths, AccountProvider::Claude, AccountKind::Local)
        .expect("claude local probe target");
    assert_eq!(claude_target.config_dir, None);
    assert_eq!(claude_target.lock, paths.data_dir().join("local-usage.probe.lock"));
    assert_eq!(
        claude_target.reading_file,
        paths.data_dir().join("accounts").join(&claude_local.id).join("usage.json")
    );

    let agy_target = agy_login
        .probe_target_for_kind(&paths, AccountProvider::Agy, AccountKind::Local)
        .expect("agy local probe target");
    assert_eq!(agy_target.config_dir, None);
    assert_eq!(agy_target.lock, paths.data_dir().join("local-agy-usage.probe.lock"));
    assert_eq!(
        agy_target.reading_file,
        paths.data_dir().join("accounts").join(&agy_local.id).join("usage.json")
    );

    // Seed a remembered NotLoggedIn verdict on Claude Local and confirm
    // `ingest_session_for_kind` heals it both in memory and on disk.
    let cache = Arc::new(QuotaCache::new(paths.clone(), Logins::stand_ins()));
    let earlier = now_ms() - 10_000;
    readings::update(&claude_target.reading_file, |shared| {
        shared.record_probe(UsageProbe::not_logged_in(), earlier);
    })
    .expect("seed not_logged_in");
    assert!(
        cache.is_unhealed_not_logged_in(&claude_login),
        "unhealed NotLoggedIn should be reported unavailable"
    );

    let future_reset = Some(iso_ms(now_ms() + 60 * 60 * 1000));
    cache.ingest_session_for_kind(
        claude_login.clone(),
        AccountKind::Local,
        vec![QuotaWindow::new("5h".into(), 300, 18.0, future_reset)],
    );
    assert!(
        !cache.is_unhealed_not_logged_in(&claude_login),
        "a newer session reading must heal NotLoggedIn on AccountKind::Local"
    );
    let cached = cache.cached(&claude_login);
    assert_eq!(cached.error, None);
    assert_eq!(cached.windows.len(), 1);
    assert_eq!(cached.windows[0].used_percent, 18.0);
}
