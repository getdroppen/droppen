use super::*;

/// An obviously fake key, and a second one to replace it with.
const KEY: &str = "sk-test-voice-key-aaaaaaaaaaaa";
const KEY_2: &str = "sk-test-voice-key-bbbbbbbbbbbb";

fn store() -> (tempfile::TempDir, Paths, VoiceProviderStore) {
    let dir = tempfile::tempdir().expect("tempdir");
    let paths = Paths::for_instance(dir.path().to_path_buf(), "unittest");
    let store = VoiceProviderStore::of(&paths);
    (dir, paths, store)
}

fn update(json: serde_json::Value) -> VoiceProviderUpdate {
    serde_json::from_value(json).expect("a valid update")
}

/// Add the provider `id` with the patch `json`.
fn create(store: &VoiceProviderStore, id: &str, json: serde_json::Value) -> Result<Saved, VoiceStoreError> {
    store.save(id, &update(json), SaveMode::Create)
}

/// Change the provider `id` with the patch `json`.
fn change(store: &VoiceProviderStore, id: &str, json: serde_json::Value) -> Result<Saved, VoiceStoreError> {
    store.save(id, &update(json), SaveMode::Update)
}

/// The refusal behind a failed save.
fn refusal(result: Result<Saved, VoiceStoreError>) -> Refusal {
    match result {
        Err(VoiceStoreError::Invalid(refusal)) => refusal,
        other => panic!("expected a refusal, got {other:?}"),
    }
}

fn stored_key(store: &VoiceProviderStore, id: &str) -> String {
    let providers = store.list().expect("list");
    providers
        .list
        .into_iter()
        .find(|p| p.id == id)
        .expect("the provider")
        .api_key
        .expose()
        .to_string()
}

#[test]
fn the_client_view_says_has_key_and_never_the_key() {
    let (_dir, _paths, store) = store();
    let saved = create(&store, "openai", serde_json::json!({ "kind": "openai", "apiKey": KEY })).expect("save");
    assert!(saved.created);
    let info = saved.provider.info();
    assert!(info.has_key);
    let encoded = serde_json::to_string(&info).expect("encode");
    assert!(!encoded.contains(KEY), "{encoded}");
    assert!(!encoded.contains("apiKey"), "{encoded}");

    let list = serde_json::to_string(&store.list().expect("list").info()).expect("encode");
    assert!(!list.contains(KEY), "{list}");
    assert!(list.contains(r#""hasKey":true"#), "{list}");

    // Nor do the debug and display forms, which is what a log line or a
    // panic would show: the key is an `ApiKey`, whatever holds it.
    assert!(!format!("{saved:?}").contains(KEY));
    assert!(format!("{:?}", saved.provider.api_key).contains("[redacted]"));
    assert_eq!(saved.provider.api_key.to_string(), "[redacted]");
    let patch = update(serde_json::json!({ "apiKey": KEY }));
    assert!(!format!("{patch:?}").contains(KEY));
    assert_eq!(format!("{:?}", ApiKey::default()), "ApiKey(none)");
}

#[test]
fn a_new_provider_takes_its_kinds_defaults() {
    let (_dir, _paths, store) = store();
    for (id, kind, model, label, base) in [
        ("openai", "openai", "gpt-transcribe", "OpenAI", "https://api.openai.com/v1"),
        (
            "gemini",
            "gemini",
            "gemini-transcribe-1",
            "Gemini",
            "https://generativelanguage.googleapis.com/v1beta",
        ),
        ("fish", "fish", "transcribe-2-pro", "Fish Audio", "https://api.fish.audio"),
    ] {
        let saved = create(&store, id, serde_json::json!({ "kind": kind })).expect("save").provider;
        assert_eq!(
            (saved.base_url.as_str(), saved.model.as_str(), saved.label.as_str()),
            (base, model, label)
        );
        assert!(!saved.api_key.is_set());
        assert_eq!(saved.language, None, "detect the language unless told");
        assert!(!saved.info().has_key);
    }

    let refused = store.save("nokind", &VoiceProviderUpdate::default(), SaveMode::Create);
    assert_eq!(refusal(refused), Refusal::KindRequired);
}

#[test]
fn adding_never_overwrites_and_changing_never_adds() {
    let (_dir, _paths, store) = store();
    create(&store, "openai", serde_json::json!({ "kind": "openai", "apiKey": KEY })).expect("add");

    // A second device adding "openai" from a stale list is told, and the
    // first one's key and settings stay.
    let again = create(&store, "openai", serde_json::json!({ "kind": "gemini", "apiKey": KEY_2 }));
    assert!(matches!(again, Err(VoiceStoreError::Exists)), "{again:?}");
    let kept = store.list().expect("list");
    assert_eq!(kept.list.len(), 1);
    assert_eq!(kept.list[0].kind, VoiceProviderKind::Openai);
    assert_eq!(stored_key(&store, "openai"), KEY);

    // Changing one that is gone does not bring it back.
    let gone = change(&store, "ghost", serde_json::json!({ "kind": "openai", "label": "Back" }));
    assert!(matches!(gone, Err(VoiceStoreError::NotFound)), "{gone:?}");
    assert_eq!(store.list().expect("list").list.len(), 1);
}

#[test]
fn an_absent_key_keeps_the_stored_one_and_a_given_key_replaces_it() {
    let (_dir, _paths, store) = store();
    create(
        &store,
        "router",
        serde_json::json!({
            "kind": "openai",
            "label": "OpenRouter",
            "baseUrl": "https://openrouter.ai/api/v1/",
            "model": "openai/gpt-transcribe",
            "apiKey": KEY,
        }),
    )
    .expect("create");
    assert_eq!(stored_key(&store, "router"), KEY);

    // Absent: kept, whatever else changes.
    let saved = change(
        &store,
        "router",
        serde_json::json!({ "label": "Router", "model": "openai/whisper-1", "language": "zh" }),
    )
    .expect("edit without a key");
    assert!(!saved.created);
    let saved = saved.provider;
    assert_eq!((saved.label.as_str(), saved.model.as_str()), ("Router", "openai/whisper-1"));
    assert_eq!(saved.language.as_deref(), Some("zh"));
    assert_eq!(saved.base_url, "https://openrouter.ai/api/v1", "the trailing slash goes");
    assert_eq!(stored_key(&store, "router"), KEY);

    // Given: replaced, trimmed.
    change(&store, "router", serde_json::json!({ "apiKey": format!("  {KEY_2}\n") })).expect("replace the key");
    assert_eq!(stored_key(&store, "router"), KEY_2);

    // Empty: cleared.
    let saved = change(&store, "router", serde_json::json!({ "apiKey": "" })).expect("clear");
    assert!(!saved.provider.info().has_key);
    assert_eq!(stored_key(&store, "router"), "");

    // Null: refused at the door rather than read as either.
    let null = serde_json::from_value::<VoiceProviderUpdate>(serde_json::json!({ "apiKey": null }));
    assert!(null.is_err(), "null must not mean keep or clear");

    // `""` for the language goes back to detecting it.
    let saved = change(&store, "router", serde_json::json!({ "language": "" })).expect("auto");
    assert_eq!(saved.provider.language, None);
}

#[test]
fn a_stored_key_is_not_carried_to_another_api_or_address() {
    let (_dir, _paths, store) = store();
    create(&store, "main", serde_json::json!({ "kind": "openai", "apiKey": KEY })).expect("create");

    for patch in [
        serde_json::json!({ "baseUrl": "https://stt.example.com/v1" }),
        serde_json::json!({ "kind": "fish" }),
    ] {
        let refused = change(&store, "main", patch.clone());
        assert_eq!(refusal(refused), Refusal::KeyRequired, "{patch}");
    }
    assert!(Refusal::KeyRequired.to_string().contains("API key again"));
    let saved = store.list().expect("list");
    assert_eq!(saved.list[0].base_url, "https://api.openai.com/v1", "a refused patch changes nothing");

    // With the key, the move goes through; a kind change starts from the
    // new kind's own address and model.
    let saved = change(&store, "main", serde_json::json!({ "kind": "fish", "apiKey": KEY_2 }))
        .expect("move with a key")
        .provider;
    assert_eq!(saved.base_url, "https://api.fish.audio");
    assert_eq!(saved.model, "transcribe-2-pro");
    assert_eq!(saved.api_key.expose(), KEY_2);

    // A provider with no key moves freely.
    create(&store, "bare", serde_json::json!({ "kind": "openai" })).expect("create bare");
    change(&store, "bare", serde_json::json!({ "baseUrl": "https://stt.example.com/v1" })).expect("no key to protect");
    // The same address, spelled differently, is not a move.
    for same in ["https://api.fish.audio/", "HTTPS://API.FISH.AUDIO", "https://api.fish.audio:443"] {
        change(&store, "main", serde_json::json!({ "baseUrl": same })).expect(same);
    }
}

#[test]
fn a_base_url_is_stored_as_the_request_will_read_it() {
    let (_dir, _paths, store) = store();
    for (sent, stored) in [
        ("HTTPS://STT.EXAMPLE.COM/v1", "https://stt.example.com/v1"),
        ("https://stt.example.com:443/v1/", "https://stt.example.com/v1"),
        ("https://@stt.example.com/v1", "https://stt.example.com/v1"),
        // A backslash ends the host for an https URL: the host is the one before it.
        ("https://evil.example\\@stt.example.com/v1", "https://evil.example/@stt.example.com/v1"),
    ] {
        let saved = create(&store, "custom", serde_json::json!({ "kind": "openai", "baseUrl": sent }))
            .expect(sent)
            .provider;
        assert_eq!(saved.base_url, stored, "{sent}");
        assert_eq!(saved.info().base_url, stored, "{sent}");
        store.remove("custom").expect("remove");
    }
}

#[test]
fn a_custom_base_url_must_be_public_https_and_is_never_quoted() {
    let (_dir, _paths, store) = store();
    let accepted = create(
        &store,
        "custom",
        serde_json::json!({
            "kind": "openai",
            "baseUrl": "https://stt.example.com/openai/v1",
            "apiKey": KEY,
        }),
    )
    .expect("a public https address");
    assert_eq!(accepted.provider.base_url, "https://stt.example.com/openai/v1");

    for (refused, why) in [
        ("http://stt.example.com/v1", Refusal::BaseUrlNotPublic),
        ("https://127.0.0.1/v1", Refusal::BaseUrlNotPublic),
        ("https://localhost:8443/v1", Refusal::BaseUrlNotPublic),
        ("https://[::1]/v1", Refusal::BaseUrlNotPublic),
        ("https://10.0.0.5/v1", Refusal::BaseUrlNotPublic),
        ("https://192.168.1.20/v1", Refusal::BaseUrlNotPublic),
        ("https://169.254.169.254/latest", Refusal::BaseUrlNotPublic),
        ("https://whisper.local/v1", Refusal::BaseUrlNotPublic),
        ("https://whisper.internal/v1", Refusal::BaseUrlNotPublic),
        ("ftp://stt.example.com/v1", Refusal::BaseUrlNotPublic),
        ("https://user:secret-in-url@stt.example.com/v1", Refusal::BaseUrlCredentials),
        ("https://stt.example.com/v1?key=secret-in-query", Refusal::BaseUrlQuery),
        ("https://stt.example.com/v1#frag", Refusal::BaseUrlQuery),
        ("not a url", Refusal::BaseUrl),
        ("", Refusal::BaseUrl),
    ] {
        let error = create(
            &store,
            "custom-2",
            serde_json::json!({ "kind": "openai", "baseUrl": refused, "apiKey": KEY }),
        )
        .expect_err(refused);
        let message = error.to_string();
        assert!(matches!(error, VoiceStoreError::Invalid(r) if r == why), "{refused}: {error:?}");
        assert!(!message.contains(KEY), "{refused}: {message}");
        assert!(!message.contains("secret-in"), "{refused}: {message}");
        if !refused.is_empty() {
            assert!(!message.contains(refused), "{refused}: {message}");
        }
    }
    assert_eq!(store.list().expect("list").list.len(), 1, "nothing refused was saved");
}

#[test]
fn a_model_name_is_safe_in_a_request_path_or_header() {
    let (_dir, _paths, store) = store();
    for model in ["gpt-transcribe", "openai/whisper-1", "models/gemini-transcribe-1", "whisper_large:v3.1"] {
        let saved = create(&store, "m", serde_json::json!({ "kind": "openai", "model": model })).expect(model);
        assert_eq!(saved.provider.model, model);
        store.remove("m").expect("remove");
    }
    let long = "m".repeat(MAX_MODEL + 1);
    for model in [
        "",
        "two words",
        "x/../../files?alt=media#",
        "a/../b",
        "./a",
        "a//b",
        "/leading",
        "trailing/",
        "模型",
        "a%2F..",
        long.as_str(),
    ] {
        let refused = create(&store, "m", serde_json::json!({ "kind": "openai", "model": model }));
        assert_eq!(refusal(refused), Refusal::Model, "{model:?}");
    }
}

#[test]
fn invalid_fields_are_refused_without_quoting_the_key() {
    let (_dir, _paths, store) = store();
    let spaced = format!("{KEY} {KEY_2}");
    let long = "k".repeat(MAX_API_KEY + 1);
    for key in [spaced.as_str(), long.as_str(), "sk-test-\u{7f}-ctrl", "sk-test-ключ"] {
        let error = create(&store, "bad", serde_json::json!({ "kind": "openai", "apiKey": key })).expect_err("a key that is not one word");
        assert!(matches!(error, VoiceStoreError::Invalid(Refusal::ApiKey)), "{error:?}");
        assert!(!error.to_string().contains(KEY), "{error}");
        assert!(!error.to_string().contains(key), "{error}");
    }
    for (patch, why) in [
        (
            serde_json::json!({ "kind": "openai", "label": "x".repeat(MAX_LABEL + 1) }),
            Refusal::Label,
        ),
        (serde_json::json!({ "kind": "openai", "label": "line\nbreak" }), Refusal::Label),
        (serde_json::json!({ "kind": "openai", "language": "chinese please" }), Refusal::Language),
        (serde_json::json!({ "kind": "openai", "language": "z" }), Refusal::Language),
        (serde_json::json!({ "kind": "openai", "language": "zh-" }), Refusal::Language),
    ] {
        assert_eq!(refusal(create(&store, "bad", patch.clone())), why, "{patch}");
    }
    for id in ["", "Upper", "-dash", "has space", &"a".repeat(MAX_PROVIDER_ID + 1)] {
        assert_eq!(
            refusal(create(&store, id, serde_json::json!({ "kind": "openai" }))),
            Refusal::Id,
            "{id:?}"
        );
    }
    for tag in ["zh", "en-US", "zh-Hant-TW", "yue"] {
        let saved = create(&store, "lang", serde_json::json!({ "kind": "gemini", "language": tag })).expect(tag);
        assert_eq!(saved.provider.language.as_deref(), Some(tag));
        store.remove("lang").expect("remove");
    }
}

#[test]
fn every_refusal_has_its_own_voice_code() {
    let all = [
        Refusal::Id,
        Refusal::KindRequired,
        Refusal::Label,
        Refusal::BaseUrl,
        Refusal::BaseUrlCredentials,
        Refusal::BaseUrlQuery,
        Refusal::BaseUrlNotPublic,
        Refusal::ApiKey,
        Refusal::Model,
        Refusal::Language,
        Refusal::KeyRequired,
        Refusal::TooMany,
    ];
    let codes: std::collections::BTreeSet<&str> = all.iter().map(|refusal| refusal.code()).collect();
    assert_eq!(codes.len(), all.len(), "one code each");
    assert!(codes.iter().all(|code| code.starts_with("voice_")), "{codes:?}");
}

#[test]
fn the_first_provider_is_the_default_and_a_removed_default_passes_to_the_oldest() {
    let (_dir, _paths, store) = store();
    assert_eq!(store.list().expect("list"), Providers::default());

    create(&store, "first", serde_json::json!({ "kind": "openai" })).expect("first");
    std::thread::sleep(std::time::Duration::from_millis(5));
    create(&store, "second", serde_json::json!({ "kind": "gemini" })).expect("second");
    std::thread::sleep(std::time::Duration::from_millis(5));
    create(&store, "a-third", serde_json::json!({ "kind": "fish" })).expect("third");

    let providers = store.list().expect("list");
    let ids: Vec<&str> = providers.list.iter().map(|p| p.id.as_str()).collect();
    assert_eq!(ids, ["first", "second", "a-third"], "oldest first, not by id");
    assert_eq!(
        providers.default.as_deref(),
        Some("first"),
        "only the first one added becomes the default"
    );

    store.set_default("a-third").expect("set default");
    assert_eq!(store.list().expect("list").default.as_deref(), Some("a-third"));
    assert!(matches!(store.set_default("ghost"), Err(VoiceStoreError::NotFound)));
    assert!(matches!(store.set_default("Not A Slug"), Err(VoiceStoreError::NotFound)));
    assert_eq!(
        store.list().expect("list").default.as_deref(),
        Some("a-third"),
        "a refused default changes nothing"
    );

    let removed = store.remove("a-third").expect("remove the default");
    assert_eq!(removed.map(|p| p.kind), Some(VoiceProviderKind::Fish), "what was removed comes back");
    assert_eq!(
        store.list().expect("list").default.as_deref(),
        Some("first"),
        "the oldest left takes over"
    );
    store.remove("second").expect("remove another");
    assert_eq!(store.list().expect("list").default.as_deref(), Some("first"));
    assert!(matches!(store.remove("second"), Err(VoiceStoreError::NotFound)));
    store.remove("first").expect("remove the last");
    assert_eq!(store.list().expect("list"), Providers::default());

    // A new first provider becomes the default again.
    create(&store, "again", serde_json::json!({ "kind": "openai" })).expect("again");
    assert_eq!(store.list().expect("list").default.as_deref(), Some("again"));
}

#[test]
fn at_most_max_providers_can_be_added() {
    let (_dir, _paths, store) = store();
    for n in 0..MAX_PROVIDERS {
        create(&store, &format!("p{n}"), serde_json::json!({ "kind": "openai" })).expect("under the cap");
    }
    let refused = create(&store, "one-more", serde_json::json!({ "kind": "openai" }));
    assert_eq!(refusal(refused), Refusal::TooMany);
    change(&store, "p0", serde_json::json!({ "label": "edit" })).expect("an edit is not an addition");
}

#[test]
fn keys_feed_redaction_even_from_a_row_this_binary_cannot_parse() {
    let (_dir, paths, store) = store();
    create(&store, "openai", serde_json::json!({ "kind": "openai", "apiKey": KEY })).expect("save");
    create(&store, "bare", serde_json::json!({ "kind": "gemini" })).expect("save");
    // A row a newer release wrote, with a kind this one has never heard of.
    let db = droppen_instance::db::at(paths.instance_db());
    db.put_voice_provider_row(
        "future",
        &format!(r#"{{"kind":"azure","apiKey":"{KEY_2}","baseUrl":"https://x"}}"#),
        false,
    )
    .expect("a future row");

    let mut secrets = store.try_all_secrets().expect("secrets");
    secrets.sort();
    assert_eq!(secrets, [KEY, KEY_2], "both keys, and no empty one");

    // The future row is skipped by the list and refused rather than overwritten.
    assert!(store.list().expect("list").list.iter().all(|p| p.id != "future"));
    let refused = change(&store, "future", serde_json::json!({ "label": "mine now" }));
    assert!(matches!(refused, Err(VoiceStoreError::Unreadable)), "{refused:?}");
    // It can still be removed, and says nothing of what it held.
    assert_eq!(store.remove("future").expect("remove"), None);
}

#[test]
fn the_database_that_holds_the_keys_is_0600() {
    let (_dir, paths, store) = store();
    create(&store, "openai", serde_json::json!({ "kind": "openai", "apiKey": KEY })).expect("save");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let db = paths.instance_db();
        for suffix in ["", "-wal", "-shm"] {
            let file = PathBuf::from(format!("{}{suffix}", db.display()));
            if file.exists() {
                let mode = std::fs::metadata(&file).expect("stat").permissions().mode() & 0o777;
                assert_eq!(mode, 0o600, "{}", file.display());
            }
        }
    }
    #[cfg(not(unix))]
    let _ = paths;
}
