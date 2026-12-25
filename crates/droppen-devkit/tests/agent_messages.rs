//! Exact wire text sent by [`droppen_devkit::agent::EchoAgent`] to the hub and
//! to a relay: raw JSON strings captured from the WebSocket before any parsing,
//! compared whole against the expected wire frames.

use std::sync::{Arc, Mutex};
use std::time::Duration;

use droppen_devkit::agent::EchoAgent;
use droppen_devkit::{hex, unhex, HubUrl};
use droppen_proto::identity::EnrollCode;
use droppen_proto::sig::{HubLogin, LoginRole};
use futures_util::{SinkExt, StreamExt};
use serde_json::{json, Value};
use tokio::net::TcpListener;
use tokio::sync::oneshot;
use tokio_tungstenite::tungstenite::Message;

fn extract_time_and_sig(raw: &str) -> (u64, String, [u8; 64]) {
    let v: Value = serde_json::from_str(raw).unwrap();
    let time_ms = v["time_ms"].as_u64().unwrap();
    let sig = v["sig"].as_str().unwrap().to_string();
    let sig_bytes: [u8; 64] = unhex(&sig).unwrap().try_into().unwrap();
    (time_ms, sig, sig_bytes)
}

#[tokio::test]
async fn enroll_declaring_and_attach_relay_send_exact_wire_text() {
    let hub_nonce = [5u8; 32];
    let relay_nonce = [9u8; 32];
    let relay_name = "r-1";
    let relay_ticket = "relay-ticket-1";

    let relay_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let relay_origin = format!("ws://127.0.0.1:{}", relay_listener.local_addr().unwrap().port());
    let relay_heard: Arc<Mutex<Vec<String>>> = Arc::default();
    let relay_kept = relay_heard.clone();
    let relay_origin_for_task = relay_origin.clone();
    tokio::spawn(async move {
        let (tcp, _) = relay_listener.accept().await.unwrap();
        let mut ws = tokio_tungstenite::accept_async(tcp).await.unwrap();
        let challenge = json!({
            "t": "challenge",
            "nonce": hex(&relay_nonce),
            "relay": relay_name,
            "origin": relay_origin_for_task,
            "version": 1,
        });
        ws.send(Message::Text(challenge.to_string().into())).await.unwrap();
        while let Some(Ok(Message::Text(text))) = ws.next().await {
            relay_kept.lock().unwrap().push(text.to_string());
            let v: Value = serde_json::from_str(text.as_str()).unwrap();
            if v["t"].as_str() == Some("login") {
                let welcome = json!({"t": "welcome", "relay": relay_name, "id": "m-1", "expires_ms": 9_999_999_999_999u64});
                ws.send(Message::Text(welcome.to_string().into())).await.unwrap();
            }
        }
    });

    let hub_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let hub = HubUrl::parse(&format!("ws://127.0.0.1:{}", hub_listener.local_addr().unwrap().port())).unwrap();
    let hub_heard: Arc<Mutex<Vec<String>>> = Arc::default();
    let hub_kept = hub_heard.clone();
    let hub_origin_for_task = hub.origin.clone();
    let relay_origin_for_hub = relay_origin.clone();
    tokio::spawn(async move {
        let (tcp, _) = hub_listener.accept().await.unwrap();
        let mut ws = tokio_tungstenite::accept_async(tcp).await.unwrap();
        let challenge = json!({
            "t": "challenge",
            "nonce": hex(&hub_nonce),
            "hub": hub_origin_for_task,
            "version": 1,
        });
        ws.send(Message::Text(challenge.to_string().into())).await.unwrap();
        while let Some(Ok(Message::Text(text))) = ws.next().await {
            hub_kept.lock().unwrap().push(text.to_string());
            let v: Value = serde_json::from_str(text.as_str()).unwrap();
            let answer = match v["t"].as_str() {
                Some("enroll") => json!({"t": "enroll_assigned", "account": "a-1", "machine": "m-1"}),
                Some("enroll_proof") => json!({"t": "welcome"}),
                Some("relay_tickets") => json!({
                    "t": "relay_tickets",
                    "tickets": [{"relay": relay_name, "origin": relay_origin_for_hub, "ticket": relay_ticket}],
                }),
                _ => continue,
            };
            ws.send(Message::Text(answer.to_string().into())).await.unwrap();
        }
    });

    let code = EnrollCode {
        account_fingerprint: [1u8; 16],
        secret: [2u8; 16],
    };
    let agent = EchoAgent::enroll_declaring(&hub, &code, &["chain/3", "policy/1"]).await.unwrap();
    agent.attach_relay(relay_name, Duration::from_secs(5)).await.unwrap();

    let hub_messages = hub_heard.lock().unwrap().clone();
    let relay_messages = relay_heard.lock().unwrap().clone();
    assert_eq!(hub_messages.len(), 5, "hub messages: {hub_messages:?}");
    assert_eq!(relay_messages.len(), 1, "relay messages: {relay_messages:?}");

    assert_eq!(hub_messages[0], format!(r#"{{"t":"enroll","token":"{}"}}"#, hex(&code.token())));

    let (enroll_time_ms, enroll_sig, enroll_sig_bytes) = extract_time_and_sig(&hub_messages[1]);
    assert!(
        HubLogin {
            role: LoginRole::Agent,
            account: "a-1".into(),
            id: "m-1".into(),
            hub: hub.origin.clone(),
            nonce: hub_nonce,
            time_ms: enroll_time_ms,
        }
        .verify(&agent.identity.sign_public(), &enroll_sig_bytes),
        "enroll_proof sig must verify against the agent's signing key"
    );
    let proof = code.proof("a-1", "m-1", &agent.identity.sign_public(), &agent.identity.dh_public());
    assert_eq!(
        hub_messages[1],
        format!(
            r#"{{"t":"enroll_proof","sign_key":"{}","dh_key":"{}","time_ms":{},"sig":"{}","proof":"{}"}}"#,
            hex(&agent.identity.sign_public()),
            hex(&agent.identity.dh_public()),
            enroll_time_ms,
            enroll_sig,
            hex(&proof),
        )
    );

    assert_eq!(
        hub_messages[2],
        r#"{"t":"agent_info","version":"devkit","features":["chain/3","policy/1"]}"#
    );
    assert_eq!(hub_messages[3], r#"{"t":"chain_sub","from":0}"#);
    assert_eq!(hub_messages[4], r#"{"t":"relay_tickets","relays":["r-1"]}"#);

    let (relay_time_ms, relay_sig, relay_sig_bytes) = extract_time_and_sig(&relay_messages[0]);
    assert!(
        HubLogin {
            role: LoginRole::RelayAgent,
            account: "a-1".into(),
            id: "m-1".into(),
            hub: relay_origin,
            nonce: relay_nonce,
            time_ms: relay_time_ms,
        }
        .verify(&agent.identity.sign_public(), &relay_sig_bytes),
        "relay login sig must verify against the agent's signing key"
    );
    assert_eq!(
        relay_messages[0],
        format!(
            r#"{{"t":"login","ticket":"{}","time_ms":{},"sig":"{}"}}"#,
            relay_ticket, relay_time_ms, relay_sig,
        )
    );
}

#[tokio::test]
async fn enroll_without_features_omits_agent_info() {
    let hub_nonce = [6u8; 32];
    let hub_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let hub = HubUrl::parse(&format!("ws://127.0.0.1:{}", hub_listener.local_addr().unwrap().port())).unwrap();
    let hub_heard: Arc<Mutex<Vec<String>>> = Arc::default();
    let hub_kept = hub_heard.clone();
    let hub_origin_for_task = hub.origin.clone();
    let (done_tx, done_rx) = oneshot::channel();
    tokio::spawn(async move {
        let (tcp, _) = hub_listener.accept().await.unwrap();
        let mut ws = tokio_tungstenite::accept_async(tcp).await.unwrap();
        let challenge = json!({
            "t": "challenge",
            "nonce": hex(&hub_nonce),
            "hub": hub_origin_for_task,
            "version": 1,
        });
        ws.send(Message::Text(challenge.to_string().into())).await.unwrap();
        let mut done_tx = Some(done_tx);
        while let Some(Ok(Message::Text(text))) = ws.next().await {
            hub_kept.lock().unwrap().push(text.to_string());
            let v: Value = serde_json::from_str(text.as_str()).unwrap();
            match v["t"].as_str() {
                Some("enroll") => {
                    let answer = json!({"t": "enroll_assigned", "account": "a-2", "machine": "m-2"});
                    ws.send(Message::Text(answer.to_string().into())).await.unwrap();
                }
                Some("enroll_proof") => {
                    let answer = json!({"t": "welcome"});
                    ws.send(Message::Text(answer.to_string().into())).await.unwrap();
                }
                Some("chain_sub") => {
                    if let Some(tx) = done_tx.take() {
                        let _ = tx.send(());
                    }
                    break;
                }
                _ => {}
            }
        }
    });

    let code = EnrollCode {
        account_fingerprint: [3u8; 16],
        secret: [4u8; 16],
    };
    let agent = EchoAgent::enroll(&hub, &code).await.unwrap();
    tokio::time::timeout(Duration::from_secs(5), done_rx).await.unwrap().unwrap();

    let hub_messages = hub_heard.lock().unwrap().clone();
    assert_eq!(hub_messages.len(), 3, "hub messages: {hub_messages:?}");
    assert_eq!(hub_messages[0], format!(r#"{{"t":"enroll","token":"{}"}}"#, hex(&code.token())));

    let (enroll_time_ms, enroll_sig, enroll_sig_bytes) = extract_time_and_sig(&hub_messages[1]);
    assert!(
        HubLogin {
            role: LoginRole::Agent,
            account: "a-2".into(),
            id: "m-2".into(),
            hub: hub.origin.clone(),
            nonce: hub_nonce,
            time_ms: enroll_time_ms,
        }
        .verify(&agent.identity.sign_public(), &enroll_sig_bytes),
        "enroll_proof sig must verify against the agent's signing key"
    );
    let proof = code.proof("a-2", "m-2", &agent.identity.sign_public(), &agent.identity.dh_public());
    assert_eq!(
        hub_messages[1],
        format!(
            r#"{{"t":"enroll_proof","sign_key":"{}","dh_key":"{}","time_ms":{},"sig":"{}","proof":"{}"}}"#,
            hex(&agent.identity.sign_public()),
            hex(&agent.identity.dh_public()),
            enroll_time_ms,
            enroll_sig,
            hex(&proof),
        )
    );

    assert_eq!(hub_messages[2], r#"{"t":"chain_sub","from":0}"#);
}
