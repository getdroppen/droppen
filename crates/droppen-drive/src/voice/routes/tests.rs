use super::*;
use droppen_http::bridge::PluginCaller;
use droppen_http::identity::AuthIdentity;
use gotcha::axum::extract::FromRequestParts;
use gotcha::axum::http::Request;

/// An obviously fake key, shaped like no pattern the redaction knows, so
/// only the exact-value layer can take it out.
const KEY: &str = "fake-voice-route-key-aaaaaaaa";
/// A second one, for a device that adds a provider of its own.
const OTHER_KEY: &str = "fake-voice-route-key-bbbbbbbb";

/// A caller as the extractor reads it off a request with `headers` and `identity`.
async fn caller(identity: Option<&str>, bearer: Option<&str>, plugin: bool) -> PrimaryCaller {
    let mut request = Request::builder().uri("/api/voice/providers");
    if let Some(token) = bearer {
        request = request.header("authorization", format!("Bearer {token}"));
    }
    let (mut parts, ()) = request.body(()).expect("request").into_parts();
    if let Some(username) = identity {
        parts.extensions.insert(AuthIdentity {
            username: username.into(),
            token_sha256: None,
        });
    }
    if plugin {
        parts.extensions.insert(PluginCaller("tasks".into()));
    }
    let Ok(caller) = PrimaryCaller::from_request_parts(&mut parts, &()).await;
    caller
}

fn state(dir: &std::path::Path) -> VoiceState {
    let (_paths, drive) = crate::fake::drive(dir);
    VoiceState { drive }
}

fn body(json: serde_json::Value) -> ApiJson<VoiceProviderUpdate> {
    ApiJson(serde_json::from_value(json).expect("a valid update"))
}

/// `?create=true`.
fn adding() -> ApiQuery<VoiceSaveQuery> {
    ApiQuery(VoiceSaveQuery { create: Some(true) })
}

/// No query: a change.
fn changing() -> ApiQuery<VoiceSaveQuery> {
    ApiQuery(VoiceSaveQuery::default())
}

fn refused_with_403(result: Result<impl std::fmt::Debug, ApiError>, what: &str) {
    let error = result.expect_err(what);
    assert_eq!(error.status(), StatusCode::FORBIDDEN, "{what}: {:?}", error.body());
}

/// The status and code of a refusal.
fn refused(error: &ApiError) -> (StatusCode, &str) {
    (error.status(), error.body()["error"].as_str().unwrap_or_default())
}

/// Every route refuses a session or agent token, a plugin frame,
/// `cloud:agent-sync`, and (with sign-in on) nobody, before it reads or
/// writes anything.
#[tokio::test]
async fn every_route_needs_a_primary_credential() {
    let dir = tempfile::tempdir().expect("tempdir");
    let state = state(dir.path());
    let refused = [
        ("scoped bearer", caller(Some("ada"), Some("rha1.example"), false).await),
        ("plugin frame", caller(Some("cloud:d-1"), None, true).await),
        ("agent sync", caller(Some("cloud:agent-sync"), None, false).await),
        ("nobody", caller(None, None, false).await),
    ];
    for (what, caller) in &refused {
        refused_with_403(list_voice_providers(State(state.clone()), caller.clone()).await, what);
        refused_with_403(
            put_voice_provider(
                State(state.clone()),
                caller.clone(),
                ApiPath("openai".into()),
                adding(),
                body(serde_json::json!({ "kind": "openai", "apiKey": KEY })),
            )
            .await,
            what,
        );
        refused_with_403(
            delete_voice_provider(State(state.clone()), caller.clone(), ApiPath("openai".into())).await,
            what,
        );
        refused_with_403(
            set_voice_default(State(state.clone()), caller.clone(), ApiJson(VoiceDefault { id: "openai".into() })).await,
            what,
        );
    }
    assert!(
        state.drive.voice.store().list().expect("list").list.is_empty(),
        "nothing refused was written"
    );
    let audit = droppen_instance::db::at(state.drive.paths.instance_db()).list_agent_audit(None, 100);
    assert!(audit.iter().all(|row| !row.action.starts_with("voice_")), "nothing refused was audited");
}

/// The routes end to end for the primary user and a device on the cloud
/// bridge: the key is stored, never returned, and never in a refusal.
#[tokio::test]
async fn the_primary_user_manages_providers_and_never_sees_a_key() {
    let dir = tempfile::tempdir().expect("tempdir");
    let state = state(dir.path());
    let primary = || async { caller(Some("ada"), None, false).await };

    let Json(saved) = put_voice_provider(
        State(state.clone()),
        primary().await,
        ApiPath("openai".into()),
        adding(),
        body(serde_json::json!({ "kind": "openai", "apiKey": KEY })),
    )
    .await
    .expect("save");
    assert!(saved.has_key);
    assert!(!serde_json::to_string(&saved).expect("encode").contains(KEY));

    // Listed oldest first, to the millisecond.
    tokio::time::sleep(std::time::Duration::from_millis(5)).await;
    let Json(_) = put_voice_provider(
        State(state.clone()),
        primary().await,
        ApiPath("fish".into()),
        adding(),
        body(serde_json::json!({ "kind": "fish" })),
    )
    .await
    .expect("save a second");

    // A phone on the cloud bridge reads the list (a `Use` route there).
    let Json(list) = list_voice_providers(State(state.clone()), caller(Some("cloud:d-1"), None, false).await)
        .await
        .expect("list");
    let encoded = serde_json::to_string(&list).expect("encode");
    assert!(!encoded.contains(KEY), "{encoded}");
    assert_eq!(list.default_id.0.as_deref(), Some("openai"));
    assert_eq!(
        list.providers.iter().map(|p| (p.id.as_str(), p.has_key)).collect::<Vec<_>>(),
        [("openai", true), ("fish", false)]
    );

    // A refusal that had the key in its request does not have it in its
    // body, and says what is wrong as a code.
    for (patch, code) in [
        (
            serde_json::json!({ "baseUrl": "https://127.0.0.1/v1", "apiKey": KEY }),
            "voice_base_url_not_public",
        ),
        (serde_json::json!({ "baseUrl": "https://stt.example.com/v1" }), "voice_key_required"),
        (serde_json::json!({ "apiKey": format!("{KEY} trailing words") }), "voice_invalid_api_key"),
        (serde_json::json!({ "model": "x/../../files?alt=media#" }), "voice_invalid_model"),
    ] {
        let error = put_voice_provider(
            State(state.clone()),
            primary().await,
            ApiPath("openai".into()),
            changing(),
            body(patch.clone()),
        )
        .await
        .expect_err("refused");
        assert_eq!(refused(&error), (StatusCode::BAD_REQUEST, code), "{patch}");
        assert!(
            error.body()["hint"].as_str().is_some_and(|hint| !hint.is_empty()),
            "{patch}: {}",
            error.body()
        );
        assert!(!error.body().to_string().contains(KEY), "{patch}: {}", error.body());
    }

    // Adding under a taken id, or changing one that is not there, is told.
    let taken = put_voice_provider(
        State(state.clone()),
        primary().await,
        ApiPath("openai".into()),
        adding(),
        body(serde_json::json!({ "kind": "gemini", "apiKey": OTHER_KEY })),
    )
    .await
    .expect_err("taken");
    assert_eq!(refused(&taken), (StatusCode::CONFLICT, "voice_provider_exists"));
    let absent = put_voice_provider(
        State(state.clone()),
        primary().await,
        ApiPath("ghost".into()),
        changing(),
        body(serde_json::json!({ "kind": "openai" })),
    )
    .await
    .expect_err("absent");
    assert_eq!(refused(&absent), (StatusCode::NOT_FOUND, "voice_provider_not_found"));
    assert_eq!(state.drive.voice.store().list().expect("list").list.len(), 2, "neither wrote anything");

    let Json(list) = set_voice_default(State(state.clone()), primary().await, ApiJson(VoiceDefault { id: "fish".into() }))
        .await
        .expect("set default");
    assert_eq!(list.default_id.0.as_deref(), Some("fish"));
    let missing = set_voice_default(State(state.clone()), primary().await, ApiJson(VoiceDefault { id: "ghost".into() }))
        .await
        .expect_err("no such provider");
    assert_eq!(refused(&missing), (StatusCode::NOT_FOUND, "voice_provider_not_found"));

    // The key is redacted wherever the server redacts stored credentials.
    let redacted = state.drive.injections.host.redact(&format!("upstream said: invalid key {KEY}"));
    assert_eq!(redacted, "upstream said: invalid key [redacted]");

    delete_voice_provider(State(state.clone()), primary().await, ApiPath("fish".into()))
        .await
        .expect("delete");
    let missing = delete_voice_provider(State(state.clone()), primary().await, ApiPath("fish".into()))
        .await
        .expect_err("gone");
    assert_eq!(refused(&missing), (StatusCode::NOT_FOUND, "voice_provider_not_found"));
    let Json(list) = list_voice_providers(State(state.clone()), primary().await).await.expect("list");
    assert_eq!(list.default_id.0.as_deref(), Some("openai"), "the one left is the default");

    // Once deleted, the key is no longer among the secrets.
    delete_voice_provider(State(state.clone()), primary().await, ApiPath("openai".into()))
        .await
        .expect("delete the last");
    assert!(state.drive.voice.refresh_secrets().is_empty());
}

/// Every change writes an audit row, as the extra MCP servers' do: who, what,
/// the kind, the address's origin and whether a key is stored. Never the key,
/// and never the address's path.
#[tokio::test]
async fn every_change_is_audited_without_the_key() {
    let dir = tempfile::tempdir().expect("tempdir");
    let state = state(dir.path());
    let primary = || async { caller(Some("ada"), None, false).await };

    put_voice_provider(
        State(state.clone()),
        primary().await,
        ApiPath("custom".into()),
        adding(),
        body(serde_json::json!({ "kind": "openai", "baseUrl": "https://stt.example.com/private-path/v1", "apiKey": KEY })),
    )
    .await
    .expect("add");
    put_voice_provider(
        State(state.clone()),
        primary().await,
        ApiPath("custom".into()),
        changing(),
        body(serde_json::json!({ "model": "whisper-1", "apiKey": KEY })),
    )
    .await
    .expect("change");
    set_voice_default(State(state.clone()), primary().await, ApiJson(VoiceDefault { id: "custom".into() }))
        .await
        .expect("default");
    delete_voice_provider(State(state.clone()), primary().await, ApiPath("custom".into()))
        .await
        .expect("delete");

    let mut rows = droppen_instance::db::at(state.drive.paths.instance_db()).list_agent_audit(Some("voice/custom"), 100);
    rows.sort_by_key(|row| row.id);
    assert_eq!(
        rows.iter().map(|row| row.action.as_str()).collect::<Vec<_>>(),
        [
            "voice_provider_create",
            "voice_provider_update",
            "voice_provider_default",
            "voice_provider_delete"
        ]
    );
    for row in &rows {
        assert_eq!(row.caller_ref, "user:ada");
        assert!(row.summary.contains("openai voice provider custom"), "{}", row.summary);
        assert!(row.summary.contains("origin=https://stt.example.com"), "{}", row.summary);
        assert!(row.summary.contains("has_key=true"), "{}", row.summary);
        let everything = format!("{row:?}");
        assert!(!everything.contains(KEY), "{everything}");
        assert!(!everything.contains("private-path"), "{everything}");
        assert!(!everything.contains("whisper-1"), "{everything}");
    }
}

/// Making a provider the default writes its audit row even when reading the
/// list back afterwards fails: the default has changed by then.
#[tokio::test]
async fn a_new_default_is_audited_when_the_list_cannot_be_read_back() {
    let dir = tempfile::tempdir().expect("tempdir");
    let state = state(dir.path());
    let primary = || async { caller(Some("ada"), None, false).await };
    put_voice_provider(
        State(state.clone()),
        primary().await,
        ApiPath("openai".into()),
        adding(),
        body(serde_json::json!({ "kind": "openai", "apiKey": KEY })),
    )
    .await
    .expect("add");

    // A row whose payload is not UTF-8 text: setting the default (which looks
    // only at its own row) still works, reading every row back does not.
    let db = droppen_instance::db::at(state.drive.paths.instance_db());
    db.read(|conn| conn.execute("INSERT INTO voice_providers (id, payload) VALUES ('garbled', CAST(X'FF' AS TEXT))", []))
        .expect("insert a garbled row");
    assert!(state.drive.voice.store().list().is_err(), "the list cannot be read back");

    let error = set_voice_default(State(state.clone()), primary().await, ApiJson(VoiceDefault { id: "openai".into() }))
        .await
        .expect_err("the read after the change fails");
    assert_eq!(error.status(), StatusCode::INTERNAL_SERVER_ERROR, "{:?}", error.body());
    assert!(!error.body().to_string().contains(KEY), "{}", error.body());

    let rows = db.list_agent_audit(Some("voice/openai"), 100);
    let row = rows
        .iter()
        .find(|row| row.action == "voice_provider_default")
        .expect("the new default is audited");
    assert_eq!(row.caller_ref, "user:ada");
    assert_eq!(row.summary, "voice_provider_default voice provider openai");
    assert!(!format!("{row:?}").contains(KEY));
}

/// Each way a transcription gives no text answers with its status and code:
/// a refusal here with a `hint`, a provider's with its words as `detail`.
#[test]
fn a_transcription_refusal_answers_with_its_status_and_code() {
    use crate::voice::{AudioRefusal, TranscribeCode};
    let cases = [
        (TranscribeError::NoKey, 409, "invalid_key", "hint"),
        (TranscribeError::NoProvider, 409, "voice_no_provider", "hint"),
        (TranscribeError::NotFound, 404, "voice_provider_not_found", "hint"),
        (TranscribeError::NotPublic, 409, "voice_base_url_not_public", "hint"),
        (TranscribeError::Audio(AudioRefusal::TooLong), 413, "too_long", "hint"),
        (TranscribeError::Audio(AudioRefusal::Format), 400, "unsupported_audio", "hint"),
        (
            TranscribeError::Provider {
                code: TranscribeCode::RateLimited,
                detail: "slow down".into(),
            },
            429,
            "rate_limited",
            "detail",
        ),
        (
            TranscribeError::Provider {
                code: TranscribeCode::InvalidKey,
                detail: "bad key".into(),
            },
            502,
            "invalid_key",
            "detail",
        ),
    ];
    for (error, status, code, field) in cases {
        let what = format!("{error:?}");
        let answer = transcribe_error(error);
        assert_eq!(answer.status().as_u16(), status, "{what}");
        assert_eq!(answer.body()["error"], code, "{what}");
        assert!(answer.body()[field].is_string(), "{what}: {}", answer.body());
    }
}
