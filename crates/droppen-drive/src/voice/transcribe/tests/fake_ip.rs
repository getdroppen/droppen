//! A proxy in fake-ip (TUN) mode answers every name with an address in
//! `198.18.0.0/15`. Dialled directly, that answer is taken only for the
//! providers' own hosts: a custom address behind it is refused, with words
//! that say why. Through a proxy, which dials for itself, nothing changes.
//! And a provider at a proxy's own name is not sent to.

use super::*;

const FAKE: IpAddr = IpAddr::V4(Ipv4Addr::new(198, 18, 0, 7));

/// Refused by the resolver where it is dialled, before any connection is
/// made, and told apart from an address inside the network.
#[tokio::test]
async fn a_custom_address_behind_a_fake_ip_answer_is_refused_directly() {
    let (_dir, providers) = providers_on(
        &[("custom", row("openai", "https://voice.example.com/v1", KEY))],
        resolving(&[FAKE], false, None),
    );
    let refused = providers.transcribe(None, voice_wav(300)).await.expect_err("refused");
    assert!(matches!(refused, TranscribeError::FakeIp), "{refused:?}");
    let words = refused.to_string();
    assert!(words.contains("fake") && words.contains("HTTPS_PROXY"), "{words}");
}

/// The hosts a fake-ip answer is dialled for are the four providers' own,
/// however a stored address spells them (the resolver's rule itself is
/// pinned in `droppen-base`, without dialling anything).
#[test]
fn the_providers_own_hosts_are_the_ones_a_fake_ip_answer_is_dialled_for() {
    for base in [
        "https://API.OpenAI.com./v1",
        "https://openrouter.ai/api/v1",
        "https://generativelanguage.googleapis.com/v1beta",
        "https://api.fish.audio",
    ] {
        let host = host_of(base).expect("host");
        assert!(PROVIDER_HOSTS.contains(&host.as_str()), "{base}");
    }
}

/// Through a proxy, the proxy dials: a custom address behind a fake-ip
/// answer is handed to it as before.
#[tokio::test]
async fn through_a_proxy_a_custom_address_behind_a_fake_ip_answer_goes_as_before() {
    let proxy = Stub::answering(200, r#"{"text":"through the proxy"}"#, &[]).await;
    let client = resolving(&[FAKE], false, Some(&proxy.base("")));
    let sent = provider(VoiceProviderKind::Openai, "http://voice.example.com/v1", "m-1", None, KEY);
    assert_eq!(run_on(&client, &sent, voice_wav(300)).await, Ok("through the proxy".to_string()));
    assert_eq!(proxy.only().path, "http://voice.example.com/v1/audio/transcriptions");
}

/// A provider whose host is the proxy's own name is not sent to, even where
/// its answer, loopback, would pass for a stub.
#[tokio::test]
async fn a_provider_at_a_proxys_name_is_not_sent_to() {
    let proxy = Stub::answering(200, r#"{"text":"through the proxy"}"#, &[]).await;
    let target = Stub::answering(200, r#"{"text":"reached"}"#, &[]).await;
    let client = resolving(&[LOOPBACK], true, Some(&format!("http://proxy.example.com:{}", proxy.port)));
    let sent = provider(
        VoiceProviderKind::Openai,
        &format!("http://proxy.example.com:{}/v1", target.port),
        "m-1",
        None,
        KEY,
    );
    assert_eq!(run_on(&client, &sent, voice_wav(300)).await, Err(Failure::AddressRefused));
    assert!(proxy.taken().is_empty() && target.taken().is_empty(), "nothing was sent");
}

/// The clients voice input builds, the production one and the one for
/// stubs, dial a fake-ip answer for the four providers' own hosts and no
/// other: read off each client's own rule, nothing dialled.
#[test]
fn the_clients_voice_input_builds_take_the_providers_own_hosts() {
    let dir = tempfile::tempdir().expect("tempdir");
    let providers = VoiceProviders::new(Arc::new(Paths::for_instance(dir.path().to_path_buf(), "unittest")));
    providers.allow_local_stubs();
    let built = [
        providers.client.as_ref().expect("the production client"),
        providers.local_stubs.get().expect("the stubs' client"),
    ];
    for client in built {
        for host in PROVIDER_HOSTS {
            assert!(client.dials_fake_ip_for(host), "{host}");
        }
        assert!(!client.dials_fake_ip_for("voice.example.com"));
    }
}
