use std::sync::Arc;
use std::time::Instant;

use droppen_proto::chain::{Action, Assurance, ChainClock, ChainState, DeviceInfo, DeviceV3, Flags, HostRotation, KeyCommit, KeyCommits, Signer};

use super::*;
use crate::{FileSeedStore, StoredSeed};
use droppen_instance::paths::Paths;
use serde_json::json;

/// m-1's state: a chain that added it with `keys[0]` and renewed it to
/// each of the others in turn (whoever held the key before signing).
fn renewed(keys: &[&MachineIdentity], hub: &str) -> AgentState {
    renewed_in("a-1", keys, hub)
}

/// [`renewed`] in account `account`.
fn renewed_in(account: &str, keys: &[&MachineIdentity], hub: &str) -> AgentState {
    let ak = MachineIdentity::from_seed(&[1; 32]);
    let d1 = MachineIdentity::from_seed(&[2; 32]);
    let genesis = chain::genesis_draft(
        account,
        ak.sign_public(),
        DeviceInfo {
            id: "d-1".into(),
            sign_key: d1.sign_public(),
            dh_key: d1.dh_public(),
            full: true,
        },
        None,
        1_000,
    )
    .sign(ak.signing_key());
    let mut chain = ChainState::verify(std::slice::from_ref(&genesis), None, &mut ChainClock::history()).unwrap();
    let mut entries = vec![genesis];
    let mut push = |chain: &mut ChainState, action: Action| {
        let e = chain
            .draft(Signer::Device("d-1".into()), action, 2_000 + chain.seq())
            .sign(d1.signing_key());
        chain.apply(&e, &mut ChainClock::history()).unwrap();
        entries.push(e);
    };
    let epoch = |e: u32| {
        Action::KeyEpochs(KeyCommits {
            user: None,
            machines: vec![(
                "m-1".into(),
                KeyCommit {
                    epoch: e,
                    hash: [e as u8; 32],
                },
            )],
        })
    };
    push(
        &mut chain,
        Action::AddDevice3(DeviceV3 {
            id: "m-1".into(),
            sign_key: keys[0].sign_public(),
            dh_key: keys[0].dh_public(),
            flags: Flags { host: true, admin: false },
        }),
    );
    push(&mut chain, epoch(0));
    for (n, pair) in keys.windows(2).enumerate() {
        let (from, to) = (pair[0], pair[1]);
        let mut r = HostRotation {
            host: "m-1".into(),
            sign_key: to.sign_public(),
            dh_key: to.dh_public(),
            staged_seq: chain.seq(),
            staged_head: chain.head(),
            nonce: [n as u8 + 1; 16],
            assurance: Assurance::Auto,
            old_sig: [0; 64],
            new_sig: [0; 64],
        };
        let body = r.body(account, &from.sign_public(), &from.dh_public());
        r.old_sig = droppen_proto::sig::sign(from.signing_key(), droppen_proto::sig::HOST_ROTATE, &body);
        r.new_sig = droppen_proto::sig::sign(to.signing_key(), droppen_proto::sig::HOST_ROTATE, &body);
        push(&mut chain, Action::RotateHostKey(r));
        push(&mut chain, epoch(n as u32 + 1));
    }
    let mut st = AgentState::enrolling(hub, account, "m-1", droppen_proto::identity::fingerprint(&ak.sign_public()), 5);
    assert!(st.absorb(&entries, now_ms_u64()).error.is_none());
    st.rotation.foreign_ms = Some(6);
    st
}

/// The instance, holding `held`'s seed; the state of `st` saved.
fn instance(name: &str, held: [u8; 32], st: &AgentState) -> (tempfile::TempDir, Paths) {
    let dir = tempfile::tempdir().unwrap();
    let paths = Paths::for_instance(dir.path().to_path_buf(), name);
    let uuid = droppen_instance::identity::ensure(&paths).unwrap().uuid;
    FileSeedStore::for_instance(&AgentFiles::of(&paths))
        .create(&StoredSeed {
            uuid,
            seed: zeroize::Zeroizing::new(held),
        })
        .unwrap();
    st.save(&AgentFiles::of(&paths)).unwrap();
    (dir, paths)
}

/// How the fake hub answers a statement.
#[derive(Clone, Copy, Debug)]
enum Answer {
    Status(u16),
    /// Longer than [`POST_WAIT`].
    Hang,
}

#[derive(Default)]
struct Fake {
    answers: Vec<Answer>,
    posts: Vec<(String, Value, Instant)>,
}

/// A hub answering `POST /v1/rotations/{host}/disputes` in turn (then 200).
async fn hub(answers: Vec<Answer>) -> (Arc<Mutex<Fake>>, String) {
    use axum::extract::{Path as UrlPath, State};
    use axum::http::StatusCode;
    use axum::Json;
    let fake = Arc::new(Mutex::new(Fake { answers, ..Fake::default() }));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let origin = format!("ws://{}", listener.local_addr().unwrap());
    let app = axum::Router::new()
        .route(
            "/v1/rotations/{host}/disputes",
            axum::routing::post(
                |State(fake): State<Arc<Mutex<Fake>>>, UrlPath(host): UrlPath<String>, Json(body): Json<Value>| async move {
                    let answer = {
                        let mut f = fake.lock().unwrap();
                        f.posts.push((host, body, Instant::now()));
                        if f.answers.is_empty() {
                            Answer::Status(200)
                        } else {
                            f.answers.remove(0)
                        }
                    };
                    let status = match answer {
                        Answer::Status(s) => s,
                        Answer::Hang => {
                            tokio::time::sleep(POST_WAIT * 3).await;
                            200
                        }
                    };
                    let body = if status == 200 {
                        json!({"ok": true})
                    } else {
                        json!({"error": "unavailable"})
                    };
                    (StatusCode::from_u16(status).unwrap(), Json(body))
                },
            ),
        )
        .with_state(fake.clone());
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    (fake, origin)
}

async fn until(what: &str, f: impl Fn() -> bool) {
    let deadline = Instant::now() + Duration::from_secs(15);
    while !f() {
        assert!(Instant::now() < deadline, "never: {what}");
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

/// The statement disputes the renewal that retired the key held — however
/// many came after — and verifies with droppen-proto on the chain; none for a
/// key the chain did not retire.
#[test]
fn the_statement_disputes_the_renewal_that_retired_the_key_held() {
    let (k0, k1, k2) = (
        MachineIdentity::from_seed(&[4; 32]),
        MachineIdentity::from_seed(&[5; 32]),
        MachineIdentity::from_seed(&[6; 32]),
    );
    let st = renewed(&[&k0, &k1, &k2], "wss://hub.example");
    let chain = st.chain.as_ref().unwrap();
    let retired = &chain.device_record("m-1").unwrap().retired;
    let (first, later) = (retired[0].until_seq, retired[1].until_seq);
    let s = statement(&st, &k0, 77).expect("K0 was retired");
    assert_eq!((s.seq, s.created_ms, s.host.as_str(), s.account.as_str()), (first, 77, "m-1", "a-1"));
    assert_eq!(s.entry_hash, hex(&chain.hash_at(first).unwrap()));
    assert_eq!(s.new_sign, hex(&k1.sign_public()), "the key that renewal installed, not the latest");
    let sig: [u8; 64] = droppen_base::text::unhex(&s.sig).unwrap().try_into().unwrap();
    assert!(
        chain.verify_rotate_dispute("m-1", first, &sig),
        "it verifies with droppen-proto on the chain"
    );
    assert!(!chain.verify_rotate_dispute("m-1", later, &sig));
    // The holder of K1 disputes the second renewal.
    let second = statement(&st, &k1, 77).unwrap();
    assert_eq!((second.seq, second.new_sign.as_str()), (later, hex(&k2.sign_public()).as_str()));
    // The key now, or one never on the chain: nothing to dispute.
    assert!(statement(&st, &k2, 77).is_none());
    assert!(statement(&st, &MachineIdentity::from_seed(&[9; 32]), 77).is_none());
    assert!(statement(&AgentState::enrolling("wss://hub.example", "a-1", "m-1", [0; 16], 5), &k0, 77).is_none());
}

/// A statement with the same seq from another enrollment
/// (another account, or this instance added again) is another statement —
/// kept beside the first and delivered too, never dropped as a duplicate
/// by its seq; the very same statement again is one; a file in its place
/// that is not it gives way.
#[tokio::test]
async fn statements_of_two_enrollments_with_the_same_seq_are_both_kept_and_delivered() {
    let (k0, k1) = (MachineIdentity::from_seed(&[4; 32]), MachineIdentity::from_seed(&[5; 32]));
    let (k2, k3) = (MachineIdentity::from_seed(&[14; 32]), MachineIdentity::from_seed(&[15; 32]));
    let (fake, origin) = hub(Vec::new()).await;
    let first = renewed_in("a-1", &[&k0, &k1], &origin);
    let (_dir, paths) = instance("disputetwo", [4; 32], &first);
    let files = AgentFiles::of(&paths);
    let a = statement(&first, &k0, now_ms_u64()).unwrap();
    let b = statement(&renewed_in("a-2", &[&k2, &k3], &origin), &k2, now_ms_u64()).unwrap();
    assert_eq!(a.seq, b.seq, "the same place on two chains");
    assert_ne!(a.entry_hash, b.entry_hash);
    assert!(files.keep_dispute(&a).unwrap());
    assert!(files.keep_dispute(&b).unwrap(), "another statement with the same seq: kept too");
    assert!(
        !files.keep_dispute(&a).unwrap() && !files.keep_dispute(&b).unwrap(),
        "the very same ones again: duplicates"
    );
    assert_eq!(files.kept_disputes().len(), 2);
    // Something in its place that is not it (damaged here) gives way.
    droppen_base::fsutil::write_private_reporting_path(&a.path(&files), b"{}").unwrap();
    assert!(files.keep_dispute(&a).unwrap());
    assert_eq!(files.kept_disputes().len(), 2);
    files.deliver_disputes();
    until("both delivered", || files.kept_disputes().is_empty()).await;
    let sigs: Vec<String> = fake
        .lock()
        .unwrap()
        .posts
        .iter()
        .map(|(_, b, _)| b["sig"].as_str().unwrap().to_string())
        .collect();
    assert!(sigs.contains(&a.sig) && sigs.contains(&b.sig), "{sigs:?}");
}

/// Kept before anything is sent, once per renewal; delivered — no session
/// — again after the hub's 5xx and after a timeout, 30 s doubling (here
/// shortened), until it says 200; then noted as `evidence_ms`, the file
/// deleted, and not delivered again.
#[tokio::test]
async fn a_statement_is_delivered_again_until_the_hub_takes_it() {
    let (k0, k1) = (MachineIdentity::from_seed(&[4; 32]), MachineIdentity::from_seed(&[5; 32]));
    let (fake, origin) = hub(vec![Answer::Status(503), Answer::Hang, Answer::Status(500)]).await;
    let st = renewed(&[&k0, &k1], &origin);
    let (_dir, paths) = instance("disputeretry", [4; 32], &st);
    let files = AgentFiles::of(&paths);
    let s = statement(&st, &k0, now_ms_u64()).unwrap();
    let before = crate::dir_syncs();
    assert!(files.keep_dispute(&s).unwrap());
    assert!(crate::dir_syncs() > before, "flushed before it is sent");
    assert!(!files.keep_dispute(&s).unwrap(), "one per renewal");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        assert_eq!(std::fs::metadata(s.path(&files)).unwrap().permissions().mode() & 0o777, 0o600);
    }
    files.deliver_disputes();
    until("taken, and then deleted", || !s.path(&files).exists()).await;
    assert!(files.kept_disputes().is_empty());
    let posts: Vec<(String, Value, Instant)> = fake.lock().unwrap().posts.clone();
    assert_eq!(posts.len(), 4, "503, a timeout, 500, then 200");
    for (host, body, _) in &posts {
        assert_eq!(host, "m-1");
        assert_eq!(body, &json!({"seq": s.seq, "entry_hash": s.entry_hash, "sig": s.sig}));
    }
    // Waited between tries, longer each time.
    let gaps: Vec<Duration> = posts.windows(2).map(|w| w[1].2 - w[0].2).collect();
    assert!(gaps[0] >= RETRY_FIRST, "{gaps:?}");
    assert!(gaps[2] >= RETRY_FIRST * 4, "{gaps:?}");
    assert!(AgentState::load(&files).unwrap().unwrap().rotation.evidence_ms.is_some());
    until("the delivery ends", || !files.delivering_disputes()).await;
    files.deliver_disputes();
    tokio::time::sleep(RETRY_MAX).await;
    assert_eq!(fake.lock().unwrap().posts.len(), 4, "taken: not sent again");
}

/// A process that ends before the hub took it: delivered again at the next
/// start (what `Control::attach` calls), from the file alone.
#[tokio::test]
async fn a_statement_is_delivered_again_after_a_restart() {
    let (k0, k1) = (MachineIdentity::from_seed(&[4; 32]), MachineIdentity::from_seed(&[5; 32]));
    let (fake, origin) = hub(vec![Answer::Status(503); 50]).await;
    let st = renewed(&[&k0, &k1], &origin);
    let (_dir, paths) = instance("disputerestart", [4; 32], &st);
    let files = AgentFiles::of(&paths);
    files.keep_dispute(&statement(&st, &k0, now_ms_u64()).unwrap()).unwrap();
    files.deliver_disputes();
    until("a first try", || !fake.lock().unwrap().posts.is_empty()).await;
    files.stop_dispute_delivery();
    until("the process gone", || !files.delivering_disputes()).await;
    assert!(files.kept_disputes()[0].1.pending());
    // The hub is well again; the next start delivers it.
    fake.lock().unwrap().answers.clear();
    files.deliver_disputes();
    until("taken after the restart", || files.kept_disputes().is_empty()).await;
}

/// 410 `host_removed`: nobody needs it any more — delivering stops, the
/// file goes, never sent again, no evidence noted.
#[tokio::test]
async fn a_removed_host_stops_the_delivery() {
    let (k0, k1) = (MachineIdentity::from_seed(&[4; 32]), MachineIdentity::from_seed(&[5; 32]));
    let (fake, origin) = hub(vec![Answer::Status(503), Answer::Status(410)]).await;
    let st = renewed(&[&k0, &k1], &origin);
    let (_dir, paths) = instance("disputegone", [4; 32], &st);
    let files = AgentFiles::of(&paths);
    files.keep_dispute(&statement(&st, &k0, now_ms_u64()).unwrap()).unwrap();
    files.deliver_disputes();
    until("stopped, and deleted", || files.kept_disputes().is_empty()).await;
    until("the delivery ends", || !files.delivering_disputes()).await;
    files.deliver_disputes();
    tokio::time::sleep(RETRY_MAX * 2).await;
    assert_eq!(fake.lock().unwrap().posts.len(), 2);
    assert!(AgentState::load(&files).unwrap().unwrap().rotation.evidence_ms.is_none());
}

/// The statement needs no seed: "add this device again with a new
/// identity" keeps it, and it is still delivered.
#[tokio::test]
async fn a_statement_outlives_adding_the_device_again() {
    let (k0, k1) = (MachineIdentity::from_seed(&[4; 32]), MachineIdentity::from_seed(&[5; 32]));
    let (fake, origin) = hub(vec![Answer::Status(503); 50]).await;
    let st = renewed(&[&k0, &k1], &origin);
    let (_dir, paths) = instance("disputefresh", [4; 32], &st);
    let files = AgentFiles::of(&paths);
    let s = statement(&st, &k0, now_ms_u64()).unwrap();
    files.keep_dispute(&s).unwrap();
    let fresh = crate::rotation::re_enroll_fresh(&paths, 99).unwrap();
    assert_ne!(fresh.sign_public(), k0.sign_public());
    assert!(!files.has_state(), "the enrollment is forgotten");
    assert_eq!(files.kept_disputes(), vec![(s.path(&files), s.clone())], "the statement is not");
    fake.lock().unwrap().answers.clear();
    files.deliver_disputes();
    until("taken", || files.kept_disputes().is_empty()).await;
    assert_eq!(fake.lock().unwrap().posts[0].1["sig"], json!(s.sig));
}
