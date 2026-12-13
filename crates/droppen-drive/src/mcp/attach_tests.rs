//! Unit tests for extra MCP lease rehydration across Droppen restarts.

use std::sync::Arc;
use std::time::Duration;

use droppen_instance::instance::InstanceDirs;
use droppen_instance::paths::Paths;
use droppen_sessions::Source;

use super::attach::rehydrate_lease;
use super::lease::{is_live, RENEWAL_GRACE};
use super::token::{mint_token_with_secret, mint_token_with_secret_at, verify_token_with_secret, TokenScope, DEFAULT_TOKEN_TTL};
use super::McpServers;

#[tokio::test]
async fn rehydrate_lease_restores_valid_claude_and_codex_leases_and_rejects_mismatched_or_revoked() {
    let dir = tempfile::tempdir().expect("tempdir");
    let paths = Arc::new(Paths::for_instance(dir.path().to_path_buf(), "default"));
    let instance = InstanceDirs::new(&paths.data_dir(), "default").expect("instance");
    let secret = droppen_notify::notify::store::secret(&paths).await.expect("secret");

    let mint = |source: Source, session_id: &str, agent_id: &str, server_id: &str, nonce: &str| {
        let scope = TokenScope {
            source,
            session_id,
            agent_id,
            server_id,
            generation: "gen-1",
            nonce,
        };
        mint_token_with_secret(&secret, instance.name(), scope).expect("mint")
    };

    let claude_tok = mint(Source::Claude, "sess-claude", "claude", "example-a", "nonce-c");
    let codex_tok = mint(Source::Codex, "sess-codex", "codex", "example-b", "nonce-x");
    let claude_caller = verify_token_with_secret(&secret, instance.name(), &claude_tok).expect("verify claude");
    let codex_caller = verify_token_with_secret(&secret, instance.name(), &codex_tok).expect("verify codex");

    // Before restart rehydration, neither nonce is live in memory.
    assert!(!is_live(&paths, &claude_caller));
    assert!(!is_live(&paths, &codex_caller));

    // Wrong session, wrong source, wrong agent, or bogus signature must be rejected.
    assert!(rehydrate_lease(
        &paths,
        &instance,
        Source::Claude,
        "other-sess",
        "claude",
        std::slice::from_ref(&claude_tok)
    )
    .is_none());
    assert!(rehydrate_lease(
        &paths,
        &instance,
        Source::Codex,
        "sess-claude",
        "claude",
        std::slice::from_ref(&claude_tok)
    )
    .is_none());
    assert!(rehydrate_lease(
        &paths,
        &instance,
        Source::Claude,
        "sess-claude",
        "codex",
        std::slice::from_ref(&claude_tok)
    )
    .is_none());
    assert!(rehydrate_lease(&paths, &instance, Source::Claude, "sess-claude", "claude", &["rhm1.forged".into()]).is_none());

    // Valid tokens rehydrate live leases; dropping revokes them again.
    let claude_lease = rehydrate_lease(
        &paths,
        &instance,
        Source::Claude,
        "sess-claude",
        "claude",
        std::slice::from_ref(&claude_tok),
    )
    .expect("rehydrate claude");
    let codex_lease =
        rehydrate_lease(&paths, &instance, Source::Codex, "sess-codex", "codex", std::slice::from_ref(&codex_tok)).expect("rehydrate codex");
    assert!(is_live(&paths, &claude_caller));
    assert!(is_live(&paths, &codex_caller));
    assert!(!claude_lease.expired());
    assert!(!codex_lease.expired());

    drop(claude_lease);
    assert!(!is_live(&paths, &claude_caller), "dropping rehydrated lease revokes it");
    assert!(is_live(&paths, &codex_caller), "sibling lease stays live");
    drop(codex_lease);
    assert!(!is_live(&paths, &codex_caller));

    // A revoked session's token must NOT rehydrate after restart.
    McpServers::new(paths.clone()).revoke_session(Source::Claude, "sess-claude");
    assert!(
        rehydrate_lease(&paths, &instance, Source::Claude, "sess-claude", "claude", &[claude_tok]).is_none(),
        "revoked session must refuse rehydration"
    );

    // A token past its 24h TTL but within RENEWAL_GRACE still rehydrates (for renewal),
    // while one past TTL + RENEWAL_GRACE is refused.
    let now = u64::try_from(droppen_base::time::now_ms()).expect("now");
    let ttl_ms = u64::try_from(DEFAULT_TOKEN_TTL.as_millis()).expect("ttl");
    let grace_ms = u64::try_from(RENEWAL_GRACE.as_millis()).expect("grace");
    let within_grace = mint_token_with_secret_at(
        &secret,
        instance.name(),
        TokenScope {
            source: Source::Codex,
            session_id: "sess-grace",
            agent_id: "codex",
            server_id: "example-a",
            generation: "gen-1",
            nonce: "nonce-grace",
        },
        now.saturating_sub(ttl_ms + 60_000),
        DEFAULT_TOKEN_TTL,
    )
    .expect("mint grace");
    let grace_lease =
        rehydrate_lease(&paths, &instance, Source::Codex, "sess-grace", "codex", &[within_grace]).expect("within renewal grace rehydrates");
    assert!(!grace_lease.expired());
    drop(grace_lease);

    let past_grace = mint_token_with_secret_at(
        &secret,
        instance.name(),
        TokenScope {
            source: Source::Codex,
            session_id: "sess-old",
            agent_id: "codex",
            server_id: "example-a",
            generation: "gen-1",
            nonce: "nonce-old",
        },
        now.saturating_sub(ttl_ms + grace_ms + u64::try_from(Duration::from_secs(60).as_millis()).unwrap()),
        DEFAULT_TOKEN_TTL,
    )
    .expect("mint old");
    assert!(
        rehydrate_lease(&paths, &instance, Source::Codex, "sess-old", "codex", &[past_grace]).is_none(),
        "token past TTL + RENEWAL_GRACE must not rehydrate"
    );
}

#[test]
fn legacy_custom_acp_agent_shadows_native_explicit_mcp_filter_until_removed() {
    use super::attach::attaches_for_source_with_shadow;
    use super::store::{McpServerStore, McpServerUpdate, McpTransport};

    let dir = tempfile::tempdir().expect("tempdir");
    let paths = Paths::for_instance(dir.path().to_path_buf(), "default");
    let store = McpServerStore::of(&paths);

    let (scoped, _) = store
        .upsert(
            "scoped-claude",
            &McpServerUpdate {
                transport: Some(McpTransport::Http).into(),
                url: Some("https://mcp.example.com/scoped".into()).into(),
                enabled: Some(true).into(),
                agents: Some(vec!["claude".into()]).into(),
                ..Default::default()
            },
        )
        .expect("scoped server");
    let (global, _) = store
        .upsert(
            "all-agents",
            &McpServerUpdate {
                transport: Some(McpTransport::Http).into(),
                url: Some("https://mcp.example.com/all".into()).into(),
                enabled: Some(true).into(),
                agents: Some(vec![]).into(),
                ..Default::default()
            },
        )
        .expect("global server");

    // While a legacy custom ACP agent named `"claude"` exists, native sessions
    // are shadowed (`shadowed = true`) while the custom ACP agent is not (`shadowed = false`).
    assert!(attaches_for_source_with_shadow(&scoped, "claude", false));
    assert!(!attaches_for_source_with_shadow(&scoped, "claude", true));
    // Empty `agents: []` still attaches even when shadowed.
    assert!(attaches_for_source_with_shadow(&global, "claude", false));
    assert!(attaches_for_source_with_shadow(&global, "claude", true));
}
