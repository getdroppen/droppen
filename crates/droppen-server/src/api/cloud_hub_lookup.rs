//! Hub discovery rules on `GET /api/cloud` and `POST /api/cloud/link`:
//! unlinked instances never contact any hub at boot or on status reads;
//! signing in asks the hub (falling back when unreachable), and enrolled
//! devices keep existing status discovery.

use std::sync::atomic::Ordering;
use std::sync::Arc;

use gotcha::axum::extract::FromRef;
use gotcha::{Json, State};

use droppen_agent::status::Standing;
use droppen_auth::MaybeIdentity;
use droppen_http::extract::ApiJson;

use crate::api::AppState;
use crate::cloud::hub_web::{hub_answering, port};
use crate::cloud::link_handoff::PageOrigin;
use crate::cloud::*;

fn signed_in(user: &str) -> MaybeIdentity {
    MaybeIdentity(Some(droppen_http::identity::AuthIdentity {
        username: user.into(),
        token_sha256: None,
    }))
}

fn attach_link(state: &AppState, addr: std::net::SocketAddr) {
    state.cloud.control.attach(droppen_agent::link::LinkEnv {
        addr,
        credential: "test".into(),
        streams: Arc::new(crate::stream_source::SessionStreams::new(
            state.drive.paths.clone(),
            state.drive.transcripts.clone(),
            state.drive.clone(),
        )),
        host: Arc::new(crate::app::PushLinkHost),
        cancel: tokio_util::sync::CancellationToken::new(),
        aggregator_switch: state.cloud.aggregator_switch(),
    });
}

fn linked_to(state: &AppState, hub: &str) {
    use droppen_proto::chain::{genesis_draft, Action, ChainClock, ChainState, DeviceInfo, Signer};
    use droppen_proto::identity::{fingerprint, MachineIdentity};
    let ak = MachineIdentity::from_seed(&[1; 32]);
    let device = MachineIdentity::from_seed(&[2; 32]);
    let machine = MachineIdentity::from_seed(&[3; 32]);
    let info = DeviceInfo {
        id: "d-1".into(),
        sign_key: device.sign_public(),
        dh_key: device.dh_public(),
        full: true,
    };
    let genesis = genesis_draft("a-1", ak.sign_public(), info, None, 1_000).sign(ak.signing_key());
    let mut chain = ChainState::verify(std::slice::from_ref(&genesis), None, &mut ChainClock::history()).unwrap();
    let add = chain
        .draft(Signer::Device("d-1".into()), Action::AddMachine(machine.info("m-1")), 2_000)
        .sign(device.signing_key());
    chain.apply(&add, &mut ChainClock::history()).unwrap();
    let mut st = droppen_agent::state::AgentState::enrolling(hub, "a-1", "m-1", fingerprint(&ak.sign_public()), 5_000);
    assert_eq!(st.absorb(&[genesis, add], 5_000).error, None);
    st.save(&droppen_agent::AgentFiles::of(state.cloud.paths())).unwrap();
    assert_eq!(state.cloud.control.status().state, Standing::Linked);
}

/// Without an account or an in-flight sign-in, neither server boot nor repeated
/// `GET /api/cloud` reads may contact any hub: the default hub reports its known
/// app origin (`https://my.droppen.app`) and any other hub reports its own HTTP(S)
/// origin, with zero discovery requests.
#[tokio::test]
async fn unlinked_status_and_boot_never_contact_the_hub() {
    let (hub, asked) = hub_answering(|hub| {
        let doc = serde_json::json!({"origin": hub, "app": format!("http://my.localhost:{}", port(hub))});
        (200, None, doc.to_string())
    })
    .await;
    let home = tempfile::tempdir().unwrap();
    let (state, addr) = crate::api::test_support::served(home.path()).await;
    state.cloud.hub_webs.set_discover(true);
    state.cloud.set_default_hub(Some(hub.clone()));
    attach_link(&state, addr);
    assert!(!state.cloud.control.start_if_enrolled().await, "unlinked server does not start a link");
    assert_eq!(asked.load(Ordering::SeqCst), 0, "boot must not contact the hub");

    state.drive.auth.users.add("alice", "correct horse battery staple").await.unwrap();
    let cloud = CloudState::from_ref(&state);
    for caller in [None, Some("alice"), Some("alice")] {
        let status = cloud.status_for(caller).await;
        assert_eq!(status.state, "none");
        assert_eq!(status.hub, hub);
        assert_eq!(status.hub_web, web_origin(&hub), "other hub uses its own web origin without lookup");
    }
    assert_eq!(asked.load(Ordering::SeqCst), 0, "status reads without an account must not contact the hub");

    state.cloud.set_default_hub(Some(DEFAULT_HUB.into()));
    let default_status = cloud.status_for(Some("alice")).await;
    assert_eq!(default_status.hub, "wss://api.droppen.app");
    assert_eq!(default_status.hub_web, DEFAULT_HUB_WEB);
}

/// Clicking Sign In (`POST /api/cloud/link`) still queries `/.well-known/droppen-hub`
/// and uses the hub's app origin, falling back to the hub's own origin when the hub
/// does not answer.
#[tokio::test]
async fn sign_in_still_asks_the_hub_and_falls_back_when_silent() {
    let (hub, asked) = hub_answering(|hub| {
        let doc = serde_json::json!({"origin": hub, "app": format!("http://my.localhost:{}", port(hub))});
        (200, None, doc.to_string())
    })
    .await;
    let app = format!("http://my.localhost:{}", port(&hub));
    let home = tempfile::tempdir().unwrap();
    let (state, addr) = crate::api::test_support::served(home.path()).await;
    state.cloud.hub_webs.set_discover(true);
    state.cloud.set_default_hub(Some(hub.clone()));
    attach_link(&state, addr);
    state.drive.auth.users.add("alice", "correct horse battery staple").await.unwrap();
    let cloud = CloudState::from_ref(&state);

    let before = cloud.status_for(Some("alice")).await;
    assert_eq!(before.hub_web, web_origin(&hub));
    assert_eq!(asked.load(Ordering::SeqCst), 0, "no lookup before sign-in");

    let Json(opened) = post_link(
        State(cloud.clone()),
        signed_in("alice"),
        PageOrigin(Some(format!("http://{addr}"))),
        ApiJson(LinkRequest { hub: None, aggregate: None }),
    )
    .await
    .unwrap();
    assert_eq!(opened.hub_web, app, "POST /api/cloud/link resolves the hub's app origin");
    assert_eq!(asked.load(Ordering::SeqCst), 1);
    let during = cloud.status_for(Some("alice")).await;
    assert_eq!(during.hub_web, app, "status follows the active sign-in attempt");
    assert_eq!(asked.load(Ordering::SeqCst), 1);

    let dead_listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let dead_hub = format!("ws://127.0.0.1:{}", dead_listener.local_addr().unwrap().port());
    drop(dead_listener);
    let Json(fallback) = post_link(
        State(cloud),
        signed_in("alice"),
        PageOrigin(Some(format!("http://{addr}"))),
        ApiJson(LinkRequest {
            hub: Some(dead_hub.clone()),
            aggregate: None,
        }),
    )
    .await
    .unwrap();
    assert_eq!(fallback.hub_web, web_origin(&dead_hub));
    assert!(fallback
        .handoff_url
        .as_deref()
        .is_some_and(|u| u.starts_with(&format!("{}/link#droppen-link=", web_origin(&dead_hub)))));
}

/// An already-enrolled device keeps the existing status discovery behavior for its hub.
#[tokio::test]
async fn linked_device_status_still_discovers_its_hub_app_origin() {
    let (hub, asked) = hub_answering(|hub| {
        let doc = serde_json::json!({"origin": hub, "app": format!("http://my.localhost:{}", port(hub))});
        (200, None, doc.to_string())
    })
    .await;
    let app = format!("http://my.localhost:{}", port(&hub));
    let home = tempfile::tempdir().unwrap();
    let state = crate::api::test_support::state(home.path()).await;
    state.cloud.hub_webs.set_discover(true);
    state.drive.auth.users.add("alice", "correct horse battery staple").await.unwrap();
    linked_to(&state, &hub);

    let cloud = CloudState::from_ref(&state);
    let first = cloud.status_for(Some("alice")).await;
    assert_eq!(first.state, "linked");
    assert_eq!(first.hub, hub);
    assert_eq!(first.hub_web, app);
    assert_eq!(asked.load(Ordering::SeqCst), 1);
    let second = cloud.status_for(Some("alice")).await;
    assert_eq!(second.hub_web, app);
    assert_eq!(asked.load(Ordering::SeqCst), 1, "cached after first lookup");
}
