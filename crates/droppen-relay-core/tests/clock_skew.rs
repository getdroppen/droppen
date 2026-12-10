use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::sync::Arc;
use std::time::Duration;

use droppen_proto::sig::HubLogin;
use droppen_proto::ticket::{RelayTicket, TicketLimits, TicketRole};
use droppen_relay_core::config::{Config, Timing, TrustProxy};
use droppen_relay_core::server::{now_ms, AdmitRefusal, Server, CLOSE_DENIED};
use ed25519_dalek::SigningKey;
use futures_util::{SinkExt, StreamExt};
use serde_json::{json, Value};
use tokio_tungstenite::tungstenite::Message;

fn make_server(ticket_key: &SigningKey) -> Arc<Server> {
    let config = Config {
        bind: SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 0),
        origin: "ws://127.0.0.1:9001".into(),
        hub: None,
        id: "sin-1".into(),
        key: SigningKey::from_bytes(&[7; 32]),
        registration_token: None,
        pinned_keys: Some(vec![(1, ticket_key.verifying_key().to_bytes())]),
        state_dir: None,
        trust_proxy: TrustProxy::None,
        max_conns: 100,
        drain: Duration::from_secs(5),
        timing: Timing::default(),
    };
    Server::new(config)
}

fn make_ticket(ticket_key: &SigningKey, holder: &SigningKey, issued_ms: u64, expires_ms: u64) -> String {
    let ticket = RelayTicket {
        kid: 1,
        relay: "sin-1".into(),
        account: "a-1".into(),
        id: "m-1".into(),
        role: TicketRole::Agent,
        sign_key: holder.verifying_key().to_bytes(),
        peers: Vec::new(),
        issued_ms,
        expires_ms,
        limits: TicketLimits {
            bytes_per_sec: 1_000_000,
            frames_per_sec: 1000,
            channels: 16,
            account_conns: 16,
        },
        flags: 0,
    };
    ticket.sign(ticket_key).unwrap()
}

fn sign_login(holder: &SigningKey, origin: &str, nonce: [u8; 32], time_ms: u64) -> String {
    let sig = HubLogin {
        role: TicketRole::Agent.login_role(),
        account: "a-1".into(),
        id: "m-1".into(),
        hub: origin.into(),
        nonce,
        time_ms,
    }
    .sign(holder)
    .unwrap();
    droppen_relay_core::config::hex(&sig)
}

#[test]
fn default_relay_login_skew_stays_strictly_one_minute() {
    assert_eq!(Timing::default().login_skew_ms, 60_000);
}

#[test]
fn admit_checks_clock_skew_before_ticket_expiry_revocation_and_signature() {
    let ticket_key = SigningKey::from_bytes(&[1; 32]);
    let holder = SigningKey::from_bytes(&[2; 32]);
    let server = make_server(&ticket_key);
    let nonce = [0xab; 32];
    let now = now_ms();

    let valid_ticket = make_ticket(&ticket_key, &holder, now.saturating_sub(1_000), now + 300_000);

    // Within ±60s window passes (exact current time, +59s, -59s).
    for offset in [0i64, 59_000, -59_000] {
        let t = (now as i64 + offset) as u64;
        let sig = sign_login(&holder, &server.config.origin, nonce, t);
        assert!(server.admit(&valid_ticket, t, &sig, nonce).is_ok(), "offset={offset} must pass");
    }

    // Outside ±60s returns ClockSkew (4401, code="clock_skew", server_time_ms=Some(now)).
    for skewed_time in [now + 61_000, now.saturating_sub(61_000), 0, u64::MAX] {
        let sig = if skewed_time < (1u64 << 53) {
            sign_login(&holder, &server.config.origin, nonce, skewed_time)
        } else {
            "00".repeat(64)
        };
        let err = server.admit(&valid_ticket, skewed_time, &sig, nonce).unwrap_err();
        match err {
            AdmitRefusal::ClockSkew { server_time_ms } => {
                assert_eq!(err.close_code(), CLOSE_DENIED);
                assert_eq!(err.error_code(), "clock_skew");
                assert_eq!(err.server_time_ms(), Some(server_time_ms));
                assert!(server_time_ms.abs_diff(now_ms()) < 5_000);
            }
            other => panic!("expected ClockSkew for skewed_time={skewed_time}, got {other:?}"),
        }
    }

    // Out-of-window login with EXPIRED ticket, REVOKED ticket, MALFORMED ticket, or BAD signature
    // must STILL fail with ClockSkew first (prevents ticket status enumeration & wasted sig verify).
    let expired_ticket = make_ticket(&ticket_key, &holder, now.saturating_sub(600_000), now.saturating_sub(10_000));
    let revoked_ticket = make_ticket(&ticket_key, &holder, now.saturating_sub(5_000), now + 300_000);
    server.revoke("a-1", Some("m-1"), now);

    let skewed = now + 120_000;
    for (label, tk, sig) in [
        ("expired ticket", expired_ticket.as_str(), "not-hex"),
        ("revoked ticket", revoked_ticket.as_str(), "00"),
        ("malformed ticket", "totally-invalid-ticket", "00"),
        ("bad signature", valid_ticket.as_str(), &"00".repeat(64)),
    ] {
        let err = server.admit(tk, skewed, sig, nonce).unwrap_err();
        assert!(
            matches!(err, AdmitRefusal::ClockSkew { .. }),
            "{label}: expected ClockSkew before ticket/sig check, got {err:?}"
        );
    }

    // In-window expired / revoked / bad-sig still produce their normal refusals.
    let valid_sig = sign_login(&holder, &server.config.origin, nonce, now);
    let fresh_after_revoke = make_ticket(&ticket_key, &holder, now + 1, now + 300_000);
    assert!(matches!(
        server.admit(&expired_ticket, now, &valid_sig, nonce),
        Err(AdmitRefusal::Expired(_))
    ));
    assert!(matches!(
        server.admit(&revoked_ticket, now, &valid_sig, nonce),
        Err(AdmitRefusal::Revoked(_))
    ));
    assert!(matches!(
        server.admit(&fresh_after_revoke, now, &"00".repeat(64), nonce),
        Err(AdmitRefusal::Denied(_))
    ));
}

async fn spawn_mock_hub(responses: Vec<Value>) -> String {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let origin = format!("ws://127.0.0.1:{}", listener.local_addr().unwrap().port());
    let hub_origin = origin.clone();
    tokio::spawn(async move {
        let (tcp, _) = listener.accept().await.unwrap();
        let mut ws = tokio_tungstenite::accept_async(tcp).await.unwrap();
        let challenge = json!({"t": "challenge", "nonce": "aa".repeat(32), "hub": hub_origin, "version": 1});
        ws.send(Message::Text(challenge.to_string().into())).await.unwrap();
        for reply in responses {
            let Some(Ok(Message::Text(_))) = ws.next().await else { break };
            ws.send(Message::Text(reply.to_string().into())).await.unwrap();
        }
    });
    origin
}

fn uplink_config(hub: String, registration_token: Option<String>) -> Config {
    Config {
        bind: SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 0),
        origin: "ws://127.0.0.1:9001".into(),
        hub: Some(hub),
        id: "sin-1".into(),
        key: SigningKey::from_bytes(&[7; 32]),
        registration_token,
        pinned_keys: None,
        state_dir: None,
        trust_proxy: TrustProxy::None,
        max_conns: 100,
        drain: Duration::from_secs(5),
        timing: Timing::default(),
    }
}

#[tokio::test]
async fn uplink_sign_in_classifies_clock_skew_origin_proof_and_retired() {
    // 1. Login -> clock_skew => Ended::ClockSkew
    let hub = spawn_mock_hub(vec![json!({
        "t": "error",
        "code": "clock_skew",
        "message": "clock out of sync",
        "server_time_ms": 1_700_000_000_000u64,
    })])
    .await;
    let cfg = uplink_config(hub, None);
    let (mut sink, mut source, nonce) = droppen_relay_core::uplink::dial(&cfg).await.unwrap();
    let err = droppen_relay_core::uplink::sign_in(&cfg, &mut sink, &mut source, nonce)
        .await
        .unwrap_err();
    assert_eq!(
        err,
        droppen_relay_core::uplink::Ended::ClockSkew {
            message: "clock out of sync".into(),
            server_time_ms: Some(1_700_000_000_000),
        }
    );

    // 2. Login -> unknown_relay -> register -> clock_skew => Ended::ClockSkew
    let hub = spawn_mock_hub(vec![
        json!({"t": "error", "code": "unknown_relay", "message": "not registered"}),
        json!({"t": "error", "code": "clock_skew", "message": "clock drifted", "server_time_ms": 1_700_000_123_000u64}),
    ])
    .await;
    let cfg = uplink_config(hub, Some("DRR1-dummy-token".into()));
    let (mut sink, mut source, nonce) = droppen_relay_core::uplink::dial(&cfg).await.unwrap();
    let err = droppen_relay_core::uplink::sign_in(&cfg, &mut sink, &mut source, nonce)
        .await
        .unwrap_err();
    assert_eq!(
        err,
        droppen_relay_core::uplink::Ended::ClockSkew {
            message: "clock drifted".into(),
            server_time_ms: Some(1_700_000_123_000),
        }
    );

    // 3. origin_proof => Ended::Retry
    let hub = spawn_mock_hub(vec![json!({"t": "error", "code": "origin_proof", "message": "unreachable"})]).await;
    let cfg = uplink_config(hub, None);
    let (mut sink, mut source, nonce) = droppen_relay_core::uplink::dial(&cfg).await.unwrap();
    let err = droppen_relay_core::uplink::sign_in(&cfg, &mut sink, &mut source, nonce)
        .await
        .unwrap_err();
    assert!(matches!(err, droppen_relay_core::uplink::Ended::Retry(_)), "got {err:?}");

    // 4. retired => Ended::Fatal
    let hub = spawn_mock_hub(vec![json!({"t": "error", "code": "retired", "message": "relay retired"})]).await;
    let cfg = uplink_config(hub, None);
    let (mut sink, mut source, nonce) = droppen_relay_core::uplink::dial(&cfg).await.unwrap();
    let err = droppen_relay_core::uplink::sign_in(&cfg, &mut sink, &mut source, nonce)
        .await
        .unwrap_err();
    assert!(matches!(err, droppen_relay_core::uplink::Ended::Fatal(_)), "got {err:?}");
}
