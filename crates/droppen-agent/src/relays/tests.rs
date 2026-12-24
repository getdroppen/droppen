use super::*;
use axum::extract::ws::WebSocketUpgrade;
use axum::routing::get;
use serde_json::json;

fn pair(id: &str, origin: &str) -> (String, String) {
    (id.to_string(), origin.to_string())
}

#[test]
fn relay_lists_take_only_sane_entries() {
    let v = json!([
        {"id": "sin-1", "origin": "wss://sin-1.relay.example"},
        {"id": "x", "origin": "ftp://nope"},
        {"origin": "wss://no-id.example"},
        {"id": "loc-1", "origin": "ws://127.0.0.1:9000"},
    ]);
    assert_eq!(relay_list([&v], 16, false), vec![pair("sin-1", "wss://sin-1.relay.example")]);
    assert_eq!(
        relay_list([&v], 16, true),
        vec![pair("sin-1", "wss://sin-1.relay.example"), pair("loc-1", "ws://127.0.0.1:9000")],
        "plain ws:// on loopback only when testing locally"
    );
    assert_eq!(web_of("wss://a.example"), "https://a.example");
    assert_eq!(web_of("ws://127.0.0.1:1"), "http://127.0.0.1:1");
}

/// A relay (or a bad hub entry) could name any origin and have this
/// machine dial into its own network.
#[test]
fn relay_origins_must_be_public_and_wss() {
    let long = format!("wss://{}.example", "a".repeat(MAX_ORIGIN));
    let refused = [
        "http://relay.example",
        "https://relay.example",
        "ws://relay.example",
        "ws://127.0.0.1:9000",
        "wss://127.0.0.1:9000",
        "wss://localhost:9000",
        "wss://[::1]:9000",
        "wss://10.0.0.5",
        "wss://192.168.1.10:8443",
        "wss://172.16.0.1",
        "wss://100.100.100.200",
        "wss://169.254.169.254",
        "wss://[fd00:ec2::254]",
        "wss://[fe80::1]",
        "wss://[::ffff:10.0.0.1]",
        "wss://0.0.0.0",
        "wss://metadata.google.internal",
        "wss://hub.railway.internal",
        "wss://printer.local",
        "wss://redis",
        "wss://0x7f.0.0.1",
        "wss://2130706433",
        "wss://user@relay.example",
        "wss://relay.example@10.0.0.5",
        "wss://relay.example\\@10.0.0.5",
        "wss://relay.example/path",
        "wss://relay.example?x=1",
        "wss://relay.example#x",
        "wss://Relay.Example",
        "wss://relay.example:443",
        "wss://relay example",
        "wss://",
        "",
        long.as_str(),
    ];
    for origin in refused {
        assert!(!origin_ok(origin, false), "{origin}");
    }
    for origin in [
        "ws://relay.example",
        "ws://10.0.0.5:9000",
        "ws://192.168.1.2",
        "wss://10.0.0.5",
        "wss://169.254.169.254",
        "wss://hub.railway.internal",
        "http://127.0.0.1:9000",
        "ws://127.0.0.1:9000/x",
    ] {
        assert!(!origin_ok(origin, true), "local testing allows loopback and nothing else: {origin}");
    }
    for origin in [
        "wss://sin-1.relay.example",
        "wss://relay.example:8443",
        "wss://8.8.8.8",
        "wss://[2606:4700::1111]",
    ] {
        assert!(origin_ok(origin, false), "{origin}");
        assert!(origin_ok(origin, true), "{origin}");
    }
    for origin in [
        "ws://127.0.0.1:9000",
        "ws://localhost:9000",
        "ws://[::1]:9000",
        "wss://127.0.0.1:9000",
        "wss://localhost:9000",
    ] {
        assert!(origin_ok(origin, true), "{origin}");
        assert!(!origin_ok(origin, false), "{origin}");
    }
    let v = json!(refused
        .iter()
        .enumerate()
        .map(|(i, o)| json!({"id": format!("r-{i}"), "origin": o}))
        .collect::<Vec<_>>());
    assert!(relay_list([&v], MAX_DIRECTORY, false).is_empty());
}

#[test]
fn relay_lists_are_capped_with_sane_ids_and_no_duplicates() {
    for bad in ["", "Sin-1", "1-sin", "-sin", "sin_1", "sin.1", "sin 1", "sïn", &"a".repeat(33)] {
        let v = json!([{"id": bad, "origin": "wss://relay.example"}]);
        assert!(relay_list([&v], 16, false).is_empty(), "{bad:?}");
    }
    for good in ["a", "sin-1", "a0-", &"a".repeat(32)] {
        assert!(id_ok(good), "{good}");
    }
    let v = json!([
        {"id": "a", "origin": "wss://a.relay.example"},
        {"id": "a", "origin": "wss://other.relay.example"},
        {"id": "b", "origin": "wss://a.relay.example"},
        {"id": "c", "origin": "wss://c.relay.example"},
    ]);
    assert_eq!(
        relay_list([&v], 16, false),
        vec![pair("a", "wss://a.relay.example"), pair("c", "wss://c.relay.example")],
        "the first of an id or origin listed twice"
    );
    let many = |prefix: &str, n: usize| {
        json!((0..n)
            .map(|i| json!({"id": format!("{prefix}-{i}"), "origin": format!("wss://{prefix}-{i}.relay.example")}))
            .collect::<Vec<_>>())
    };
    assert_eq!(relay_list([&many("d", 100)], MAX_DIRECTORY, false).len(), 64);
    let (relays, emergency) = (many("r", 10), many("e", 10));
    let wanted = relay_list([&relays, &emergency], MAX_WANTED, false);
    assert_eq!(wanted.len(), 16, "relays and emergency together");
    assert_eq!(wanted[0].0, "r-0");
    assert_eq!(wanted[15].0, "e-5");
}

#[test]
fn only_addresses_the_rules_allow_are_dialled() {
    let a = |s: &str| -> SocketAddr { s.parse().unwrap() };
    for name in [None, Some("relay.example")] {
        assert!(vet(vec![a("127.0.0.1:443")], false, name).is_err());
        assert!(vet(vec![a("[::1]:443")], false, name).is_err());
        assert!(vet(vec![a("10.0.0.5:443")], false, name).is_err());
        assert!(
            vet(vec![a("10.0.0.5:443")], true, name).is_err(),
            "local testing allows loopback, nothing else"
        );
        assert!(vet(vec![a("169.254.169.254:80")], true, name).is_err());
        assert!(vet(vec![a("[::ffff:192.168.0.1]:443")], false, name).is_err());
        assert!(
            vet(vec![a("8.8.8.8:443"), a("10.0.0.5:443")], false, name).is_err(),
            "a name with one internal address is refused"
        );
        assert!(vet(Vec::new(), false, name).is_err());
        assert_eq!(vet(vec![a("8.8.8.8:443")], false, name), Ok(vec![a("8.8.8.8:443")]));
        assert_eq!(vet(vec![a("127.0.0.1:9000")], true, name), Ok(vec![a("127.0.0.1:9000")]));
    }
}

/// A proxy in fake-ip mode (Clash, mihomo, Stash, Surge) answers every
/// name with an address in `198.18.0.0/15`: a relay's name that resolves
/// to such addresses only is dialled (TLS verifies the name); nothing
/// else about the rules moves.
#[test]
fn a_name_behind_a_fake_ip_proxy_is_dialled() {
    let a = |s: &str| -> SocketAddr { s.parse().unwrap() };
    let name = Some("sin-1-production.up.railway.app");
    for fake in ["198.18.0.92:443", "198.18.0.0:443", "198.19.255.255:443", "[::ffff:198.18.0.92]:443"] {
        for insecure in [false, true] {
            assert_eq!(vet(vec![a(fake)], insecure, name), Ok(vec![a(fake)]), "{fake}");
        }
    }
    let all_fake = vec![a("198.18.0.92:443"), a("198.19.1.2:443")];
    assert_eq!(vet(all_fake.clone(), false, name), Ok(all_fake), "every address fake");

    // An address literal in the range is not a proxy's answer.
    assert!(vet(vec![a("198.18.0.92:443")], false, None).is_err());
    assert!(vet(vec![a("198.18.0.92:443")], true, None).is_err());
    for literal in ["wss://198.18.0.92", "wss://198.19.0.1:8443", "wss://[::ffff:198.18.0.92]"] {
        assert!(!origin_ok(literal, false) && !origin_ok(literal, true), "{literal}");
    }
    // Fake and anything refused together: refused.
    for other in [
        "10.0.0.5:443",
        "127.0.0.1:443",
        "169.254.169.254:443",
        "100.100.100.200:443",
        "[fd00::1]:443",
        "8.8.8.8:443",
    ] {
        assert!(vet(vec![a("198.18.0.92:443"), a(other)], false, name).is_err(), "{other}");
        assert!(vet(vec![a(other), a("198.18.0.92:443")], false, name).is_err(), "{other}");
    }
    // Next to the range: refused or public as before.
    assert!(!proxy_fake("198.17.255.255".parse().unwrap()) && !proxy_fake("198.20.0.0".parse().unwrap()));
    assert!(!proxy_fake("::198.18.0.92".parse().unwrap()) && !proxy_fake("64:ff9b::c612:5c".parse().unwrap()));
    // Names internal by their form never get the exception: `localhost`
    // (the only name plain `ws://` may dial, local testing) stays loopback.
    for internal in ["localhost", "redis", "hub.railway.internal", "printer.local"] {
        assert!(vet(vec![a("198.18.0.92:443")], true, Some(internal)).is_err(), "{internal}");
    }
    assert!(
        !origin_ok("ws://sin-1-production.up.railway.app", true),
        "plain ws:// stays loopback only"
    );
}

/// Hosts are judged on their text before anything resolves: internal
/// names and refused literals (the fake-ip range among them) go nowhere.
#[tokio::test]
async fn hosts_are_refused_before_they_resolve() {
    for host in [
        "198.18.0.92",
        "[::ffff:198.18.0.92]",
        "hub.railway.internal",
        "metadata.google.internal",
        "redis",
        "box.local",
    ] {
        for insecure in [false, true] {
            let e = resolve(host, 443, insecure).await.unwrap_err();
            assert!(e.ends_with("not a host this agent dials"), "{host}: {e}");
        }
    }
    assert!(resolve("localhost", 443, false)
        .await
        .unwrap_err()
        .ends_with("not a host this agent dials"));
}

/// The addresses a name resolves to are what is checked: `localhost`
/// resolves to loopback, which only local testing may dial.
#[tokio::test]
async fn names_are_checked_after_they_resolve() {
    assert!(lookup("localhost", 9000, false).await.is_err());
    let addrs = lookup("localhost", 9000, true).await.unwrap();
    assert!(!addrs.is_empty() && addrs.iter().all(|a| a.ip().is_loopback() && a.port() == 9000));
    let refusing = Resolver { allow_loopback: false };
    let name: reqwest::dns::Name = "localhost".parse().unwrap();
    assert!(reqwest::dns::Resolve::resolve(&refusing, name).await.is_err());
}

async fn serve(app: axum::Router) -> SocketAddr {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    addr
}

/// A relay that refuses this machine's ticket as revoked (the hub revoked
/// its tickets) is not asked again with that ticket until it nears expiry:
/// the manager hears `Revoked` at once, and the connection waits for a
/// fresh ticket, then signs in with it.
#[tokio::test]
async fn a_ticket_refused_as_revoked_is_not_tried_again() {
    use axum::extract::ws::{CloseFrame, Message as WsMessage};
    let logins: Arc<Mutex<Vec<String>>> = Arc::default();
    let seen = logins.clone();
    let relay = serve(axum::Router::new().route(
        "/v1/connect",
        get(move |ws: WebSocketUpgrade| {
            let seen = seen.clone();
            async move {
                ws.on_upgrade(move |mut socket| async move {
                    let challenge = json!({"t": "challenge", "nonce": hex(&[7u8; 32])}).to_string();
                    let _ = socket.send(WsMessage::Text(challenge.into())).await;
                    let Some(Ok(WsMessage::Text(login))) = socket.recv().await else { return };
                    let login: Value = serde_json::from_str(login.as_str()).unwrap();
                    let ticket = login["ticket"].as_str().unwrap_or_default().to_string();
                    seen.lock().unwrap().push(ticket.clone());
                    if ticket == "revoked" {
                        let error = json!({"t": "error", "code": "denied", "message": "revoked"}).to_string();
                        let _ = socket.send(WsMessage::Text(error.into())).await;
                        let close = CloseFrame {
                            code: CLOSE_REVOKED,
                            reason: "revoked".into(),
                        };
                        let _ = socket.send(WsMessage::Close(Some(close))).await;
                        return;
                    }
                    let welcome = json!({"t": "welcome", "relay": "r-1", "id": "m-1", "expires_ms": now_ms_u64() + 600_000}).to_string();
                    let _ = socket.send(WsMessage::Text(welcome.into())).await;
                    while let Some(Ok(_)) = socket.recv().await {}
                })
            }
        }),
    ))
    .await;
    let dir = tempfile::tempdir().unwrap();
    let paths = droppen_instance::paths::Paths::for_instance(dir.path().to_path_buf(), "relays");
    let st = super::super::state::AgentState::enrolling("http://hub.invalid", "a-1", "m-1", [0; 16], now_ms_u64());
    let identity = droppen_proto::identity::MachineIdentity::from_seed(&[5; 32]);
    let shared = super::super::link::test_shared(
        &paths,
        st,
        identity,
        super::super::streams::Handle::detached(),
        super::super::rotation::no_restart(),
    );
    let (tickets, rx) = watch::channel(Some(("revoked".to_string(), now_ms_u64() + 600_000)));
    let (events, mut heard) = mpsc::unbounded_channel();
    let cancel = CancellationToken::new();
    let target = Target {
        origin: format!("ws://{relay}"),
        insecure: true,
    };
    tokio::spawn(run(
        shared,
        "r-1".into(),
        1,
        target,
        rx,
        cancel.clone(),
        Arc::new(AtomicUsize::new(0)),
        events,
    ));
    // Refused once, and not again with that ticket (with backoff alone it
    // would be tried again within a second or two).
    tokio::time::sleep(Duration::from_secs(4)).await;
    assert_eq!(*logins.lock().unwrap(), vec!["revoked".to_string()], "the revoked ticket tried again");
    // The manager heard it, to drop the ticket and ask for a fresh one.
    let mut revoked = Vec::new();
    while let Ok(event) = heard.try_recv() {
        if let Event::Revoked(id, _) = event {
            revoked.push(id);
        }
    }
    assert_eq!(revoked, vec!["r-1".to_string()]);
    // The manager drops it, then brings a fresh one: signed in with that.
    tickets.send_replace(None);
    tickets.send_replace(Some(("fresh".to_string(), now_ms_u64() + 600_000)));
    tokio::time::timeout(Duration::from_secs(10), async {
        loop {
            match heard.recv().await {
                Some(Event::Attached(id, _, true)) if id == "r-1" => break,
                Some(_) => continue,
                None => panic!("the connection ended"),
            }
        }
    })
    .await
    .expect("signed in with the fresh ticket");
    assert_eq!(*logins.lock().unwrap(), vec!["revoked".to_string(), "fresh".to_string()]);
    cancel.cancel();
}

/// What this machine sends a relay, compared whole: its sign-in with the
/// hub's ticket, and a renewed ticket on the same connection.
#[tokio::test]
async fn a_machine_signs_in_and_renews_on_a_relay_in_the_documented_shape() {
    use crate::hub::BlankExt;
    use axum::extract::ws::Message as WsMessage;
    let heard: Arc<Mutex<Vec<Value>>> = Arc::default();
    let kept = heard.clone();
    let relay = serve(axum::Router::new().route(
        "/v1/connect",
        get(move |ws: WebSocketUpgrade| {
            let kept = kept.clone();
            async move {
                ws.on_upgrade(move |mut socket| async move {
                    let challenge = json!({"t": "challenge", "nonce": hex(&[7u8; 32])}).to_string();
                    let _ = socket.send(WsMessage::Text(challenge.into())).await;
                    let mut welcomed = false;
                    // The machine's heartbeat, a binary ping, can come
                    // before the renewal: a relay keeps the connection
                    // open over it, and so does this one. Only text is kept.
                    while let Some(Ok(message)) = socket.recv().await {
                        let WsMessage::Text(text) = message else { continue };
                        kept.lock().unwrap().push(serde_json::from_str(text.as_str()).unwrap());
                        if !welcomed {
                            welcomed = true;
                            let welcome = json!({"t": "welcome", "relay": "r-1", "id": "m-1", "expires_ms": now_ms_u64() + 600_000}).to_string();
                            let _ = socket.send(WsMessage::Text(welcome.into())).await;
                        }
                    }
                })
            }
        }),
    ))
    .await;
    let dir = tempfile::tempdir().unwrap();
    let paths = droppen_instance::paths::Paths::for_instance(dir.path().to_path_buf(), "relays");
    let st = super::super::state::AgentState::enrolling("http://hub.invalid", "a-1", "m-1", [0; 16], now_ms_u64());
    let shared = super::super::link::test_shared(
        &paths,
        st,
        droppen_proto::identity::MachineIdentity::from_seed(&[5; 32]),
        super::super::streams::Handle::detached(),
        super::super::rotation::no_restart(),
    );
    let (tickets, rx) = watch::channel(Some(("first".to_string(), now_ms_u64() + 600_000)));
    let (events, mut said) = mpsc::unbounded_channel();
    let cancel = CancellationToken::new();
    let target = Target {
        origin: format!("ws://{relay}"),
        insecure: true,
    };
    tokio::spawn(run(
        shared,
        "r-1".into(),
        1,
        target,
        rx,
        cancel.clone(),
        Arc::new(AtomicUsize::new(0)),
        events,
    ));
    tokio::time::timeout(Duration::from_secs(10), async {
        loop {
            match said.recv().await {
                Some(Event::Attached(id, _, true)) if id == "r-1" => break,
                Some(_) => continue,
                None => panic!("the connection ended"),
            }
        }
    })
    .await
    .expect("signed in");
    tickets.send_replace(Some(("second".to_string(), now_ms_u64() + 900_000)));
    let renewed = tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            if heard.lock().unwrap().len() >= 2 {
                break;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await;
    assert!(renewed.is_ok(), "the renewal reached the relay");
    let heard = heard.lock().unwrap().clone();
    assert_eq!(
        heard[0].clone().blank(&["time_ms", "sig"]),
        json!({"t": "login", "ticket": "first", "time_ms": 0, "sig": ""})
    );
    assert_eq!(heard[1], json!({"t": "ticket", "ticket": "second"}));
    cancel.cancel();
}

/// What this machine tells the hub of its relays, compared whole.
#[tokio::test]
async fn the_relay_state_has_the_documented_shape() {
    let dir = tempfile::tempdir().unwrap();
    let paths = droppen_instance::paths::Paths::for_instance(dir.path().to_path_buf(), "relays");
    let st = super::super::state::AgentState::enrolling("http://hub.invalid", "a-1", "m-1", [0; 16], now_ms_u64());
    let shared = super::super::link::test_shared(
        &paths,
        st,
        droppen_proto::identity::MachineIdentity::from_seed(&[5; 32]),
        super::super::streams::Handle::detached(),
        super::super::rotation::no_restart(),
    );
    let (hub, mut told) = mpsc::unbounded_channel::<String>();
    let mut m = Manager {
        shared,
        events: mpsc::unbounded_channel().0,
        next_gen: 1,
        wanted: BTreeMap::new(),
        directory: BTreeMap::new(),
        tickets: HashMap::new(),
        conns: HashMap::new(),
        hub: Some(hub),
        attached: BTreeSet::from(["r-1".to_string()]),
        rtts: BTreeMap::from([("r-2".to_string(), 40), ("r-1".to_string(), 12)]),
        reported: None,
        asked_ms: 0,
        insecure: false,
        http: None,
        measuring: Measuring::default(),
        measure_round: 0,
        pending_retry: None,
    };
    m.report();
    let state: Value = serde_json::from_str(&told.try_recv().expect("told")).unwrap();
    assert_eq!(state, json!({"t": "relay_state", "rtts": {"r-1": 12, "r-2": 40}, "attached": ["r-1"]}));
}

/// The manager, told a ticket was refused as revoked, drops it and asks
/// the hub for a fresh one at once — though the old one had long to run.
#[tokio::test]
async fn the_manager_asks_for_a_fresh_ticket_once_one_is_revoked() {
    let dir = tempfile::tempdir().unwrap();
    let paths = droppen_instance::paths::Paths::for_instance(dir.path().to_path_buf(), "relays");
    let st = super::super::state::AgentState::enrolling("http://hub.invalid", "a-1", "m-1", [0; 16], now_ms_u64());
    let shared = super::super::link::test_shared(
        &paths,
        st,
        droppen_proto::identity::MachineIdentity::from_seed(&[5; 32]),
        super::super::streams::Handle::detached(),
        super::super::rotation::no_restart(),
    );
    let (hub, mut asked) = mpsc::unbounded_channel::<String>();
    let mut m = Manager {
        shared,
        events: mpsc::unbounded_channel().0,
        next_gen: 1,
        wanted: BTreeMap::from([(
            "r-1".to_string(),
            Wanted {
                origin: "wss://r-1.relay.example".into(),
            },
        )]),
        directory: BTreeMap::new(),
        tickets: HashMap::from([("r-1".to_string(), ("old".to_string(), now_ms_u64() + 14 * 60 * 1000))]),
        conns: HashMap::new(),
        hub: Some(hub),
        attached: BTreeSet::new(),
        rtts: BTreeMap::new(),
        reported: None,
        asked_ms: 0,
        insecure: false,
        http: None,
        measuring: Measuring::default(),
        measure_round: 0,
        pending_retry: None,
    };
    m.ask_tickets(false);
    assert!(asked.try_recv().is_err(), "a ticket with 14 minutes left is not asked for again");
    m.on_event(Event::Revoked("r-1".into(), 1));
    assert!(!m.tickets.contains_key("r-1"), "the revoked ticket is dropped");
    let request: Value = serde_json::from_str(&asked.try_recv().expect("a fresh ticket asked for")).unwrap();
    assert_eq!(request, json!({"t": "relay_tickets", "relays": ["r-1"]}));
}

/// Leaving a relay immediately removes it from `attached` and reports to the hub;
/// a stale `Attached(_, false)` from a superseded connection generation is ignored.
#[tokio::test]
async fn leaving_a_relay_clears_attached_and_ignores_stale_generation_events() {
    let dir = tempfile::tempdir().unwrap();
    let paths = droppen_instance::paths::Paths::for_instance(dir.path().to_path_buf(), "relays");
    let st = super::super::state::AgentState::enrolling("http://hub.invalid", "a-1", "m-1", [0; 16], now_ms_u64());
    let shared = super::super::link::test_shared(
        &paths,
        st,
        droppen_proto::identity::MachineIdentity::from_seed(&[5; 32]),
        super::super::streams::Handle::detached(),
        super::super::rotation::no_restart(),
    );
    let (hub, mut told) = mpsc::unbounded_channel::<String>();
    let cancel_old = CancellationToken::new();
    let mut m = Manager {
        shared,
        events: mpsc::unbounded_channel().0,
        next_gen: 3,
        wanted: BTreeMap::from([(
            "r-1".to_string(),
            Wanted {
                origin: "wss://r-1.relay.example".into(),
            },
        )]),
        directory: BTreeMap::new(),
        tickets: HashMap::new(),
        conns: HashMap::from([(
            "r-1".to_string(),
            Conn {
                generation: 2,
                origin: "wss://r-1.relay.example".into(),
                ticket: watch::channel(None).0,
                cancel: cancel_old.clone(),
                channels: Arc::new(AtomicUsize::new(0)),
                done: tokio::spawn(std::future::pending()),
            },
        )]),
        hub: Some(hub),
        attached: BTreeSet::new(),
        rtts: BTreeMap::new(),
        reported: None,
        asked_ms: 0,
        insecure: false,
        http: None,
        measuring: Measuring::default(),
        measure_round: 0,
        pending_retry: None,
    };
    m.on_event(Event::Attached("r-1".into(), 2, true));
    assert!(m.attached.contains("r-1"));
    let state: Value = serde_json::from_str(&told.try_recv().expect("attached reported")).unwrap();
    assert_eq!(state["attached"], json!(["r-1"]));
    // Stale disconnect from generation 1 must not clear generation 2.
    m.on_event(Event::Attached("r-1".into(), 1, false));
    assert!(m.attached.contains("r-1"));
    assert!(told.try_recv().is_err());
    // Dropping r-1 from wanted immediately leaves, clears attached, and reports.
    m.wanted.clear();
    m.reconcile();
    assert!(cancel_old.is_cancelled());
    assert!(m.attached.is_empty());
    let state: Value = serde_json::from_str(&told.try_recv().expect("leave reported")).unwrap();
    assert_eq!(state["attached"], json!([]));
}

/// A `/v1/ping` that counts its hits.
async fn counted_ping() -> (SocketAddr, Arc<AtomicUsize>) {
    let hits = Arc::new(AtomicUsize::new(0));
    let counter = hits.clone();
    let app = axum::Router::new().route(
        "/v1/ping",
        get(move || {
            counter.fetch_add(1, Ordering::SeqCst);
            async { "ok" }
        }),
    );
    (serve(app).await, hits)
}

#[tokio::test]
async fn pings_follow_no_redirects() {
    let (target, hits) = counted_ping().await;
    let to = format!("http://{target}/v1/ping");
    let redirector = serve(axum::Router::new().route(
        "/v1/ping",
        get(move || async move { (axum::http::StatusCode::FOUND, [(axum::http::header::LOCATION, to)]) }),
    ))
    .await;
    let http = http_client(true).unwrap();
    assert_eq!(ping(&http, &format!("ws://{redirector}"), true).await, None);
    assert_eq!(hits.load(Ordering::SeqCst), 0, "the redirect was not followed");
    assert!(ping(&http, &format!("ws://{target}"), true).await.is_some());
}

#[tokio::test]
async fn pings_reach_no_internal_address() {
    let (target, hits) = counted_ping().await;
    let http = http_client(false).unwrap();
    assert_eq!(ping(&http, &format!("ws://{target}"), false).await, None);
    // A name that resolves to loopback, past the text check: the resolver refuses it.
    assert!(http.get(format!("http://localhost:{}/v1/ping", target.port())).send().await.is_err());
    assert_eq!(hits.load(Ordering::SeqCst), 0);
}

#[tokio::test]
async fn relay_connections_go_only_where_the_rules_allow() {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let refused = listener.local_addr().unwrap();
    let accepted = Arc::new(AtomicUsize::new(0));
    let counter = accepted.clone();
    tokio::spawn(async move {
        while let Ok((_stream, _)) = listener.accept().await {
            counter.fetch_add(1, Ordering::SeqCst);
        }
    });
    for origin in [
        format!("ws://{refused}"),
        format!("wss://{refused}"),
        format!("ws://localhost:{}", refused.port()),
    ] {
        assert!(connect(&origin, false).await.is_err(), "{origin}");
    }
    tokio::time::sleep(Duration::from_millis(50)).await;
    assert_eq!(accepted.load(Ordering::SeqCst), 0, "nothing dialled");

    // Local testing: the handshake runs over the connection dialled here.
    let relay = serve(axum::Router::new().route(
        "/v1/connect",
        get(|ws: WebSocketUpgrade| async move {
            ws.on_upgrade(|mut socket| async move {
                let _ = socket.send(axum::extract::ws::Message::Text(r#"{"t":"challenge"}"#.into())).await;
                let _ = socket.recv().await;
            })
        }),
    ))
    .await;
    for origin in [format!("ws://{relay}"), format!("ws://localhost:{}", relay.port())] {
        let mut socket = connect(&origin, true).await.unwrap();
        assert_eq!(hub::read_json(&mut socket, Peer::Relay).await.unwrap()["t"], "challenge", "{origin}");
    }
}

#[test]
fn a_relay_is_measured_once_at_a_time() {
    let ids = |targets: &[(String, String)]| targets.iter().map(|(id, _)| id.clone()).collect::<Vec<_>>();
    let directory = |names: &[&str]| names.iter().map(|n| pair(n, &format!("wss://{n}.relay.example"))).collect();
    let measuring = Measuring::default();
    let (first, first_flight) = measuring.begin(directory(&["a", "b"]));
    assert_eq!(ids(&first), ["a", "b"]);
    let (second, second_flight) = measuring.begin(directory(&["a", "b", "c"]));
    assert_eq!(ids(&second), ["c"], "a and b are still being measured");
    drop(first_flight);
    let (third, _third_flight) = measuring.begin(directory(&["a", "b", "c"]));
    assert_eq!(ids(&third), ["a", "b"], "c is still being measured");
    drop(second_flight);
    let (fourth, _) = measuring.begin(directory(&["c"]));
    assert_eq!(ids(&fourth), ["c"]);
}

#[tokio::test(start_paused = true)]
async fn relay_clock_skew_backs_off_slowly_keeps_ticket_and_wakes_on_jump() {
    use std::sync::atomic::AtomicU64;

    struct FakeClock {
        wall: AtomicU64,
        mono: AtomicU64,
    }
    impl droppen_proto::clock_skew::DualClock for FakeClock {
        fn wall_ms(&self) -> u64 {
            self.wall.load(Ordering::SeqCst)
        }
        fn mono_ms(&self) -> u64 {
            self.mono.load(Ordering::SeqCst)
        }
    }

    let attempts = Arc::new(AtomicUsize::new(0));
    let attempts_srv = attempts.clone();
    let relay_addr = serve(axum::Router::new().route(
        "/v1/connect",
        get(move |ws: WebSocketUpgrade| {
            let attempts = attempts_srv.clone();
            async move {
                ws.on_upgrade(move |mut socket| async move {
                    let n = attempts.fetch_add(1, Ordering::SeqCst) + 1;
                    let challenge = json!({
                        "t": "challenge",
                        "nonce": hex(&[3; 32]),
                        "relay": "sin-1",
                        "origin": "ws://127.0.0.1",
                        "version": 1,
                    });
                    let _ = socket.send(axum::extract::ws::Message::Text(challenge.to_string().into())).await;
                    let _ = socket.recv().await;
                    if n == 1 {
                        let err = json!({
                            "t": "error",
                            "code": "clock_skew",
                            "message": "system clock out of sync",
                            "server_time_ms": 1_700_000_000_000u64,
                        });
                        let _ = socket.send(axum::extract::ws::Message::Text(err.to_string().into())).await;
                        let _ = socket
                            .send(axum::extract::ws::Message::Close(Some(axum::extract::ws::CloseFrame {
                                code: 4401,
                                reason: "system clock out of sync".into(),
                            })))
                            .await;
                    } else {
                        let ok = json!({"t": "welcome", "relay": "sin-1", "id": "m-1", "expires_ms": u64::MAX});
                        let _ = socket.send(axum::extract::ws::Message::Text(ok.to_string().into())).await;
                        while socket.recv().await.is_some() {}
                    }
                })
            }
        }),
    ))
    .await;

    let dir = tempfile::tempdir().unwrap();
    let paths = droppen_instance::paths::Paths::for_instance(dir.path().to_path_buf(), "relay-skew");
    let identity = droppen_proto::identity::MachineIdentity::from_seed(&[8; 32]);
    let st = crate::state::AgentState::enrolling("ws://127.0.0.1:9", "a-1", "m-1", [1; 16], 1_000);
    let mut shared = crate::link::test_shared(&paths, st, identity, crate::streams::Handle::detached(), crate::rotation::no_restart());
    // Simulate 60s–300s skew window: Hub accepts (±5m) while Relay rejects (±1m).
    shared.health.lock().unwrap().connected = true;
    let clock = Arc::new(FakeClock {
        wall: AtomicU64::new(1_700_000_180_000),
        mono: AtomicU64::new(5_000),
    });
    Arc::get_mut(&mut shared).unwrap().dual_clock = clock.clone();

    let (_ticket_tx, ticket_rx) = watch::channel(Some(("signed-ticket".to_string(), u64::MAX)));
    let cancel = CancellationToken::new();
    let channels = Arc::new(AtomicUsize::new(0));
    let (ev_tx, mut ev_rx) = mpsc::unbounded_channel();
    let shared_check = shared.clone();
    let task = tokio::spawn(run(
        shared,
        "sin-1".into(),
        1,
        Target {
            origin: format!("ws://{relay_addr}"),
            insecure: true,
        },
        ticket_rx,
        cancel.clone(),
        channels,
        ev_tx,
    ));

    // Wait for first attempt (clock_skew).
    for _ in 0..50 {
        if attempts.load(Ordering::SeqCst) >= 1 {
            break;
        }
        tokio::task::yield_now().await;
        tokio::time::advance(Duration::from_millis(50)).await;
    }
    assert_eq!(attempts.load(Ordering::SeqCst), 1);

    // Wait until relay_clock_skew_ms is recorded on Health (proves refusal processed into backoff).
    for _ in 0..50 {
        if shared_check.health.lock().unwrap().relay_server_time_ms.is_some() {
            break;
        }
        tokio::task::yield_now().await;
        tokio::time::advance(Duration::from_millis(50)).await;
    }
    {
        let h = shared_check.health.lock().unwrap();
        assert!(h.connected, "relay clock_skew must NOT overwrite hub connected=true");
        assert_eq!(h.refusal_code, None, "relay clock_skew must NOT overwrite hub refusal_code");
        assert!(h.relay_clock_skew_ms.is_some(), "relay_clock_skew_ms must be exposed on Health");
        assert_eq!(h.relay_server_time_ms, Some(1_700_000_000_000));
    }

    // Pump 4s (80 * 50ms) across real loopback WS I/O: must stay in slow backoff (no fast retry)
    // and must NOT emit Revoked (kills fast-backoff regressions).
    for _ in 0..80 {
        assert_eq!(attempts.load(Ordering::SeqCst), 1, "relay must remain in slow backoff");
        while let Ok(ev) = ev_rx.try_recv() {
            assert!(!matches!(ev, Event::Revoked(..)), "clock_skew must NOT discard ticket as Revoked");
        }
        tokio::task::yield_now().await;
        tokio::time::advance(Duration::from_millis(50)).await;
    }

    // Jump wall clock back 3 minutes (> 15s) and advance 10s poll interval.
    clock.wall.store(1_700_000_000_000, Ordering::SeqCst);
    clock.mono.store(15_000, Ordering::SeqCst);
    tokio::time::advance(Duration::from_secs(10)).await;

    let mut attached = false;
    for _ in 0..50 {
        while let Ok(ev) = ev_rx.try_recv() {
            assert!(!matches!(ev, Event::Revoked(..)), "clock_skew must never emit Revoked");
            if matches!(ev, Event::Attached(_, 1, true)) {
                attached = true;
            }
        }
        if attached {
            break;
        }
        tokio::task::yield_now().await;
        tokio::time::advance(Duration::from_millis(50)).await;
    }
    assert!(attached, "relay must wake immediately on clock jump and attach with kept ticket");
    assert_eq!(attempts.load(Ordering::SeqCst), 2);
    {
        let h = shared_check.health.lock().unwrap();
        assert!(h.connected);
        assert_eq!(h.relay_clock_skew_ms, None, "relay attach must clear relay_clock_skew_ms");
        assert_eq!(h.relay_server_time_ms, None, "relay attach must clear relay_server_time_ms");
    }
    cancel.cancel();
    let _ = task.await;
}

#[tokio::test(start_paused = true)]
async fn relay_clock_skew_survives_hub_reconnect_and_clears_on_cancel_or_attach() {
    use std::sync::atomic::AtomicU64;
    use axum::extract::WebSocketUpgrade;
    use axum::routing::get;
    use serde_json::json;

    struct FakeClock {
        wall: AtomicU64,
        mono: AtomicU64,
    }
    impl droppen_proto::clock_skew::DualClock for FakeClock {
        fn wall_ms(&self) -> u64 {
            self.wall.load(Ordering::SeqCst)
        }
        fn mono_ms(&self) -> u64 {
            self.mono.load(Ordering::SeqCst)
        }
    }

    async fn spawn_skew_relay(server_time_ms: u64, accept: Arc<std::sync::atomic::AtomicBool>) -> std::net::SocketAddr {
        serve(axum::Router::new().route(
            "/v1/connect",
            get(move |ws: WebSocketUpgrade| {
                let accept = accept.clone();
                async move {
                    ws.on_upgrade(move |mut socket| async move {
                        let challenge = json!({"t": "challenge", "nonce": "aa".repeat(32)});
                        let _ = socket.send(axum::extract::ws::Message::Text(challenge.to_string().into())).await;
                        let _ = socket.recv().await;
                        if accept.load(Ordering::SeqCst) {
                            let ok = json!({"t": "welcome", "relay": "r", "id": "m-1", "expires_ms": u64::MAX});
                            let _ = socket.send(axum::extract::ws::Message::Text(ok.to_string().into())).await;
                            while socket.recv().await.is_some() {}
                        } else {
                            let err = json!({
                                "t": "error",
                                "code": "clock_skew",
                                "message": "system clock out of sync",
                                "server_time_ms": server_time_ms,
                            });
                            let _ = socket.send(axum::extract::ws::Message::Text(err.to_string().into())).await;
                            let _ = socket
                                .send(axum::extract::ws::Message::Close(Some(axum::extract::ws::CloseFrame {
                                    code: 4401,
                                    reason: "system clock out of sync".into(),
                                })))
                                .await;
                        }
                    })
                }
            }),
        ))
        .await
    }

    let sin_time = 1_700_000_000_000u64;
    let fra_time = 1_700_000_060_000u64;
    let sin_accept = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let fra_accept = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let sin_addr = spawn_skew_relay(sin_time, sin_accept.clone()).await;
    let fra_addr = spawn_skew_relay(fra_time, fra_accept).await;

    let dir = tempfile::tempdir().unwrap();
    let paths = droppen_instance::paths::Paths::for_instance(dir.path().to_path_buf(), "relay-skew-track");
    let identity = droppen_proto::identity::MachineIdentity::from_seed(&[9; 32]);
    let st = crate::state::AgentState::enrolling("ws://127.0.0.1:9", "a-1", "m-1", [1; 16], 1_000);
    let mut shared = crate::link::test_shared(&paths, st, identity, crate::streams::Handle::detached(), crate::rotation::no_restart());
    let clock = Arc::new(FakeClock {
        wall: AtomicU64::new(1_700_000_180_000),
        mono: AtomicU64::new(5_000),
    });
    Arc::get_mut(&mut shared).unwrap().dual_clock = clock.clone();

    let (_t1, rx1) = watch::channel(Some(("ticket-1".to_string(), u64::MAX)));
    let (_t2, rx2) = watch::channel(Some(("ticket-2".to_string(), u64::MAX)));
    let cancel_sin = CancellationToken::new();
    let cancel_fra = CancellationToken::new();
    let (ev_tx, mut ev_rx) = mpsc::unbounded_channel();

    let sin_task = tokio::spawn(run(
        shared.clone(),
        "sin-1".into(),
        1,
        Target {
            origin: format!("ws://{sin_addr}"),
            insecure: true,
        },
        rx1,
        cancel_sin.clone(),
        Arc::new(AtomicUsize::new(0)),
        ev_tx.clone(),
    ));
    for _ in 0..50 {
        if shared.health.lock().unwrap().relay_server_time_ms == Some(sin_time) {
            break;
        }
        tokio::task::yield_now().await;
        tokio::time::advance(Duration::from_millis(50)).await;
    }
    assert_eq!(shared.health.lock().unwrap().relay_server_time_ms, Some(sin_time));

    let fra_task = tokio::spawn(run(
        shared.clone(),
        "fra-1".into(),
        2,
        Target {
            origin: format!("ws://{fra_addr}"),
            insecure: true,
        },
        rx2,
        cancel_fra.clone(),
        Arc::new(AtomicUsize::new(0)),
        ev_tx,
    ));
    for _ in 0..50 {
        if shared.health.lock().unwrap().relay_server_time_ms == Some(fra_time) {
            break;
        }
        tokio::task::yield_now().await;
        tokio::time::advance(Duration::from_millis(50)).await;
    }
    assert_eq!(shared.health.lock().unwrap().relay_server_time_ms, Some(fra_time));

    // 1. Hub reconnects (`set_health(true)`) while both relays stay in slow backoff:
    //    relay clock-skew fields MUST remain visible (no false negative).
    shared.set_health(true, None);
    {
        let h = shared.health.lock().unwrap();
        assert!(h.connected);
        assert!(h.relay_clock_skew_ms.is_some(), "hub reconnect must not clear active relay skew");
        assert_eq!(h.relay_server_time_ms, Some(fra_time));
    }

    // 2. Removing/cancelling `fra-1` clears only `fra-1`, falling back to still-skewed `sin-1`.
    cancel_fra.cancel();
    let _ = fra_task.await;
    {
        let h = shared.health.lock().unwrap();
        assert!(h.relay_clock_skew_ms.is_some(), "sin-1 is still in clock_skew backoff");
        assert_eq!(h.relay_server_time_ms, Some(sin_time));
    }

    // 3. Letting `sin-1` recover after clock jump clears the last active entry to None.
    sin_accept.store(true, Ordering::SeqCst);
    clock.wall.store(1_700_000_000_000, Ordering::SeqCst);
    clock.mono.store(15_000, Ordering::SeqCst);
    tokio::time::advance(Duration::from_secs(10)).await;
    let mut attached = false;
    for _ in 0..50 {
        while let Ok(ev) = ev_rx.try_recv() {
            if matches!(ev, Event::Attached(ref id, 1, true) if id == "sin-1") {
                attached = true;
            }
        }
        if attached {
            break;
        }
        tokio::task::yield_now().await;
        tokio::time::advance(Duration::from_millis(50)).await;
    }
    assert!(attached, "sin-1 must attach after clock jump");
    {
        let h = shared.health.lock().unwrap();
        assert_eq!(h.relay_clock_skew_ms, None);
        assert_eq!(h.relay_server_time_ms, None);
    }

    // 4. Also verify cancelling the sole skewed relay clears Health immediately (no stale leak).
    let solo_addr = spawn_skew_relay(sin_time, Arc::new(std::sync::atomic::AtomicBool::new(false))).await;
    let (_t3, rx3) = watch::channel(Some(("ticket-3".to_string(), u64::MAX)));
    let cancel_solo = CancellationToken::new();
    let (ev_tx3, _ev_rx3) = mpsc::unbounded_channel();
    let solo_task = tokio::spawn(run(
        shared.clone(),
        "nrt-1".into(),
        3,
        Target {
            origin: format!("ws://{solo_addr}"),
            insecure: true,
        },
        rx3,
        cancel_solo.clone(),
        Arc::new(AtomicUsize::new(0)),
        ev_tx3,
    ));
    for _ in 0..50 {
        if shared.health.lock().unwrap().relay_server_time_ms == Some(sin_time) {
            break;
        }
        tokio::task::yield_now().await;
        tokio::time::advance(Duration::from_millis(50)).await;
    }
    assert_eq!(shared.health.lock().unwrap().relay_server_time_ms, Some(sin_time));
    cancel_solo.cancel();
    let _ = solo_task.await;
    {
        let h = shared.health.lock().unwrap();
        assert_eq!(h.relay_clock_skew_ms, None, "cancelling last skewed relay must clear relay_clock_skew_ms");
        assert_eq!(h.relay_server_time_ms, None, "cancelling last skewed relay must clear relay_server_time_ms");
    }

    cancel_sin.cancel();
    let _ = sin_task.await;
}

#[tokio::test]
async fn ping_tolerates_a_single_failure() {
    for fail_probe in [1usize, 2] {
        let hits = Arc::new(AtomicUsize::new(0));
        let counter = hits.clone();
        let addr = serve(axum::Router::new().route(
            "/v1/ping",
            get(move || {
                let n = counter.fetch_add(1, Ordering::SeqCst) + 1;
                async move {
                    if n == fail_probe {
                        (axum::http::StatusCode::SERVICE_UNAVAILABLE, "busy")
                    } else {
                        (axum::http::StatusCode::OK, "ok")
                    }
                }
            }),
        ))
        .await;
        let http = http_client(true).unwrap();
        let ms = ping(&http, &format!("ws://{addr}"), true).await;
        assert!(ms.is_some(), "single 503 on probe #{fail_probe} should still yield an RTT");
        assert_eq!(hits.load(Ordering::SeqCst), 4);
    }
}

#[test]
fn median_after_first_matches_web_rules() {
    assert_eq!(median_after_first(&[]), None);
    assert_eq!(median_after_first(&[12.0]), None);
    // 4 samples -> drop first -> 3 samples -> middle value.
    assert_eq!(median_after_first(&[100.0, 30.0, 10.0, 20.0]), Some(20));
    // 3 samples (1 failure) -> drop first successful -> 2 samples -> mean of the two.
    assert_eq!(median_after_first(&[100.0, 10.0, 20.0]), Some(15));
    // Sub-millisecond loopback rounds up to at least 1 ms.
    assert_eq!(median_after_first(&[0.4, 0.1, 0.2]), Some(1));
    assert_eq!(PING_TIMEOUT, Duration::from_millis(2500));
    assert_eq!(RETRY_AFTER, Duration::from_secs(60));
}

fn test_manager_shared(name: &str) -> (tempfile::TempDir, Arc<Shared>) {
    let dir = tempfile::tempdir().unwrap();
    let paths = droppen_instance::paths::Paths::for_instance(dir.path().to_path_buf(), name);
    let st = super::super::state::AgentState::enrolling("http://hub.invalid", "a-1", "m-1", [0; 16], now_ms_u64());
    let shared = super::super::link::test_shared(
        &paths,
        st,
        droppen_proto::identity::MachineIdentity::from_seed(&[5; 32]),
        super::super::streams::Handle::detached(),
        super::super::rotation::no_restart(),
    );
    (dir, shared)
}

struct TestManager {
    handle: Handle,
    hub_rx: mpsc::UnboundedReceiver<String>,
    measured_count: Arc<AtomicUsize>,
    measured_notify: Arc<tokio::sync::Notify>,
}

impl TestManager {
    async fn wait_measured(&self, expected: usize) {
        tokio::time::timeout(Duration::from_secs(5), async {
            while self.measured_count.load(Ordering::SeqCst) < expected {
                self.measured_notify.notified().await;
            }
        })
        .await
        .expect("timed out waiting for Event::Measured");
        // Event::Measured was just forwarded into manage_with's unbounded channel;
        // let manage_with run its synchronous on_measured handler before pausing time.
        for _ in 0..4 {
            tokio::task::yield_now().await;
        }
    }
}

fn spawn_test_manager(shared: Arc<Shared>) -> TestManager {
    let (to_mgr_tx, to_mgr_rx) = mpsc::unbounded_channel();
    let (from_tasks_tx, mut from_tasks_rx) = mpsc::unbounded_channel();
    let (hub_tx, hub_rx) = mpsc::unbounded_channel();
    let measured_count = Arc::new(AtomicUsize::new(0));
    let measured_notify = Arc::new(tokio::sync::Notify::new());
    let forward_tx = to_mgr_tx.clone();
    let count = measured_count.clone();
    let notify = measured_notify.clone();
    tokio::spawn(async move {
        while let Some(ev) = from_tasks_rx.recv().await {
            let is_measured = matches!(ev, Event::Measured { .. });
            let _ = forward_tx.send(ev);
            if is_measured {
                count.fetch_add(1, Ordering::SeqCst);
                notify.notify_waiters();
            }
        }
    });
    let handle = Handle { tx: to_mgr_tx };
    tokio::spawn(manage_with(shared, to_mgr_rx, from_tasks_tx, true));
    handle.send(Event::HubUp(hub_tx));
    TestManager {
        handle,
        hub_rx,
        measured_count,
        measured_notify,
    }
}

fn relay_set_directory(entries: &[(&str, &str)]) -> Value {
    json!({
        "t": "relay_set",
        "relays": [],
        "emergency": [],
        "directory": entries
            .iter()
            .map(|(id, origin)| json!({"id": id, "origin": origin}))
            .collect::<Vec<_>>(),
    })
}

async fn recv_relay_state(hub_rx: &mut mpsc::UnboundedReceiver<String>) -> Value {
    tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            let text = hub_rx.recv().await.expect("hub channel closed");
            let v: Value = serde_json::from_str(&text).unwrap();
            if v["t"] == "relay_state" {
                return v;
            }
        }
    })
    .await
    .expect("timed out waiting for relay_state")
}

#[tokio::test]
async fn measure_pings_relays_concurrently() {
    let b_hits = Arc::new(AtomicUsize::new(0));
    let b_done = Arc::new(tokio::sync::Notify::new());
    let b_hits_srv = b_hits.clone();
    let b_done_srv = b_done.clone();
    let b_addr = serve(axum::Router::new().route(
        "/v1/ping",
        get(move || {
            let hits = b_hits_srv.clone();
            let done = b_done_srv.clone();
            async move {
                if hits.fetch_add(1, Ordering::SeqCst) + 1 >= 4 {
                    done.notify_waiters();
                }
                "ok"
            }
        }),
    ))
    .await;

    let a_done_wait = b_done.clone();
    let a_b_hits = b_hits.clone();
    let a_addr = serve(axum::Router::new().route(
        "/v1/ping",
        get(move || {
            let done = a_done_wait.clone();
            let b_hits = a_b_hits.clone();
            async move {
                while b_hits.load(Ordering::SeqCst) < 4 {
                    done.notified().await;
                }
                "ok"
            }
        }),
    ))
    .await;

    let (_dir, shared) = test_manager_shared("measure-concurrent");
    let (ev_tx, mut ev_rx) = mpsc::unbounded_channel();
    let mut m = Manager {
        shared,
        events: ev_tx,
        next_gen: 1,
        wanted: BTreeMap::new(),
        directory: BTreeMap::from([
            ("r-a".to_string(), format!("ws://{a_addr}")),
            ("r-b".to_string(), format!("ws://{b_addr}")),
        ]),
        tickets: HashMap::new(),
        conns: HashMap::new(),
        hub: None,
        attached: BTreeSet::new(),
        rtts: BTreeMap::new(),
        reported: None,
        asked_ms: 0,
        insecure: true,
        http: http_client(true),
        measuring: Measuring::default(),
        measure_round: 0,
        pending_retry: None,
    };
    m.measure();
    let ev = tokio::time::timeout(Duration::from_secs(5), ev_rx.recv())
        .await
        .expect("measurement round finished")
        .expect("event sent");
    m.on_event(ev);
    assert!(m.rtts.contains_key("r-a"), "r-a should have an RTT: {:?}", m.rtts);
    assert!(m.rtts.contains_key("r-b"), "r-b should have an RTT: {:?}", m.rtts);
}

#[tokio::test]
async fn missed_relay_keeps_previous_rtt_until_60s_retry_fails() {
    let fail_r2 = Arc::new(AtomicBool::new(false));
    let r1_hits = Arc::new(AtomicUsize::new(0));
    let r2_hits = Arc::new(AtomicUsize::new(0));
    let hit_notify = Arc::new(tokio::sync::Notify::new());

    let r1_addr = serve(axum::Router::new().route(
        "/v1/ping",
        get({
            let hits = r1_hits.clone();
            let notify = hit_notify.clone();
            move || {
                let hits = hits.clone();
                let notify = notify.clone();
                async move {
                    hits.fetch_add(1, Ordering::SeqCst);
                    notify.notify_waiters();
                    "ok"
                }
            }
        }),
    ))
    .await;

    let fail_srv = fail_r2.clone();
    let hits_srv = r2_hits.clone();
    let notify_srv = hit_notify.clone();
    let r2_addr = serve(axum::Router::new().route(
        "/v1/ping",
        get(move || {
            let fail = fail_srv.clone();
            let hits = hits_srv.clone();
            let notify = notify_srv.clone();
            async move {
                hits.fetch_add(1, Ordering::SeqCst);
                notify.notify_waiters();
                if fail.load(Ordering::SeqCst) {
                    (axum::http::StatusCode::SERVICE_UNAVAILABLE, "down")
                } else {
                    (axum::http::StatusCode::OK, "ok")
                }
            }
        }),
    ))
    .await;

    let (_dir, shared) = test_manager_shared("retry-drop");
    let mut tm = spawn_test_manager(shared.clone());
    // Consume the initial empty relay_state sent on HubUp.
    let initial = recv_relay_state(&mut tm.hub_rx).await;
    assert_eq!(initial["rtts"], json!({}));

    let r1_origin = format!("ws://{r1_addr}");
    let r2_origin = format!("ws://{r2_addr}");
    tm.handle.send(Event::Hub(relay_set_directory(&[("r-1", &r1_origin), ("r-2", &r2_origin)])));
    let round1 = recv_relay_state(&mut tm.hub_rx).await;
    tm.wait_measured(1).await;
    assert!(round1["rtts"].get("r-1").is_some());
    assert!(round1["rtts"].get("r-2").is_some());
    assert_eq!(r1_hits.load(Ordering::SeqCst), 4);
    assert_eq!(r2_hits.load(Ordering::SeqCst), 4);

    // Round 2: r-2 fails, r-1 succeeds -> r-2 keeps previous RTT and no relay_state is emitted.
    fail_r2.store(true, Ordering::SeqCst);
    tokio::time::pause();
    tokio::time::advance(MEASURE_EVERY).await;
    tokio::time::resume();

    tm.wait_measured(2).await;
    assert!(tm.hub_rx.try_recv().is_err(), "first miss must preserve previous RTT without reporting");
    assert_eq!(r1_hits.load(Ordering::SeqCst), 8);
    assert_eq!(r2_hits.load(Ordering::SeqCst), 6, "2 failures abort ping early");

    // 58 s later: retry must not have fired yet.
    tokio::time::pause();
    tokio::time::advance(Duration::from_secs(58)).await;
    for _ in 0..8 {
        tokio::task::yield_now().await;
    }
    assert_eq!(r2_hits.load(Ordering::SeqCst), 6, "retry must not fire before 60 s");
    assert!(tm.hub_rx.try_recv().is_err());

    // 60 s total: retry fires ONLY for r-2, fails again, and now r-2 is dropped and reported.
    tokio::time::advance(Duration::from_secs(2)).await;
    tokio::time::resume();
    let after_retry = recv_relay_state(&mut tm.hub_rx).await;
    tm.wait_measured(3).await;
    assert!(after_retry["rtts"].get("r-1").is_some(), "r-1 stays: {after_retry}");
    assert!(after_retry["rtts"].get("r-2").is_none(), "r-2 dropped after retry failed: {after_retry}");
    assert_eq!(r1_hits.load(Ordering::SeqCst), 8, "retry must probe only missed relays");
    assert_eq!(r2_hits.load(Ordering::SeqCst), 8, "r-2 retried once");

    // Another 120 s (still < 15 min): at most one retry per round.
    tokio::time::pause();
    tokio::time::advance(Duration::from_secs(120)).await;
    for _ in 0..8 {
        tokio::task::yield_now().await;
    }
    assert_eq!(r2_hits.load(Ordering::SeqCst), 8, "at most one retry per round");
    assert!(tm.hub_rx.try_recv().is_err());
    shared.cancel.cancel();
}

#[tokio::test]
async fn missed_relay_recovers_on_retry_and_new_round_cancels_pending_retry() {
    let fail_r2 = Arc::new(AtomicBool::new(false));
    let r1_hits = Arc::new(AtomicUsize::new(0));
    let r2_hits = Arc::new(AtomicUsize::new(0));
    let hit_notify = Arc::new(tokio::sync::Notify::new());

    let r1_addr = serve(axum::Router::new().route(
        "/v1/ping",
        get({
            let hits = r1_hits.clone();
            let notify = hit_notify.clone();
            move || {
                let hits = hits.clone();
                let notify = notify.clone();
                async move {
                    hits.fetch_add(1, Ordering::SeqCst);
                    notify.notify_waiters();
                    "ok"
                }
            }
        }),
    ))
    .await;

    let fail_srv = fail_r2.clone();
    let hits_srv = r2_hits.clone();
    let notify_srv = hit_notify.clone();
    let r2_addr = serve(axum::Router::new().route(
        "/v1/ping",
        get(move || {
            let fail = fail_srv.clone();
            let hits = hits_srv.clone();
            let notify = notify_srv.clone();
            async move {
                hits.fetch_add(1, Ordering::SeqCst);
                notify.notify_waiters();
                if fail.load(Ordering::SeqCst) {
                    (axum::http::StatusCode::SERVICE_UNAVAILABLE, "down")
                } else {
                    (axum::http::StatusCode::OK, "ok")
                }
            }
        }),
    ))
    .await;

    let (_dir, shared) = test_manager_shared("retry-recover");
    let mut tm = spawn_test_manager(shared.clone());
    let _ = recv_relay_state(&mut tm.hub_rx).await;

    let r1_origin = format!("ws://{r1_addr}");
    let r2_origin = format!("ws://{r2_addr}");
    tm.handle.send(Event::Hub(relay_set_directory(&[("r-1", &r1_origin), ("r-2", &r2_origin)])));
    let _ = recv_relay_state(&mut tm.hub_rx).await;
    tm.wait_measured(1).await;

    // Miss r-2 in round 2, then recover r-2 before the 60 s retry.
    fail_r2.store(true, Ordering::SeqCst);
    tokio::time::pause();
    tokio::time::advance(MEASURE_EVERY).await;
    tokio::time::resume();
    tm.wait_measured(2).await;

    fail_r2.store(false, Ordering::SeqCst);
    tokio::time::pause();
    tokio::time::advance(RETRY_AFTER).await;
    tokio::time::resume();
    tm.wait_measured(3).await;
    assert_eq!(r2_hits.load(Ordering::SeqCst), 10);
    assert!(tm.hub_rx.try_recv().is_err(), "recovered r-2 stays in rtts without drop");

    // Miss r-2 again, then start a new primary round before 60 s: old retry is cancelled.
    fail_r2.store(true, Ordering::SeqCst);
    tokio::time::pause();
    tokio::time::advance(MEASURE_EVERY).await;
    tokio::time::resume();
    tm.wait_measured(4).await;

    // New directory adds r-3 at t = 30 s, triggering a fresh primary round and cancelling the old retry.
    let (r3_addr, r3_hits) = counted_ping().await;
    let r3_origin = format!("ws://{r3_addr}");
    fail_r2.store(false, Ordering::SeqCst);
    tokio::time::pause();
    tokio::time::advance(Duration::from_secs(30)).await;
    tokio::time::resume();
    tm.handle.send(Event::Hub(relay_set_directory(&[
        ("r-1", &r1_origin),
        ("r-2", &r2_origin),
        ("r-3", &r3_origin),
    ])));
    let with_r3 = recv_relay_state(&mut tm.hub_rx).await;
    tm.wait_measured(5).await;
    assert!(with_r3["rtts"].get("r-3").is_some());
    assert_eq!(r3_hits.load(Ordering::SeqCst), 4);
    let r2_after_new_round = r2_hits.load(Ordering::SeqCst);
    assert_eq!(r2_after_new_round, 16);

    // Passing the old 60 s deadline (+35 s) must not trigger a stale retry for r-2.
    tokio::time::pause();
    tokio::time::advance(Duration::from_secs(35)).await;
    for _ in 0..8 {
        tokio::task::yield_now().await;
    }
    assert_eq!(r2_hits.load(Ordering::SeqCst), r2_after_new_round, "old retry was cancelled");
    shared.cancel.cancel();
}

#[tokio::test]
async fn stale_origin_result_is_discarded_and_new_origin_remeasured() {
    // 1. Direct unit check: a Measured event carrying an old origin never writes into rtts.
    let (_dir_unit, shared_unit) = test_manager_shared("origin-unit");
    let mut m = Manager {
        shared: shared_unit,
        events: mpsc::unbounded_channel().0,
        next_gen: 1,
        wanted: BTreeMap::new(),
        directory: BTreeMap::from([("r-1".to_string(), "ws://127.0.0.1:2".to_string())]),
        tickets: HashMap::new(),
        conns: HashMap::new(),
        hub: None,
        attached: BTreeSet::new(),
        rtts: BTreeMap::new(),
        reported: None,
        asked_ms: 0,
        insecure: true,
        http: None,
        measuring: Measuring::default(),
        measure_round: 1,
        pending_retry: None,
    };
    m.on_event(Event::Measured {
        results: vec![("r-1".into(), "ws://127.0.0.1:1".into(), Some(42))],
        is_retry: false,
        round: 1,
        elapsed: Duration::from_millis(5),
    });
    assert!(!m.rtts.contains_key("r-1"), "stale origin result must not enter rtts");

    // 2. End-to-end check: origin changes mid-flight -> old result ignored, new origin re-measured.
    let old_started = Arc::new(tokio::sync::Notify::new());
    let old_hits = Arc::new(AtomicUsize::new(0));
    let old_release = Arc::new(AtomicBool::new(false));
    let old_release_notify = Arc::new(tokio::sync::Notify::new());
    let old_addr = serve(axum::Router::new().route(
        "/v1/ping",
        get({
            let started = old_started.clone();
            let hits = old_hits.clone();
            let release = old_release.clone();
            let release_notify = old_release_notify.clone();
            move || {
                let started = started.clone();
                let hits = hits.clone();
                let release = release.clone();
                let release_notify = release_notify.clone();
                async move {
                    if hits.fetch_add(1, Ordering::SeqCst) == 0 {
                        started.notify_waiters();
                        while !release.load(Ordering::SeqCst) {
                            release_notify.notified().await;
                        }
                    }
                    "ok"
                }
            }
        }),
    ))
    .await;

    let new_started = Arc::new(tokio::sync::Notify::new());
    let new_hits = Arc::new(AtomicUsize::new(0));
    let new_release = Arc::new(AtomicBool::new(false));
    let new_release_notify = Arc::new(tokio::sync::Notify::new());
    let new_addr = serve(axum::Router::new().route(
        "/v1/ping",
        get({
            let started = new_started.clone();
            let hits = new_hits.clone();
            let release = new_release.clone();
            let release_notify = new_release_notify.clone();
            move || {
                let started = started.clone();
                let hits = hits.clone();
                let release = release.clone();
                let release_notify = release_notify.clone();
                async move {
                    if hits.fetch_add(1, Ordering::SeqCst) == 0 {
                        started.notify_waiters();
                        while !release.load(Ordering::SeqCst) {
                            release_notify.notified().await;
                        }
                    }
                    "ok"
                }
            }
        }),
    ))
    .await;

    let (_dir, shared) = test_manager_shared("origin-e2e");
    let mut tm = spawn_test_manager(shared.clone());
    let _ = recv_relay_state(&mut tm.hub_rx).await;

    let old_origin = format!("ws://{old_addr}");
    let new_origin = format!("ws://{new_addr}");
    tm.handle.send(Event::Hub(relay_set_directory(&[("r-1", &old_origin)])));
    tokio::time::timeout(Duration::from_secs(5), async {
        while old_hits.load(Ordering::SeqCst) == 0 {
            old_started.notified().await;
        }
    })
    .await
    .expect("old origin probe in flight");

    // Change r-1's origin while old_origin is still in flight.
    tm.handle.send(Event::Hub(relay_set_directory(&[("r-1", &new_origin)])));
    for _ in 0..32 {
        tokio::task::yield_now().await;
    }
    assert_eq!(new_hits.load(Ordering::SeqCst), 0, "Measuring keeps r-1 from running twice concurrently");

    // Release old_origin: its result must be discarded (no relay_state yet), and new_origin is immediately re-measured.
    old_release.store(true, Ordering::SeqCst);
    old_release_notify.notify_waiters();
    tokio::time::timeout(Duration::from_secs(5), async {
        while new_hits.load(Ordering::SeqCst) == 0 {
            new_started.notified().await;
        }
    })
    .await
    .expect("new origin re-measurement started after old origin finished");
    assert!(tm.hub_rx.try_recv().is_err(), "stale old-origin result must not be reported");

    // Release new_origin: now r-1 is reported.
    new_release.store(true, Ordering::SeqCst);
    new_release_notify.notify_waiters();
    let reported = recv_relay_state(&mut tm.hub_rx).await;
    assert!(reported["rtts"].get("r-1").is_some(), "new origin RTT reported: {reported}");
    assert_eq!(new_hits.load(Ordering::SeqCst), 4);
    shared.cancel.cancel();
}

#[tokio::test]
async fn measurement_round_emits_a_single_relay_state() {
    let mut entries = Vec::new();
    for i in 0..10 {
        let (addr, _) = counted_ping().await;
        entries.push((format!("r-{i:02}"), format!("ws://{addr}")));
    }
    let refs: Vec<(&str, &str)> = entries.iter().map(|(i, o)| (i.as_str(), o.as_str())).collect();

    let (_dir, shared) = test_manager_shared("single-report");
    let mut tm = spawn_test_manager(shared.clone());
    let _ = recv_relay_state(&mut tm.hub_rx).await;

    tm.handle.send(Event::Hub(relay_set_directory(&refs)));
    let state = recv_relay_state(&mut tm.hub_rx).await;
    assert_eq!(state["rtts"].as_object().unwrap().len(), 10);
    for _ in 0..32 {
        tokio::task::yield_now().await;
    }
    assert!(tm.hub_rx.try_recv().is_err(), "one measurement round must emit only one relay_state");
    shared.cancel.cancel();
}

#[tokio::test]
async fn ping_returns_none_after_two_failures() {
    let hits = Arc::new(AtomicUsize::new(0));
    let counter = hits.clone();
    let addr = serve(axum::Router::new().route(
        "/v1/ping",
        get(move || {
            let n = counter.fetch_add(1, Ordering::SeqCst) + 1;
            async move {
                if n == 2 || n == 3 {
                    (axum::http::StatusCode::SERVICE_UNAVAILABLE, "down")
                } else {
                    (axum::http::StatusCode::OK, "ok")
                }
            }
        }),
    ))
    .await;
    let http = http_client(true).unwrap();
    assert_eq!(ping(&http, &format!("ws://{addr}"), true).await, None);
    assert_eq!(hits.load(Ordering::SeqCst), 3, "aborts immediately on the second failure");
}

#[tokio::test]
async fn concurrent_pings_are_capped_at_eight() {
    let in_flight = Arc::new(AtomicUsize::new(0));
    let max_in_flight = Arc::new(AtomicUsize::new(0));
    let arrived = Arc::new(AtomicUsize::new(0));
    let arrived_notify = Arc::new(tokio::sync::Notify::new());
    let released = Arc::new(AtomicBool::new(false));
    let release_notify = Arc::new(tokio::sync::Notify::new());

    let mut entries = Vec::new();
    for i in 0..16 {
        let first_hit = Arc::new(AtomicBool::new(false));
        let in_flight = in_flight.clone();
        let max_in_flight = max_in_flight.clone();
        let arrived = arrived.clone();
        let arrived_notify = arrived_notify.clone();
        let released = released.clone();
        let release_notify = release_notify.clone();
        let addr = serve(axum::Router::new().route(
            "/v1/ping",
            get(move || {
                let first_hit = first_hit.clone();
                let in_flight = in_flight.clone();
                let max_in_flight = max_in_flight.clone();
                let arrived = arrived.clone();
                let arrived_notify = arrived_notify.clone();
                let released = released.clone();
                let release_notify = release_notify.clone();
                async move {
                    if !first_hit.swap(true, Ordering::SeqCst) {
                        let cur = in_flight.fetch_add(1, Ordering::SeqCst) + 1;
                        max_in_flight.fetch_max(cur, Ordering::SeqCst);
                        arrived.fetch_add(1, Ordering::SeqCst);
                        arrived_notify.notify_waiters();
                        while !released.load(Ordering::SeqCst) {
                            release_notify.notified().await;
                        }
                        in_flight.fetch_sub(1, Ordering::SeqCst);
                    }
                    "ok"
                }
            }),
        ))
        .await;
        entries.push((format!("r-{i:02}"), format!("ws://{addr}")));
    }
    let refs: Vec<(&str, &str)> = entries.iter().map(|(i, o)| (i.as_str(), o.as_str())).collect();

    let (_dir, shared) = test_manager_shared("cap-eight");
    let mut tm = spawn_test_manager(shared.clone());
    let _ = recv_relay_state(&mut tm.hub_rx).await;

    tm.handle.send(Event::Hub(relay_set_directory(&refs)));
    tokio::time::timeout(Duration::from_secs(5), async {
        while arrived.load(Ordering::SeqCst) < 8 {
            arrived_notify.notified().await;
        }
    })
    .await
    .expect("8 relays concurrently in flight");

    // Yield generously so any 9th+ concurrent relay would hit its handler if the cap were broken.
    for _ in 0..64 {
        tokio::task::yield_now().await;
    }
    assert_eq!(in_flight.load(Ordering::SeqCst), 8, "at most 8 relays probed concurrently");

    released.store(true, Ordering::SeqCst);
    release_notify.notify_waiters();
    let state = recv_relay_state(&mut tm.hub_rx).await;
    assert_eq!(state["rtts"].as_object().unwrap().len(), 16);
    assert_eq!(max_in_flight.load(Ordering::SeqCst), 8);
    shared.cancel.cancel();
}

#[tokio::test]
async fn removed_directory_relay_is_not_retried() {
    let (r1_addr, _) = counted_ping().await;
    let r2_hits = Arc::new(AtomicUsize::new(0));
    let r2_notify = Arc::new(tokio::sync::Notify::new());
    let r2_addr = serve(axum::Router::new().route(
        "/v1/ping",
        get({
            let hits = r2_hits.clone();
            let notify = r2_notify.clone();
            move || {
                let hits = hits.clone();
                let notify = notify.clone();
                async move {
                    hits.fetch_add(1, Ordering::SeqCst);
                    notify.notify_waiters();
                    (axum::http::StatusCode::SERVICE_UNAVAILABLE, "down")
                }
            }
        }),
    ))
    .await;

    let (_dir, shared) = test_manager_shared("removed-retry");
    let mut tm = spawn_test_manager(shared.clone());
    let _ = recv_relay_state(&mut tm.hub_rx).await;

    let r1_origin = format!("ws://{r1_addr}");
    let r2_origin = format!("ws://{r2_addr}");
    tm.handle.send(Event::Hub(relay_set_directory(&[("r-1", &r1_origin), ("r-2", &r2_origin)])));
    let state = recv_relay_state(&mut tm.hub_rx).await;
    tm.wait_measured(1).await;
    assert!(state["rtts"].get("r-1").is_some());
    assert!(state["rtts"].get("r-2").is_none());
    assert_eq!(r2_hits.load(Ordering::SeqCst), 2);

    // Remove r-2 from directory (and empty directory so no new round masks a stale pending retry).
    tm.handle.send(Event::Hub(relay_set_directory(&[])));
    for _ in 0..32 {
        tokio::task::yield_now().await;
    }

    tokio::time::pause();
    tokio::time::advance(RETRY_AFTER + Duration::from_secs(10)).await;
    for _ in 0..32 {
        tokio::task::yield_now().await;
    }
    assert_eq!(r2_hits.load(Ordering::SeqCst), 2, "removed relay must never be retried");

    // Also guard measure_retry directly if directory lost the relay after pending_retry was queued.
    let (_dir_unit, shared_unit) = test_manager_shared("removed-retry-unit");
    let mut m = Manager {
        shared: shared_unit,
        events: mpsc::unbounded_channel().0,
        next_gen: 1,
        wanted: BTreeMap::new(),
        directory: BTreeMap::from([("r-2".to_string(), r2_origin.clone())]),
        tickets: HashMap::new(),
        conns: HashMap::new(),
        hub: None,
        attached: BTreeSet::new(),
        rtts: BTreeMap::new(),
        reported: None,
        asked_ms: 0,
        insecure: true,
        http: http_client(true),
        measuring: Measuring::default(),
        measure_round: 1,
        pending_retry: None,
    };
    m.on_event(Event::Measured {
        results: vec![("r-2".into(), r2_origin, None)],
        is_retry: false,
        round: 1,
        elapsed: Duration::from_millis(5),
    });
    assert!(m.retry_at().is_some());
    m.directory.clear();
    m.measure_retry();
    tokio::time::resume();
    for _ in 0..32 {
        tokio::task::yield_now().await;
    }
    assert_eq!(r2_hits.load(Ordering::SeqCst), 2, "measure_retry skips relays no longer in directory");
    shared.cancel.cancel();
}

#[tokio::test]
async fn missed_round_logs_debug_summary_without_names_or_addresses() {
    use std::io::Write;
    use tracing_subscriber::fmt::MakeWriter;

    #[derive(Clone, Default)]
    struct Buf(Arc<Mutex<Vec<u8>>>);
    struct Guard(Arc<Mutex<Vec<u8>>>);
    impl Write for Guard {
        fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
            self.0.lock().unwrap().extend_from_slice(buf);
            Ok(buf.len())
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }
    impl<'a> MakeWriter<'a> for Buf {
        type Writer = Guard;
        fn make_writer(&'a self) -> Self::Writer {
            Guard(self.0.clone())
        }
    }

    let buf = Buf::default();
    let subscriber = tracing_subscriber::fmt()
        .with_max_level(tracing::Level::DEBUG)
        .with_ansi(false)
        .with_writer(buf.clone())
        .finish();
    let _guard = tracing::subscriber::set_default(subscriber);

    let (_dir, shared) = test_manager_shared("missed-log");
    let mut m = Manager {
        shared,
        events: mpsc::unbounded_channel().0,
        next_gen: 1,
        wanted: BTreeMap::new(),
        directory: BTreeMap::from([
            ("r-1".to_string(), "ws://127.0.0.1:1001".to_string()),
            ("r-2".to_string(), "ws://127.0.0.1:1002".to_string()),
        ]),
        tickets: HashMap::new(),
        conns: HashMap::new(),
        hub: None,
        attached: BTreeSet::new(),
        rtts: BTreeMap::new(),
        reported: None,
        asked_ms: 0,
        insecure: true,
        http: None,
        measuring: Measuring::default(),
        measure_round: 1,
        pending_retry: None,
    };

    // Round with all relays measured -> no debug log emitted.
    m.on_event(Event::Measured {
        results: vec![
            ("r-1".into(), "ws://127.0.0.1:1001".into(), Some(10)),
            ("r-2".into(), "ws://127.0.0.1:1002".into(), Some(20)),
        ],
        is_retry: false,
        round: 1,
        elapsed: Duration::from_millis(12),
    });
    assert!(
        String::from_utf8_lossy(&buf.0.lock().unwrap()).trim().is_empty(),
        "no debug log when all relays answered"
    );

    // Round with 1 missed relay -> one DEBUG summary line, no relay id or address.
    m.on_event(Event::Measured {
        results: vec![
            ("r-1".into(), "ws://127.0.0.1:1001".into(), Some(10)),
            ("r-2".into(), "ws://127.0.0.1:1002".into(), None),
        ],
        is_retry: false,
        round: 1,
        elapsed: Duration::from_millis(45),
    });
    let output = String::from_utf8_lossy(&buf.0.lock().unwrap()).to_string();
    assert!(output.contains("DEBUG"), "{output}");
    assert!(output.contains("tried=2") && output.contains("missed=1") && output.contains("elapsed_ms=45") && output.contains("retry=true"), "{output}");
    assert!(!output.contains("r-1") && !output.contains("r-2") && !output.contains("127.0.0.1") && !output.contains("ws://"), "{output}");
}
