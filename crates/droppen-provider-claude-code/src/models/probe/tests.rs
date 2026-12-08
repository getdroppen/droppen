use super::*;
use serde_json::json;

/// The `initialize` response of the live CLI, verbatim but for the `account`
/// object — which is present in the real payload and is deliberately *not*
/// reproduced here, because nothing in this module may read it.
fn live_response() -> Value {
    json!({
        "type": "control_response",
        "response": {
            "subtype": "success",
            "request_id": "remote-hand-models",
            "response": {
                "models": [
                    {
                        "value": "default",
                        "resolvedModel": "claude-opus-5[1m]",
                        "displayName": "Default (recommended)",
                        "description": "Opus 5 with 1M context · Best for everyday, complex tasks · $5/$25 per Mtok",
                        "supportsEffort": true,
                        "supportedEffortLevels": ["low", "medium", "high", "xhigh", "max"],
                        "supportsAdaptiveThinking": true,
                        "supportsFastMode": true,
                        "supportsAutoMode": true
                    },
                    {
                        "value": "opus[1m]",
                        "resolvedModel": "claude-opus-5[1m]",
                        "displayName": "Opus (1M context)",
                        "description": "Opus 5 with 1M context · Best for everyday, complex tasks · $5/$25 per Mtok",
                        "supportsEffort": true,
                        "supportedEffortLevels": ["low", "medium", "high", "xhigh", "max"],
                        "supportsAdaptiveThinking": true,
                        "supportsFastMode": true,
                        "supportsAutoMode": true
                    },
                    {
                        "value": "sonnet",
                        "resolvedModel": "claude-sonnet-5",
                        "displayName": "Sonnet",
                        "description": "Sonnet 5 · Best for daily use · $3/$15 per Mtok",
                        "supportsEffort": true,
                        "supportedEffortLevels": ["low", "medium", "high", "xhigh", "max"],
                        "supportsAdaptiveThinking": true,
                        "supportsFastMode": true,
                        "supportsAutoMode": true
                    },
                    {
                        "value": "haiku",
                        "resolvedModel": "claude-haiku-4-5-20251001",
                        "displayName": "Haiku",
                        "description": "Haiku 4.5 · Fastest for quick answers · $1/$5 per Mtok"
                    }
                ],
                "account": { "email": "nobody@example.com", "organization": "an org nothing may read" },
                "pid": 1234
            }
        }
    })
}

#[test]
fn the_live_response_lists_the_concrete_model_each_alias_resolves_to() {
    let models = control_response_models(&live_response()).expect("a model list");

    let ids: Vec<&str> = models.iter().map(|model| model.id.as_str()).collect();
    assert_eq!(ids, vec!["opus[1m]", "sonnet", "haiku"], "the alias is the id, and default collapses");
    assert_eq!(
        models[0].label,
        Nullable(Some("claude-opus-5[1m]".to_string())),
        "the label is the concrete id, which is the point of asking"
    );
    assert_eq!(models[1].label, Nullable(Some("claude-sonnet-5".to_string())));
    assert_eq!(
        models[0].efforts,
        Nullable(Some(vec![
            "low".to_string(),
            "medium".to_string(),
            "high".to_string(),
            "xhigh".to_string(),
            "max".to_string()
        ]))
    );
    assert_eq!(models[0].default_effort, Nullable(Some("medium".to_string())));
}

/// The haiku row carries neither effort key, which is the payload stating
/// that the model takes no `--effort` — not that it failed to mention one.
#[test]
fn a_row_with_no_effort_keys_at_all_takes_no_effort() {
    let models = control_response_models(&live_response()).expect("a model list");
    let haiku = models.iter().find(|model| model.id == "haiku").expect("the haiku row");
    assert_eq!(haiku.efforts, Nullable(Some(Vec::new())), "an empty ladder, not an unknown one");
    assert_eq!(haiku.default_effort, Nullable(None), "and so no rung to default to");
}

#[test]
fn a_row_that_refuses_efforts_outright_is_read_the_same_way() {
    let models = control_response_models(&json!({
        "response": { "response": { "models": [
            { "value": "haiku", "resolvedModel": "claude-haiku-4-5", "supportsEffort": false },
            { "value": "mystery", "resolvedModel": "claude-mystery-9", "supportsEffort": true }
        ] } }
    }))
    .expect("a model list");
    assert_eq!(models[0].efforts, Nullable(Some(Vec::new())), "supportsEffort: false is an empty ladder");
    assert_eq!(
        models[1].efforts,
        Nullable(None),
        "efforts claimed but never named is unknown, which leaves the whole ladder on offer"
    );
    assert_eq!(models[1].default_effort, Nullable(None), "and nothing to default to either");
}

/// Dropping `default` is about the label collision, not about the alias: one
/// that names a model nothing else names is the only way to reach it.
#[test]
fn a_default_that_names_a_model_of_its_own_is_kept() {
    let models = control_response_models(&json!({
        "response": { "response": { "models": [
            { "value": "default", "resolvedModel": "claude-opus-5" },
            { "value": "sonnet", "resolvedModel": "claude-sonnet-5" }
        ] } }
    }))
    .expect("a model list");
    let ids: Vec<&str> = models.iter().map(|model| model.id.as_str()).collect();
    assert_eq!(ids, vec!["default", "sonnet"], "and the CLI's own order is kept");
}

#[test]
fn a_response_with_nothing_usable_in_it_is_no_answer() {
    for msg in [
        json!({ "type": "control_response" }),
        json!({ "response": {} }),
        json!({ "response": { "response": { "models": [] } } }),
        json!({ "response": { "response": { "models": "not a list" } } }),
        json!({ "response": { "subtype": "error", "error": "no", "response": { "models": [{ "value": "opus" }] } } }),
        json!({ "response": { "response": { "models": [{ "displayName": "no value" }, "not an object"] } } }),
    ] {
        assert!(control_response_models(&msg).is_none(), "{msg} must not answer");
    }
}

/// The flatter shape, in case the wrapping the live CLI uses ever goes.
#[test]
fn the_payload_is_found_whether_or_not_it_is_wrapped_twice() {
    let models = control_response_models(&json!({
        "response": { "subtype": "success", "models": [{ "value": "opus", "resolvedModel": "claude-opus-5" }] }
    }))
    .expect("a model list");
    assert_eq!(models[0].id, "opus");
    assert_eq!(models[0].label, Nullable(Some("claude-opus-5".to_string())));
}

fn cache() -> (tempfile::TempDir, Arc<ClaudeModelCache>) {
    let home = tempfile::tempdir().expect("tempdir");
    let cache = Arc::new(ClaudeModelCache::new(Arc::new(Paths::new(home.path().to_path_buf()))));
    (home, cache)
}

/// A probe that cannot run at all leaves the picker on the static list, and
/// says so — the one thing that must never happen is an empty picker.
#[tokio::test]
async fn a_failed_probe_falls_back_to_the_aliases() {
    let (_home, cache) = cache();
    // Nothing is spawned: the entry is planted, so `refresh` is inside its
    // TTL and the failure path is what answers.
    cache.store(&cache_key(None), None);

    let (models, source) = cache.models(None).await;
    assert_eq!(models, claude_fallback());
    assert_eq!(source, ModelListSource::Fallback, "and the picker is told it is a guess");
}

/// A CLI that is briefly unaskable must not empty a picker that was answered
/// half an hour ago.
#[tokio::test]
async fn a_failure_keeps_the_last_good_list() {
    let (_home, cache) = cache();
    let good = control_response_models(&live_response()).expect("a model list");
    cache.store(&cache_key(None), Some(good.clone()));
    cache.store(&cache_key(None), None);

    let (models, source) = cache.models(None).await;
    assert_eq!(models, good);
    assert_eq!(source, ModelListSource::Cache);
}

/// The whole point of the key: two logins, two lists, and neither one is
/// ever answered with the other's.
///
/// The lists here are the shape the defect has in the wild — a root entitled
/// to a model the other is not — so a cache that shared one entry would fail
/// this exactly as the picker failed the user.
#[tokio::test]
async fn two_config_dirs_keep_two_lists() {
    let (_home, cache) = cache();
    let local = control_response_models(&live_response()).expect("a model list");
    let managed = control_response_models(&json!({
        "response": { "response": { "models": [{ "value": "sonnet", "resolvedModel": "claude-sonnet-5" }] } }
    }))
    .expect("a model list");
    let account = Path::new("/tmp/does-not-need-to-exist/accounts/an-account/claude");

    cache.store(&cache_key(None), Some(local.clone()));
    cache.store(&cache_key(Some(account)), Some(managed.clone()));

    assert_eq!(cache.models(None).await, (local.clone(), ModelListSource::Cache));
    assert_eq!(cache.models(Some(account)).await, (managed.clone(), ModelListSource::Cache));

    // And a failure on one root does not reach into the other's entry.
    cache.store(&cache_key(Some(account)), None);
    assert_eq!(
        cache.models(Some(account)).await,
        (managed, ModelListSource::Cache),
        "its own last good list"
    );
    assert_eq!(
        cache.models(None).await,
        (local, ModelListSource::Cache),
        "and the local one is untouched"
    );
}

/// A root nobody has asked about is not answered out of another root's
/// entry: it falls back, which is what tells the picker the list is a guess.
#[tokio::test]
async fn an_unprobed_dir_does_not_borrow_another_dirs_list() {
    let (_home, cache) = cache();
    let good = control_response_models(&live_response()).expect("a model list");
    cache.store(&cache_key(None), Some(good));

    // Planted rather than probed: an entry that exists and holds nothing is
    // what a root whose CLI failed looks like, and no spawn happens.
    let account = Path::new("/tmp/does-not-need-to-exist/accounts/another-account/claude");
    cache.store(&cache_key(Some(account)), None);

    let (models, source) = cache.models(Some(account)).await;
    assert_eq!(models, claude_fallback());
    assert_eq!(source, ModelListSource::Fallback);
}

/// The key is the directory and nothing else — no token, no email, no
/// account object from the probe's own answer ever goes near it.
#[test]
fn the_key_is_the_directory() {
    assert_eq!(cache_key(None), "local");
    assert_eq!(cache_key(Some(Path::new("/data/accounts/abc/claude"))), "/data/accounts/abc/claude");
    assert_ne!(
        cache_key(Some(Path::new("/data/accounts/abc/claude"))),
        cache_key(Some(Path::new("/data/accounts/def/claude")))
    );
}

/// The end-to-end check, against the `claude` actually installed here.
///
/// Ignored by default: it spawns a real CLI and depends on a real login, so
/// it is a thing to run by hand — `cargo test --lib models -- --ignored
/// --nocapture` — not a thing CI can hold anybody to.
#[tokio::test]
#[ignore = "spawns the real claude CLI"]
async fn the_installed_cli_publishes_concrete_ids() {
    let (_home, cache) = cache();
    let (models, source) = cache.models(None).await;
    for model in &models {
        println!("{} -> {:?} efforts={:?}", model.id, model.label.0, model.efforts.0);
    }
    assert_eq!(source, ModelListSource::Cache, "the CLI answered");
    assert!(
        models
            .iter()
            .any(|model| model.label.0.as_deref().is_some_and(|label| label.starts_with("claude-"))),
        "at least one row is labelled with the concrete model it resolves to"
    );
}

/// `probe_claude_models_with` acquires the local login's `ProbeLock` when
/// `config_dir` is `None` (skipping cleanly when held), publishes the model
/// list immediately without waiting for the shutdown grace period (L3),
/// keeps stdout drained so shutdown writes never hit EPIPE (L2), and holds
/// the lock until the child finishes its graceful EOF exit.
#[tokio::test]
async fn local_model_probe_takes_probe_lock_and_exits_gracefully() {
    use std::os::unix::fs::PermissionsExt;
    use droppen_accounts::quota::readings::{ProbeLock, UsageLogin};

    let home = tempfile::tempdir().expect("tempdir");
    let paths = Paths::new(home.path().to_path_buf());
    let spawned_marker = home.path().join("spawned.txt");
    let flushed_marker = home.path().join("flushed.txt");
    let fake = home.path().join("fake-claude.sh");
    let reply = serde_json::to_string(&live_response()).expect("json");
    let script = format!(
        "#!/bin/sh\necho ran > '{spawned}'\nread _line\nprintf '%s\\n' '{reply}'\ncat >/dev/null\nsleep 0.25\nprintf 'post-reply shutdown log\\n'\necho clean > '{flushed}'\n",
        spawned = spawned_marker.display(),
        reply = reply.replace('\'', "'\\''"),
        flushed = flushed_marker.display(),
    );
    std::fs::write(&fake, script).expect("write script");
    std::fs::set_permissions(&fake, std::fs::Permissions::from_mode(0o755)).expect("chmod");

    // When another prober holds the local ProbeLock, the model probe skips
    // without spawning the CLI at all.
    let lock_path = UsageLogin::Local.probe_target(&paths).expect("local target").lock;
    let held = ProbeLock::try_acquire(&lock_path).expect("lock").expect("free");
    let (skipped, shutdown) = probe_claude_models_with(&fake, &paths, None).await;
    assert!(skipped.is_none());
    assert!(shutdown.is_none());
    assert!(!spawned_marker.exists(), "must not spawn while local ProbeLock is held");
    drop(held);

    // Once free, it returns the models immediately before the 250ms EOF
    // flush finishes (L3), keeps ProbeLock held during shutdown, drains
    // post-reply stdout without EPIPE (L2), and releases the lock once done.
    let (models, shutdown) = probe_claude_models_with(&fake, &paths, None).await;
    let models = models.expect("models");
    assert_eq!(models[0].id, "opus[1m]");
    assert!(
        !flushed_marker.exists(),
        "model answer must be returned before waiting out the child's shutdown grace"
    );
    assert!(
        ProbeLock::try_acquire(&lock_path).expect("lockable").is_none(),
        "ProbeLock must stay held until the child finishes shutting down"
    );

    shutdown.expect("background shutdown handle").await.expect("join");
    assert_eq!(
        std::fs::read_to_string(&flushed_marker).expect("clean exit marker").trim(),
        "clean",
        "child must finish exiting cleanly on EOF without EPIPE"
    );
    assert!(
        ProbeLock::try_acquire(&lock_path).expect("lockable").is_some(),
        "ProbeLock is released once the child is reaped"
    );
}
