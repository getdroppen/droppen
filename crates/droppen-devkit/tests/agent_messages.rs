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
use tokio_tungstenite::tungstenite::Message;

async fn listen(
    challenge: impl FnOnce(&str) -> Value + Send + 'static,
    mut answer: impl FnMut(&Value) -> Option<Value> + Send + 'static,
) -> (String, Arc<Mutex<Vec<String>>>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let origin = format!("ws://127.0.0.1:{}", listener.local_addr().unwrap().port());
    let heard: Arc<Mutex<Vec<String>>> = Arc::default();
    let kept = heard.clone();
    let origin_for_task = origin.clone();
    tokio::spawn(async move {
        let (tcp, _) = listener.accept().await.unwrap();
        let mut ws = tokio_tungstenite::accept_async(tcp).await.unwrap();
        let first = challenge(&origin_for_task);
        ws.send(Message::Text(first.to_string().into())).await.unwrap();
        while let Some(Ok(Message::Text(text))) = ws.next().await {
            kept.lock().unwrap().push(text.to_string());
            let v: Value = serde_json::from_str(text.as_str()).unwrap();
            if let Some(reply) = answer(&v) {
                ws.send(Message::Text(reply.to_string().into())).await.unwrap();
            }
        }
    });
    (origin, heard)
}

fn take_signed(raw: &str, role: LoginRole, agent: &EchoAgent, origin: &str, nonce: [u8; 32]) -> (u64, String) {
    let v: Value = serde_json::from_str(raw).unwrap();
    let time_ms = v["time_ms"].as_u64().unwrap();
    let sig = v["sig"].as_str().unwrap().to_string();
    let sig_bytes: [u8; 64] = unhex(&sig).unwrap().try_into().unwrap();
    let login = HubLogin {
        role,
        account: agent.account.clone(),
        id: agent.machine.clone(),
        hub: origin.to_string(),
        nonce,
        time_ms,
    };
    assert!(login.verify(&agent.identity.sign_public(), &sig_bytes), "{role:?} sig verifies");
    (time_ms, sig)
}

fn assert_enroll_proof(raw: &str, agent: &EchoAgent, code: &EnrollCode, hub_origin: &str, nonce: [u8; 32]) {
    let (time_ms, sig) = take_signed(raw, LoginRole::Agent, agent, hub_origin, nonce);
    let proof = code.proof(&agent.account, &agent.machine, &agent.identity.sign_public(), &agent.identity.dh_public());
    assert_eq!(
        raw,
        format!(
            r#"{{"t":"enroll_proof","sign_key":"{}","dh_key":"{}","time_ms":{time_ms},"sig":"{sig}","proof":"{}"}}"#,
            hex(&agent.identity.sign_public()),
            hex(&agent.identity.dh_public()),
            hex(&proof)
        )
    );
}

#[tokio::test]
async fn enroll_declaring_and_attach_relay_send_exact_wire_text() {
    let hub_nonce = [5u8; 32];
    let relay_nonce = [9u8; 32];
    let relay_name = "r-1";
    let relay_ticket = "relay-ticket-1";

    let (relay_origin, relay_heard) = listen(
        move |origin| json!({"t": "challenge", "nonce": hex(&relay_nonce), "relay": relay_name, "origin": origin, "version": 1}),
        move |v| {
            (v["t"].as_str() == Some("login")).then(|| json!({"t": "welcome", "relay": relay_name, "id": "m-1", "expires_ms": 9_999_999_999_999u64}))
        },
    )
    .await;

    let relay_origin_for_hub = relay_origin.clone();
    let (hub_origin, hub_heard) = listen(
        move |origin| json!({"t": "challenge", "nonce": hex(&hub_nonce), "hub": origin, "version": 1}),
        move |v| match v["t"].as_str() {
            Some("enroll") => Some(json!({"t": "enroll_assigned", "account": "a-1", "machine": "m-1"})),
            Some("enroll_proof") => Some(json!({"t": "welcome"})),
            Some("relay_tickets") => Some(json!({
                "t": "relay_tickets",
                "tickets": [{"relay": relay_name, "origin": relay_origin_for_hub, "ticket": relay_ticket}],
            })),
            _ => None,
        },
    )
    .await;

    let hub = HubUrl::parse(&hub_origin).unwrap();
    let code = EnrollCode {
        account_fingerprint: [1u8; 16],
        secret: [2u8; 16],
    };
    let agent = EchoAgent::enroll_declaring(&hub, &code, &["chain/3", "policy/1"]).await.unwrap();
    assert_eq!((agent.account.as_str(), agent.machine.as_str()), ("a-1", "m-1"));
    agent.attach_relay(relay_name, Duration::from_secs(5)).await.unwrap();

    let hub_messages = hub_heard.lock().unwrap().clone();
    let relay_messages = relay_heard.lock().unwrap().clone();
    assert_eq!(hub_messages.len(), 5, "hub messages: {hub_messages:?}");
    assert_eq!(relay_messages.len(), 1, "relay messages: {relay_messages:?}");

    assert_eq!(hub_messages[0], format!(r#"{{"t":"enroll","token":"{}"}}"#, hex(&code.token())));
    assert_enroll_proof(&hub_messages[1], &agent, &code, &hub.origin, hub_nonce);
    assert_eq!(
        hub_messages[2],
        r#"{"t":"agent_info","version":"devkit","features":["chain/3","policy/1"]}"#
    );
    assert_eq!(hub_messages[3], r#"{"t":"chain_sub","from":0}"#);
    assert_eq!(hub_messages[4], r#"{"t":"relay_tickets","relays":["r-1"]}"#);

    let (relay_time_ms, relay_sig) = take_signed(&relay_messages[0], LoginRole::RelayAgent, &agent, &relay_origin, relay_nonce);
    assert_eq!(
        relay_messages[0],
        format!(r#"{{"t":"login","ticket":"{relay_ticket}","time_ms":{relay_time_ms},"sig":"{relay_sig}"}}"#)
    );
}

#[tokio::test]
async fn enroll_without_features_omits_agent_info() {
    let hub_nonce = [6u8; 32];
    let (hub_origin, hub_heard) = listen(
        move |origin| json!({"t": "challenge", "nonce": hex(&hub_nonce), "hub": origin, "version": 1}),
        |v| match v["t"].as_str() {
            Some("enroll") => Some(json!({"t": "enroll_assigned", "account": "a-2", "machine": "m-2"})),
            Some("enroll_proof") => Some(json!({"t": "welcome"})),
            _ => None,
        },
    )
    .await;

    let hub = HubUrl::parse(&hub_origin).unwrap();
    let code = EnrollCode {
        account_fingerprint: [3u8; 16],
        secret: [4u8; 16],
    };
    let agent = EchoAgent::enroll(&hub, &code).await.unwrap();
    assert_eq!((agent.account.as_str(), agent.machine.as_str()), ("a-2", "m-2"));
    let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
    while hub_heard.lock().unwrap().len() < 3 {
        assert!(tokio::time::Instant::now() < deadline, "timed out waiting for chain_sub");
        tokio::time::sleep(Duration::from_millis(10)).await;
    }

    let hub_messages = hub_heard.lock().unwrap().clone();
    assert_eq!(hub_messages.len(), 3, "hub messages: {hub_messages:?}");
    assert_eq!(hub_messages[0], format!(r#"{{"t":"enroll","token":"{}"}}"#, hex(&code.token())));
    assert_enroll_proof(&hub_messages[1], &agent, &code, &hub.origin, hub_nonce);
    assert_eq!(hub_messages[2], r#"{"t":"chain_sub","from":0}"#);
}
