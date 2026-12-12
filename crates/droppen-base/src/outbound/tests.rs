use std::io::{Read, Write};
use std::sync::atomic::{AtomicUsize, Ordering};

use super::*;

#[test]
fn https_blocks_loopback_private_metadata_and_internal_hosts() {
    assert!(endpoint_is_acceptable("https://api.day.app/AbCd1234", false));
    assert!(endpoint_is_acceptable("https://fcm.googleapis.com/fcm/send/abc", false));
    for blocked in [
        "https://127.0.0.1/hook",
        "https://[::1]/hook",
        "https://[::ffff:127.0.0.1]/hook",
        "https://localhost/hook",
        "https://169.254.169.254/latest/meta-data/",
        "https://[fd00:ec2::254]/latest/meta-data/",
        "https://10.0.0.5/hook",
        "https://172.16.0.1/hook",
        "https://192.168.1.5/hook",
        "https://100.64.0.1/hook",
        "https://0.0.0.0/hook",
        "https://redis/hook",
        "https://service.internal/hook",
        "https://printer.local/hook",
    ] {
        assert!(!endpoint_is_acceptable(blocked, false), "must reject {blocked}");
    }
    assert!(endpoint_is_acceptable("https://127.0.0.1:8443/hook", true));
    assert!(endpoint_is_acceptable("http://127.0.0.1:8443/hook", true));
    assert!(!endpoint_is_acceptable("https://169.254.169.254/latest/meta-data/", true));
}

/// A stub on `127.0.0.1` answering every request with `response`, and how
/// many connections it took.
fn stub(response: &'static str) -> (u16, Arc<AtomicUsize>) {
    let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("bind");
    let port = listener.local_addr().expect("addr").port();
    let hits = Arc::new(AtomicUsize::new(0));
    let counter = hits.clone();
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            let Ok(mut stream) = stream else { break };
            counter.fetch_add(1, Ordering::SeqCst);
            let mut seen = Vec::new();
            let mut buf = [0u8; 4096];
            while !seen.windows(4).any(|w| w == b"\r\n\r\n") {
                match stream.read(&mut buf) {
                    Ok(0) | Err(_) => break,
                    Ok(n) => seen.extend_from_slice(&buf[..n]),
                }
            }
            let _ = stream.write_all(response.as_bytes());
        }
    });
    (port, hits)
}

const OK: &str = "HTTP/1.1 200 OK\r\ncontent-length: 2\r\nconnection: close\r\n\r\nok";

/// The hosts a fake-ip answer is dialled for, in these tests.
const FAKE_IP_HOSTS: &[&str] = &["api.openai.com"];

/// A resolver that answers every name with `answer`.
fn answering(answer: &[&str], allow_loopback: bool, proxies: &[&str]) -> PublicResolver {
    answering_in_turn(&[answer], allow_loopback, proxies)
}

/// A resolver that answers each lookup with the next of `answers`, the
/// last one staying.
fn answering_in_turn(answers: &[&[&str]], allow_loopback: bool, proxies: &[&str]) -> PublicResolver {
    let mut resolver = PublicResolver::new(allow_loopback, proxies.iter().map(|p| p.to_string()).collect(), FAKE_IP_HOSTS);
    let answers = answers.iter().map(|answer| answer.iter().map(|ip| ip.parse().expect("ip")).collect());
    resolver.answers = Some(Arc::new(std::sync::Mutex::new(answers.collect())));
    resolver
}

fn addrs(ips: &[&str]) -> Vec<SocketAddr> {
    ips.iter().map(|ip| SocketAddr::new(ip.parse().expect("ip"), 443)).collect()
}

fn refused_by(result: Result<Vec<SocketAddr>, Box<dyn Error + Send + Sync>>) -> Option<IpAddr> {
    let error = result.err()?;
    Some(error.downcast_ref::<AddressRefused>()?.address)
}

#[test]
fn a_name_is_dialled_only_when_every_address_is_public() {
    assert!(vet(
        "api.example.com",
        addrs(&["93.184.216.34", "2606:2800:220:1::1"]),
        false,
        FakeIp::PublicNames
    )
    .is_ok());
    for inside in [
        "127.0.0.1",
        "10.0.0.5",
        "169.254.169.254",
        "192.168.1.5",
        "100.100.100.200",
        "::1",
        "fd00:ec2::254",
        "::ffff:127.0.0.1",
    ] {
        let refused = refused_by(vet("127.0.0.1.nip.io", addrs(&[inside]), false, FakeIp::PublicNames));
        assert_eq!(refused, Some(inside.parse().expect("ip")), "{inside} must be refused");
    }
    // A name that resolves partly inside the network is refused whole.
    let mixed = vet("api.example.com", addrs(&["93.184.216.34", "10.0.0.5"]), false, FakeIp::PublicNames);
    assert_eq!(refused_by(mixed), Some("10.0.0.5".parse().expect("ip")));
    // No address at all is a failed lookup, not a refusal.
    let none = vet("api.example.com", Vec::new(), false, FakeIp::PublicNames).expect_err("no address");
    assert!(none.downcast_ref::<AddressRefused>().is_none());
}

#[test]
fn loopback_passes_only_for_the_stubs_and_nothing_else_inside_does() {
    assert!(vet("stub.example.com", addrs(&["127.0.0.1", "::1"]), true, FakeIp::PublicNames).is_ok());
    for inside in ["10.0.0.5", "169.254.169.254", "fd00:ec2::254"] {
        assert!(
            refused_by(vet("stub.example.com", addrs(&[inside]), true, FakeIp::PublicNames)).is_some(),
            "{inside}"
        );
    }
}

#[test]
fn a_fake_ip_proxy_answer_passes_for_a_public_looking_name_only() {
    assert!(vet("api.openai.com", addrs(&["198.18.0.7", "198.19.255.1"]), false, FakeIp::PublicNames).is_ok());
    assert!(refused_by(vet("redis", addrs(&["198.18.0.7"]), false, FakeIp::PublicNames)).is_some());
    assert!(refused_by(vet("printer.local", addrs(&["198.18.0.7"]), false, FakeIp::PublicNames)).is_some());
    assert!(refused_by(vet("api.openai.com", addrs(&["198.18.0.7", "127.0.0.1"]), false, FakeIp::PublicNames)).is_some());
}

#[test]
fn a_proxy_setting_names_its_host() {
    assert_eq!(proxy_host("http://user:secret@Proxy.Example:3128").as_deref(), Some("proxy.example"));
    assert_eq!(proxy_host("localhost:7890").as_deref(), Some("localhost"));
    assert_eq!(proxy_host("socks5h://[::1]:1080").as_deref(), Some("::1"));
    assert_eq!(proxy_host("  "), None);
}

/// A client whose names all resolve to `answer`, going straight to the endpoint.
fn direct(answer: &[&str], allow_loopback: bool, proxies: &[&str]) -> EndpointClient {
    client_with(answering(answer, allow_loopback, proxies), Duration::from_secs(5), "test", Route::Direct).expect("client")
}

#[tokio::test]
async fn a_public_looking_name_that_resolves_to_loopback_is_not_sent_to() {
    let (port, hits) = stub(OK);
    let client = direct(&["127.0.0.1"], false, &[]);
    let url = format!("http://127.0.0.1.nip.io:{port}/v1/audio/transcriptions");
    // Before sending: the host is resolved here first.
    let refused = client.send(client.http().get(&url)).await.expect_err("refused");
    assert!(
        matches!(&refused, EndpointError::Refused(AddressRefused { name, .. }) if name == "127.0.0.1.nip.io"),
        "{refused:?}"
    );
    // Where it is dialled: the client's own resolver refuses it as well.
    let error = client.http().get(&url).send().await.expect_err("refused");
    assert!(refused_address(&error).is_some(), "{error:?}");
    assert_eq!(hits.load(Ordering::SeqCst), 0);
}

#[tokio::test]
async fn the_name_is_dialled_where_the_resolver_says() {
    // The same name and answer reach the stub once loopback is allowed: the
    // refusal above is the resolver's, not a failed connection.
    let (port, hits) = stub(OK);
    let client = direct(&["127.0.0.1"], true, &[]);
    let response = client
        .send(client.http().get(format!("http://127.0.0.1.nip.io:{port}/")))
        .await
        .expect("sent");
    assert_eq!(response.status(), 200);
    assert_eq!(hits.load(Ordering::SeqCst), 1);
}

/// Through a proxy the endpoint's name is resolved by the proxy, out of the
/// client's resolver's reach: it is resolved here first, and a name inside
/// the network is not handed to the proxy at all.
#[tokio::test]
async fn through_a_proxy_a_name_inside_the_network_is_refused_before_the_proxy_is_asked() {
    let (proxy, proxy_hits) = stub("HTTP/1.1 403 Forbidden\r\ncontent-length: 0\r\nconnection: close\r\n\r\n");
    let proxy = format!("http://127.0.0.1:{proxy}");
    for inside in ["10.0.0.5", "169.254.169.254", "127.0.0.1"] {
        let client = endpoint_client_for_tests(Duration::from_secs(5), false, vec![inside.parse().expect("ip")], Some(&proxy), &[]).expect("client");
        let refused = client
            .send(client.http().get("https://voice.example.com/v1/audio/transcriptions"))
            .await
            .expect_err("refused");
        assert!(matches!(refused, EndpointError::Refused(_)), "{inside}: {refused:?}");
    }
    assert_eq!(proxy_hits.load(Ordering::SeqCst), 0, "the proxy is never asked");

    // A public answer is handed to the proxy (which refuses it here).
    let client = endpoint_client_for_tests(
        Duration::from_secs(5),
        false,
        vec!["93.184.216.34".parse().expect("ip")],
        Some(&proxy),
        &[],
    )
    .expect("client");
    let failed = client
        .send(client.http().get("https://voice.example.com/v1/audio/transcriptions"))
        .await
        .expect_err("the proxy refuses");
    assert!(matches!(failed, EndpointError::Http(_)), "{failed:?}");
    assert_eq!(proxy_hits.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn an_address_literal_is_checked_before_sending() {
    let client = endpoint_client_for_tests(Duration::from_secs(5), false, Vec::new(), None, &[]).expect("client");
    for url in [
        "http://10.0.0.5:9/",
        "https://[::ffff:169.254.169.254]/",
        "https://[fd00:ec2::254]/latest",
        "http://127.0.0.1:9/",
    ] {
        let refused = client.send(client.http().get(url)).await.expect_err("refused");
        assert!(matches!(refused, EndpointError::Refused(_)), "{url}: {refused:?}");
    }
}

#[tokio::test]
async fn a_name_that_resolves_to_nothing_is_not_sent() {
    let client = endpoint_client_for_tests(Duration::from_secs(5), false, Vec::new(), None, &[]).expect("client");
    let failed = client
        .send(client.http().get("https://voice.example.com/"))
        .await
        .expect_err("unresolved");
    assert!(matches!(failed, EndpointError::Unresolved(_)), "{failed:?}");
}

#[tokio::test]
async fn a_proxy_the_environment_names_resolves_as_it_is() {
    // The resolver's exemption, where the client dials the proxy.
    let (port, hits) = stub(OK);
    let client = direct(&["127.0.0.1"], false, &["proxy.example"]);
    assert!(client.resolver.is_proxy("PROXY.example"));
    let response = client.http().get(format!("http://proxy.example:{port}/")).send().await.expect("sent");
    assert_eq!(response.status(), 200);
    assert_eq!(hits.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn a_redirect_is_answered_not_followed() {
    let (second, second_hits) = stub(OK);
    let redirect: &'static str = Box::leak(
        format!("HTTP/1.1 307 Temporary Redirect\r\nlocation: http://127.0.0.1:{second}/\r\ncontent-length: 0\r\nconnection: close\r\n\r\n")
            .into_boxed_str(),
    );
    let (first, first_hits) = stub(redirect);
    let client = endpoint_client(Duration::from_secs(5), "test", true, &[]).expect("client");
    let response = client.send(client.http().get(format!("http://127.0.0.1:{first}/"))).await.expect("sent");
    assert_eq!(response.status(), 307);
    assert_eq!(first_hits.load(Ordering::SeqCst), 1);
    assert_eq!(second_hits.load(Ordering::SeqCst), 0);
}

mod dial;
