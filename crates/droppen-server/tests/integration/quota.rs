//! The quota panel: what the `/usage` probes cost, and how often they run.

use crate::support;

use std::time::SystemTime;

use droppen_accounts::quota::USAGE_TTL;
use droppen_base::time::iso8601;
use serde_json::{json, Value};
use support::{call_count, plan_auth, plan_usage, Probe};

const USAGE: &str = concat!(
    r#"{"result": "Current session: 12% used · resets Aug 11, 7:30am (UTC)\n"#,
    r#"Current week (all models): 40% used"}"#
);

/// A stored, verified account whose probe directory answers `/usage`.
async fn probing_account(probe: &Probe, label: &str, secret: &str) -> String {
    let account = probe.create_account(label, secret).await;
    let id = account["id"].as_str().expect("id").to_string();
    plan_auth(&probe.data_dir().join("accounts").join(&id).join("cwd"), r#"{"loggedIn": true}"#);
    probe.send_ok("POST", &format!("/api/accounts/{id}/usage-verify"), json!({}), 200).await;
    plan_usage(&probe.data_dir().join("accounts").join(&id).join("claude"), USAGE);
    id
}

/// Find one account's quota entry by id.
fn account_quota<'a>(quota: &'a Value, id: &str) -> &'a Value {
    quota["accounts"]
        .as_array()
        .expect("accounts")
        .iter()
        .find(|entry| entry["id"] == id)
        .unwrap_or_else(|| panic!("account {id} missing from quota: {quota}"))
}

/// Add a single `kind: "local"` account for `provider` and return its id.
async fn add_local(probe: &Probe, provider: &str) -> String {
    probe
        .send_ok(
            "POST",
            "/api/accounts",
            json!({"label": "Local login", "kind": "local", "provider": provider}),
            201,
        )
        .await["id"]
        .as_str()
        .expect("local id")
        .to_string()
}

#[tokio::test]
async fn the_local_plan_and_windows_come_back_together() {
    let probe = Probe::start_empty().await;
    let claude_local_id = add_local(&probe, "claude").await;
    // The plan label is the one thing read out of the user's own credentials.
    std::fs::create_dir_all(probe.local_root()).expect("local root");
    std::fs::write(
        probe.local_root().join(".credentials.json"),
        r#"{"claudeAiOauth": {"subscriptionType": "max", "rateLimitTier": "default_max_20x", "accessToken": "sk-ant-oat01-NEVERREAD"}}"#,
    )
    .expect("credentials");
    plan_usage(&probe.home, USAGE);

    let quota = probe.get_json("/api/stats/quota").await;
    assert_eq!(quota["claude"]["plan"], "Max 20x");
    assert_eq!(quota["claude"]["tier"], "default_max_20x");
    let windows = quota["claude"]["windows"].as_array().expect("windows");
    assert_eq!(windows.len(), 2, "{:?}", quota["claude"]);
    assert_eq!(windows[0]["label"], "5h");
    assert_eq!(windows[0]["usedPercent"], 12.0);
    assert_eq!(windows[0]["remainingPercent"], 88.0);
    assert_eq!(windows[1]["label"], "weekly");
    assert_eq!(quota["codex"], Value::Null, "no codex local account, nothing to report");
    assert_eq!(quota["accounts"].as_array().expect("accounts").len(), 1);
    let local_entry = account_quota(&quota, &claude_local_id);
    assert_eq!(local_entry["plan"], "Max 20x");
    assert_eq!(local_entry["tier"], "default_max_20x");
    assert_eq!(local_entry["windows"].as_array().expect("windows").len(), 2);

    // Nothing out of the credentials file beyond the plan may ever be read.
    let raw = probe.get("/api/stats/quota").await.1;
    assert!(!raw.contains("NEVERREAD"), "the access token reached a response: {raw}");

    probe.stop().await;
}

/// Either field of the user's own credentials names a plan on its own: a
/// subscription with no tier, and a tier with no subscription.
#[tokio::test]
async fn either_credentials_field_names_the_local_plan() {
    let probe = Probe::start().await;
    std::fs::create_dir_all(probe.local_root()).expect("local root");
    for (credentials, plan, tier) in [
        (r#"{"claudeAiOauth": {"subscriptionType": "pro"}}"#, json!("Pro"), Value::Null),
        (
            r#"{"claudeAiOauth": {"rateLimitTier": "default_max_5x"}}"#,
            json!("Claude 5x"),
            json!("default_max_5x"),
        ),
    ] {
        std::fs::write(probe.local_root().join(".credentials.json"), credentials).expect("credentials");
        let quota = probe.get_json("/api/stats/quota").await;
        assert_eq!(quota["claude"]["plan"], plan, "{credentials}");
        assert_eq!(quota["claude"]["tier"], tier, "{credentials}");
    }
    probe.stop().await;
}

/// What a `/usage` probe runs: the same command line for every login, an
/// account's under that account's own config dir, the local login's under the
/// user's own (no `CLAUDE_CONFIG_DIR` at all), and both in UTC, which is what
/// the reset times are parsed in.
#[tokio::test]
async fn each_usage_probe_runs_under_its_own_login() {
    let probe = Probe::start().await;
    let id = probing_account(&probe, "Probed", "sk-ant-oat01-SILENT01234567").await;
    plan_usage(&probe.home, USAGE);
    probe.get_json("/api/stats/quota").await;
    let usage_args = ["-p", "/usage", "--output-format", "json", "--no-session-persistence"];

    let config_dir = probe.data_dir().join("accounts").join(&id).join("claude");
    let account = support::Spawn::read(&config_dir).expect("the account's probe ran");
    assert_eq!(account.argv, usage_args);
    assert_eq!(account.env("CLAUDE_CONFIG_DIR"), Some(config_dir.to_str().expect("utf-8 path")));
    assert_eq!(account.env("TZ"), Some("UTC"));

    let local = support::Spawn::read(&probe.home).expect("the local probe ran");
    assert_eq!(local.argv, usage_args);
    assert_eq!(local.env("CLAUDE_CONFIG_DIR"), None, "the user's own ~/.claude");
    assert_eq!(local.env("TZ"), Some("UTC"));

    probe.stop().await;
}

#[tokio::test]
async fn a_config_dir_nobody_is_signed_in_to_is_not_logged_in() {
    let probe = Probe::start().await;
    let id = probing_account(&probe, "Silent", "sk-ant-oat01-SILENT01234567").await;
    // Verified, but the probe directory prints no windows, and its login is gone.
    let config_dir = probe.data_dir().join("accounts").join(&id).join("claude");
    std::fs::remove_file(config_dir.join("usage.out")).expect("remove");
    plan_auth(&config_dir, r#"{"loggedIn": false, "authMethod": "none"}"#);

    let quota = probe.get_json("/api/stats/quota").await;
    let account = account_quota(&quota, &id);
    assert_eq!(account["usageEnabled"], true);
    assert_eq!(account["error"], "not_logged_in", "the CLI ran and said that nobody is signed in");
    assert_eq!(account["windows"].as_array().expect("windows").len(), 0);
    assert_eq!(account["updatedAt"], Value::Null);

    // Re-verifying the usage login clears the remembered `not_logged_in`
    // verdict so the next quota read picks up fresh windows immediately.
    plan_usage(&config_dir, USAGE);
    let verified = probe.send_ok("POST", &format!("/api/accounts/{id}/usage-verify"), json!({}), 200).await;
    assert_eq!(verified["loggedIn"], true);

    let after = probe.get_json("/api/stats/quota").await;
    let healed = account_quota(&after, &id);
    assert_eq!(healed["error"], Value::Null, "verify_usage_login clears probeError: {healed}");
    assert_eq!(
        healed["windows"].as_array().expect("windows").len(),
        2,
        "probing resumes once cleared: {healed}"
    );

    probe.stop().await;
}

/// The user's own login works, and has no quota to show: it goes through a
/// gateway or an API key. It is not called signed out, no quota is made up for
/// it, and who is signed in reaches neither an answer nor a file of ours.
#[tokio::test]
async fn a_local_login_without_windows_is_not_called_signed_out() {
    let probe = Probe::start_empty().await;
    let id = add_local(&probe, "claude").await;
    plan_auth(
        &probe.home,
        r#"{"loggedIn": true, "email": "someone@example.com", "orgName": "Example Org"}"#,
    );

    let quota = probe.get_json("/api/stats/quota").await;
    let account = account_quota(&quota, &id);
    assert_eq!(account["error"], "probe_failed", "there is no reading, and that is all: {account}");
    assert_eq!(account["windows"], json!([]));
    assert_eq!(call_count(&probe.home), 2, "the reading, then who is signed in");

    let accounts = probe.get_json("/api/accounts").await;
    assert_eq!(accounts["local"]["claude"]["state"], "unknown", "{accounts}");

    // The next poll waits the failure out, like any other.
    let again = probe.get("/api/stats/quota").await.1;
    assert_eq!(call_count(&probe.home), 2);
    let reading = std::fs::read_to_string(probe.data_dir().join("accounts").join(&id).join("usage.json")).expect("the stored reading");
    for (place, text) in [
        ("the quota", &again),
        ("the accounts", &accounts.to_string()),
        ("the stored reading", &reading),
    ] {
        assert!(!text.contains("example.com") && !text.contains("Example Org"), "{place}: {text}");
    }

    probe.stop().await;
}

/// Holding an account's `ProbeLock` keeps `usage-verify` from racing an active
/// probe or login wizard: if the lock frees within the wait window it verifies
/// cleanly, and if the lock stays held past the window it returns an actionable
/// 409 busy conflict instead of a misleading `loggedIn: false` (and never flips
/// `usageEnabled` off).
#[tokio::test]
async fn verify_usage_login_respects_probe_lock_without_disabling_usage() {
    use droppen_accounts::quota::readings::{probe_lock_path, ProbeLock};

    let probe = Probe::start().await;
    let id = probing_account(&probe, "Locked", "sk-ant-oat01-LOCKED01234567").await;
    let config_dir = probe.data_dir().join("accounts").join(&id).join("claude");
    let lock_path = probe_lock_path(&config_dir);

    // 1. Short contention (e.g. CLI finishing its flush after login): verify
    //    waits for the lock to free and succeeds without spurious failure.
    let short_lock = ProbeLock::try_acquire(&lock_path).expect("lockable").expect("free");
    let releaser = tokio::spawn(async move {
        tokio::time::sleep(std::time::Duration::from_millis(300)).await;
        drop(short_lock);
    });
    let verified = probe.send_ok("POST", &format!("/api/accounts/{id}/usage-verify"), json!({}), 200).await;
    releaser.await.expect("join");
    assert_eq!(verified["loggedIn"], true, "waited for brief lock holder and verified cleanly");

    // 2. Sustained lock past VERIFY_LOCK_WAIT returns 409 busy (not loggedIn: false)
    //    and leaves usageEnabled untouched.
    let held = ProbeLock::try_acquire(&lock_path).expect("lockable").expect("free");
    let conflict = probe.send_ok("POST", &format!("/api/accounts/{id}/usage-verify"), json!({}), 409).await;
    let err = conflict["error"].as_str().expect("error message");
    assert!(err.contains("probe"), "409 names what holds the lock: {err}");
    drop(held);

    let listed = probe.get_json("/api/accounts").await;
    let stored = listed["accounts"]
        .as_array()
        .expect("accounts")
        .iter()
        .find(|a| a["id"] == id)
        .expect("account");
    assert_eq!(stored["usageEnabled"], true, "a busy verify must not disable usage");

    probe.stop().await;
}

#[tokio::test]
async fn an_account_that_never_opted_in_is_never_probed() {
    let probe = Probe::start().await;
    let account = probe.create_account("Unverified", "sk-ant-oat01-UNVERIFIED0123").await;
    let id = account["id"].as_str().expect("id");
    let config_dir = probe.data_dir().join("accounts").join(id).join("claude");
    plan_usage(&config_dir, USAGE);

    let quota = probe.get_json("/api/stats/quota").await;
    let reported = account_quota(&quota, id);
    assert_eq!(reported["usageEnabled"], false);
    assert_eq!(reported["windows"].as_array().expect("windows").len(), 0);
    assert_eq!(reported["error"], Value::Null, "not probed at all is not an error to explain away");
    assert_eq!(call_count(&config_dir), 0, "an account that never opted in costs no CLI startup");

    probe.stop().await;
}

/// The panel once the local login's reading and every one of `accounts`
/// accounts' readings are stamped.
///
/// A cold panel answers within `COLLECT_BUDGET` with whatever is on file while
/// the probes carry on behind it, and three serialized probes can take longer
/// than that on a loaded machine. Asking until the stamps are there asserts on
/// what the probes read rather than on how fast they read it; a poll while they
/// run joins them rather than starting more.
async fn quota_once_stamped(probe: &Probe, accounts: usize) -> Value {
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(30);
    loop {
        let quota = probe.get_json("/api/stats/quota").await;
        let listed = quota["accounts"].as_array().map(Vec::as_slice).unwrap_or_default();
        let stamped = listed.len() == accounts && listed.iter().all(|account| account["updatedAt"].is_string());
        if stamped && quota["claude"]["updatedAt"].is_string() {
            return quota;
        }
        assert!(std::time::Instant::now() < deadline, "the readings were never stamped: {quota}");
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
    }
}

#[tokio::test]
async fn readings_are_cached_per_config_dir_and_probes_never_overlap() {
    let probe = Probe::start_empty().await;
    let _local = add_local(&probe, "claude").await;
    let first = probing_account(&probe, "One", "sk-ant-oat01-ONE0123456789").await;
    let second = probing_account(&probe, "Two", "sk-ant-oat01-TWO0123456789").await;
    plan_usage(&probe.home, USAGE);

    let quota = quota_once_stamped(&probe, 3).await;
    let accounts = quota["accounts"].as_array().expect("accounts");
    assert_eq!(accounts.len(), 3);
    for account in accounts {
        assert_eq!(account["windows"].as_array().expect("windows").len(), 2, "{account}");
        assert_eq!(account["error"], Value::Null);
        assert!(account["updatedAt"].as_str().is_some(), "a reading that produced windows is stamped");
    }

    let dirs = [
        probe.home.clone(),
        probe.data_dir().join("accounts").join(&first).join("claude"),
        probe.data_dir().join("accounts").join(&second).join("claude"),
    ];
    for dir in &dirs {
        assert_eq!(call_count(dir), 1, "one probe each so far: {}", dir.display());
    }

    // The fake CLI records an overlap whenever two probes run at once; the
    // 300 ms each one sleeps is what makes an overlap observable at all.
    assert!(
        !probe.home.join("overlap.txt").exists(),
        "probes must be serialized so N accounts never cost N CLI startups at once"
    );

    // Inside the TTL a second call re-reads the cache instead of the CLI.
    probe.get_json("/api/stats/quota").await;
    for dir in &dirs {
        assert_eq!(call_count(dir), 1, "a cached reading must not re-probe: {}", dir.display());
    }

    probe.stop().await;
}

/// The poll budget, asserted against the endpoint rather than the constant.
///
/// 429 is keyed by account, so an eager panel spends the allowance the user's
/// real work needs; the ceiling adopted here is 20 requests per hour per
/// account. Two things hold it and both are exercised below: the 180 s cache
/// TTL (3600 / 180 = 20), and the in-flight map that collapses concurrent
/// callers onto one probe. A caller cannot buy extra probes by asking harder,
/// whether it asks all at once or one after another.
#[tokio::test]
async fn hammering_the_quota_panel_cannot_buy_more_than_twenty_probes_an_hour() {
    let probe = Probe::start_empty().await;
    let _local = add_local(&probe, "claude").await;
    let account = probing_account(&probe, "Hammered", "sk-ant-oat01-HAMMER0123456").await;
    plan_usage(&probe.home, USAGE);

    let dirs = [probe.home.clone(), probe.data_dir().join("accounts").join(&account).join("claude")];

    // Cold cache, sixteen callers at once: single-flight has to collapse them.
    // Serially these would be sixteen CLI startups, and an hour of them at this
    // rate would be far past the ceiling.
    let burst = (0..16).map(|_| probe.get_json("/api/stats/quota"));
    let answers = futures_util::future::join_all(burst).await;
    assert_eq!(answers.len(), 16);

    // Then twenty more, one after another, all inside the same TTL.
    for _ in 0..20 {
        probe.get_json("/api/stats/quota").await;
    }

    for dir in &dirs {
        let calls = call_count(dir);
        assert_eq!(
            calls,
            1,
            "36 polls inside one TTL cost exactly one probe; got {calls} for {}",
            dir.display()
        );
        assert!(
            calls as u64 <= 3600 / USAGE_TTL.as_secs(),
            "and one TTL's worth of probes can never exceed the hourly budget"
        );
    }
    assert_eq!(3600 / USAGE_TTL.as_secs(), 20, "the budget is the TTL: 3600 s / 180 s");

    probe.stop().await;
}

/// A rate-limited probe must not be dressed up as a logged-out account.
///
/// `not_logged_in` is a verdict the UI acts on by sending the user back through
/// `claude auth login` — which for an account that is merely over its limit is
/// both useless and alarming, and costs another round of requests to an account
/// that has none to spare.
#[tokio::test]
async fn a_rate_limited_probe_is_never_mistaken_for_a_logged_out_account() {
    let probe = Probe::start().await;
    let id = probing_account(&probe, "Limited", "sk-ant-oat01-LIMITED012345").await;
    let config_dir = probe.data_dir().join("accounts").join(&id).join("claude");
    // What the CLI prints instead of windows when the account is over its limit.
    plan_usage(&config_dir, r#"{"result": "API Error: 429 Too Many Requests"}"#);

    let quota = probe.get_json("/api/stats/quota").await;
    let account = account_quota(&quota, &id);
    assert_eq!(
        account["error"], "probe_failed",
        "a 429 says the reading did not happen, not that the login is gone: {account}"
    );
    assert_eq!(account["windows"].as_array().expect("windows").len(), 0);

    // And the backed-off account is not re-probed by the next poll either.
    probe.get_json("/api/stats/quota").await;
    assert_eq!(call_count(&config_dir), 1, "a backed-off account is left alone");

    probe.stop().await;
}

#[tokio::test]
async fn codex_windows_fall_back_to_the_newest_recent_session_file() {
    let probe = Probe::start().await;
    // The fake `codex app-server` answers `account/rateLimits/read` with an
    // empty result, so this exercises the fallback — which is the only path a
    // machine without a working Codex login has.
    let sessions = probe.home.join(".codex/sessions/2024/08/01");
    std::fs::create_dir_all(&sessions).expect("codex sessions");
    let reading = |stamp: &str, used: f64| {
        format!(
            "{}\n",
            json!({
                "type": "event_msg",
                "timestamp": stamp,
                "payload": {
                    "type": "token_count",
                    "rate_limits": {
                        "plan_type": "pro",
                        "primary": {"used_percent": used, "window_minutes": 300, "resets_at": 1_722_470_400},
                        "secondary": {"used_percent": 60.0, "window_minutes": 10080},
                    },
                },
            })
        )
    };
    // Written first, so it is also the *older* file by mtime: the fallback
    // picks the newest reading, not the newest file.
    std::fs::write(sessions.join("rollout.jsonl"), reading(&iso8601(SystemTime::now()), 25.0)).expect("rollout");
    // Older than the fallback's cutoff: it must not answer for today.
    std::fs::write(sessions.join("ancient.jsonl"), reading("2024-08-01T00:00:00.000Z", 90.0)).expect("ancient rollout");

    let quota = probe.get_json("/api/stats/quota").await;
    assert_eq!(quota["codex"]["plan"], "pro");
    assert_eq!(
        quota["codex"]["source"], "session_log",
        "the app server did not answer, and the panel is told so"
    );
    assert_eq!(quota["codex"]["blocked"], Value::Null, "the logs never say whether usage is blocked");
    let windows = quota["codex"]["windows"].as_array().expect("windows");
    assert_eq!(windows.len(), 2);
    assert_eq!(windows[0]["label"], "5h");
    assert_eq!(windows[0]["remainingPercent"], 75.0, "the recent reading, not the ancient one");
    assert_eq!(windows[0]["resetsAt"], "2024-08-01T00:00:00.000Z");
    assert_eq!(windows[1]["label"], "weekly");
    assert_eq!(windows[1]["resetsAt"], Value::Null);

    // Codex Local MUST NEVER materialize `<data>/accounts/<id>/usage.json`
    // (keeps external usage-file scanners from seeing Codex accounts as Claude).
    let codex_local = probe.get_json("/api/accounts").await["accounts"]
        .as_array()
        .expect("accounts")
        .iter()
        .find(|a| a["provider"] == "codex" && a["kind"] == "local")
        .expect("codex local")["id"]
        .as_str()
        .expect("codex local id")
        .to_string();
    assert!(
        !probe.data_dir().join("accounts").join(&codex_local).join("usage.json").exists(),
        "codex local must never write accounts/<id>/usage.json"
    );

    probe.stop().await;
}

/// The quota probe's whole conversation with `codex app-server`, byte for
/// byte: a JSON-RPC 2.0 handshake that opts into the experimental API, then
/// the one rate-limit request. Its ids are fixed, so only the version is
/// filled in.
#[tokio::test]
async fn the_codex_quota_probe_sends_a_json_rpc_handshake_and_one_rate_limit_request() {
    let probe = Probe::start().await;
    probe.get_json("/api/stats/quota").await;

    let lines = support::wait_for_codex_stdin(&probe.home, 3).await;
    assert_eq!(
        lines,
        [
            support::wire(
                r#"{"jsonrpc":"2.0","id":1,"method":"initialize","params":{"clientInfo":{"name":"remote_hand","title":"remote-hand","version":"VERSION"},"capabilities":{"experimentalApi":true}}}"#,
                &[("VERSION", env!("CARGO_PKG_VERSION"))]
            ),
            support::wire(r#"{"jsonrpc":"2.0","method":"initialized","params":{}}"#, &[]),
            support::wire(r#"{"jsonrpc":"2.0","id":2,"method":"account/rateLimits/read","params":{}}"#, &[]),
        ]
    );

    probe.stop().await;
}
