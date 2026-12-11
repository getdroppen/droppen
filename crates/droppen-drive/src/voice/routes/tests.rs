use super::*;
use droppen_http::bridge::PluginCaller;
use droppen_http::identity::AuthIdentity;
use gotcha::axum::http::{Request, StatusCode};

/// An obviously fake key, shaped like no pattern the redaction knows, so
/// only the exact-value layer can take it out.
const KEY: &str = "fake-voice-route-key-aaaaaaaa";

/// A caller as the extractor reads it off a request with `headers` and `identity`.
async fn caller(identity: Option<&str>, bearer: Option<&str>, plugin: bool) -> VoiceCaller {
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
    let Ok(caller) = VoiceCaller::from_request_parts(&mut parts, &()).await;
    caller
}

fn state(dir: &std::path::Path) -> VoiceState {
    let (_paths, drive) = crate::fake::drive(dir);
    VoiceState { drive }
}

fn body(json: serde_json::Value) -> ApiJson<VoiceProviderUpdate> {
    ApiJson(serde_json::from_value(json).expect("a valid update"))
}

fn refused_with_403(result: Result<impl std::fmt::Debug, ApiError>, what: &str) {
    let error = result.expect_err(what);
    assert_eq!(error.status(), StatusCode::FORBIDDEN, "{what}: {:?}", error.body());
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
        let caller = || VoiceCaller(caller.0.clone());
        refused_with_403(list_voice_providers(State(state.clone()), caller()).await, what);
        refused_with_403(
            put_voice_provider(
                State(state.clone()),
                caller(),
                ApiPath("openai".into()),
                body(serde_json::json!({ "kind": "openai", "apiKey": KEY })),
            )
            .await,
            what,
        );
        refused_with_403(
            delete_voice_provider(State(state.clone()), caller(), ApiPath("openai".into())).await,
            what,
        );
        refused_with_403(
            set_voice_default(State(state.clone()), caller(), ApiJson(VoiceDefault { id: "openai".into() })).await,
            what,
        );
    }
    let (providers, _) = state.drive.voice.store().list().expect("list");
    assert!(providers.is_empty(), "nothing refused was written");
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

    // A refusal that had the key in its request does not have it in its body.
    for patch in [
        serde_json::json!({ "baseUrl": "https://127.0.0.1/v1", "apiKey": KEY }),
        serde_json::json!({ "baseUrl": "https://stt.example.com/v1" }),
        serde_json::json!({ "apiKey": format!("{KEY} trailing words") }),
    ] {
        let error = put_voice_provider(State(state.clone()), primary().await, ApiPath("openai".into()), body(patch.clone()))
            .await
            .expect_err("refused");
        assert_eq!(error.status(), StatusCode::BAD_REQUEST, "{patch}");
        assert!(!error.body().to_string().contains(KEY), "{patch}: {}", error.body());
    }

    let Json(list) = set_voice_default(State(state.clone()), primary().await, ApiJson(VoiceDefault { id: "fish".into() }))
        .await
        .expect("set default");
    assert_eq!(list.default_id.0.as_deref(), Some("fish"));
    let missing = set_voice_default(State(state.clone()), primary().await, ApiJson(VoiceDefault { id: "ghost".into() }))
        .await
        .expect_err("no such provider");
    assert_eq!(missing.status(), StatusCode::NOT_FOUND);

    // The key is redacted wherever the server redacts stored credentials.
    let redacted = state.drive.injections.host.redact(&format!("upstream said: invalid key {KEY}"));
    assert_eq!(redacted, "upstream said: invalid key [redacted]");

    delete_voice_provider(State(state.clone()), primary().await, ApiPath("fish".into()))
        .await
        .expect("delete");
    let missing = delete_voice_provider(State(state.clone()), primary().await, ApiPath("fish".into()))
        .await
        .expect_err("gone");
    assert_eq!(missing.status(), StatusCode::NOT_FOUND);
    let Json(list) = list_voice_providers(State(state.clone()), primary().await).await.expect("list");
    assert_eq!(list.default_id.0.as_deref(), Some("openai"), "the one left is the default");

    // Once deleted, the key is no longer among the secrets.
    delete_voice_provider(State(state.clone()), primary().await, ApiPath("openai".into()))
        .await
        .expect("delete the last");
    assert!(state.drive.voice.refresh_secrets().is_empty());
}
