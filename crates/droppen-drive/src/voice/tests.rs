use super::*;

/// An obviously fake key.
const KEY: &str = "sk-test-voice-facade-aaaaaaaa";

#[test]
fn the_stored_keys_are_read_when_the_providers_are_made() {
    let dir = tempfile::tempdir().expect("tempdir");
    let paths = Paths::for_instance(dir.path().to_path_buf(), "unittest");
    let patch: VoiceProviderUpdate = serde_json::from_value(serde_json::json!({ "kind": "openai", "apiKey": KEY })).expect("patch");
    VoiceProviderStore::of(&paths).save("openai", &patch, SaveMode::Create).expect("save");

    // Before anything asks for them: a first read that fails at redaction
    // time still has these to take out.
    let providers = VoiceProviders::new(Arc::new(paths));
    let cached = providers.last_known_secrets.lock().expect("lock").clone();
    assert_eq!(cached, [KEY]);
    assert_eq!(providers.secrets(), [KEY]);
}
