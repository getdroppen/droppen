use super::*;
use droppen_base::env_block::parse_env_block;

/// The two credential shapes, as short as the tests need them.
fn oauth(secret: &str) -> Credential {
    Credential::Oauth(secret.to_string())
}

fn env(block: &str) -> Credential {
    Credential::Env(parse_env_block(block).expect("a block the tests wrote"))
}

fn store() -> (tempfile::TempDir, AccountsStore) {
    let dir = tempfile::tempdir().expect("tempdir");
    let paths = Arc::new(Paths::new(dir.path().to_path_buf()));
    (dir, AccountsStore::new(paths, Logins::stand_ins()))
}

/// A login filed under the other CLI cannot launch an account: the launch
/// it builds names its own CLI, and that is checked against the account's,
/// which is the word every spawn's provider check then relies on.
#[tokio::test]
async fn a_login_filed_under_the_other_cli_cannot_launch_an_account() {
    let dir = tempfile::tempdir().expect("tempdir");
    let paths = Arc::new(Paths::new(dir.path().to_path_buf()));
    let logins = Logins::stand_ins();
    let swapped = Logins {
        claude: logins.codex.clone(),
        codex: logins.claude.clone(),
        agy: logins.agy.clone(),
    };
    let store = AccountsStore::new(paths, swapped);
    // A block both CLIs could be started with, so storing it succeeds.
    let account = store
        .create("Swapped", AccountProvider::Claude, env("OPENAI_API_KEY=k"))
        .await
        .expect("stored");
    let error = store.account_env(&account.id).await.expect_err("refused");
    assert!(
        matches!(
            error,
            AccountError::ProviderMismatch {
                account: AccountProvider::Claude,
                wanted: AccountProvider::Codex
            }
        ),
        "{error:?}"
    );
}

/// The default account is either an explicit stored account (including a
/// `Local` account) or unset (auto-rotate): `set_default(None)` and
/// `clear_default` both clear the default, and `local.<cli>.isDefault` mirrors
/// whether that provider's `Local` account is currently the default.
#[tokio::test]
async fn the_local_login_chosen_as_the_default_is_a_choice_not_a_blank() {
    let (_dir, store) = store();
    let local_claude = store
        .create("Local login", AccountProvider::Claude, Credential::Local)
        .await
        .expect("local claude");
    let work = store
        .create("Work", AccountProvider::Claude, oauth("sk-ant-token-work"))
        .await
        .expect("work");
    assert!(!store.local_is_default(AccountProvider::Claude), "nobody chose anything yet");
    assert!(!store.account_list().await.local.claude.is_default);

    assert!(store.set_default(Some(&local_claude.id), AccountProvider::Claude).await.expect("local"));
    assert!(store.local_is_default(AccountProvider::Claude));
    assert!(!store.local_is_default(AccountProvider::Codex), "the other CLI's choice is its own");
    let list = store.account_list().await;
    assert_eq!(list.default_account_id.0.as_deref(), Some(local_claude.id.as_str()));
    assert!(list.local.claude.is_default && !list.local.codex.is_default);
    assert_eq!(
        store.default_account_id(AccountProvider::Claude).await.as_deref(),
        Some(local_claude.id.as_str())
    );

    // Both `set_default(None)` and `clear_default` clear to auto-rotate.
    assert!(store.set_default(None, AccountProvider::Claude).await.expect("clear"));
    assert!(!store.local_is_default(AccountProvider::Claude));
    assert_eq!(store.default_account_id(AccountProvider::Claude).await, None);
    assert!(!store.account_list().await.local.claude.is_default);

    assert!(store
        .set_default(Some(&local_claude.id), AccountProvider::Claude)
        .await
        .expect("local again"));
    assert!(store.local_is_default(AccountProvider::Claude));
    store.clear_default(AccountProvider::Claude).await.expect("automatic");
    assert!(!store.local_is_default(AccountProvider::Claude));

    assert!(store.set_default(Some(&work.id), AccountProvider::Claude).await.expect("work"));
    assert!(!store.local_is_default(AccountProvider::Claude), "an account picked later replaces it");
    assert!(store.delete(&work.id).await.expect("delete"));
    assert!(
        !store.local_is_default(AccountProvider::Claude),
        "a deleted default leaves no choice behind, not a choice of the local login"
    );
}

/// `Account.rest` is the active rests of this instance's log; a new
/// credential ends the `auth` one and leaves a spent quota alone; deleting
/// the account ends them all.
#[tokio::test]
async fn an_account_carries_its_active_rests_and_reauthorizing_ends_the_auth_one() {
    use super::super::limits::Verdict;
    use super::super::rest::{now_ms, Observation};
    use droppen_sessions::account::LimitClass;

    let (_dir, store) = store();
    let account = store
        .create("Work", AccountProvider::Claude, oauth("sk-ant-token-one"))
        .await
        .expect("create");
    assert!(account.rest.is_empty());
    let seen = |class: LimitClass, scope: &str| Observation {
        account_id: account.id.clone(),
        session_id: Some("session-1".into()),
        source: "claude:result",
        model: Some("claude-fable-5-1".into()),
        verdict: Verdict {
            class,
            scope: scope.into(),
            until_ms: None,
        },
        raw: "401 OAuth access token is invalid.".into(),
        reason: "401 OAuth access token is invalid.".into(),
        may_rest: true,
    };
    let log = store.limit_log();
    log.record(&seen(LimitClass::Auth, "all"), now_ms()).expect("auth");
    log.record(&seen(LimitClass::Weekly, "opus"), now_ms()).expect("weekly");
    // An expired rest is not reported.
    log.record(
        &Observation {
            account_id: account.id.clone(),
            verdict: Verdict {
                class: LimitClass::Rate,
                scope: "sonnet".into(),
                until_ms: Some(now_ms() - 1),
            },
            ..seen(LimitClass::Rate, "sonnet")
        },
        now_ms() - 60_000,
    )
    .expect("expired");

    let listed = store.account_list().await;
    let classes: Vec<_> = listed.accounts[0].rest.iter().map(|rest| (rest.class, rest.scope.clone())).collect();
    assert_eq!(
        classes,
        vec![(LimitClass::Auth, "all".to_string()), (LimitClass::Weekly, "opus".to_string())]
    );
    assert_eq!(store.get(&account.id).await.expect("get").rest.len(), 2);
    let wire = serde_json::to_value(&listed.accounts[0]).expect("json");
    assert_eq!(wire["rest"][0]["class"], "auth");
    assert!(wire["rest"][0]["untilAt"].is_null(), "an auth rest has no end: {wire}");
    assert_eq!(wire["rest"][1]["scope"], "opus");

    // A rename is not a new credential.
    let renamed = store
        .update(
            &account.id,
            AccountPatch {
                label: Some("Renamed".into()),
                ..Default::default()
            },
        )
        .await
        .expect("rename")
        .expect("found");
    assert_eq!(renamed.rest.len(), 2);

    let reauthorized = store
        .update(
            &account.id,
            AccountPatch {
                credential: Some(oauth("sk-ant-token-two")),
                ..Default::default()
            },
        )
        .await
        .expect("reauthorize")
        .expect("found");
    assert_eq!(
        reauthorized.rest.iter().map(|rest| rest.class).collect::<Vec<_>>(),
        vec![LimitClass::Weekly],
        "the auth rest went with the old credential; the spent quota did not"
    );

    assert!(store.delete(&account.id).await.expect("delete"));
    assert!(store.limit_log().active_rests(now_ms()).is_empty(), "no rest outlives its account");
    assert_eq!(store.limit_log().events(Some(&account.id), 10).len(), 3, "the history does");
}

/// The rotation pool, for rows that predate it and rows that say.
///
/// A row written before the field existed reads as its default — an OAuth
/// claude account in, an env account and every codex account out — and an
/// explicit answer, from creation or a patch, survives a round trip.
#[tokio::test]
async fn the_pool_defaults_by_provider_and_kind_and_keeps_what_it_was_told() {
    let now = now_iso();
    let legacy = |provider: &str, kind: &str, extra: serde_json::Value| {
        let mut row = serde_json::json!({
            "id": "11111111-2222-3333-4444-555555555555",
            "label": "old",
            "kind": kind,
            "provider": provider,
            "secret": "sk-ant-legacy-token",
            "secretSha256": "x",
            "usageEnabled": false,
            "env": [{"key": "OPENAI_API_KEY", "value": "sk-legacy"}, {"key": "ANTHROPIC_API_KEY", "value": "sk-ant-legacy"}],
        });
        row.as_object_mut()
            .expect("object")
            .extend(extra.as_object().cloned().unwrap_or_default());
        sanitize_account(&row, &now).expect("a readable row").to_public().rotation
    };
    assert!(
        legacy("claude", "oauth_token", serde_json::json!({})),
        "an OAuth claude account is in by default"
    );
    assert!(!legacy("claude", "env", serde_json::json!({})), "an env account is out by default");
    assert!(!legacy("codex", "env", serde_json::json!({})), "and so is every codex account");
    assert!(
        legacy("", "", serde_json::json!({})),
        "a row older than both fields is an OAuth claude account, and in"
    );
    assert!(
        !legacy("claude", "oauth_token", serde_json::json!({"rotation": false})),
        "an explicit no stands"
    );
    assert!(
        legacy("claude", "env", serde_json::json!({"rotation": true})),
        "and so does an explicit yes"
    );

    let (_dir, store) = store();
    let token = store
        .create("Work", AccountProvider::Claude, oauth("sk-ant-token-one"))
        .await
        .expect("create");
    assert!(token.rotation);
    let block = store
        .create_with(
            "Relay",
            AccountProvider::Claude,
            env("ANTHROPIC_AUTH_TOKEN=t\nANTHROPIC_BASE_URL=https://relay.example"),
            Some(true),
        )
        .await
        .expect("create");
    assert!(block.rotation, "put in the pool when it was created");
    let out = store
        .update(
            &token.id,
            AccountPatch {
                rotation: Some(false),
                ..Default::default()
            },
        )
        .await
        .expect("update")
        .expect("found");
    assert!(!out.rotation);
    let listed = store.list().await;
    assert_eq!(
        listed.iter().map(|account| account.rotation).collect::<Vec<_>>(),
        vec![false, true],
        "and it is stored"
    );
    let wire = serde_json::to_value(&listed[0]).expect("json");
    assert_eq!(wire["rotation"], false, "always on the wire: {wire}");
}

#[test]
fn only_a_uuid_names_a_directory() {
    assert!(is_uuid("11111111-2222-3333-4444-555555555555"));
    assert!(!is_uuid("../../etc"));
    assert!(!is_uuid("11111111-2222-3333-4444-55555555555"), "one digit short");
    assert!(!is_uuid("11111111-2222-3333-4444-555555555555-x"));
}

#[test]
fn a_secret_must_be_a_single_unpadded_token() {
    assert!(matches!(normalize_secret("  "), Err(AccountError::Invalid(_))));
    assert!(matches!(normalize_secret("a b"), Err(AccountError::Invalid(_))));
    assert!(matches!(normalize_secret(&"x".repeat(5000)), Err(AccountError::Invalid(_))));
    assert_eq!(normalize_secret("  sk-ant-x  ").expect("trimmed"), "sk-ant-x");
}

#[tokio::test]
async fn the_same_token_twice_is_a_duplicate_naming_the_first_label() {
    let (_dir, store) = store();
    let first = store
        .create("Work", AccountProvider::Claude, oauth("sk-ant-token"))
        .await
        .expect("create");
    let clash = store.create("Home", AccountProvider::Claude, oauth(" sk-ant-token ")).await;
    match clash {
        Err(AccountError::Duplicate { existing_id, existing_label }) => {
            assert_eq!(existing_id, first.id);
            assert_eq!(existing_label, "Work");
        }
        other => panic!("expected a duplicate, got {other:?}"),
    }
}

/// The inverse of the test that used to pin the mirror's bytes, its `0600`
/// mode and its tmp+rename: there is no second copy of anyone's OAuth
/// refresh token on disk to get any of those wrong. The one copy left is the
/// database, which is `0600` for the reason the file was.
#[tokio::test]
async fn creating_an_account_writes_no_file() {
    let (_dir, store) = store();
    store
        .create("Work", AccountProvider::Claude, oauth("sk-ant-token"))
        .await
        .expect("create");

    let file = store.paths.config_dir().join("accounts.json");
    assert!(!file.exists(), "no file is created where there was none");
    assert!(!std::fs::exists(file.with_extension("json.tmp")).unwrap_or(false));

    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = std::fs::metadata(store.paths.config_db()).expect("stat").permissions().mode() & 0o777;
        assert_eq!(mode, 0o600, "the database holds the secrets now, so it is as private as the file was");
    }
}

/// The model picker needs to know which model a block runs, and must not
/// be handed the token sitting in the same block.
#[tokio::test]
async fn only_the_named_variables_of_a_block_come_back_out_of_it() {
    let (_dir, store) = store();
    let account = store
        .create(
            "Gateway",
            AccountProvider::Claude,
            env("ANTHROPIC_AUTH_TOKEN=sk-ant-secret-value\nANTHROPIC_BASE_URL=https://gw.example.com\nANTHROPIC_MODEL=GLM-5.3\nCLAUDE_CODE_EFFORT_LEVEL=max"),
        )
        .await
        .expect("create");

    let values = store.env_values(&account.id, &["ANTHROPIC_MODEL", "CLAUDE_CODE_EFFORT_LEVEL"]).await;
    assert_eq!(values.get("ANTHROPIC_MODEL").map(String::as_str), Some("GLM-5.3"));
    assert_eq!(values.get("CLAUDE_CODE_EFFORT_LEVEL").map(String::as_str), Some("max"));
    assert_eq!(values.len(), 2, "the keys that were asked for, and not one more: {values:?}");

    assert!(store.env_values(&account.id, &[]).await.is_empty(), "asking for nothing reads nothing");
    assert!(
        store
            .env_values("22222222-2222-2222-2222-222222222222", &["ANTHROPIC_MODEL"])
            .await
            .is_empty(),
        "an account nobody has is a block nobody reads"
    );

    // An OAuth account has no block, and the accessor is not a way to look.
    let oauth = store
        .create("Login", AccountProvider::Claude, oauth("sk-ant-oat01-whatever"))
        .await
        .expect("create");
    assert!(store.env_values(&oauth.id, &["ANTHROPIC_MODEL"]).await.is_empty());
}

/// What a resident is fingerprinted by, so that editing a block retires the
/// process already running under it.
#[tokio::test]
async fn the_credential_hash_changes_when_the_credential_does() {
    let (_dir, store) = store();
    let account = store
        .create(
            "Gateway",
            AccountProvider::Claude,
            env("ANTHROPIC_AUTH_TOKEN=sk-ant-value\nANTHROPIC_BASE_URL=https://gw.example.com/v1"),
        )
        .await
        .expect("create");
    let before = store.credential_hash(&account.id).await.expect("a hash");
    assert!(!before.is_empty());
    assert!(!before.contains("sk-ant-value"), "a name for the credential, not the credential");
    assert_eq!(
        store.credential_hash(&account.id).await.as_deref(),
        Some(before.as_str()),
        "stable while nothing changes"
    );

    // The same edit the picker exists to make painless: one variable fixed.
    store
        .update(
            &account.id,
            AccountPatch {
                credential: Some(env("ANTHROPIC_AUTH_TOKEN=sk-ant-value\nANTHROPIC_BASE_URL=https://gw.example.com")),
                ..Default::default()
            },
        )
        .await
        .expect("update");
    let after = store.credential_hash(&account.id).await.expect("a hash");
    assert_ne!(before, after, "the block is a different credential, and the running process is not on it");
    assert_eq!(store.credential_hash("22222222-2222-2222-2222-222222222222").await, None);
}

#[tokio::test]
async fn a_public_account_never_carries_the_secret() {
    let (_dir, store) = store();
    let account = store
        .create("Work", AccountProvider::Claude, env("ANTHROPIC_API_KEY=sk-ant-secret-value"))
        .await
        .expect("create");
    let json = serde_json::to_string(&account).expect("serialize");
    assert!(!json.contains("sk-ant-secret-value"), "the API shape has no field for it: {json}");
    assert!(!json.contains("secretSha256"), "not even the hash: {json}");
    assert_eq!(
        store.account_env(&account.id).await.expect("env").env,
        vec![("ANTHROPIC_API_KEY".to_string(), "sk-ant-secret-value".to_string())]
    );
}

#[tokio::test]
async fn deleting_an_account_takes_its_default_status_and_bindings_with_it() {
    let (_dir, store) = store();
    let account = store.create("Work", AccountProvider::Claude, oauth("sk-ant-one")).await.expect("create");
    assert!(store.set_default(Some(&account.id), AccountProvider::Claude).await.expect("set default"));
    store
        .bind_session_account("session-a", Some(&account.id), AccountProvider::Claude)
        .await
        .expect("bind");
    let probe_dir = store.usage_config_dir(&account.id).expect("dir");
    std::fs::create_dir_all(&probe_dir).expect("probe dir");

    assert!(store.delete(&account.id).await.expect("delete"));
    assert_eq!(store.default_account_id(AccountProvider::Claude).await, None);
    assert_eq!(store.session_account_id("session-a").await, None);
    assert!(!probe_dir.exists(), "the probe login goes with the account");
    assert!(!store.delete(&account.id).await.expect("delete"), "a second delete is a no-op");
}

#[tokio::test]
async fn binding_to_an_unknown_account_is_refused() {
    let (_dir, store) = store();
    let error = store
        .bind_session_account("session-a", Some("11111111-2222-3333-4444-555555555555"), AccountProvider::Claude)
        .await
        .expect_err("unknown account");
    assert!(matches!(error, AccountError::NotFound(_)));
    // Unbinding is always allowed, even for a session that was never bound.
    store
        .bind_session_account("session-a", None, AccountProvider::Claude)
        .await
        .expect("unbind");
}

/// A deletion has one place to reach, and the credential is gone from the
/// machine with it — there is no copy beside the table for it to survive in.
#[tokio::test]
async fn a_deletion_takes_the_credential_with_it() {
    let (_dir, store) = store();
    let account = store.create("Work", AccountProvider::Claude, oauth("sk-ant-one")).await.expect("create");
    assert_eq!(store.list().await.len(), 1);

    store.delete(&account.id).await.expect("delete");
    assert_eq!(store.list().await.len(), 0);
    assert!(payloads(&store).is_empty(), "and the credential is gone from the row as well");
}

/// Every account row's payload, exactly as the table holds it.
fn payloads(store: &AccountsStore) -> Vec<String> {
    store
        .db
        .read(|conn| {
            let mut statement = conn.prepare_cached("SELECT payload FROM accounts ORDER BY rowid")?;
            let rows = statement.query_map([], |row| row.get::<_, String>(0))?;
            Ok(rows.filter_map(Result::ok).collect())
        })
        .expect("payloads")
}

/// The bindings are why this store was rewritten whole so often: there is
/// one more of them every time a session starts under an account, and each
/// one used to re-encode and re-`fsync` every account's OAuth token.
#[tokio::test]
async fn binding_a_session_writes_one_row_and_leaves_the_accounts_untouched() {
    let (_dir, store) = store();
    let work = store.create("Work", AccountProvider::Claude, oauth("sk-ant-one")).await.expect("create");
    store
        .create("Home", AccountProvider::Claude, env("ANTHROPIC_API_KEY=sk-ant-two"))
        .await
        .expect("create");
    let before = payloads(&store);
    let changes = |store: &AccountsStore| store.db.read(|conn| Ok(conn.total_changes())).expect("counter");
    let counted = changes(&store);

    store
        .bind_session_account("session-a", Some(&work.id), AccountProvider::Claude)
        .await
        .expect("bind");

    assert_eq!(changes(&store) - counted, 1, "one row changed: the binding, and nothing else");
    assert_eq!(payloads(&store), before, "the secrets were not so much as re-encoded");
    assert_eq!(store.session_account_id("session-a").await.as_deref(), Some(work.id.as_str()));

    // Unbinding is the same shape, and neither one writes anything else.
    store
        .bind_session_account("session-a", None, AccountProvider::Claude)
        .await
        .expect("unbind");
    assert_eq!(payloads(&store), before);
    assert_eq!(store.session_account_id("session-a").await, None);
}

/// A row is a row on disk, not a copy in this process.
#[tokio::test]
async fn an_account_survives_a_reopen_of_the_database() {
    let dir = tempfile::tempdir().expect("tempdir");
    let paths = Arc::new(Paths::new(dir.path().to_path_buf()));
    let store = AccountsStore::new(paths.clone(), Logins::stand_ins());
    let account = store.create("Work", AccountProvider::Claude, oauth("sk-ant-one")).await.expect("create");
    store
        .bind_session_account("session-a", Some(&account.id), AccountProvider::Claude)
        .await
        .expect("bind");

    // A second connection to the same file, as another process would open it.
    let reopened = droppen_instance::db::Db::open(paths.config_db());
    let bound: String = reopened
        .read(|conn| {
            conn.query_row("SELECT account_id FROM session_accounts WHERE session_id = 'session-a'", [], |row| {
                row.get(0)
            })
        })
        .expect("the binding is on disk");
    assert_eq!(bound, account.id);
    let payload: String = reopened
        .read(|conn| conn.query_row("SELECT payload FROM accounts WHERE id = ?1", (&account.id,), |row| row.get(0)))
        .expect("the account is on disk");
    assert!(payload.contains("sk-ant-one"));
}

#[tokio::test]
async fn updating_email_and_usage_round_trips_through_disk() {
    let (_dir, store) = store();
    let account = store.create("Work", AccountProvider::Claude, oauth("sk-ant-one")).await.expect("create");
    let patched = store
        .update(
            &account.id,
            AccountPatch {
                email: Some("me@example.com".into()),
                usage_enabled: Some(true),
                ..Default::default()
            },
        )
        .await
        .expect("update")
        .expect("found");
    assert_eq!(patched.email.as_deref(), Some("me@example.com"));
    assert!(patched.usage_enabled);

    // A second store proves the values are in the database rather than in
    // this store's head.
    let reopened = AccountsStore::new(store.paths.clone(), Logins::stand_ins());
    let reloaded = reopened.get(&account.id).await.expect("still there");
    assert_eq!(reloaded.email.as_deref(), Some("me@example.com"));

    let cleared = store
        .update(
            &account.id,
            AccountPatch {
                email: Some(String::new()),
                ..Default::default()
            },
        )
        .await
        .expect("update")
        .expect("found");
    assert_eq!(cleared.email.as_deref(), None, "an empty email removes the field");
    assert!(store
        .update("11111111-2222-3333-4444-555555555555", AccountPatch::default())
        .await
        .expect("ok")
        .is_none());
}

/// The editor opens on what is stored, so reading a block back must produce
/// text that parses to the same variables — an edit may change one line
/// without the others silently changing with it.
#[tokio::test]
async fn an_env_accounts_block_reads_back_as_text_that_parses_to_itself() {
    let (_dir, store) = store();
    let block = "ANTHROPIC_AUTH_TOKEN=sk-ant-one\n\
                     ANTHROPIC_BASE_URL=https://gw.example.com\n\
                     PADDED=\"  spaced  \"\n\
                     EMPTY=\n\
                     WITH_EQUALS=a=b=c";
    let account = store.create("Gateway", AccountProvider::Claude, env(block)).await.expect("create");
    let text = store.env_block(&account.id).await.expect("read back");
    assert_eq!(
        parse_env_block(&text).expect("the text the editor shows is a block"),
        parse_env_block(block).expect("the block that was stored"),
        "leading and trailing spaces survive inside quotes"
    );

    let token_account = store.create("Work", AccountProvider::Claude, oauth("sk-ant-two")).await.expect("create");
    assert!(
        matches!(store.env_block(&token_account.id).await, Err(AccountError::Invalid(_))),
        "an OAuth account has no environment block to read"
    );
    assert!(matches!(
        store.env_block("11111111-2222-3333-4444-555555555555").await,
        Err(AccountError::NotFound(_))
    ));
}

/// A row written before any of this, and a row this build cannot read.
#[test]
fn an_unreadable_row_is_dropped_where_an_old_one_is_read_as_claude() {
    let now = "2024-01-01T00:00:00.000Z";
    let id = "11111111-2222-3333-4444-555555555555";
    let parse = |raw: serde_json::Value| sanitize_account(&raw, now);

    let legacy = parse(serde_json::json!({"id": id, "secret": "sk-ant-x"})).expect("a row with no kind at all");
    assert_eq!(legacy.provider, AccountProvider::Claude);
    assert_eq!(legacy.kind, AccountKind::OauthToken);

    let block = parse(serde_json::json!({
        "id": id, "kind": "env", "provider": "codex",
        "env": [{"key": "OPENAI_API_KEY", "value": "k"}, {"key": "not a name", "value": "x"}]
    }))
    .expect("a row this build wrote");
    assert_eq!(block.env.len(), 1, "an unusable pair is dropped, the row survives");

    assert!(
        parse(serde_json::json!({"id": id, "secret": "x", "kind": "device_code"})).is_none(),
        "unknown kind"
    );
    assert!(
        parse(serde_json::json!({"id": id, "secret": "x", "provider": "gemini"})).is_none(),
        "unknown CLI"
    );
    assert!(
        parse(serde_json::json!({"id": id, "secret": "x", "kind": "oauth_token", "provider": "codex"})).is_none(),
        "a pairing no spawn could use"
    );
    assert!(
        parse(serde_json::json!({"id": id, "kind": "env", "provider": "claude", "env": []})).is_none(),
        "an env account with no variables is not an account"
    );
}

/// Duplicates compare the whole block, order-independently, per CLI.
#[tokio::test]
async fn a_block_is_the_same_credential_however_its_lines_are_ordered() {
    let (_dir, store) = store();
    assert_eq!(
        block_sha256(&parse_env_block("A=1\nB=2").expect("block")),
        block_sha256(&parse_env_block("B=2\nA=1").expect("block")),
        "the same variables are the same credential to every CLI that reads them"
    );
    assert_ne!(
        block_sha256(&parse_env_block("A=1\nB=2").expect("block")),
        block_sha256(&parse_env_block("A=1\nB=3").expect("block"))
    );

    store
        .create(
            "Gateway",
            AccountProvider::Claude,
            env("ANTHROPIC_API_KEY=k\nANTHROPIC_BASE_URL=https://gw/v1"),
        )
        .await
        .expect("create");
    let clash = store
        .create(
            "Same, reordered",
            AccountProvider::Claude,
            env("ANTHROPIC_BASE_URL=https://gw/v1\nANTHROPIC_API_KEY=k"),
        )
        .await;
    assert!(
        matches!(clash, Err(AccountError::Duplicate { ref existing_label, .. }) if existing_label == "Gateway"),
        "{clash:?}"
    );
    // One string, two credentials: the same key at a relay that fronts both
    // vendors is two accounts, not a merge.
    store
        .create(
            "Relay (codex)",
            AccountProvider::Codex,
            env("OPENAI_API_KEY=k\nANTHROPIC_BASE_URL=https://gw/v1"),
        )
        .await
        .expect("the other CLI is not a duplicate");
    assert_eq!(store.list().await.len(), 2);
}

/// A block is a credential in as many pieces as the user typed, and a CLI
/// refused by one of them quotes that one back into `injection.error`.
#[tokio::test]
async fn every_value_of_a_block_is_taken_out_of_a_clis_complaint_by_value() {
    let (_dir, store) = store();
    store
        .create(
            "Gateway",
            AccountProvider::Claude,
            env("ANTHROPIC_AUTH_TOKEN=hunter2-gateway-token\nANTHROPIC_BASE_URL=https://gw.example.com/v1\nSHORT=xy"),
        )
        .await
        .expect("create");

    let redacted = store.redact_known_secrets("401 for hunter2-gateway-token at https://gw.example.com/v1 (SHORT=xy)");
    assert!(!redacted.contains("hunter2"), "{redacted}");
    assert!(
        !redacted.contains("gw.example.com"),
        "a base URL is a value of the block like any other: {redacted}"
    );
    assert!(
        redacted.contains("SHORT=xy"),
        "a two-character value is a word, not a credential: {redacted}"
    );
    assert!(redacted.contains("401 for [redacted]"), "{redacted}");
    assert_eq!(store.redact_known_secrets("nothing to do here"), "nothing to do here");
    assert_eq!(store.redact_known_secrets(""), "");
}

/// Two CLIs, two defaults, one delete.
#[tokio::test]
async fn each_cli_keeps_its_own_default_and_a_deletion_clears_only_its_own() {
    let (_dir, store) = store();
    let claude = store.create("Work", AccountProvider::Claude, oauth("sk-ant-one")).await.expect("create");
    let codex = store
        .create("Codex", AccountProvider::Codex, env("OPENAI_API_KEY=sk-codex-one"))
        .await
        .expect("create");

    assert!(store
        .set_default(Some(&claude.id), AccountProvider::Claude)
        .await
        .expect("claude default"));
    assert!(store.set_default(Some(&codex.id), AccountProvider::Codex).await.expect("codex default"));
    assert_eq!(
        store.default_account_id(AccountProvider::Claude).await.as_deref(),
        Some(claude.id.as_str())
    );
    assert_eq!(store.default_account_id(AccountProvider::Codex).await.as_deref(), Some(codex.id.as_str()));
    let list = store.account_list().await;
    assert_eq!(list.default_account_id.0.as_deref(), Some(claude.id.as_str()));
    assert_eq!(list.default_codex_account_id.0.as_deref(), Some(codex.id.as_str()));

    // A default nothing can spawn under is refused rather than stored.
    assert!(matches!(
        store.set_default(Some(&codex.id), AccountProvider::Claude).await,
        Err(AccountError::Invalid(_))
    ));
    assert_eq!(
        store.default_account_id(AccountProvider::Claude).await.as_deref(),
        Some(claude.id.as_str())
    );

    assert!(store.delete(&codex.id).await.expect("delete"));
    assert_eq!(store.default_account_id(AccountProvider::Codex).await, None);
    assert_eq!(
        store.default_account_id(AccountProvider::Claude).await.as_deref(),
        Some(claude.id.as_str()),
        "the other CLI's default is untouched"
    );
}

/// One binding table for both CLIs, so the pairing is checked on the write.
#[tokio::test]
async fn a_session_cannot_be_bound_to_the_other_clis_account() {
    let (_dir, store) = store();
    let codex = store
        .create("Codex", AccountProvider::Codex, env("OPENAI_API_KEY=sk-codex-one"))
        .await
        .expect("create");

    let error = store
        .bind_session_account("thread-a", Some(&codex.id), AccountProvider::Claude)
        .await
        .expect_err("a codex key cannot run a claude session");
    assert!(
        matches!(error, AccountError::ProviderMismatch { account, wanted }
            if account == AccountProvider::Codex && wanted == AccountProvider::Claude),
        "{error:?}"
    );
    assert_eq!(error.to_string(), "provider_mismatch", "the client keys on the token, not the sentence");
    assert_eq!(store.session_account_id("thread-a").await, None, "and nothing was written");

    store
        .bind_session_account("thread-a", Some(&codex.id), AccountProvider::Codex)
        .await
        .expect("its own CLI");
    assert_eq!(store.session_account_id("thread-a").await.as_deref(), Some(codex.id.as_str()));
    assert_eq!(store.account_env(&codex.id).await.expect("env").provider, AccountProvider::Codex);
}

/// One binding table, two CLIs, uuids for ids: "a row exists" is not the
/// same question as "this CLI knows this session", and every ownership
/// shortcut in the routes turns on the second one.
#[tokio::test]
async fn a_binding_only_answers_for_the_cli_whose_account_it_names() {
    let (_dir, store) = store();
    let claude = store.create("Work", AccountProvider::Claude, oauth("sk-ant-one")).await.expect("create");
    let codex = store
        .create("Codex", AccountProvider::Codex, env("OPENAI_API_KEY=sk-codex-one"))
        .await
        .expect("create");

    // The same id under both routes: a codex thread bound to a codex key.
    store
        .bind_session_account("shared-id", Some(&codex.id), AccountProvider::Codex)
        .await
        .expect("bind");
    assert_eq!(
        store.session_account_id_for("shared-id", AccountProvider::Codex).await.as_deref(),
        Some(codex.id.as_str())
    );
    assert_eq!(
        store.session_account_id_for("shared-id", AccountProvider::Claude).await,
        None,
        "the claude route must not read a codex binding as a session it owns"
    );

    // And the mirror image.
    store
        .bind_session_account("shared-id", Some(&claude.id), AccountProvider::Claude)
        .await
        .expect("rebind");
    assert_eq!(
        store.session_account_id_for("shared-id", AccountProvider::Claude).await.as_deref(),
        Some(claude.id.as_str())
    );
    assert_eq!(store.session_account_id_for("shared-id", AccountProvider::Codex).await, None);

    // An id nobody has bound answers for neither.
    assert_eq!(store.session_account_id_for("nothing", AccountProvider::Claude).await, None);
    assert_eq!(store.session_account_id_for("nothing", AccountProvider::Codex).await, None);
}

/// Re-authorization is a *replacement*, not a new account: the id is what
/// `sessionAccounts` binds sessions to, so a session mid-conversation has to
/// come out the other side still bound.
#[tokio::test]
async fn re_authorizing_swaps_the_credential_and_keeps_the_id() {
    let (_dir, store) = store();
    let account = store.create("Work", AccountProvider::Claude, oauth("sk-ant-old")).await.expect("create");
    store
        .bind_session_account("session-a", Some(&account.id), AccountProvider::Claude)
        .await
        .expect("bind");

    let patch = |secret: &str| AccountPatch {
        credential: Some(oauth(secret)),
        ..Default::default()
    };
    let updated = store.update(&account.id, patch("  sk-ant-new  ")).await.expect("update").expect("found");
    assert_eq!(updated.id, account.id, "the id survives, and with it the bindings");
    assert_eq!(updated.label, "Work");
    assert_eq!(store.session_account_id("session-a").await.as_deref(), Some(account.id.as_str()));

    // A fresh store proves the swap reached disk, hash and all.
    let reopened = AccountsStore::new(store.paths.clone(), Logins::stand_ins());
    assert_eq!(reopened.account_env(&account.id).await.expect("env").env[0].1, "sk-ant-new");
    // The old token is gone, so it is free to be stored again elsewhere.
    reopened
        .create("Home", AccountProvider::Claude, oauth("sk-ant-old"))
        .await
        .expect("no clash");

    // Re-authorizing into the token this account already holds is a no-op…
    store.update(&account.id, patch("sk-ant-new")).await.expect("same token").expect("found");
    // …but taking another account's is a clash, not a merge.
    let clash = store.update(&account.id, patch("sk-ant-old")).await;
    assert!(
        matches!(clash, Err(AccountError::Duplicate { ref existing_label, .. }) if existing_label == "Home"),
        "{clash:?}"
    );
    assert!(matches!(store.update(&account.id, patch("  ")).await, Err(AccountError::Invalid(_))));
}

/// A patch of the auto-compact window is three things, and the store keeps
/// them apart: absent leaves the window alone, `null` clears it, and a
/// number sets it. A cleared window leaves the row as it was before it had
/// one, and none of it is ever on the wire for an account without one.
#[tokio::test]
async fn an_auto_compact_window_is_set_left_alone_or_cleared() {
    let (_dir, store) = store();
    let account = store
        .create("Work", AccountProvider::Claude, oauth("sk-ant-token-one"))
        .await
        .expect("create");
    assert_eq!(account.auto_compact_window.0, None, "a new account leaves the CLI to its default");
    let window = |patch: AccountPatch| {
        let store = &store;
        let id = account.id.clone();
        async move { store.update(&id, patch).await.expect("update").expect("found").auto_compact_window.0 }
    };

    let set = AccountPatch {
        auto_compact_window: Some(Some(500_000)),
        ..Default::default()
    };
    assert_eq!(window(set).await, Some(500_000));
    let wire = serde_json::to_value(&store.list().await[0]).expect("json");
    assert_eq!(wire["autoCompactWindow"], 500_000, "{wire}");

    let rename = AccountPatch {
        label: Some("Renamed".into()),
        ..Default::default()
    };
    assert_eq!(window(rename).await, Some(500_000), "a patch that does not name it leaves it alone");
    let reopened = AccountsStore::new(store.paths.clone(), Logins::stand_ins());
    assert_eq!(
        reopened.get(&account.id).await.expect("found").auto_compact_window.0,
        Some(500_000),
        "and it is on disk"
    );

    let clear = AccountPatch {
        auto_compact_window: Some(None),
        ..Default::default()
    };
    assert_eq!(window(clear).await, None);
    let wire = serde_json::to_value(&store.list().await[0]).expect("json");
    assert!(wire.get("autoCompactWindow").is_none(), "no window, no key: {wire}");
    assert!(
        !payloads(&store)[0].contains("autoCompactWindow"),
        "the row is the shape it had before it had one"
    );
}

/// The window is the range the CLI itself takes, ends included, and only a
/// claude account has one — set or cleared. A refused patch changes nothing.
#[tokio::test]
async fn an_auto_compact_window_out_of_range_or_on_a_codex_account_is_refused() {
    let (_dir, store) = store();
    let claude = store
        .create("Work", AccountProvider::Claude, oauth("sk-ant-token-one"))
        .await
        .expect("create");
    let codex = store
        .create("Codex", AccountProvider::Codex, env("OPENAI_API_KEY=not-a-real-openai-key"))
        .await
        .expect("create");
    let patch = |window: Option<u64>| AccountPatch {
        auto_compact_window: Some(window),
        ..Default::default()
    };

    for edge in [100_000, 1_000_000] {
        let updated = store.update(&claude.id, patch(Some(edge))).await.expect("in range").expect("found");
        assert_eq!(updated.auto_compact_window.0, Some(edge));
    }
    for outside in [0, 99_999, 1_000_001, 2_000_000] {
        let refused = store.update(&claude.id, patch(Some(outside))).await;
        assert!(
            matches!(refused, Err(AccountError::Invalid(ref why)) if why.contains("between 100000 and 1000000")),
            "{outside}: {refused:?}"
        );
    }
    assert_eq!(
        store.get(&claude.id).await.expect("found").auto_compact_window.0,
        Some(1_000_000),
        "the last good value stands"
    );

    for window in [Some(500_000), None] {
        let refused = store.update(&codex.id, patch(window)).await;
        assert!(
            matches!(refused, Err(AccountError::Invalid(ref why)) if why.contains("only a claude account")),
            "{window:?}: {refused:?}"
        );
    }
    assert_eq!(store.get(&codex.id).await.expect("found").auto_compact_window.0, None);
}

/// The window reaches a spawn as the CLI's own variable, after the
/// credential. A block that sets the variable itself keeps its own value,
/// and one that declares the model's real window caps it. A codex account
/// never carries it, whatever its row says.
#[tokio::test]
async fn the_window_reaches_the_launch_unless_the_block_says_otherwise() {
    let (_dir, store) = store();
    let set = |id: String, window: u64| {
        let store = &store;
        async move {
            let patch = AccountPatch {
                auto_compact_window: Some(Some(window)),
                ..Default::default()
            };
            store.update(&id, patch).await.expect("update").expect("found");
        }
    };
    let launched = |id: String| {
        let store = &store;
        async move { store.account_env(&id).await.expect("launch").env }
    };
    let pair = |key: &str, value: &str| (key.to_string(), value.to_string());

    let token = store
        .create("Work", AccountProvider::Claude, oauth("sk-ant-token-one"))
        .await
        .expect("create");
    assert_eq!(
        launched(token.id.clone()).await,
        vec![pair(CLAUDE_OAUTH_ENV, "sk-ant-token-one")],
        "no window, no variable"
    );
    assert_eq!(store.auto_compact_window(&token.id).await, None);
    set(token.id.clone(), 500_000).await;
    assert_eq!(
        launched(token.id.clone()).await,
        vec![pair(CLAUDE_OAUTH_ENV, "sk-ant-token-one"), pair(CLAUDE_AUTO_COMPACT_WINDOW_ENV, "500000")],
        "a plain number of tokens, which every CLI that knows the variable reads"
    );
    assert_eq!(store.auto_compact_window(&token.id).await, Some(500_000));

    let gateway = |extra: &str| format!("ANTHROPIC_AUTH_TOKEN=t-{extra}\nANTHROPIC_BASE_URL=https://relay.example\n{extra}");
    let own = store
        .create("Own", AccountProvider::Claude, env(&gateway("CLAUDE_CODE_AUTO_COMPACT_WINDOW=300000")))
        .await
        .expect("create");
    set(own.id.clone(), 500_000).await;
    let env_of = launched(own.id.clone()).await;
    assert_eq!(
        env_of.iter().filter(|(key, _)| key == CLAUDE_AUTO_COMPACT_WINDOW_ENV).collect::<Vec<_>>(),
        vec![&pair(CLAUDE_AUTO_COMPACT_WINDOW_ENV, "300000")],
        "the block's own value, once"
    );
    assert_eq!(store.auto_compact_window(&own.id).await, None, "the setting adds nothing to this launch");
    assert_eq!(
        store.get(&own.id).await.expect("found").auto_compact_window.0,
        Some(500_000),
        "but it is still the setting"
    );

    // A declared window below the CLI's floor is raised to it, as the CLI
    // would: the variable is never set to a value it does not take.
    for (declared, expected) in [
        ("200000", 200_000),
        ("800000", 500_000),
        ("lots", 500_000),
        ("0", 500_000),
        ("64000", 100_000),
    ] {
        let capped = store
            .create(
                declared,
                AccountProvider::Claude,
                env(&gateway(&format!("CLAUDE_CODE_MAX_CONTEXT_TOKENS={declared}"))),
            )
            .await
            .expect("create");
        set(capped.id.clone(), 500_000).await;
        let env_of = launched(capped.id.clone()).await;
        assert_eq!(
            env_of.last(),
            Some(&pair(CLAUDE_AUTO_COMPACT_WINDOW_ENV, &expected.to_string())),
            "{declared}"
        );
        assert_eq!(store.auto_compact_window(&capped.id).await, Some(expected), "{declared}");
    }

    let codex = store
        .create("Codex", AccountProvider::Codex, env("OPENAI_API_KEY=not-a-real-openai-key"))
        .await
        .expect("create");
    let db = rusqlite::Connection::open(store.paths.config_db()).expect("the store's database");
    let rows = payloads(&store);
    let mut row: serde_json::Value = serde_json::from_str(rows.last().expect("the codex row")).expect("row");
    row["autoCompactWindow"] = serde_json::json!(500_000);
    db.execute("UPDATE accounts SET payload = ?1 WHERE id = ?2", (row.to_string(), &codex.id))
        .expect("hand edit");
    assert!(
        !launched(codex.id.clone())
            .await
            .iter()
            .any(|(key, _)| key == CLAUDE_AUTO_COMPACT_WINDOW_ENV),
        "a codex row with a window in it is read as having none"
    );
    assert_eq!(store.auto_compact_window(&codex.id).await, None);
}

/// A window in a row is read back only as the store would have written it:
/// a number of tokens in range, on a claude account. Anything else is no
/// window, which is what the CLI does without one.
#[test]
fn a_hand_edited_window_outside_what_the_store_writes_reads_as_none() {
    let now = now_iso();
    let read = |provider: &str, kind: &str, window: serde_json::Value| {
        let row = serde_json::json!({
            "id": "11111111-2222-3333-4444-555555555555",
            "label": "old",
            "kind": kind,
            "provider": provider,
            "secret": "sk-ant-legacy-token",
            "secretSha256": "x",
            "usageEnabled": false,
            "env": [{"key": "OPENAI_API_KEY", "value": "sk-legacy"}],
            "autoCompactWindow": window,
        });
        sanitize_account(&row, &now).expect("a readable row").auto_compact_window
    };
    assert_eq!(read("claude", "oauth_token", serde_json::json!(500_000)), Some(500_000));
    assert_eq!(read("claude", "env", serde_json::json!(100_000)), Some(100_000));
    assert_eq!(read("claude", "oauth_token", serde_json::json!(50)), None, "too small");
    assert_eq!(read("claude", "oauth_token", serde_json::json!(1_000_001)), None, "too large");
    assert_eq!(read("claude", "oauth_token", serde_json::json!("500000")), None, "not a number");
    assert_eq!(read("claude", "oauth_token", serde_json::json!(-500_000)), None, "not a count");
    assert_eq!(read("claude", "oauth_token", serde_json::json!(500_000.5)), None, "not a whole count");
    assert_eq!(read("claude", "oauth_token", serde_json::Value::Null), None);
    assert_eq!(read("codex", "env", serde_json::json!(500_000)), None, "not a claude account");
}

/// The window is a setting, not a credential: a CLI's complaint that
/// quotes it keeps it, while the token beside it is still taken out.
#[tokio::test]
async fn a_window_is_not_taken_out_of_a_complaint_as_a_secret() {
    let (_dir, store) = store();
    let account = store
        .create("Work", AccountProvider::Claude, oauth("sk-ant-token-one"))
        .await
        .expect("create");
    let patch = AccountPatch {
        auto_compact_window: Some(Some(500_000)),
        ..Default::default()
    };
    store.update(&account.id, patch).await.expect("update").expect("found");
    let redacted = store.redact_known_secrets("window 500000 for sk-ant-token-one");
    assert!(redacted.contains("window 500000"), "{redacted}");
    assert!(!redacted.contains("sk-ant-token-one"), "{redacted}");
}

/// `AccountKind::Local` enforces uniqueness per provider, supports renaming,
/// rotation toggling, and Claude's `auto_compact_window`, refuses credential
/// patching, and deleting a `Local` account never touches host CLI directories
/// (`~/.claude`, `~/.codex`, `~/.gemini`).
#[tokio::test]
async fn local_accounts_enforce_uniqueness_support_edits_and_never_touch_host_dirs_on_delete() {
    let (dir, store) = store();
    let claude_creds = dir.path().join(".claude/.credentials.json");
    let codex_auth = dir.path().join(".codex/auth.json");
    let agy_token = dir.path().join(".gemini/antigravity-cli/antigravity-oauth-token");
    for (path, bytes) in [
        (&claude_creds, b"claude-host-secret".as_slice()),
        (&codex_auth, b"codex-host-secret".as_slice()),
        (&agy_token, b"agy-host-secret".as_slice()),
    ] {
        std::fs::create_dir_all(path.parent().expect("parent")).expect("mkdir");
        std::fs::write(path, bytes).expect("write host file");
    }

    let claude_local = store
        .create("Local Claude", AccountProvider::Claude, Credential::Local)
        .await
        .expect("create claude local");
    let codex_local = store
        .create("Local Codex", AccountProvider::Codex, Credential::Local)
        .await
        .expect("create codex local");
    let agy_local = store
        .create("Local AGY", AccountProvider::Agy, Credential::Local)
        .await
        .expect("create agy local");

    assert_eq!(claude_local.kind, AccountKind::Local);
    assert!(claude_local.rotation, "Claude Local joins auto-rotation by default");
    assert!(claude_local.usage_enabled, "Claude Local enables probing by default");
    assert!(!codex_local.rotation, "Codex Local does not join rotation");
    assert!(agy_local.rotation, "AGY Local joins auto-rotation by default");

    // Duplicate Local for the same provider is rejected with Duplicate.
    for (provider, expected_label) in [
        (AccountProvider::Claude, "Local Claude"),
        (AccountProvider::Codex, "Local Codex"),
        (AccountProvider::Agy, "Local AGY"),
    ] {
        let dup = store.create("Second", provider, Credential::Local).await;
        assert!(
            matches!(dup, Err(AccountError::Duplicate { ref existing_label, .. }) if existing_label == expected_label),
            "{provider:?}: {dup:?}"
        );
    }

    // Rename, toggle rotation, and set auto_compact_window (Claude only) succeed.
    let patched = store
        .update(
            &claude_local.id,
            AccountPatch {
                label: Some("Mac Studio".into()),
                rotation: Some(false),
                auto_compact_window: Some(Some(450_000)),
                ..Default::default()
            },
        )
        .await
        .expect("patch claude local")
        .expect("found");
    assert_eq!(patched.label, "Mac Studio");
    assert!(!patched.rotation);
    assert_eq!(patched.auto_compact_window.0, Some(450_000));

    // Patching credentials on a Local account is refused.
    assert!(matches!(
        store
            .update(
                &claude_local.id,
                AccountPatch {
                    credential: Some(oauth("sk-ant-forbidden")),
                    ..Default::default()
                },
            )
            .await,
        Err(AccountError::Invalid(_))
    ));

    // Deleting every Local account removes DB rows and Droppen-owned account
    // dirs, while leaving host `~/.claude`, `~/.codex`, `~/.gemini` untouched.
    for id in [&claude_local.id, &codex_local.id, &agy_local.id] {
        assert!(store.delete(id).await.expect("delete local"));
    }
    assert!(store.list().await.is_empty());
    assert_eq!(std::fs::read(&claude_creds).expect("claude host intact"), b"claude-host-secret");
    assert_eq!(std::fs::read(&codex_auth).expect("codex host intact"), b"codex-host-secret");
    assert_eq!(std::fs::read(&agy_token).expect("agy host intact"), b"agy-host-secret");
}

/// A fresh host with zero accounts and zero positive evidence never creates
/// ghost `Local` rows during migration.
#[tokio::test]
async fn migration_creates_zero_ghost_rows_on_empty_host() {
    let (_dir, store) = store();
    assert!(
        store.list().await.is_empty(),
        "empty home with no credentials/sessions/defaults must produce zero ghost rows"
    );
}

/// Flattening migration creates `Local` rows only for providers with positive
/// evidence, copies Claude's legacy reading into `<data>/accounts/<id>/usage.json`,
/// and never creates a `usage.json` file for Codex.
#[tokio::test]
async fn migration_creates_local_only_with_positive_evidence_and_never_writes_codex_usage() {
    let dir = tempfile::tempdir().expect("tempdir");
    let paths = Arc::new(Paths::new(dir.path().to_path_buf()));

    // Positive evidence for Claude (.credentials.json + valid local-usage.json)
    // and Codex (.codex/auth.json); NO evidence for AGY.
    std::fs::create_dir_all(paths.claude_root(droppen_instance::paths::ClaudeRoot::Local)).expect("claude dir");
    std::fs::write(
        paths.claude_root(droppen_instance::paths::ClaudeRoot::Local).join(".credentials.json"),
        r#"{"claudeAiOauth":{"subscriptionType":"max"}}"#,
    )
    .expect("claude creds");
    std::fs::create_dir_all(paths.data_dir()).expect("data dir");
    std::fs::write(
        paths.data_dir().join("local-usage.json"),
        r#"{"windows":[{"label":"5h","windowMinutes":300,"usedPercent":15.0,"remainingPercent":85.0,"resetsAt":null,"observedAtMs":1700000000000,"source":"probe"}]}"#,
    )
    .expect("legacy local-usage.json");
    std::fs::create_dir_all(dir.path().join(".codex")).expect("codex dir");
    std::fs::write(dir.path().join(".codex/auth.json"), r#"{"tokens":{}}"#).expect("codex auth");

    let store = AccountsStore::new(paths.clone(), Logins::stand_ins());
    let listed = store.list().await;
    let providers: Vec<AccountProvider> = listed.iter().map(|a| a.provider).collect();
    assert_eq!(listed.len(), 2, "only Claude and Codex have positive evidence: {listed:?}");
    assert!(providers.contains(&AccountProvider::Claude));
    assert!(providers.contains(&AccountProvider::Codex));
    assert!(!providers.contains(&AccountProvider::Agy), "no ghost AGY row");

    let claude_local = listed.iter().find(|a| a.provider == AccountProvider::Claude).expect("claude local");
    let codex_local = listed.iter().find(|a| a.provider == AccountProvider::Codex).expect("codex local");
    assert!(
        paths.data_dir().join("accounts").join(&claude_local.id).join("usage.json").is_file(),
        "Claude legacy local-usage.json must be copied to the migrated account"
    );
    assert!(
        !paths.data_dir().join("accounts").join(&codex_local.id).join("usage.json").exists(),
        "Codex Local MUST NEVER receive a usage.json file"
    );
}

/// Legacy `kv == "local"` defaults rewrite to the migrated `Local` UUID with
/// `rotation = false`. When default is unset and the local login carries an
/// unhealed `NotLoggedIn` verdict while another pool account is usable,
/// migration does not pin `Local` as default, and `pool_of` / `start_for`
/// mark `Local` unavailable and skip it even when `Local` precedes other
/// pool accounts in listing order.
#[tokio::test]
async fn migration_preserves_explicit_local_default_and_avoids_not_logged_in_default() {
    struct PerLoginReads(Arc<dyn crate::login::Login>);
    impl crate::login::Login for PerLoginReads {
        fn spawn_env(&self, kind: AccountKind, secret: &str, env: &[droppen_base::env_block::EnvVar]) -> Result<AccountLaunch, AccountError> {
            self.0.spawn_env(kind, secret, env)
        }
        fn verify<'a>(
            &'a self,
            paths: &'a Paths,
            launch: &'a AccountLaunch,
            secrets: &'a [&'a str],
        ) -> futures_util::future::BoxFuture<'a, crate::verify::Verdict> {
            self.0.verify(paths, launch, secrets)
        }
        fn rotates(&self) -> bool {
            true
        }
        fn reads_per_login(&self) -> bool {
            true
        }
    }
    let logins_per_login = || {
        let base = Logins::stand_ins();
        Logins {
            claude: Arc::new(PerLoginReads(base.claude)),
            codex: base.codex,
            agy: base.agy,
        }
    };

    // Case A: explicit legacy `"local"` default -> Local UUID default, rotation = false.
    {
        let dir = tempfile::tempdir().expect("tempdir");
        let paths = Arc::new(Paths::new(dir.path().to_path_buf()));
        let cfg = droppen_instance::db::at(paths.config_db());
        cfg.write(|conn| {
            conn.execute(
                "INSERT INTO kv (scope, key, value) VALUES (?1, ?2, ?3)",
                (super::persistence::SETTINGS_SCOPE, AccountProvider::Claude.default_key(), "local"),
            )?;
            Ok(())
        })
        .expect("seed legacy local default");

        let store = AccountsStore::new(paths.clone(), Logins::stand_ins());
        let local = store
            .list()
            .await
            .into_iter()
            .find(|a| a.provider == AccountProvider::Claude && a.kind == AccountKind::Local)
            .expect("migrated claude local");
        assert!(!local.rotation, "explicit local default disables rotation on migration");
        assert_eq!(
            store.default_account_id(AccountProvider::Claude).await.as_deref(),
            Some(local.id.as_str()),
            "legacy 'local' default rewrites to the new UUID"
        );
    }

    // Case B: unset default + NotLoggedIn local + healthy pool account -> do NOT set Local as default,
    // and verify `pool_of` marks an unhealed NotLoggedIn Local unavailable even when Local comes first.
    {
        let dir = tempfile::tempdir().expect("tempdir");
        let paths = Arc::new(Paths::new(dir.path().to_path_buf()));
        let cfg = droppen_instance::db::at(paths.config_db());
        let pool_id = "11111111-2222-4333-8444-555555555555";
        let payload = serde_json::json!({
            "id": pool_id,
            "label": "Healthy",
            "kind": "oauth_token",
            "provider": "claude",
            "secret": "sk-ant-healthy",
            "secretSha256": "abc",
            "usageEnabled": false,
            "rotation": true,
            "createdAt": "2026-01-01T00:00:00.000Z",
            "updatedAt": "2026-01-01T00:00:00.000Z",
        });
        cfg.write(|conn| {
            conn.execute("INSERT INTO accounts (id, payload) VALUES (?1, ?2)", (pool_id, payload.to_string()))?;
            Ok(())
        })
        .expect("seed healthy account");
        std::fs::create_dir_all(paths.claude_root(droppen_instance::paths::ClaudeRoot::Local)).expect("claude dir");
        std::fs::write(
            paths.claude_root(droppen_instance::paths::ClaudeRoot::Local).join(".credentials.json"),
            r#"{"claudeAiOauth":{}}"#,
        )
        .expect("creds");
        std::fs::create_dir_all(paths.data_dir()).expect("data dir");
        std::fs::write(
            paths.data_dir().join("local-usage.json"),
            r#"{"windows":[],"probeError":"not_logged_in","probeErrorAtMs":1700000000000}"#,
        )
        .expect("not logged in reading");

        let logins = logins_per_login();
        let store = AccountsStore::new(paths.clone(), logins.clone());
        assert_eq!(
            store.default_account_id(AccountProvider::Claude).await,
            None,
            "must not pin a NotLoggedIn local account as default when a healthy pool account exists"
        );
        let quota = crate::quota::QuotaCache::new(paths.clone(), logins);
        let pool = crate::rotation::pool_of(&store, &quota, AccountProvider::Claude).await;
        let local_entry = pool.iter().find(|a| a.kind == AccountKind::Local).expect("local in pool");
        assert!(local_entry.unavailable, "pool_of must mark unhealed NotLoggedIn Local unavailable");
        let start = crate::rotation::start_for(&store, &quota, AccountProvider::Claude, None).await;
        assert_eq!(
            start.account_id.0.as_deref(),
            Some(pool_id),
            "auto-rotation skips unhealed NotLoggedIn Local and picks the healthy pool account: {start:?}"
        );
    }

    // Case C: Local created FIRST (index 0 in listing order), ahead of Healthy,
    // with an unhealed NotLoggedIn reading -> `pool_of` marks Local unavailable
    // and `start_for` skips index 0 to pick Healthy.
    {
        let dir = tempfile::tempdir().expect("tempdir");
        let paths = Arc::new(Paths::new(dir.path().to_path_buf()));
        let logins = logins_per_login();
        let store = AccountsStore::new(paths.clone(), logins.clone());
        let local = store
            .create("Local Claude", AccountProvider::Claude, Credential::Local)
            .await
            .expect("local first");
        let healthy = store
            .create("Healthy", AccountProvider::Claude, oauth("sk-ant-healthy-2"))
            .await
            .expect("healthy second");
        let local_usage = paths.data_dir().join("accounts").join(&local.id).join("usage.json");
        std::fs::create_dir_all(local_usage.parent().expect("parent")).expect("mkdir");
        std::fs::write(
            &local_usage,
            r#"{"windows":[],"probeError":"not_logged_in","probeErrorAtMs":1700000000000}"#,
        )
        .expect("seed not_logged_in");

        let quota = crate::quota::QuotaCache::new(paths.clone(), logins);
        let pool = crate::rotation::pool_of(&store, &quota, AccountProvider::Claude).await;
        assert_eq!(pool[0].id, local.id, "Local must precede Healthy in pool order");
        assert!(pool[0].unavailable, "Local with unhealed NotLoggedIn must be unavailable");
        assert!(!pool[1].unavailable, "Healthy must remain available");
        let start = crate::rotation::start_for(&store, &quota, AccountProvider::Claude, None).await;
        assert_eq!(
            start.account_id.0.as_deref(),
            Some(healthy.id.as_str()),
            "start_for must skip unavailable Local at index 0 and pick Healthy: {start:?}"
        );
    }
}

/// Cross-DB split migration: Instance A migrates machine-wide `config_db` and
/// its own `instance_db` rests, and sibling Instance B booting later still
/// migrates its own `instance_db` `local:*` rests to the same UUID.
#[tokio::test]
async fn migration_splits_config_and_instance_dbs_across_sibling_instances() {
    let dir = tempfile::tempdir().expect("tempdir");
    let paths_a = Arc::new(Paths::for_instance(dir.path().to_path_buf(), "alpha"));
    let paths_b = Arc::new(Paths::for_instance(dir.path().to_path_buf(), "beta"));

    std::fs::create_dir_all(paths_a.claude_root(droppen_instance::paths::ClaudeRoot::Local)).expect("claude dir");
    std::fs::write(
        paths_a.claude_root(droppen_instance::paths::ClaudeRoot::Local).join(".credentials.json"),
        r#"{"claudeAiOauth":{"subscriptionType":"pro"}}"#,
    )
    .expect("creds");

    for paths in [&paths_a, &paths_b] {
        let db = droppen_instance::db::at(paths.instance_db());
        db.write(|conn| {
            conn.execute(
                "INSERT INTO account_rest (account_id, scope, class, until_ms, reason, session_id, source, observed_ms)
                 VALUES (?1, 'all', 'session', 9999999999999, '5h limit', NULL, 'claude:result', 1700000000000)",
                [crate::rest::LOCAL_CLAUDE],
            )?;
            Ok(())
        })
        .expect("seed legacy local:claude rest");
    }

    let store_a = AccountsStore::new(paths_a.clone(), Logins::stand_ins());
    let local_id = store_a.local_account_id(AccountProvider::Claude).expect("alpha created claude local");
    assert!(
        store_a.limit_log().rest_until(&local_id, "all", 1700000000001).is_some(),
        "alpha migrated its own local:claude rest to the new UUID"
    );
    assert!(
        store_a.limit_log().rest_until(crate::rest::LOCAL_CLAUDE, "all", 1700000000001).is_none(),
        "alpha removed legacy local:claude sentinel row"
    );

    // Sibling instance beta boots AFTER config_db already has `local-flattened-v1`.
    let store_b = AccountsStore::new(paths_b.clone(), Logins::stand_ins());
    assert_eq!(
        store_b.local_account_id(AccountProvider::Claude).as_deref(),
        Some(local_id.as_str()),
        "beta shares the exact same machine-level Local UUID"
    );
    assert!(
        store_b.limit_log().rest_until(&local_id, "all", 1700000000001).is_some(),
        "beta still migrated its own instance_db local:claude rest to that UUID"
    );
    assert!(
        store_b.limit_log().rest_until(crate::rest::LOCAL_CLAUDE, "all", 1700000000001).is_none(),
        "beta removed legacy local:claude sentinel row"
    );
}
