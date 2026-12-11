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

fn stored_key(store: &VoiceProviderStore, id: &str) -> String {
    let (providers, _) = store.list().expect("list");
    providers.into_iter().find(|p| p.id == id).expect("the provider").api_key
}

#[test]
fn the_client_view_says_has_key_and_never_the_key() {
    let (_dir, _paths, store) = store();
    let (saved, created) = store
        .upsert("openai", &update(serde_json::json!({ "kind": "openai", "apiKey": KEY })))
        .expect("save");
    assert!(created);
    let info = saved.info();
    assert!(info.has_key);
    let encoded = serde_json::to_string(&info).expect("encode");
    assert!(!encoded.contains(KEY), "{encoded}");
    assert!(!encoded.contains("apiKey"), "{encoded}");

    let list = serde_json::to_string(&store.list_info().expect("list")).expect("encode");
    assert!(!list.contains(KEY), "{list}");
    assert!(list.contains(r#""hasKey":true"#), "{list}");

    // Nor do the debug forms, which is what a log line or a panic would show.
    assert!(!format!("{saved:?}").contains(KEY));
    let patch = update(serde_json::json!({ "apiKey": KEY }));
    assert!(!format!("{patch:?}").contains(KEY));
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
        let (saved, _) = store.upsert(id, &update(serde_json::json!({ "kind": kind }))).expect("save");
        assert_eq!(
            (saved.base_url.as_str(), saved.model.as_str(), saved.label.as_str()),
            (base, model, label)
        );
        assert!(saved.api_key.is_empty());
        assert_eq!(saved.language, None, "detect the language unless told");
        assert!(!saved.info().has_key);
    }

    let refused = store.upsert("nokind", &VoiceProviderUpdate::default()).expect_err("kind is required");
    assert!(matches!(refused, VoiceStoreError::Invalid(_)), "{refused:?}");
}

#[test]
fn an_absent_key_keeps_the_stored_one_and_a_given_key_replaces_it() {
    let (_dir, _paths, store) = store();
    store
        .upsert(
            "router",
            &update(serde_json::json!({
                "kind": "openai",
                "label": "OpenRouter",
                "baseUrl": "https://openrouter.ai/api/v1/",
                "model": "openai/gpt-transcribe",
                "apiKey": KEY,
            })),
        )
        .expect("create");
    assert_eq!(stored_key(&store, "router"), KEY);

    // Absent: kept, whatever else changes.
    let (saved, created) = store
        .upsert(
            "router",
            &update(serde_json::json!({ "label": "Router", "model": "openai/whisper-1", "language": "zh" })),
        )
        .expect("edit without a key");
    assert!(!created);
    assert_eq!((saved.label.as_str(), saved.model.as_str()), ("Router", "openai/whisper-1"));
    assert_eq!(saved.language.as_deref(), Some("zh"));
    assert_eq!(saved.base_url, "https://openrouter.ai/api/v1", "the trailing slash goes");
    assert_eq!(stored_key(&store, "router"), KEY);

    // Given: replaced, trimmed.
    store
        .upsert("router", &update(serde_json::json!({ "apiKey": format!("  {KEY_2}\n") })))
        .expect("replace the key");
    assert_eq!(stored_key(&store, "router"), KEY_2);

    // Empty: cleared.
    let (saved, _) = store.upsert("router", &update(serde_json::json!({ "apiKey": "" }))).expect("clear");
    assert!(!saved.info().has_key);
    assert_eq!(stored_key(&store, "router"), "");

    // Null: refused at the door rather than read as either.
    let null = serde_json::from_value::<VoiceProviderUpdate>(serde_json::json!({ "apiKey": null }));
    assert!(null.is_err(), "null must not mean keep or clear");

    // `""` for the language goes back to detecting it.
    let (saved, _) = store.upsert("router", &update(serde_json::json!({ "language": "" }))).expect("auto");
    assert_eq!(saved.language, None);
}

#[test]
fn a_stored_key_is_not_carried_to_another_api_or_address() {
    let (_dir, _paths, store) = store();
    store
        .upsert("main", &update(serde_json::json!({ "kind": "openai", "apiKey": KEY })))
        .expect("create");

    for patch in [
        serde_json::json!({ "baseUrl": "https://stt.example.com/v1" }),
        serde_json::json!({ "kind": "fish" }),
    ] {
        let refused = store
            .upsert("main", &update(patch.clone()))
            .expect_err("the key stays where it was saved for");
        let VoiceStoreError::Invalid(message) = refused else {
            panic!("{refused:?}")
        };
        assert!(message.contains("API key again"), "{message}");
        assert!(!message.contains(KEY), "{message}");
    }
    let (saved, _) = store.list().expect("list");
    assert_eq!(saved[0].base_url, "https://api.openai.com/v1", "a refused patch changes nothing");

    // With the key, the move goes through; a kind change starts from the
    // new kind's own address and model.
    let (saved, _) = store
        .upsert("main", &update(serde_json::json!({ "kind": "fish", "apiKey": KEY_2 })))
        .expect("move with a key");
    assert_eq!(saved.base_url, "https://api.fish.audio");
    assert_eq!(saved.model, "transcribe-2-pro");
    assert_eq!(saved.api_key, KEY_2);

    // A provider with no key moves freely.
    store
        .upsert("bare", &update(serde_json::json!({ "kind": "openai" })))
        .expect("create bare");
    store
        .upsert("bare", &update(serde_json::json!({ "baseUrl": "https://stt.example.com/v1" })))
        .expect("no key to protect");
    // The same address, spelled with a trailing slash, is not a move.
    store
        .upsert("main", &update(serde_json::json!({ "baseUrl": "https://api.fish.audio/" })))
        .expect("the same address");
}

#[test]
fn a_custom_base_url_must_be_public_https_and_is_never_quoted() {
    let (_dir, _paths, store) = store();
    let accepted = store
        .upsert(
            "custom",
            &update(serde_json::json!({
                "kind": "openai",
                "baseUrl": "https://stt.example.com/openai/v1",
                "apiKey": KEY,
            })),
        )
        .expect("a public https address");
    assert_eq!(accepted.0.base_url, "https://stt.example.com/openai/v1");

    for refused in [
        "http://stt.example.com/v1",
        "https://127.0.0.1/v1",
        "https://localhost:8443/v1",
        "https://[::1]/v1",
        "https://10.0.0.5/v1",
        "https://192.168.1.20/v1",
        "https://169.254.169.254/latest",
        "https://whisper.local/v1",
        "https://whisper.internal/v1",
        "https://user:secret-in-url@stt.example.com/v1",
        "https://stt.example.com/v1?key=secret-in-query",
        "https://stt.example.com/v1#frag",
        "ftp://stt.example.com/v1",
        "not a url",
        "",
    ] {
        let error = store
            .upsert(
                "custom-2",
                &update(serde_json::json!({ "kind": "openai", "baseUrl": refused, "apiKey": KEY })),
            )
            .expect_err(refused);
        let VoiceStoreError::Invalid(message) = error else {
            panic!("{refused}: {error:?}")
        };
        assert!(!message.contains(KEY), "{refused}: {message}");
        assert!(!message.contains("secret-in"), "{refused}: {message}");
        if !refused.is_empty() {
            assert!(!message.contains(refused), "{refused}: {message}");
        }
    }
    let (providers, _) = store.list().expect("list");
    assert_eq!(providers.len(), 1, "nothing refused was saved");
}

#[test]
fn invalid_fields_are_refused_without_quoting_the_key() {
    let (_dir, _paths, store) = store();
    let spaced = format!("{KEY} {KEY_2}");
    let long = "k".repeat(MAX_API_KEY + 1);
    for key in [spaced.as_str(), long.as_str(), "sk-test-\u{7f}-ctrl", "sk-test-ключ"] {
        let error = store
            .upsert("bad", &update(serde_json::json!({ "kind": "openai", "apiKey": key })))
            .expect_err("a key that is not one word");
        assert!(!error.to_string().contains(KEY), "{error}");
        assert!(!error.to_string().contains(key), "{error}");
    }
    for patch in [
        serde_json::json!({ "kind": "openai", "model": "" }),
        serde_json::json!({ "kind": "openai", "model": "two words" }),
        serde_json::json!({ "kind": "openai", "label": "x".repeat(MAX_LABEL + 1) }),
        serde_json::json!({ "kind": "openai", "label": "line\nbreak" }),
        serde_json::json!({ "kind": "openai", "language": "chinese please" }),
        serde_json::json!({ "kind": "openai", "language": "z" }),
        serde_json::json!({ "kind": "openai", "language": "zh-" }),
    ] {
        assert!(
            matches!(store.upsert("bad", &update(patch.clone())), Err(VoiceStoreError::Invalid(_))),
            "{patch}"
        );
    }
    for id in ["", "Upper", "-dash", "has space", &"a".repeat(MAX_PROVIDER_ID + 1)] {
        assert!(
            matches!(
                store.upsert(id, &update(serde_json::json!({ "kind": "openai" }))),
                Err(VoiceStoreError::Invalid(_))
            ),
            "{id:?}"
        );
    }
    for tag in ["zh", "en-US", "zh-Hant-TW", "yue"] {
        let (saved, _) = store
            .upsert("lang", &update(serde_json::json!({ "kind": "gemini", "language": tag })))
            .expect(tag);
        assert_eq!(saved.language.as_deref(), Some(tag));
    }
}

#[test]
fn the_first_provider_is_the_default_and_a_removed_default_passes_to_the_oldest() {
    let (_dir, _paths, store) = store();
    assert_eq!(store.list().expect("list"), (Vec::new(), None));

    store.upsert("first", &update(serde_json::json!({ "kind": "openai" }))).expect("first");
    std::thread::sleep(std::time::Duration::from_millis(5));
    store.upsert("second", &update(serde_json::json!({ "kind": "gemini" }))).expect("second");
    std::thread::sleep(std::time::Duration::from_millis(5));
    store.upsert("a-third", &update(serde_json::json!({ "kind": "fish" }))).expect("third");

    let (providers, default) = store.list().expect("list");
    let ids: Vec<&str> = providers.iter().map(|p| p.id.as_str()).collect();
    assert_eq!(ids, ["first", "second", "a-third"], "oldest first, not by id");
    assert_eq!(default.as_deref(), Some("first"), "only the first one added becomes the default");

    store.set_default("a-third").expect("set default");
    assert_eq!(store.list().expect("list").1.as_deref(), Some("a-third"));
    assert_eq!(store.set_default("ghost"), Err(VoiceStoreError::NotFound));
    assert_eq!(store.set_default("Not A Slug"), Err(VoiceStoreError::NotFound));
    assert_eq!(
        store.list().expect("list").1.as_deref(),
        Some("a-third"),
        "a refused default changes nothing"
    );

    store.remove("a-third").expect("remove the default");
    assert_eq!(store.list().expect("list").1.as_deref(), Some("first"), "the oldest left takes over");
    store.remove("second").expect("remove another");
    assert_eq!(store.list().expect("list").1.as_deref(), Some("first"));
    assert_eq!(store.remove("second"), Err(VoiceStoreError::NotFound));
    store.remove("first").expect("remove the last");
    assert_eq!(store.list().expect("list"), (Vec::new(), None));

    // A new first provider becomes the default again.
    store.upsert("again", &update(serde_json::json!({ "kind": "openai" }))).expect("again");
    assert_eq!(store.list().expect("list").1.as_deref(), Some("again"));
}

#[test]
fn at_most_max_providers_can_be_added() {
    let (_dir, _paths, store) = store();
    for n in 0..MAX_PROVIDERS {
        store
            .upsert(&format!("p{n}"), &update(serde_json::json!({ "kind": "openai" })))
            .expect("under the cap");
    }
    let refused = store.upsert("one-more", &update(serde_json::json!({ "kind": "openai" })));
    assert!(matches!(refused, Err(VoiceStoreError::Invalid(_))), "{refused:?}");
    store
        .upsert("p0", &update(serde_json::json!({ "label": "edit" })))
        .expect("an edit is not an addition");
}

#[test]
fn keys_feed_redaction_even_from_a_row_this_binary_cannot_parse() {
    let (_dir, paths, store) = store();
    store
        .upsert("openai", &update(serde_json::json!({ "kind": "openai", "apiKey": KEY })))
        .expect("save");
    store.upsert("bare", &update(serde_json::json!({ "kind": "gemini" }))).expect("save");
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
    let (providers, _) = store.list().expect("list");
    assert!(providers.iter().all(|p| p.id != "future"));
    let refused = store.upsert("future", &update(serde_json::json!({ "label": "mine now" })));
    assert!(matches!(refused, Err(VoiceStoreError::Conflict(_))), "{refused:?}");

    // The service caches what it read.
    let voice = super::super::VoiceProviders::new(std::sync::Arc::new(paths.clone()));
    let mut refreshed = voice.refresh_secrets();
    refreshed.sort();
    assert_eq!(refreshed, [KEY, KEY_2]);
}

#[test]
fn the_database_that_holds_the_keys_is_0600() {
    let (_dir, paths, store) = store();
    store
        .upsert("openai", &update(serde_json::json!({ "kind": "openai", "apiKey": KEY })))
        .expect("save");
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
