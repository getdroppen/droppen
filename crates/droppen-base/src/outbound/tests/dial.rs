//! Where a request is dialled: a fake-ip proxy's answer is dialled for the
//! hosts named and no other, while it still passes before sending; and an
//! endpoint with a proxy's name, which is not checked where it is dialled,
//! is not sent to at all.

use super::*;

/// What the client's own resolver, where it dials, makes of `name`.
async fn dialled(resolver: &PublicResolver, name: &str) -> Result<Vec<SocketAddr>, Box<dyn Error + Send + Sync>> {
    let name: reqwest::dns::Name = name.parse().expect("a name");
    Ok(reqwest::dns::Resolve::resolve(resolver, name).await?.collect())
}

#[tokio::test]
async fn a_fake_ip_answer_is_dialled_only_for_the_hosts_named() {
    let resolver = answering(&["198.18.0.7", "198.19.1.2"], false, &[]);
    let fake: Vec<IpAddr> = addrs(&["198.18.0.7", "198.19.1.2"]).iter().map(SocketAddr::ip).collect();
    for host in ["api.openai.com", "API.OpenAI.com."] {
        let dialled: Vec<IpAddr> = dialled(&resolver, host).await.expect(host).iter().map(SocketAddr::ip).collect();
        assert_eq!(dialled, fake, "{host}");
    }
    for custom in ["voice.example.com", "openai.com", "api.openai.com.example.com"] {
        let refused = dialled(&resolver, custom).await.expect_err(custom);
        let refused = refused.downcast_ref::<AddressRefused>().expect("an address refused");
        assert!(refused.fake_ip(), "{custom}: {refused}");
    }
    // Before sending, any name that looks public passes, and none inside.
    assert!(vet("voice.example.com", addrs(&["198.18.0.7"]), false, FakeIp::PublicNames).is_ok());
    assert!(vet("voice.local", addrs(&["198.18.0.7"]), false, FakeIp::PublicNames).is_err());
}

/// A custom name whose answer is a fake-ip proxy's, sent directly: refused
/// by the resolver where it is dialled, before any connection is made.
#[tokio::test]
async fn a_custom_name_behind_a_fake_ip_answer_is_not_dialled() {
    let client = direct(&["198.18.0.7"], false, &[]);
    let error = client
        .send(client.http().get("http://voice.example.com:9/v1/audio/transcriptions"))
        .await
        .expect_err("refused");
    let EndpointError::Http(error) = error else {
        panic!("passes before sending, refused where it is dialled: {error:?}");
    };
    let refused = refused_address(&error).expect("an address refused");
    assert!(refused.fake_ip() && refused.name == "voice.example.com", "{refused}");
}

/// Through a proxy, the proxy dials: a custom name whose answer here is a
/// fake-ip proxy's is handed to it as before.
#[tokio::test]
async fn through_a_proxy_a_custom_name_behind_a_fake_ip_answer_goes_as_before() {
    let (proxy, hits) = stub(OK);
    let proxy = format!("http://127.0.0.1:{proxy}");
    let client =
        endpoint_client_for_tests(Duration::from_secs(5), false, vec!["198.18.0.7".parse().expect("ip")], Some(&proxy), &[]).expect("client");
    let response = client
        .send(client.http().get("http://voice.example.com/v1/audio/transcriptions"))
        .await
        .expect("handed to the proxy");
    assert_eq!(response.status(), 200);
    assert_eq!(hits.load(Ordering::SeqCst), 1);
}

/// A proxy's name resolves as it is where it is dialled. An endpoint with
/// that name, reached directly, would ride that exemption once its answer
/// changed after the check here (public, then loopback): it is not sent to.
#[tokio::test]
async fn an_endpoint_with_a_proxys_name_is_not_sent_to() {
    let (port, hits) = stub(OK);
    let resolver = answering_in_turn(&[&["93.184.216.34"], &["127.0.0.1"]], false, &["proxy.example"]);
    let client = client_with(resolver, Duration::from_secs(5), "test", Route::Direct).expect("client");
    let refused = client
        .send(client.http().get(format!("http://proxy.example:{port}/v1/audio/transcriptions")))
        .await
        .expect_err("refused");
    assert!(
        matches!(&refused, EndpointError::ProxyName(name) if name == "proxy.example"),
        "{refused:?}"
    );
    assert_eq!(hits.load(Ordering::SeqCst), 0, "no connection");
}

#[test]
fn a_host_is_compared_with_a_proxys_in_one_form() {
    assert_eq!(host_key("Proxy.Example."), "proxy.example");
    assert_eq!(host_key("[::FFFF:10.0.0.1]"), "10.0.0.1");
    assert_eq!(host_key("[2001:DB8::1]"), "2001:db8::1");
    assert_eq!(proxy_host("http://[::ffff:127.0.0.1]:7890").as_deref(), Some("127.0.0.1"));
    assert_eq!(proxy_host("PROXY.example.:3128").as_deref(), Some("proxy.example"));
}

/// A proxy's host however the endpoint spells it (a trailing dot and
/// capitals, another port, the same address in another form) is not sent
/// to; an address is compared before it is checked as it is.
#[tokio::test]
async fn an_endpoint_at_a_proxys_host_however_spelled_is_not_sent_to() {
    let (port, hits) = stub(OK);
    let resolver = answering_in_turn(&[&["93.184.216.34"], &["127.0.0.1"]], false, &["proxy.example"]);
    let client = client_with(resolver, Duration::from_secs(5), "test", Route::Direct).expect("client");
    let refused = client
        .send(client.http().get(format!("http://Proxy.Example.:{port}/v1")))
        .await
        .expect_err("refused");
    assert!(matches!(&refused, EndpointError::ProxyName(_)), "{refused:?}");

    let client = direct(&[], true, &["127.0.0.1"]);
    for url in [format!("http://127.0.0.1:{port}/v1"), format!("http://[::ffff:127.0.0.1]:{port}/v1")] {
        let refused = client.send(client.http().get(&url)).await.expect_err("refused");
        assert!(matches!(&refused, EndpointError::ProxyName(_)), "{url}: {refused:?}");
    }
    assert_eq!(hits.load(Ordering::SeqCst), 0, "no connection");
}
