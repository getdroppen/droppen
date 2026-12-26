use super::*;

/// What a message on its way ran under, kept only where nothing came after.
mod sending;
/// Stale picks cleared only as the resume read them.
mod stale;

/// The paths of instance `name`'s server on `home`, a temporary directory of
/// the test's own, returned only once both databases they name, the
/// instance's and the machine's state one, are under `home` and neither
/// `DROPPEN_CONFIG_DIR` nor `DROPPEN_DATA_DIR` is set in this process.
/// [`Paths`] follows either: these tests would then change another
/// install's picks, and the boot tests make an identity and forget messages
/// on their way in its files. This fails before anything is opened or
/// written instead. Every store these tests make has its paths from here.
fn paths_on(home: &tempfile::TempDir, name: &str) -> Arc<Paths> {
    let paths = Paths::for_instance(home.path().to_path_buf(), name);
    for db in [paths.instance_db(), paths.config_db()] {
        assert!(
            db.starts_with(home.path()),
            "{} is outside the test's home {}: unset DROPPEN_CONFIG_DIR and DROPPEN_DATA_DIR to run these tests",
            db.display(),
            home.path().display()
        );
    }
    for variable in ["DROPPEN_CONFIG_DIR", "DROPPEN_DATA_DIR"] {
        assert!(
            std::env::var_os(variable).is_none(),
            "{variable} is set in this test process, so these tests would use another install's files: unset it to run them"
        );
    }
    Arc::new(paths)
}

/// A store on a home of its own ([`paths_on`]).
fn store() -> (tempfile::TempDir, ComposerPrefsStore) {
    let dir = tempfile::tempdir().expect("tempdir");
    let store = ComposerPrefsStore::new(paths_on(&dir, droppen_instance::instance::DEFAULT_INSTANCE));
    (dir, store)
}

fn choice(model: Option<&str>, effort: Option<&str>) -> ComposerChoice {
    ComposerChoice {
        model: Optional(model.map(str::to_owned)),
        effort: Optional(effort.map(str::to_owned)),
        ..Default::default()
    }
}

#[tokio::test]
async fn a_session_pick_also_becomes_the_source_default() {
    let (_dir, store) = store();
    let prefs = store
        .update(Source::Claude, ModelRule::NAMED, Some("abc"), &choice(Some("opus"), None))
        .await
        .expect("update");
    assert_eq!(prefs.defaults["claude"].model.as_deref(), Some("opus"));
    assert_eq!(prefs.sessions["claude/abc"].model.as_deref(), Some("opus"));
    assert!(prefs.sessions["claude/abc"].updated_at.as_deref().is_some(), "every write is stamped");

    // A later partial pick merges rather than replacing.
    let prefs = store
        .update(Source::Claude, ModelRule::NAMED, Some("abc"), &choice(None, Some("high")))
        .await
        .expect("update");
    assert_eq!(
        prefs.sessions["claude/abc"].model.as_deref(),
        Some("opus"),
        "the untouched field survives"
    );
    assert_eq!(prefs.sessions["claude/abc"].effort.as_deref(), Some("high"));
    assert!(store.read().await.sessions.contains_key("claude/abc"), "and it is on disk");
}

/// Picked for one session alone, a mode is that session's: neither what the
/// next one starts with nor another session's.
#[tokio::test]
async fn a_pick_for_a_session_alone_leaves_the_default_and_the_others() {
    let (_home, store) = store();
    let rule = ModelRule::NAMED;
    let update = |id: &'static str, mode: &'static str| {
        let store = &store;
        async move { store.update(Source::Claude, rule, Some(id), &permission(mode)).await.expect("picked") }
    };
    update("other", "plan").await;
    update("s", "auto").await;
    let before = store.read().await;

    let after = store
        .update_session(Source::Claude, rule, "s", &permission("acceptEdits"))
        .await
        .expect("picked");
    for prefs in [after, store.read().await] {
        assert_eq!(prefs.sessions["claude/s"].permission.as_deref(), Some("acceptEdits"));
        assert_eq!(prefs.defaults["claude"].permission.as_deref(), Some("auto"));
        assert_eq!(
            prefs.defaults["claude"].updated_at, before.defaults["claude"].updated_at,
            "not touched at all"
        );
        assert_eq!(prefs.sessions["claude/other"].permission.as_deref(), Some("plan"));
    }
    let refused = store.update_session(Source::Claude, rule, "s", &permission("--yolo")).await;
    assert!(refused.is_err(), "the same words are refused");
}

#[tokio::test]
async fn a_default_without_a_session_touches_only_the_default_bucket() {
    let (_dir, store) = store();
    let prefs = store
        .update(Source::Codex, ModelRule::NAMED, None, &choice(Some("gpt-5"), None))
        .await
        .expect("update");
    assert_eq!(prefs.defaults["codex"].model.as_deref(), Some("gpt-5"));
    assert!(prefs.sessions.is_empty());
}

#[tokio::test]
async fn a_value_that_could_read_as_a_flag_is_refused() {
    let (_dir, store) = store();
    assert!(store
        .update(Source::Claude, ModelRule::NAMED, None, &choice(Some("--dangerously"), None))
        .await
        .is_err());
    assert!(
        store
            .update(Source::Claude, ModelRule::NAMED, None, &choice(None, Some("HIGH")))
            .await
            .is_err(),
        "effort is lowercase only"
    );
    assert!(store
        .update(
            Source::Claude,
            ModelRule::NAMED,
            None,
            &ComposerChoice {
                permission: Optional(Some("--sandbox".into())),
                ..Default::default()
            }
        )
        .await
        .is_err());
    let prefs = store.read().await;
    assert!(
        prefs.defaults.is_empty() && prefs.sessions.is_empty(),
        "a refused patch leaves no trace: not a row, not a database where there was none"
    );
}

/// The stored pick is what the next send is built from, so it has to accept
/// exactly what the send routes accept — a variant tag included, or a
/// long-context pick would be refused on its way to disk and silently
/// forgotten between devices.
#[tokio::test]
async fn a_long_context_variant_tag_survives_the_round_trip() {
    let (_dir, store) = store();
    let prefs = store
        .update(Source::Claude, ModelRule::NAMED, Some("abc"), &choice(Some("claude-opus-4-8[1m]"), None))
        .await
        .expect("update");
    assert_eq!(prefs.sessions["claude/abc"].model.as_deref(), Some("claude-opus-4-8[1m]"));
    assert!(
        store
            .update(Source::Claude, ModelRule::NAMED, None, &choice(Some("opus[1m"), None))
            .await
            .is_err(),
        "an unbalanced bracket is not a variant tag"
    );
    assert!(store
        .update(Source::Claude, ModelRule::NAMED, None, &choice(Some("opus[$(id)]"), None))
        .await
        .is_err());
}

/// One session's row reads as the whole document has it, and a session
/// nobody picked for has none: the source default is not its choice.
#[tokio::test]
async fn one_session_s_choice_reads_as_the_document_has_it() {
    let (_dir, store) = store();
    store
        .update(
            Source::Claude,
            ModelRule::NAMED,
            Some("abc"),
            &choice(Some("deepseek-v4.1-flash[1m]"), Some("high")),
        )
        .await
        .expect("update");
    let prefs = store.read().await;
    let row = store.session(Source::Claude, "abc").expect("the row");
    assert_eq!(row, prefs.sessions["claude/abc"]);
    assert_eq!(row.model.as_deref(), Some("deepseek-v4.1-flash[1m]"));
    assert_eq!(
        store.session(Source::Claude, "nobody-picked"),
        None,
        "the default is not a session's choice"
    );
    assert_eq!(store.session(Source::Codex, "abc"), None, "nor is another CLI's session of the same id");
}

#[tokio::test]
async fn a_pick_is_still_there_through_a_fresh_connection() {
    let dir = tempfile::tempdir().expect("tempdir");
    let paths = paths_on(&dir, droppen_instance::instance::DEFAULT_INSTANCE);
    let store = ComposerPrefsStore::new(paths.clone());
    store
        .update(Source::Claude, ModelRule::NAMED, Some("abc"), &choice(Some("opus"), None))
        .await
        .expect("update");

    let reopened = droppen_instance::db::Db::open(paths.config_db());
    let rows = reopened.kv_scope(scope::COMPOSER);
    assert!(rows.contains_key(DEFAULTS_KEY), "the defaults are one row: {rows:?}");
    assert!(
        rows.get("claude/abc").is_some_and(|row| row.contains("opus")),
        "and the session has a row of its own: {rows:?}"
    );
}

#[test]
fn eviction_drops_the_least_recently_written_entries() {
    let mut sessions: BTreeMap<String, ComposerChoice> = (0..MAX_SESSION_ENTRIES + 5)
        .map(|n| {
            (
                format!("claude/{n:04}"),
                ComposerChoice {
                    updated_at: Optional(Some(format!("2024-01-01T00:00:00.{n:04}Z"))),
                    ..Default::default()
                },
            )
        })
        .collect();
    evict_oldest(&mut sessions);
    assert_eq!(sessions.len(), MAX_SESSION_ENTRIES);
    assert!(!sessions.contains_key("claude/0000"), "the oldest went first");
    assert!(
        sessions.contains_key(&format!("claude/{:04}", MAX_SESSION_ENTRIES + 4)),
        "the newest stayed"
    );
}

fn permission(value: &str) -> ComposerChoice {
    ComposerChoice {
        permission: Optional(Some(value.to_string())),
        ..Default::default()
    }
}

/// #563: an existing permission is a pick's to change. A message carrying
/// another value — a stale device's bypass, or what an older build
/// inherited — replaces nothing, and a dangerous value never becomes a
/// session's stored choice through a send.
#[tokio::test]
async fn a_send_never_changes_an_existing_permission_or_stores_a_dangerous_one() {
    let (_dir, store) = store();
    store
        .update(Source::Claude, ModelRule::NAMED, Some("abc"), &permission("bypassPermissions"))
        .await
        .expect("pick");
    // The user narrows it in the same session: an explicit pick may change it.
    store
        .update(Source::Claude, ModelRule::NAMED, Some("abc"), &permission("plan"))
        .await
        .expect("pick");
    // A stale device now sends the value it still has. The row stays plan.
    store
        .pin_permission(Source::Claude, ModelRule::NAMED, "abc", "bypassPermissions")
        .await
        .expect("pin");
    assert_eq!(
        store.session(Source::Claude, "abc").unwrap().permission.as_deref(),
        Some("plan"),
        "a send must not put the stale bypass back over the pick"
    );
    // Nor does a safe value from a send replace the stored choice.
    store
        .pin_permission(Source::Claude, ModelRule::NAMED, "abc", "acceptEdits")
        .await
        .expect("pin");
    assert_eq!(store.session(Source::Claude, "abc").unwrap().permission.as_deref(), Some("plan"));
    // The default is a pick's, not a send's.
    assert_eq!(store.read().await.defaults["claude"].permission.as_deref(), Some("plan"));
}

/// A send fills a missing permission — that is how a session learned what
/// it ran under starts keeping it — but a dangerous value is never stored
/// this way.
#[tokio::test]
async fn a_send_fills_only_a_missing_permission_and_only_a_safe_mode() {
    let (_dir, store) = store();
    // A row that picked a model only: the send fills the permission and
    // leaves the model and effort alone.
    store
        .update(Source::Claude, ModelRule::NAMED, Some("abc"), &choice(Some("opus"), Some("high")))
        .await
        .expect("update");
    store
        .pin_permission(Source::Claude, ModelRule::NAMED, "abc", "read-only")
        .await
        .expect("pin");
    let row = store.session(Source::Claude, "abc").expect("row");
    assert_eq!(row.permission.as_deref(), Some("read-only"));
    assert_eq!(row.model.as_deref(), Some("opus"));
    assert_eq!(row.effort.as_deref(), Some("high"));
    assert_eq!(store.read().await.defaults["claude"].permission.0, None, "a send writes no default");

    // A dangerous value from a send never creates a row for a session that
    // had none (the version-skew and stale-cache cases), including codex's
    // `danger-full-access` alias for `full-access`.
    store
        .pin_permission(Source::Claude, ModelRule::NAMED, "other", "bypassPermissions")
        .await
        .expect("pin");
    store
        .pin_permission(Source::Codex, ModelRule::NAMED, "other", "danger-full-access")
        .await
        .expect("pin");
    assert_eq!(store.session(Source::Claude, "other"), None);
    assert_eq!(store.session(Source::Codex, "other"), None);
    assert_eq!(store.read().await.sessions.len(), 1, "no row is left behind");
}

/// The permission a session is *started* with is explicit — the new-session
/// screen shows it, danger styling included — so it is recorded as such.
#[tokio::test]
async fn a_start_records_its_permission_dangerous_included() {
    let (_dir, store) = store();
    store
        .record_start_permission(Source::Claude, ModelRule::NAMED, "started", "bypassPermissions")
        .await
        .expect("record");
    let row = store.session(Source::Claude, "started").expect("row");
    assert_eq!(row.permission.as_deref(), Some("bypassPermissions"));
    assert!(row.updated_at.as_deref().is_some(), "a new row is stamped");
    assert!(store.read().await.defaults.is_empty(), "a start writes no default");

    store
        .record_start_permission(Source::Codex, ModelRule::NAMED, "started", "read-only")
        .await
        .expect("record");
    assert_eq!(store.session(Source::Codex, "started").unwrap().permission.as_deref(), Some("read-only"));
}

/// Turbo is a session's own: picked in one, it is that session's choice
/// and moves no default, so no other session of any ACP agent starts in
/// it — nor when it is picked on the new-session screen, where it is the
/// started session's alone. A message carrying it stores nothing, like
/// every mode that drops the guard rails, and a start records it.
#[tokio::test]
async fn turbo_is_only_ever_the_choice_of_whoever_picked_it() {
    let (_dir, store) = store();
    store
        .update(Source::Acp, ModelRule::NAMED, None, &permission("auto"))
        .await
        .expect("pick");
    let prefs = store
        .update(
            Source::Acp,
            ModelRule::NAMED,
            Some("abc"),
            &ComposerChoice {
                model: Optional(Some("m1".into())),
                ..permission("turbo")
            },
        )
        .await
        .expect("pick");
    assert_eq!(prefs.sessions["acp/abc"].permission.as_deref(), Some("turbo"));
    assert_eq!(prefs.defaults["acp"].permission.as_deref(), Some("auto"), "the default keeps its mode");
    assert_eq!(prefs.defaults["acp"].model.as_deref(), Some("m1"), "and still takes the rest of the pick");

    store.pin_permission(Source::Acp, ModelRule::NAMED, "sent", "turbo").await.expect("pin");
    assert_eq!(store.session(Source::Acp, "sent"), None, "a send never stores Turbo");

    store
        .record_start_permission(Source::Acp, ModelRule::NAMED, "started", "turbo")
        .await
        .expect("record");
    assert_eq!(store.session(Source::Acp, "started").unwrap().permission.as_deref(), Some("turbo"));

    // Turbo that would not run: the pick goes back to the mode the session
    // runs in, whichever of that and the start's record lands first.
    store.fall_back_permission(Source::Acp, "fell", "default").await.expect("fall back");
    store
        .record_start_permission(Source::Acp, ModelRule::NAMED, "fell", "turbo")
        .await
        .expect("record");
    assert_eq!(store.session(Source::Acp, "fell").unwrap().permission.as_deref(), Some("default"));
    store.fall_back_permission(Source::Acp, "started", "default").await.expect("fall back");
    assert_eq!(store.session(Source::Acp, "started").unwrap().permission.as_deref(), Some("default"));

    let prefs = store
        .update(Source::Acp, ModelRule::NAMED, None, &permission("turbo"))
        .await
        .expect("pick");
    assert_eq!(
        prefs.defaults["acp"].permission.as_deref(),
        Some("auto"),
        "never a default, even picked as one"
    );
}

#[tokio::test]
async fn a_send_fills_a_session_with_no_row() {
    let (_dir, store) = store();
    store.pin_permission(Source::Claude, ModelRule::NAMED, "abc", "plan").await.expect("pin");
    let prefs = store.read().await;
    assert_eq!(prefs.sessions["claude/abc"].permission.as_deref(), Some("plan"));
    assert!(prefs.sessions["claude/abc"].updated_at.as_deref().is_some(), "a new row is stamped");
    assert!(prefs.defaults.is_empty(), "and no default is invented from it");
}

/// The bulk `GET /api/composer-prefs` snapshot is capped at
/// `MAX_SESSION_ENTRIES`, while older sessions' rows remain durable in
/// SQLite so `session()` point lookups (used by cold `--resume`) never lose
/// their settings.
#[tokio::test]
async fn bulk_snapshot_caps_send_rows_while_point_lookups_stay_durable() {
    let (_dir, store) = store();
    for n in 0..MAX_SESSION_ENTRIES + 5 {
        let id = format!("{n:04}");
        store
            .pin_sent_choice(Source::Claude, ModelRule::NAMED, &id, Some("opus"), Some("high"), Some("plan"))
            .await
            .expect("pin");
    }
    let prefs = store.read().await;
    assert_eq!(prefs.sessions.len(), MAX_SESSION_ENTRIES, "the bulk snapshot is capped");
    assert!(!prefs.sessions.contains_key("claude/0000"), "oldest omitted from bulk snapshot");
    assert!(
        prefs.sessions.contains_key(&format!("claude/{:04}", MAX_SESSION_ENTRIES + 4)),
        "the newest row stayed"
    );
    // Point lookup for the oldest existing session still returns all three fields.
    let oldest = store.session(Source::Claude, "0000").expect("oldest session row must survive on disk");
    assert_eq!(oldest.model.as_deref(), Some("opus"));
    assert_eq!(oldest.effort.as_deref(), Some("high"));
    assert_eq!(oldest.permission.as_deref(), Some("plan"));
}

#[tokio::test]
async fn bulk_snapshot_caps_start_rows_while_point_lookups_stay_durable() {
    let (_dir, store) = store();
    for n in 0..MAX_SESSION_ENTRIES + 5 {
        let id = format!("{n:04}");
        store
            .record_start_choice(Source::Codex, ModelRule::NAMED, &id, Some("gpt-5"), Some("high"), Some("read-only"))
            .await
            .expect("record");
    }
    let prefs = store.read().await;
    assert_eq!(prefs.sessions.len(), MAX_SESSION_ENTRIES, "the bulk snapshot is capped");
    assert!(!prefs.sessions.contains_key("codex/0000"), "oldest omitted from bulk snapshot");
    assert!(
        prefs.sessions.contains_key(&format!("codex/{:04}", MAX_SESSION_ENTRIES + 4)),
        "the newest row stayed"
    );
    let oldest = store.session(Source::Codex, "0000").expect("oldest session row must survive on disk");
    assert_eq!(oldest.model.as_deref(), Some("gpt-5"));
    assert_eq!(oldest.effort.as_deref(), Some("high"));
    assert_eq!(oldest.permission.as_deref(), Some("read-only"));
}

#[tokio::test]
async fn start_send_and_model_switch_persist_model_effort_and_permission() {
    let (_dir, store) = store();
    store
        .record_start_choice(
            Source::Claude,
            ModelRule::NAMED,
            "s1",
            Some("haiku"),
            Some("xhigh"),
            Some("bypassPermissions"),
        )
        .await
        .expect("record start");
    let row = store.session(Source::Claude, "s1").expect("row");
    assert_eq!(row.model.as_deref(), Some("haiku"));
    assert_eq!(row.effort.as_deref(), Some("xhigh"));
    assert_eq!(row.permission.as_deref(), Some("bypassPermissions"));
    assert!(store.read().await.defaults.is_empty(), "start must not touch defaults");

    // In-session /model updates only model, preserving effort & permission.
    store
        .record_switched_model(Source::Claude, "s1", "claude-sonnet-4-6")
        .await
        .expect("switch");
    let switched = store.session(Source::Claude, "s1").expect("row");
    assert_eq!(switched.model.as_deref(), Some("claude-sonnet-4-6"));
    assert_eq!(switched.effort.as_deref(), Some("xhigh"));
    assert_eq!(switched.permission.as_deref(), Some("bypassPermissions"));
    assert_eq!(switched.updated_at, row.updated_at);

    // Sending a message updates explicit model/effort without replacing permission.
    store
        .pin_sent_choice(Source::Claude, ModelRule::NAMED, "s1", Some("opus"), Some("medium"), Some("plan"))
        .await
        .expect("pin");
    let sent = store.session(Source::Claude, "s1").expect("row");
    assert_eq!(sent.model.as_deref(), Some("opus"));
    assert_eq!(sent.effort.as_deref(), Some("medium"));
    assert_eq!(sent.permission.as_deref(), Some("bypassPermissions"));
}

/// The row's `updatedAt` is the pick time the composer orders a transcript
/// against. Pinning records a run, not a pick, and must not make an older
/// model pick look newer than the turn that ran with it.
#[tokio::test]
async fn pinning_does_not_restamp_the_row_it_writes_to() {
    let (_dir, store) = store();
    let picked = store
        .update(Source::Claude, ModelRule::NAMED, Some("abc"), &choice(Some("opus"), None))
        .await
        .expect("update");
    let picked_at = picked.sessions["claude/abc"].updated_at.0.clone();
    store.pin_permission(Source::Claude, ModelRule::NAMED, "abc", "plan").await.expect("pin");
    let prefs = store.read().await;
    assert_eq!(prefs.sessions["claude/abc"].updated_at.0, picked_at);
}

#[tokio::test]
async fn a_permission_that_could_read_as_a_flag_is_refused_by_a_pin() {
    let (_dir, store) = store();
    assert!(store.pin_permission(Source::Claude, ModelRule::NAMED, "abc", "--sandbox").await.is_err());
    assert!(store
        .record_start_permission(Source::Claude, ModelRule::NAMED, "abc", "--sandbox")
        .await
        .is_err());
    assert!(store.read().await.sessions.is_empty(), "and it leaves no row behind");
}

#[tokio::test]
async fn backfill_fills_missing_safe_fields_without_overwriting_or_storing_dangerous_modes() {
    let (_dir, store) = store();
    // Legacy session with only permission stored (e.g. pre-upgrade agent worker).
    store
        .record_start_permission(Source::Claude, ModelRule::NAMED, "legacy", "acceptEdits")
        .await
        .expect("record");
    let before = store.session(Source::Claude, "legacy").expect("row");
    let after = store.backfill_missing_sync(
        Source::Claude,
        ModelRule::NAMED,
        "legacy",
        Some("claude-opus-4-6"),
        Some("high"),
        Some("plan"),
    );
    assert_eq!(after.model.as_deref(), Some("claude-opus-4-6"));
    assert_eq!(after.effort.as_deref(), Some("high"));
    assert_eq!(
        after.permission.as_deref(),
        Some("acceptEdits"),
        "existing permission must never be overwritten"
    );
    assert_eq!(after.updated_at, before.updated_at, "existing updatedAt preserved");
    assert!(store.read().await.defaults.is_empty(), "backfill never touches defaults");

    // Second backfill with different model/effort must NOT overwrite already-stored values.
    let unchanged = store.backfill_missing_sync(Source::Claude, ModelRule::NAMED, "legacy", Some("haiku"), Some("low"), Some("plan"));
    assert_eq!(unchanged.model.as_deref(), Some("claude-opus-4-6"));
    assert_eq!(unchanged.effort.as_deref(), Some("high"));

    // Backfill ignores dangerous permissions (`#563`) and invalid placeholder
    // models like `"<synthetic>"` while keeping valid fields.
    let safe_only = store.backfill_missing_sync(
        Source::Claude,
        ModelRule::NAMED,
        "fresh-legacy",
        Some("<synthetic>"),
        Some("medium"),
        Some("bypassPermissions"),
    );
    assert_eq!(safe_only.model.0, None);
    assert_eq!(safe_only.effort.as_deref(), Some("medium"));
    assert_eq!(safe_only.permission.0, None, "dangerous permission must never be backfilled");
}

#[tokio::test]
async fn prune_orphans_removes_missing_sessions_and_preserves_defaults_and_kept_rows() {
    let (_dir, store) = store();
    store
        .update(Source::Claude, ModelRule::NAMED, Some("alive"), &choice(Some("opus"), Some("high")))
        .await
        .expect("alive");
    store
        .record_start_choice(Source::Claude, ModelRule::NAMED, "orphan", Some("sonnet"), None, Some("plan"))
        .await
        .expect("orphan");
    store
        .record_start_choice(Source::Codex, ModelRule::NAMED, "unchecked", Some("gpt-5"), None, Some("auto"))
        .await
        .expect("unchecked");

    let keep: HashSet<String> = ["claude/alive".to_string()].into_iter().collect();
    let checked: HashSet<Source> = [Source::Claude].into_iter().collect();
    let removed = store.prune_orphans(&keep, &checked);

    assert_eq!(removed, 1);
    assert!(store.session(Source::Claude, "alive").is_some());
    assert!(store.session(Source::Claude, "orphan").is_none());
    assert!(store.session(Source::Codex, "unchecked").is_some(), "unchecked sources preserved");
    assert_eq!(
        store.read().await.defaults["claude"].model.as_deref(),
        Some("opus"),
        "source defaults are never pruned"
    );
}

#[tokio::test]
async fn clear_permission_clears_only_dangerous_permission_and_preserves_safe_picks() {
    let (_dir, store) = store();
    store
        .record_start_choice(
            Source::Claude,
            ModelRule::NAMED,
            "claude-danger",
            Some("opus"),
            Some("high"),
            Some("bypassPermissions"),
        )
        .await
        .expect("claude danger start");
    store
        .record_start_choice(Source::Claude, ModelRule::NAMED, "claude-safe", Some("sonnet"), None, Some("plan"))
        .await
        .expect("claude safe start");
    store
        .record_start_permission(Source::Codex, ModelRule::NAMED, "codex-danger", "full-access")
        .await
        .expect("codex danger start");
    store
        .record_start_permission(Source::Codex, ModelRule::NAMED, "codex-safe", "read-only")
        .await
        .expect("codex safe start");
    store
        .record_start_permission(Source::Acp, ModelRule::NAMED, "acp-safe", "accept-edits")
        .await
        .expect("acp safe start");
    store
        .record_start_permission(Source::Acp, ModelRule::NAMED, "acp-yolo", "yolo")
        .await
        .expect("acp yolo start");
    store
        .update(Source::Claude, ModelRule::NAMED, None, &permission("plan"))
        .await
        .expect("default");

    store.clear_permission_sync(Source::Claude, "claude-danger");
    store.clear_permission_sync(Source::Claude, "claude-safe");
    store.clear_permission_sync(Source::Codex, "codex-danger");
    store.clear_permission_sync(Source::Codex, "codex-safe");
    store.clear_permission_sync(Source::Acp, "acp-safe");
    store.clear_permission_sync(Source::Acp, "acp-yolo");

    // Dangerous modes cleared across all 3 engines (model/effort kept):
    let claude = store.session(Source::Claude, "claude-danger").expect("model/effort kept");
    assert_eq!(claude.model.as_deref(), Some("opus"));
    assert_eq!(claude.effort.as_deref(), Some("high"));
    assert_eq!(claude.permission.0, None, "dangerous permission cleared");
    assert!(store.was_permission_backfill_checked("claude/claude-danger"));
    assert_eq!(store.session(Source::Codex, "codex-danger"), None);
    assert!(store.was_permission_backfill_checked("codex/codex-danger"));
    assert_eq!(store.session(Source::Acp, "acp-yolo"), None);
    assert!(store.was_permission_backfill_checked("acp/acp-yolo"));

    // Safe permissions preserved across all 3 engines (M5):
    assert_eq!(store.session(Source::Claude, "claude-safe").unwrap().permission.as_deref(), Some("plan"));
    assert_eq!(
        store.session(Source::Codex, "codex-safe").unwrap().permission.as_deref(),
        Some("read-only")
    );
    assert_eq!(
        store.session(Source::Acp, "acp-safe").unwrap().permission.as_deref(),
        Some("accept-edits")
    );

    assert_eq!(
        store.read().await.defaults["claude"].permission.as_deref(),
        Some("plan"),
        "source defaults untouched"
    );
}

#[tokio::test]
async fn last_model_for_account_picks_newest_model_across_active_archived_chat_rebind_and_ignores_invalid() {
    let dir = tempfile::tempdir().expect("tempdir");
    let paths = paths_on(&dir, droppen_instance::instance::DEFAULT_INSTANCE);
    let store = ComposerPrefsStore::new(paths.clone());
    let db = droppen_instance::db::at(paths.config_db());

    let bind = |session_id: &str, account_id: &str| {
        db.commit("bind", |tx| {
            tx.execute(
                "INSERT INTO session_accounts (session_id, account_id) VALUES (?1, ?2)
                 ON CONFLICT (session_id) DO UPDATE SET account_id = excluded.account_id",
                (session_id, account_id),
            )?;
            Ok(())
        });
    };
    let put_row = |key: &str, json: &str| {
        db.kv_set(scope::COMPOSER, key, json);
    };

    // Gateway A: older session (claude-sonnet-5), newer session (claude-opus-5-6),
    // and an even newer session with only permission (no model) -> claude-opus-5-6 wins.
    bind("s-a-old", "gw-a");
    bind("s-a-new", "gw-a");
    bind("s-a-perm-only", "gw-a");
    put_row("claude/s-a-old", r#"{"model":"claude-sonnet-5","updatedAt":"2026-12-26T10:00:00.000Z"}"#);
    put_row("claude/s-a-new", r#"{"model":"claude-opus-5-6","updatedAt":"2026-12-26T11:00:00.000Z"}"#);
    put_row("claude/s-a-perm-only", r#"{"permission":"auto","updatedAt":"2026-12-26T12:00:00.000Z"}"#);

    // Gateway B: separate model; Codex row on gw-a must not leak into Claude; unbound session must not leak.
    bind("s-b-1", "gw-b");
    put_row("claude/s-b-1", r#"{"model":"glm-5.3","updatedAt":"2026-12-26T11:30:00.000Z"}"#);
    put_row("codex/s-a-old", r#"{"model":"gpt-5.5","updatedAt":"2026-12-26T23:00:00.000Z"}"#);
    put_row("claude/s-unbound", r#"{"model":"claude-haiku-4-5","updatedAt":"2026-12-26T23:59:00.000Z"}"#);

    assert_eq!(
        store.last_model_for_account(Source::Claude, "gw-a").expect("gw-a"),
        Some("claude-opus-5-6".to_string())
    );
    assert_eq!(
        store.last_model_for_account(Source::Claude, "gw-b").expect("gw-b"),
        Some("glm-5.3".to_string())
    );
    assert_eq!(store.last_model_for_account(Source::Claude, "gw-never").expect("gw-never"), None);

    // Archived sessions still count (archiving writes to scope::ARCHIVED without unbinding).
    db.kv_set(scope::ARCHIVED, "claude/s-a-new", "1");
    assert_eq!(
        store.last_model_for_account(Source::Claude, "gw-a").expect("archived counts"),
        Some("claude-opus-5-6".to_string())
    );

    // Chat session bound to gw-a with newer updatedAt wins too.
    bind("chat-a-1", "gw-a");
    put_row("claude/chat-a-1", r#"{"model":"claude-haiku-4-5","updatedAt":"2026-12-26T13:00:00.000Z"}"#);
    assert_eq!(
        store.last_model_for_account(Source::Claude, "gw-a").expect("chat counts"),
        Some("claude-haiku-4-5".to_string())
    );

    // Rebinding chat-a-1 from gw-a to gw-b attributes its model to gw-b and restores gw-a to claude-opus-5-6.
    bind("chat-a-1", "gw-b");
    assert_eq!(
        store.last_model_for_account(Source::Claude, "gw-b").expect("rebound to gw-b"),
        Some("claude-haiku-4-5".to_string())
    );
    assert_eq!(
        store.last_model_for_account(Source::Claude, "gw-a").expect("gw-a after rebind"),
        Some("claude-opus-5-6".to_string())
    );

    // Unsendable model stored directly in kv is ignored.
    bind("s-bad", "gw-a");
    put_row("claude/s-bad", r#"{"model":"--dangerously-skip-permissions","updatedAt":"2026-12-26T20:00:00.000Z"}"#);
    assert_eq!(
        store.last_model_for_account(Source::Claude, "gw-a").expect("bad model ignored"),
        Some("claude-opus-5-6".to_string())
    );
    bind("s-only-bad", "gw-bad-only");
    put_row("claude/s-only-bad", r#"{"model":"<synthetic>","updatedAt":"2026-12-26T20:00:00.000Z"}"#);
    assert_eq!(store.last_model_for_account(Source::Claude, "gw-bad-only").expect("only bad"), None);
}
