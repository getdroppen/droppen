use super::*;
use droppen_proto::chain::{Accept, Action, ChainClock, Flags, KeyCommit, KeyCommits, Signer};
use droppen_proto::keys::DhKeypair;
use droppen_proto::wrap::{encode_host_key_mail, seal_host_key};

/// An account: admin `d-a`; hosts `m-me` (this computer, not an admin),
/// `m-2` (its key epoch 0 committed as `[0x22; 32]`) and `m-3` (epoch 0
/// as `[0x33; 32]`); `m-2` accepts every device.
struct Account {
    state: ChainState,
    admin: (ed25519_dalek::SigningKey, DhKeypair),
    me: MachineIdentity,
}

fn sk(b: u8) -> ed25519_dalek::SigningKey {
    ed25519_dalek::SigningKey::from_bytes(&[b; 32])
}

fn commit(host: &str, epoch: u32, key: &[u8; 32]) -> Action {
    Action::KeyEpochs(KeyCommits {
        user: None,
        machines: vec![(
            host.into(),
            KeyCommit {
                epoch,
                hash: droppen_proto::chain::machine_key_commit("a-1", host, epoch, key),
            },
        )],
    })
}

fn account() -> Account {
    let ak = sk(1);
    let admin = (sk(2), DhKeypair::from_secret([3; 32]));
    let device = |id: &str, sign: &ed25519_dalek::SigningKey, dh: [u8; 32], host: bool, admin: bool| droppen_proto::chain::DeviceV3 {
        id: id.into(),
        sign_key: sign.verifying_key().to_bytes(),
        dh_key: dh,
        flags: Flags { host, admin },
    };
    let genesis = droppen_proto::chain::genesis3_draft(
        "a-1",
        ak.verifying_key().to_bytes(),
        device("d-a", &admin.0, admin.1.public(), false, true),
        None,
        1,
    )
    .sign(&ak);
    let mut clock = ChainClock::history();
    let mut state = ChainState::genesis(&genesis, None).unwrap();
    let me = MachineIdentity::from_seed(&[9; 32]);
    let m2 = MachineIdentity::from_seed(&[10; 32]);
    let m3 = MachineIdentity::from_seed(&[11; 32]);
    let mut push = |state: &mut ChainState, action: Action| {
        let e = state.draft(Signer::Device("d-a".into()), action, 2 + state.seq()).sign(&admin.0);
        state.apply(&e, &mut clock).unwrap();
    };
    for (id, m, key) in [("m-me", &me, [0x11; 32]), ("m-2", &m2, [0x22; 32]), ("m-3", &m3, [0x33; 32])] {
        push(&mut state, Action::AddDevice3(device(id, m.signing_key(), m.dh_public(), true, false)));
        push(&mut state, commit(id, 0, &key));
    }
    push(
        &mut state,
        Action::SetAccept {
            host: "m-2".into(),
            from: Accept::All,
        },
    );
    Account { state, admin, me }
}

fn mail(a: &Account, sender: &str, sender_dh: &DhKeypair, host: &str, epoch: u32, key: &[u8; 32]) -> Mail {
    let ctx = HostKeyContext {
        account: "a-1".into(),
        sender: sender.into(),
        recipient: "m-me".into(),
        host: host.into(),
        epoch,
    };
    let sealed = seal_host_key(sender_dh, &a.me.dh_public(), &ctx, key, &mut rand::rngs::OsRng).unwrap();
    Mail {
        id: 1,
        sender: sender.into(),
        purpose: wrap::MAIL_HOST_KEY,
        epoch,
        sealed: encode_host_key_mail(host, &sealed),
    }
}

#[test]
fn a_host_key_is_kept_only_from_an_admin_as_committed_for_a_host_that_accepts_this_device() {
    let a = account();
    let judge = |m: &Mail| judge(&a.state, "a-1", "m-me", a.me.dh(), m);
    // The admin seals m-2's epoch 0: kept.
    match judge(&mail(&a, "d-a", &a.admin.1, "m-2", 0, &[0x22; 32])) {
        Verdict::Keep { host, epoch, key } => assert_eq!((host.as_str(), epoch, key.as_slice()), ("m-2", 0, &[0x22; 32][..])),
        other => panic!("{other:?}"),
    }
    // Another key than the committed one: dropped.
    assert!(matches!(judge(&mail(&a, "d-a", &a.admin.1, "m-2", 0, &[0x99; 32])), Verdict::Drop(_)));
    // m-3 does not accept this device: dropped, even from the admin (D2).
    assert!(matches!(judge(&mail(&a, "d-a", &a.admin.1, "m-3", 0, &[0x33; 32])), Verdict::Drop(_)));
    // From a host (not an admin): dropped.
    let m3 = MachineIdentity::from_seed(&[11; 32]);
    assert!(matches!(judge(&mail(&a, "m-3", m3.dh(), "m-2", 0, &[0x22; 32])), Verdict::Drop(_)));
    // An epoch the chain has not committed yet, or a sender it does not know yet: later.
    assert_eq!(judge(&mail(&a, "d-a", &a.admin.1, "m-2", 1, &[0x23; 32])), Verdict::Later);
    assert_eq!(judge(&mail(&a, "d-new", &a.admin.1, "m-2", 0, &[0x22; 32])), Verdict::Later);
    assert_eq!(judge(&mail(&a, "d-a", &a.admin.1, "m-9", 0, &[0x22; 32])), Verdict::Later);
    // Any other purpose: dropped unread (a user key never comes to a device that manages nothing).
    for purpose in [wrap::MAIL_USER_KEY, wrap::MAIL_PAIRING, wrap::MAIL_KEY_REQUEST, 200] {
        let m = Mail {
            purpose,
            ..mail(&a, "d-a", &a.admin.1, "m-2", 0, &[0x22; 32])
        };
        assert!(matches!(judge(&m), Verdict::Drop(_)), "purpose {purpose}");
    }
}

#[test]
fn gaps_are_the_newest_epochs_of_the_hosts_that_accept_this_device() {
    let a = account();
    let dir = tempfile::tempdir().unwrap();
    let paths = Paths::for_instance(dir.path().to_path_buf(), "gaps");
    let mut keys = HostKeys::load(&paths, "a-1", "m-me").unwrap();
    assert_eq!(
        gaps(&a.state, "m-me", &keys),
        vec![("m-2".to_string(), 0)],
        "m-3 does not accept it; never itself"
    );
    keys.put("m-2", 0, &[0x22; 32]).unwrap();
    assert!(gaps(&a.state, "m-me", &keys).is_empty());
}

/// S1-5: the copies task follows only hosts that accept this device
/// (D2) and whose keys it holds — never itself, whatever keys it is handed.
#[test]
fn only_hosts_that_accept_this_device_and_whose_keys_are_held_are_followed() {
    let a = account();
    let view = View {
        hub: "wss://hub.example".into(),
        account: "a-1".into(),
        me: "m-me".into(),
        chain: a.state.clone(),
    };
    let keys = |e: u32, k: u8| super::super::copies::Keys(vec![(e, [k; 32])]);
    let ring = super::super::copies::KeyRing {
        account: "a-1".into(),
        device: "m-me".into(),
        hosts: [("m-me", keys(0, 1)), ("m-2", keys(0, 0x22)), ("m-3", keys(0, 0x33))]
            .into_iter()
            .map(|(h, k)| (h.to_string(), k))
            .collect(),
    };
    let followed = super::super::copies::followed(&view, &ring);
    assert_eq!(followed.iter().map(|h| h.id.as_str()).collect::<Vec<_>>(), vec!["m-2"]);
    assert_eq!(followed[0].machine_key, MachineIdentity::from_seed(&[10; 32]).sign_public());
    // No keys of it: not followed either.
    let empty = super::super::copies::KeyRing {
        hosts: Default::default(),
        ..ring.clone()
    };
    assert!(super::super::copies::followed(&view, &empty).is_empty());
}

#[test]
fn a_verdict_never_prints_its_key() {
    let keep = Verdict::Keep {
        host: "m-2".into(),
        epoch: 3,
        key: zeroize::Zeroizing::new(vec![0xab; 32]),
    };
    let printed = format!("{keep:?}");
    assert!(printed.contains("m-2") && printed.contains("[redacted]"), "{printed}");
    assert!(!printed.contains("171") && !printed.to_lowercase().contains("abab"), "{printed}");
}

/// Security re-review of S1-4, 2: requests about the same gap back off —
/// 10 minutes, then an hour, then six hours — and a changed gap starts
/// again, never sooner than the first step after any request.
#[test]
fn key_requests_back_off_per_gap() {
    let m = 60_000u64;
    let t = Timing {
        gap_every: GAP_EVERY,
        idle_every: IDLE_EVERY,
        ask_after: ASK_AFTER,
        ask_backoff: ASK_BACKOFF,
    };
    let gap = "m-2/1";
    assert_eq!(ask_due(10_000, 0, (None, "", 0), gap, &t), None, "the admin's own delivery comes first");
    assert_eq!(ask_due(20_000, 0, (None, "", 0), gap, &t), Some(1));
    let at = 1_000_000;
    let next = |tries: u32, after: u64| ask_due(at + after, 0, (Some(at), gap, tries), gap, &t);
    assert_eq!(next(1, 10 * m - 1), None);
    assert_eq!(next(1, 10 * m), Some(2));
    assert_eq!(next(2, 60 * m - 1), None);
    assert_eq!(next(2, 60 * m), Some(3));
    assert_eq!(next(3, 360 * m - 1), None);
    assert_eq!(next(3, 360 * m), Some(4));
    assert_eq!(next(9, 360 * m), Some(10), "six hours from then on");
    // A day of a gap nobody answers: a handful of requests, not 144.
    let (mut now, mut tries, mut asked, mut count) = (at, 0u32, None, 0);
    while now < at + 24 * 60 * m {
        if let Some(n) = ask_due(now, 0, (asked, gap, tries), gap, &t) {
            tries = n;
            asked = Some(now);
            count += 1;
        }
        now += 5_000;
    }
    assert_eq!(count, 6, "at 0, 10 min, 1 h 10, 7 h 10, 13 h 10, 19 h 10");
    // Another gap (the epoch moved): asked again — but not within the first step of the last request.
    assert_eq!(ask_due(at + 5 * m, 0, (Some(at), gap, 5), "m-2/2", &t), None);
    assert_eq!(ask_due(at + 10 * m, 0, (Some(at), gap, 5), "m-2/2", &t), Some(1));
    // A clock that went back is not a reason to stay silent for good.
    assert_eq!(ask_due(at, 0, (Some(at + 600 * m), gap, 3), gap, &t), Some(4));
    assert_eq!(gap_name(&[("m-2".into(), 1), ("m-3".into(), 4)]), "m-2/1,m-3/4");
}

#[test]
fn ua_label_allowlist_accepts_only_known_device_and_browser_words() {
    assert_eq!(ua_label_of("Mac · Chrome"), Some("Mac · Chrome"));
    assert_eq!(ua_label_of("iPhone · Safari"), Some("iPhone · Safari"));
    assert_eq!(ua_label_of("Android · Samsung Internet"), Some("Android · Samsung Internet"));
    assert_eq!(ua_label_of("iPad"), Some("iPad"));
    assert_eq!(ua_label_of("Firefox"), Some("Firefox"));
    assert_eq!(ua_label_of(""), None);
    assert_eq!(ua_label_of("Click here to remove your Mac"), None);
    assert_eq!(ua_label_of("Mac · Chrome · extra"), None);
    assert_eq!(ua_label_of("Chrome · Mac"), None);
}

#[test]
fn refresh_me_device_names_rebuilds_trusted_browsers_skips_untrusted_and_keeps_hosts() {
    let mut a = account();
    let rk = sk(35);
    let d2 = MachineIdentity::from_seed(&[32; 32]);
    let rec = MachineIdentity::from_seed(&[34; 32]);
    let mut clock = ChainClock::history();
    let set_rk = a
        .state
        .draft(
            Signer::Device("d-a".into()),
            Action::SetRecoveryKey(Some(droppen_proto::chain::RecoveryKey::new(
                &rk,
                a.state.account(),
                &a.state.account_key(),
            ))),
            100,
        )
        .sign(&a.admin.0);
    a.state.apply(&set_rk, &mut clock).unwrap();
    let add_d2 = a
        .state
        .draft(
            Signer::Device("d-a".into()),
            Action::AddDevice3(droppen_proto::chain::DeviceV3 {
                id: "d-2".into(),
                sign_key: d2.sign_public(),
                dh_key: d2.dh_public(),
                flags: Flags { host: false, admin: true },
            }),
            101,
        )
        .sign(&a.admin.0);
    a.state.apply(&add_d2, &mut clock).unwrap();
    let pending_rec = a
        .state
        .draft(
            Signer::Recovery,
            Action::RecoveryJoin3(droppen_proto::chain::DeviceV3 {
                id: "d-pending".into(),
                sign_key: rec.sign_public(),
                dh_key: rec.dh_public(),
                flags: Flags { host: false, admin: true },
            }),
            102,
        )
        .sign(&rk);
    a.state.apply(&pending_rec, &mut clock).unwrap();

    let stop_m3 = a
        .state
        .draft(
            Signer::Device("d-a".into()),
            Action::SetHost {
                id: "m-3".into(),
                host: false,
            },
            103,
        )
        .sign(&a.admin.0);
    a.state.apply(&stop_m3, &mut clock).unwrap();
    assert!(!a.state.device_record("m-3").unwrap().host);
    assert!(a.state.device_record("m-3").unwrap().ran_ai);

    let d3 = MachineIdentity::from_seed(&[36; 32]);
    let add_d3_by_d2 = a
        .state
        .draft(
            Signer::Device("d-2".into()),
            Action::AddDevice3(droppen_proto::chain::DeviceV3 {
                id: "d-3".into(),
                sign_key: d3.sign_public(),
                dh_key: d3.dh_public(),
                flags: Flags { host: false, admin: true },
            }),
            104,
        )
        .sign(d2.signing_key());
    a.state.apply(&add_d3_by_d2, &mut clock).unwrap();
    let remove_d2 = a
        .state
        .draft(Signer::Device("d-a".into()), Action::RemoveDevice3("d-2".into()), 105)
        .sign(&a.admin.0);
    a.state.apply(&remove_d2, &mut clock).unwrap();
    assert_eq!(a.state.device_record("d-2").unwrap().status, DeviceStatus::Removed);
    assert!(device_may_be_named(&a.state, "d-2"), "removed trusted adder keeps its name");
    assert!(
        device_may_be_named(&a.state, "d-3"),
        "R3: device added by a later-removed trusted adder stays trusted by history"
    );

    let store = Mutex::new(BTreeMap::from([
        ("m-2".to_string(), "Studio Mac".to_string()),
        ("m-3".to_string(), "Retired Studio".to_string()),
        ("d-stale".to_string(), "Windows · Edge".to_string()),
    ]));
    let devices = vec![
        serde_json::json!({"id": "d-a", "ua_label": "Mac · Safari"}),
        serde_json::json!({"id": "d-2", "ua_label": "iPhone · Safari"}),
        serde_json::json!({"id": "d-3", "ua_label": "iPad · Safari"}),
        serde_json::json!({"id": "m-2", "ua_label": "Mac · Chrome"}),
        serde_json::json!({"id": "m-3", "ua_label": "Linux · Chrome"}),
        serde_json::json!({"id": "d-pending", "ua_label": "Windows · Firefox"}),
        serde_json::json!({"id": "d-offchain", "ua_label": "Linux · Chrome"}),
    ];
    refresh_me_device_names(&store, &a.state, &devices);
    let got = store.lock().unwrap().clone();
    assert_eq!(got.get("d-a").map(String::as_str), Some("Mac · Safari"));
    assert_eq!(got.get("d-2").map(String::as_str), Some("iPhone · Safari"));
    assert_eq!(got.get("d-3").map(String::as_str), Some("iPad · Safari"));
    assert_eq!(
        got.get("m-2").map(String::as_str),
        Some("Studio Mac"),
        "cached host name preserved, never overwritten by ua_label"
    );
    assert_eq!(
        got.get("m-3").map(String::as_str),
        Some("Retired Studio"),
        "N1: stopped host (ran_ai=true) keeps its cached name across /v1/me polls"
    );
    assert!(!got.contains_key("d-stale"), "stale browser entry rebuilt out so cache cannot wedge");
    assert!(!got.contains_key("d-pending"), "pending device never cached");
    assert!(!got.contains_key("d-offchain"), "off-chain device never cached");
}
