use super::*;
use droppen_proto::record::{FMT_FEED_V1, FMT_INDEX_V1, FMT_STATUS_V1};
use serde_json::json;

/// An agent state that is not enrolled yet (`AgentState::enrolling`
/// before it absorbs a chain): the device role sees no enrollment.
struct Unenrolled;

impl Enrollment for Unenrolled {
    fn view(&self) -> Option<View> {
        None
    }
}

#[test]
fn keys_say_their_epochs_and_nothing_else() {
    let keys = Keys(vec![(0, [0x42; 32]), (3, [0x43; 32])]);
    let shown = format!("{keys:?}");
    assert_eq!(shown, "[0, 3]");
    assert!(!shown.contains("66"));
}

#[test]
fn a_fold_takes_bodies_of_its_own_format_only() {
    let index = (
        FMT_INDEX_V1,
        br#"{"upserts":[{"source":"claude","id":"a"}],"removed":[],"asOf":5}"#.to_vec(),
    );
    let mut fold = Fold::empty(Kind::Index);
    fold.apply(&index).unwrap();
    let state = fold.to_json();
    let back = Fold::restore(Kind::Index, &state).unwrap();
    let Fold::Index(copy) = back else { panic!() };
    assert_eq!((copy.rows.len(), copy.as_of), (1, Some(5)));
    let mut status = Fold::empty(Kind::Status);
    assert!(status.apply(&index).is_err(), "an index body on a status stream");
    status.apply(&(FMT_STATUS_V1, br#"{"asOf":1,"os":{"name":"macos"}}"#.to_vec())).unwrap();
    status.apply(&(FMT_STATUS_V1, br#"{"asOf":2}"#.to_vec())).unwrap();
    assert_eq!(status.to_json(), r#"{"asOf":2}"#, "the newest status replaces the last");
    let mut feed = Fold::empty(Kind::Session);
    feed.apply(&(FMT_FEED_V1, br#"{"fromIndex":0,"items":[{"t":1}],"endIndex":1}"#.to_vec()))
        .unwrap();
    assert!(
        feed.apply(&(FMT_FEED_V1, br#"{"fromIndex":5,"items":[],"endIndex":5}"#.to_vec()))
            .is_err(),
        "a body past the items held"
    );
}

/// F3: a session's size is counted as it is folded: past
/// [`MAX_SESSION_BYTES`] it stops, before the whole copy is built.
#[test]
fn a_session_too_large_to_keep_is_stopped_while_it_is_folded() {
    let mut feed = Fold::empty(Kind::Session);
    let line = "x".repeat(64 * 1024);
    let mut from = 0usize;
    let mut stopped = None;
    for round in 0..200 {
        let items: Vec<Value> = (0..4).map(|_| json!({"text": line})).collect();
        let body = json!({"fromIndex": from, "items": items, "endIndex": from + 4}).to_string();
        from += 4;
        match feed.apply(&(FMT_FEED_V1, body.into_bytes())) {
            Ok(()) => {}
            Err(e) => {
                stopped = Some((round, e));
                break;
            }
        }
    }
    let (round, error) = stopped.expect("stopped");
    assert_eq!(error, FoldError::TooLarge);
    assert!(round < 40, "stopped right past 8 MiB (round {round})");
    // Replace-from shrinks what is counted: a copy that starts over is small again.
    let Fold::Feed(_, sizes) = &feed else { panic!() };
    assert!(sizes.iter().sum::<usize>() > MAX_SESSION_BYTES);
    feed.apply(&(FMT_FEED_V1, br#"{"fromIndex":0,"items":[{"t":1}],"endIndex":1}"#.to_vec()))
        .unwrap();
    let Fold::Feed(copy, sizes) = &feed else { panic!() };
    assert_eq!((copy.items.len(), sizes.len()), (1, 1));
}

/// A connection's state for tests: a store under `paths`, following `hosts`.
pub(super) fn live(paths: &Paths, hosts: &[&str]) -> (Copies, Live) {
    use droppen_proto::chain::{ChainState, DeviceV3, Flags};
    let ak = ed25519_dalek::SigningKey::from_bytes(&[1; 32]);
    let admin = ed25519_dalek::SigningKey::from_bytes(&[2; 32]);
    let genesis = droppen_proto::chain::genesis3_draft(
        "a-1",
        ak.verifying_key().to_bytes(),
        DeviceV3 {
            id: "d-a".into(),
            sign_key: admin.verifying_key().to_bytes(),
            dh_key: [3; 32],
            flags: Flags { host: false, admin: true },
        },
        None,
        1,
    )
    .sign(&ak);
    let chain = ChainState::genesis(&genesis, None).unwrap();
    let env = Env {
        paths: paths.clone(),
        identity: Arc::new(MachineIdentity::from_seed(&[9; 32])),
        enrollment: Arc::new(Unenrolled),
        switch: super::super::TestSwitch::on(),
        chain: watch::channel(0).1,
        keys: watch::channel(None).1,
        nudge: Arc::default(),
        cancel: CancellationToken::new(),
        status: Arc::default(),
        live: LiveCopies::new(),
        resync: None,
        may_sign_in: None,
    };
    env.live.set_hosts(&hosts.iter().map(|h| h.to_string()).collect::<Vec<_>>());
    env.live.set_signers(&hosts.iter().map(|h| (h.to_string(), [7; 32])).collect::<Vec<_>>());
    let c = Copies {
        store: Some(CopyStore::open(paths, "a-1", "m-me", Box::new(|| true)).unwrap()),
        interest: env.live.interest(),
        env,
        backoff: Backoff::new(BACKOFF_MIN, BACKOFF_MAX, STABLE_AFTER),
        quiet_until: None,
        parked: None,
        session: None,
        failures: HashMap::new(),
        too_large: HashSet::new(),
        http: None,
    };
    let link = Link::spawn(
        futures_util::sink::drain(),
        futures_util::stream::pending::<Result<tokio_tungstenite::tungstenite::Message, tokio_tungstenite::tungstenite::Error>>(),
        "/v1/client",
    );
    let (tx, rx) = mpsc::unbounded_channel();
    let live = Live {
        view: View {
            hub: "ws://127.0.0.1:1".into(),
            account: "a-1".into(),
            me: "m-me".into(),
            chain,
        },
        hosts: hosts
            .iter()
            .map(|id| Host {
                id: id.to_string(),
                machine_key: [7; 32],
                retired: Vec::new(),
                first_key: [7; 32],
                keys: Keys(vec![(0, [8; 32])]),
            })
            .collect(),
        link: Arc::new(link),
        pages: PageSource {
            http: {
                droppen_base::outbound::plain_client(None).expect("a client")
            },
            hub: HubUrl::parse("ws://127.0.0.1:1").unwrap(),
            token: Arc::default(),
        },
        tx,
        rx,
        subs: HashMap::new(),
        exists: HashMap::new(),
        stored: HashMap::new(),
        indexes: BTreeMap::new(),
        pending: HashMap::new(),
        written: HashMap::new(),
        touches: HashMap::new(),
        online: BTreeMap::new(),
        reported: None,
    };
    (c, live)
}

/// Host identity renewal (the hub phase's constraint): while this
/// computer's renewal is pending the hub suspends its device role —
/// `rotation_pending` on `/v1/session` or `/v1/client`. Not a removal:
/// nothing is deleted, nothing goes quiet for an hour. Parked — no connection
/// on the back-off — until the chain moves (R6 review).
#[tokio::test]
async fn a_suspended_device_role_is_parked_until_the_chain_moves_not_taken_for_a_removal() {
    let dir = tempfile::tempdir().unwrap();
    let paths = Paths::for_instance(dir.path().to_path_buf(), "pendingtest");
    let (mut c, live) = live(&paths, &["m-2"]);
    let (bump, chain) = watch::channel(3u64);
    c.env.chain = chain;
    let wait = c.refused(&live.view, "rotation_pending");
    assert!(wait <= IDLE_EVERY, "{wait:?}");
    let quiet = c.quiet_until.expect("parked");
    assert!(
        quiet > droppen_base::time::now_ms_u64() + REFUSED_EVERY.as_millis() as u64 - 60_000
            && quiet < droppen_base::time::now_ms_u64() + REMOVED_EVERY.as_millis() as u64
    );
    assert_eq!(c.parked, Some(3));
    assert!(super::super::store::path(&paths).exists(), "the copies stay");
    assert!(c.store.is_some());
    assert!(c
        .env
        .status
        .lock()
        .unwrap()
        .error
        .as_deref()
        .is_some_and(|e| e.contains("rotation_pending")));
    // Woken, the chain where it was: still parked.
    c.unpark_if_moved();
    assert!(c.quiet_until.is_some() && c.parked.is_some());
    // The chain moved (the renewal written, say): the quiet ends.
    bump.send_modify(|v| *v += 1);
    c.unpark_if_moved();
    assert!(c.quiet_until.is_none() && c.parked.is_none());
}

/// R6 review: a stored cursor resumes under exactly the key recorded with
/// it in `copies.db` — a key the host held — and not under whichever of
/// its retired keys happens to verify; one that does not is read again
/// from the start (under its floor only when that key signed it).
#[test]
fn a_stored_cursor_resumes_only_under_the_key_it_was_stored_under() {
    let (old, new) = (
        ed25519_dalek::SigningKey::from_bytes(&[7; 32]),
        ed25519_dalek::SigningKey::from_bytes(&[8; 32]),
    );
    let (old_key, new_key) = (old.verifying_key().to_bytes(), new.verifying_key().to_bytes());
    let want = want("m-2", "s");
    let head = droppen_proto::record::StreamHead {
        stream: want.stream,
        next_seq: 4,
        epoch: 0,
        link: [5; 32],
        time_ms: 1_700_000_000_000,
    }
    .sign(&old);
    let mut copy = Fold::empty(Kind::Session);
    copy.apply(&(FMT_FEED_V1, br#"{"fromIndex":0,"items":[{"t":1}],"endIndex":1}"#.to_vec()))
        .unwrap();
    let state = copy.to_json();
    assert!(Fold::restore(Kind::Session, &state).is_some());
    let keys = Keys(vec![(0, [3; 32])]);
    let resume = |head: &SignedHead, head_key| Start::Resume {
        head: head.clone(),
        state: state.clone(),
        head_key,
    };
    // Stored under the key the host held then, renewed since: resumed.
    let (f, fold) = started(&want, new_key, &[old_key], &keys, resume(&head, old_key));
    assert_eq!(f.from_seq(), 4);
    assert!(matches!(fold, Fold::Feed(ref copy, _) if copy.items.len() == 1));
    // Recorded under the key now but signed by the old one: read again
    // from the start, no floor.
    let (f, fold) = started(&want, new_key, &[old_key], &keys, resume(&head, new_key));
    assert_eq!((f.from_seq(), f.floor()), (0, None));
    assert!(matches!(fold, Fold::Feed(ref copy, _) if copy.items.is_empty()));
    // Recorded under a key the chain does not say the host held.
    let (f, _) = started(&want, new_key, &[], &keys, resume(&head, old_key));
    assert_eq!((f.from_seq(), f.floor()), (0, None));
    // A copy that does not restore: from the start, under the cursor's floor.
    let broken = Start::Resume {
        head: head.clone(),
        state: "not json".into(),
        head_key: old_key,
    };
    let (f, _) = started(&want, new_key, &[old_key], &keys, broken);
    assert_eq!((f.from_seq(), f.floor().map(|fl| fl.next_seq)), (0, Some(4)));

    // A row from before `copies.db` kept the key (no `head_key`): every
    // such row was verified before any renewal, so under the key the host
    // joined with — and resumes under that one after a renewal, never
    // under any other of its retired keys.
    let later = ed25519_dalek::SigningKey::from_bytes(&[9; 32]);
    let later_key = later.verifying_key().to_bytes();
    let host = |machine_key, retired: Vec<[u8; 32]>| Host {
        id: "m-2".into(),
        machine_key,
        first_key: retired.first().copied().unwrap_or(machine_key),
        retired,
        keys: keys.clone(),
    };
    let never_renewed = host(old_key, Vec::new());
    assert_eq!(resume_key(&never_renewed, None), old_key, "the key now is the one it joined with");
    assert_eq!(resume_key(&never_renewed, Some(new_key)), new_key, "a recorded key is the one");
    // Renewed once since (old → new): the legacy row still resumes.
    let renewed = host(new_key, vec![old_key]);
    let (f, fold) = started(&want, new_key, &renewed.retired, &keys, resume(&head, resume_key(&renewed, None)));
    assert_eq!(f.from_seq(), 4, "still resumes after the renewal");
    assert!(matches!(fold, Fold::Feed(ref copy, _) if copy.items.len() == 1));
    // Renewed twice (old → later → new): a legacy row whose head the
    // later retired key signed is refused — read again from the start.
    let twice = host(new_key, vec![old_key, later_key]);
    assert_eq!(resume_key(&twice, None), old_key);
    let by_later = droppen_proto::record::StreamHead {
        stream: want.stream,
        next_seq: 6,
        epoch: 0,
        link: [5; 32],
        time_ms: 1_700_000_000_000,
    }
    .sign(&later);
    let (f, fold) = started(&want, new_key, &twice.retired, &keys, resume(&by_later, resume_key(&twice, None)));
    assert_eq!((f.from_seq(), f.floor()), (0, None), "not under a later retired key");
    assert!(matches!(fold, Fold::Feed(ref copy, _) if copy.items.is_empty()));
    // …while the same head, recorded with its key, resumes.
    let (f, _) = started(
        &want,
        new_key,
        &twice.retired,
        &keys,
        resume(&by_later, resume_key(&twice, Some(later_key))),
    );
    assert_eq!(f.from_seq(), 6);
}

/// Final review of the agent's renewal: a copy resumed from a position
/// its host signed before renewing its key, and told before the host
/// signs anything newer (caught up at once), is kept with the key that
/// signed that position — not the host's key now, which its task checks
/// new heads under. So the next resume takes it again, floor and all,
/// instead of refusing it and reading the stream again from the start
/// with no floor.
#[tokio::test]
async fn a_position_resumed_from_before_a_renewal_is_kept_with_the_key_that_signed_it() {
    let dir = tempfile::tempdir().unwrap();
    let paths = Paths::for_instance(dir.path().to_path_buf(), "resumekey");
    let (mut c, mut live) = live(&paths, &["m-2"]);
    let (old, new) = (
        ed25519_dalek::SigningKey::from_bytes(&[7; 32]),
        ed25519_dalek::SigningKey::from_bytes(&[8; 32]),
    );
    let (old_key, new_key) = (old.verifying_key().to_bytes(), new.verifying_key().to_bytes());
    // m-2 renewed old → new since its position was stored.
    live.hosts[0].machine_key = new_key;
    live.hosts[0].retired = vec![old_key];
    live.hosts[0].first_key = old_key;
    let w = want("m-2", "s");
    live.subs.insert(
        w.stream,
        Sub {
            want: w.clone(),
            stop: CancellationToken::new(),
        },
    );
    let head = droppen_proto::record::StreamHead {
        stream: w.stream,
        next_seq: 4,
        epoch: 0,
        link: [5; 32],
        time_ms: 1_700_000_000_000,
    }
    .sign(&old);
    let mut copy = Fold::empty(Kind::Session);
    copy.apply(&(FMT_FEED_V1, br#"{"fromIndex":0,"items":[{"t":1}],"endIndex":1}"#.to_vec()))
        .unwrap();
    // Where the copy's task starts: as `replan` starts it from a stored row.
    let start = |live: &Live, row: Row| {
        let host = &live.hosts[0];
        let start = Start::Resume {
            head: row.head.expect("a cursor"),
            state: row.state.expect("a copy"),
            head_key: resume_key(host, row.head_key),
        };
        started(&w, host.machine_key, &host.retired, &host.keys, start)
    };
    let stored = Row {
        host: "m-2".into(),
        kind: Kind::Session,
        name: "s".into(),
        stream: w.stream,
        epoch: 0,
        head: Some(head.clone()),
        head_key: Some(old_key),
        state: Some(copy.to_json()),
        too_large: false,
        updated_ms: 1,
    };
    let (f, fold) = start(&live, stored);
    assert_eq!(
        (f.from_seq(), f.floor().map(|fl| fl.next_seq)),
        (4, Some(4)),
        "resumed from the stored position"
    );
    // Caught up at once: the task tells the copy, at the stored position,
    // under the host's key now — and it is written.
    live.on_update_from(&mut c, Some(new_key), Update::State(Box::new(copied(&w, &f, fold.to_json(), None))))
        .ok()
        .unwrap();
    live.flush(&mut c, true).ok().unwrap();
    let row = c.store.as_ref().unwrap().row("m-2", Kind::Session, "s").unwrap().expect("written");
    assert_eq!(row.head.as_ref(), Some(&head));
    // The next resume: from where it was, its floor kept.
    let (g, fold) = start(&live, row.clone());
    assert_eq!(
        (g.from_seq(), g.floor().map(|fl| fl.next_seq)),
        (4, Some(4)),
        "the next resume refused the position and dropped its floor (kept as the new key's: {})",
        row.head_key == Some(new_key)
    );
    assert!(matches!(fold, Fold::Feed(ref copy, _) if copy.items.len() == 1));
    assert_eq!(row.head_key, Some(old_key));
}

/// R6 review (the outbound direction of the pause overlay, §3.4 rule
/// 10): another host, m-2, pausing THIS computer's control of it — a
/// renewal pause removing m-2←m-me — stops this computer's device role
/// using m-2: the copies task no longer follows it, and the controller
/// neither asks for its keys nor counts it among the hosts that accept
/// it. Ending the pause gives it back.
#[test]
fn a_pause_of_this_computers_control_stops_its_device_role_until_it_ends() {
    use droppen_proto::chain::{Accept, Action, ChainClock, ChainState, DeviceV3, Flags, KeyCommit, KeyCommits, PausePhase, Signer};
    let ak = ed25519_dalek::SigningKey::from_bytes(&[1; 32]);
    let admin = MachineIdentity::from_seed(&[2; 32]);
    let genesis = droppen_proto::chain::genesis3_draft(
        "a-1",
        ak.verifying_key().to_bytes(),
        DeviceV3 {
            id: "d-a".into(),
            sign_key: admin.sign_public(),
            dh_key: admin.dh_public(),
            flags: Flags { host: false, admin: true },
        },
        None,
        1,
    )
    .sign(&ak);
    let mut chain = ChainState::genesis(&genesis, None).unwrap();
    let push = |chain: &mut ChainState, action: Action| {
        let e = chain
            .draft(Signer::Device("d-a".into()), action, 100 + chain.seq())
            .sign(admin.signing_key());
        chain.apply(&e, &mut ChainClock::history()).unwrap();
    };
    for (id, seed) in [("m-me", 19u8), ("m-2", 20u8)] {
        let k = MachineIdentity::from_seed(&[seed; 32]);
        push(
            &mut chain,
            Action::AddDevice3(DeviceV3 {
                id: id.into(),
                sign_key: k.sign_public(),
                dh_key: k.dh_public(),
                flags: Flags { host: true, admin: false },
            }),
        );
        push(
            &mut chain,
            Action::KeyEpochs(KeyCommits {
                user: None,
                machines: vec![(id.into(), KeyCommit { epoch: 0, hash: [0; 32] })],
            }),
        );
    }
    push(
        &mut chain,
        Action::SetAccept {
            host: "m-2".into(),
            from: Accept::Devices(vec!["m-me".into()]),
        },
    );
    let ring = KeyRing {
        account: "a-1".into(),
        device: "m-me".into(),
        hosts: BTreeMap::from([("m-2".to_string(), Keys(vec![(0, [8; 32])]))]),
    };
    let dir = tempfile::tempdir().unwrap();
    let paths = Paths::for_instance(dir.path().to_path_buf(), "pauseout");
    let keys = super::super::keys::HostKeys::load(&paths, "a-1", "m-me").unwrap();
    let uses = |chain: &ChainState| {
        let view = View {
            hub: "ws://127.0.0.1:1".into(),
            account: "a-1".into(),
            me: "m-me".into(),
            chain: chain.clone(),
        };
        let followed: Vec<String> = followed(&view, &ring).into_iter().map(|h| h.id).collect();
        let asked: Vec<String> = super::super::controller::gaps(chain, "m-me", &keys).into_iter().map(|(h, _)| h).collect();
        (followed, asked, chain.may_control("m-me", "m-2").is_ok())
    };
    let using = (vec!["m-2".to_string()], vec!["m-2".to_string()], true);
    let stopped = (Vec::<String>::new(), Vec::<String>::new(), false);
    assert_eq!(uses(&chain), using, "m-2 accepts this computer");
    let pause = |op: u8, phase: PausePhase, removals: Vec<(String, Vec<String>)>| Action::RenewalPause {
        op: [op; 16],
        phase,
        removals,
    };
    push(&mut chain, pause(1, PausePhase::Start, vec![("m-2".into(), vec!["m-me".into()])]));
    assert_eq!(uses(&chain), stopped, "paused: not followed, no keys asked for, no control");
    assert_eq!(chain.base_accept("m-2"), Accept::Devices(vec!["m-me".into()]), "the base stands");
    push(&mut chain, pause(1, PausePhase::Completed, Vec::new()));
    assert_eq!(uses(&chain), using, "the pause ended: in use again");
    push(&mut chain, pause(2, PausePhase::Start, vec![("m-2".into(), vec!["m-me".into()])]));
    assert_eq!(uses(&chain), stopped);
    push(&mut chain, pause(2, PausePhase::Cancelled, Vec::new()));
    assert_eq!(uses(&chain), using, "cancelled: in use again");
}

/// The key a host joined with, from its own verified chain (`keys_at`
/// the entry that added it), whatever it renewed to since.
#[test]
fn a_followed_host_carries_the_key_it_joined_with() {
    use droppen_proto::chain::{Action, ChainClock, ChainState, DeviceV3, Flags, HostRotation, KeyCommit, KeyCommits, Signer};
    let ak = ed25519_dalek::SigningKey::from_bytes(&[1; 32]);
    let admin = MachineIdentity::from_seed(&[2; 32]);
    let genesis = droppen_proto::chain::genesis3_draft(
        "a-1",
        ak.verifying_key().to_bytes(),
        DeviceV3 {
            id: "d-a".into(),
            sign_key: admin.sign_public(),
            dh_key: admin.dh_public(),
            flags: Flags { host: false, admin: true },
        },
        None,
        1,
    )
    .sign(&ak);
    let mut chain = ChainState::genesis(&genesis, None).unwrap();
    let push = |chain: &mut ChainState, action: Action| {
        let e = chain
            .draft(Signer::Device("d-a".into()), action, 100 + chain.seq())
            .sign(admin.signing_key());
        chain.apply(&e, &mut ChainClock::history()).unwrap();
    };
    let host_epoch = |host: &str, e: u32| {
        Action::KeyEpochs(KeyCommits {
            user: None,
            machines: vec![(
                host.into(),
                KeyCommit {
                    epoch: e,
                    hash: [e as u8; 32],
                },
            )],
        })
    };
    let epoch = |e: u32| host_epoch("m-2", e);
    // This computer (m-me), a host too, and m-2, the one it follows.
    let me = MachineIdentity::from_seed(&[19; 32]);
    push(
        &mut chain,
        Action::AddDevice3(DeviceV3 {
            id: "m-me".into(),
            sign_key: me.sign_public(),
            dh_key: me.dh_public(),
            flags: Flags { host: true, admin: false },
        }),
    );
    push(&mut chain, host_epoch("m-me", 0));
    let joined = MachineIdentity::from_seed(&[20; 32]);
    push(
        &mut chain,
        Action::AddDevice3(DeviceV3 {
            id: "m-2".into(),
            sign_key: joined.sign_public(),
            dh_key: joined.dh_public(),
            flags: Flags { host: true, admin: false },
        }),
    );
    push(&mut chain, epoch(0));
    let renew = |chain: &mut ChainState, from: &MachineIdentity, to: &MachineIdentity, e: u32| {
        let mut r = HostRotation {
            host: "m-2".into(),
            sign_key: to.sign_public(),
            dh_key: to.dh_public(),
            staged_seq: chain.seq(),
            staged_head: chain.head(),
            nonce: [e as u8; 16],
            assurance: droppen_proto::chain::Assurance::Auto,
            old_sig: [0; 64],
            new_sig: [0; 64],
        };
        let body = r.body("a-1", &from.sign_public(), &from.dh_public());
        r.old_sig = droppen_proto::sig::sign(from.signing_key(), droppen_proto::sig::HOST_ROTATE, &body);
        r.new_sig = droppen_proto::sig::sign(to.signing_key(), droppen_proto::sig::HOST_ROTATE, &body);
        push(chain, Action::RotateHostKey(r));
        push(chain, epoch(e));
    };
    let (second, third) = (MachineIdentity::from_seed(&[21; 32]), MachineIdentity::from_seed(&[22; 32]));
    renew(&mut chain, &joined, &second, 1);
    renew(&mut chain, &second, &third, 2);
    push(
        &mut chain,
        Action::SetAccept {
            host: "m-2".into(),
            from: droppen_proto::chain::Accept::Devices(vec!["m-me".into()]),
        },
    );
    let view = View {
        hub: "ws://127.0.0.1:1".into(),
        account: "a-1".into(),
        me: "m-me".into(),
        chain,
    };
    let ring = KeyRing {
        account: "a-1".into(),
        device: "m-me".into(),
        hosts: BTreeMap::from([("m-2".to_string(), Keys(vec![(0, [8; 32])]))]),
    };
    let hosts = followed(&view, &ring);
    assert_eq!(hosts.len(), 1, "{hosts:?}");
    assert_eq!(hosts[0].machine_key, third.sign_public());
    assert_eq!(hosts[0].retired, vec![joined.sign_public(), second.sign_public()]);
    assert_eq!(hosts[0].first_key, joined.sign_public());
    assert_eq!(resume_key(&hosts[0], None), joined.sign_public());
}

/// A host renewed its identity key — its stream tasks
/// are cancelled and the same wants followed again under the new key.
/// What an old task had queued (a copy, a heartbeat, a failure) is not
/// taken for the new task's: not stored, not labelled with the new key,
/// no failure counted against the new task. The new task's is taken,
/// labelled with the key it verified under.
#[tokio::test]
async fn updates_queued_by_a_task_of_a_key_its_host_renewed_away_from_are_not_taken() {
    let dir = tempfile::tempdir().unwrap();
    let paths = Paths::for_instance(dir.path().to_path_buf(), "rekeytest");
    let (mut c, mut live) = live(&paths, &["m-2"]);
    let (old, new) = ([7; 32], [9; 32]);
    let w = want("m-2", "s");
    // Renewed: the same want followed again, under the new key.
    live.hosts[0].machine_key = new;
    live.hosts[0].retired = vec![old];
    live.subs.insert(
        w.stream,
        Sub {
            want: w.clone(),
            stop: CancellationToken::new(),
        },
    );
    let machine = ed25519_dalek::SigningKey::from_bytes(&[7; 32]);
    let head = droppen_proto::record::StreamHead {
        stream: w.stream,
        next_seq: 3,
        epoch: 0,
        link: [5; 32],
        time_ms: 1_700_000_000_000,
    }
    .sign(&machine);
    // The old task's: none taken.
    live.on_update_from(&mut c, Some(old), state(&w, "OLD")).ok().unwrap();
    live.on_update_from(
        &mut c,
        Some(old),
        Update::Fresh {
            want: w.clone(),
            head: head.clone(),
            at_ms: Some(1),
        },
    )
    .ok()
    .unwrap();
    live.on_update_from(
        &mut c,
        Some(old),
        Update::Failed {
            want: w.clone(),
            error: "a head the new key signed".into(),
            unauthorized: false,
        },
    )
    .ok()
    .unwrap();
    assert!(live.pending.is_empty() && live.touches.is_empty(), "nothing of the old task's kept");
    assert!(live.subs.contains_key(&w.stream), "the new task carries on");
    assert!(c.failures.is_empty(), "no failure counted against it");
    // The new task's: taken, labelled with the key it verified under.
    live.on_update_from(&mut c, Some(new), state(&w, "NEW")).ok().unwrap();
    let row = live.pending.values().next().expect("kept");
    assert_eq!(row.head_key, Some(new));
    assert!(row.state.as_deref().is_some_and(|s| s.contains("NEW")));
}

fn want(host: &str, name: &str) -> Want {
    Want {
        host: host.into(),
        kind: Kind::Session,
        name: name.into(),
        epoch: 0,
        stream: droppen_proto::record::stream_id(&[8; 32], "claude", name).unwrap(),
    }
}

fn state(want: &Want, text: &str) -> Update {
    Update::State(Box::new(Copied {
        want: want.clone(),
        head: None,
        head_key: None,
        at_ms: None,
        state: json!({"items": [text]}).to_string(),
        index: None,
    }))
}

/// F4: an update that arrives after its host was purged (narrowed,
/// removed) brings nothing back — not a copy, not a "too large" mark —
/// and no row of a host no longer followed is written.
#[tokio::test]
async fn a_late_update_never_brings_back_a_purged_hosts_row() {
    let dir = tempfile::tempdir().unwrap();
    let paths = Paths::for_instance(dir.path().to_path_buf(), "latetest");
    let (mut c, mut live) = live(&paths, &["m-2"]);
    let kept = want("m-2", "a");
    live.subs.insert(
        kept.stream,
        Sub {
            want: kept.clone(),
            stop: CancellationToken::new(),
        },
    );
    // m-9 was followed and purged: its updates come late.
    let purged = want("m-9", "b");
    live.on_update_from(&mut c, None, Update::TooLarge { want: purged.clone() }).ok().unwrap();
    live.on_update_from(&mut c, None, state(&purged, "PURGED")).ok().unwrap();
    assert!(live.pending.is_empty() && live.stored.is_empty(), "nothing of m-9 comes back");
    assert!(!c.too_large.contains(&purged.stream));
    // Even with its sub still listed (the race), a host no longer followed is not admitted.
    live.subs.insert(
        purged.stream,
        Sub {
            want: purged.clone(),
            stop: CancellationToken::new(),
        },
    );
    live.on_update_from(&mut c, None, Update::TooLarge { want: purged.clone() }).ok().unwrap();
    assert!(live.pending.is_empty());
    // m-2's updates are kept; a row already pending for m-9 is never written.
    live.on_update_from(&mut c, None, state(&kept, "KEPT")).ok().unwrap();
    live.pending.insert(
        ("m-9".into(), Kind::Session, "b".into()),
        Row {
            host: "m-9".into(),
            kind: Kind::Session,
            name: "b".into(),
            stream: purged.stream,
            epoch: 0,
            head: None,
            state: Some("{}".into()),
            too_large: false,
            head_key: None,
            updated_ms: 1,
        },
    );
    live.flush(&mut c, true).ok().unwrap();
    let rows = c.store.as_ref().unwrap().rows().unwrap();
    assert_eq!(rows.iter().map(|r| r.host.as_str()).collect::<Vec<_>>(), vec!["m-2"]);
}

/// F3: a session copy is written at once the first time, then at most
/// every [`SESSION_WRITE_EVERY`]; everything is written when the
/// connection ends.
#[tokio::test]
async fn a_busy_session_is_written_at_most_every_ten_seconds() {
    let dir = tempfile::tempdir().unwrap();
    let paths = Paths::for_instance(dir.path().to_path_buf(), "throttletest");
    let (mut c, mut live) = live(&paths, &["m-2"]);
    let w = want("m-2", "a");
    live.subs.insert(
        w.stream,
        Sub {
            want: w.clone(),
            stop: CancellationToken::new(),
        },
    );
    let text = |c: &Copies| {
        c.store
            .as_ref()
            .unwrap()
            .rows()
            .unwrap()
            .into_iter()
            .find(|r| r.name == "a")
            .and_then(|r| r.state)
            .unwrap_or_default()
    };
    live.on_update_from(&mut c, None, state(&w, "FIRST")).ok().unwrap();
    live.flush(&mut c, false).ok().unwrap();
    assert!(text(&c).contains("FIRST"), "the first write is at once");
    live.on_update_from(&mut c, None, state(&w, "SECOND")).ok().unwrap();
    live.flush(&mut c, false).ok().unwrap();
    assert!(text(&c).contains("FIRST") && !live.pending.is_empty(), "the next waits");
    live.flush(&mut c, true).ok().unwrap();
    assert!(text(&c).contains("SECOND"), "and is written when the connection ends");
}

/// N2: a heartbeat on an unchanged copy moves how current it is known to
/// be — its time and its cursor — without writing its state again.
#[tokio::test]
async fn a_heartbeat_keeps_a_quiet_copy_current_without_rewriting_it() {
    let dir = tempfile::tempdir().unwrap();
    let paths = Paths::for_instance(dir.path().to_path_buf(), "freshtest");
    let (mut c, mut live) = live(&paths, &["m-2"]);
    let w = Want {
        host: "m-2".into(),
        kind: Kind::Status,
        name: String::new(),
        epoch: 0,
        stream: droppen_proto::stream::status_stream(&[8; 32]),
    };
    live.subs.insert(
        w.stream,
        Sub {
            want: w.clone(),
            stop: CancellationToken::new(),
        },
    );
    let machine = ed25519_dalek::SigningKey::from_bytes(&[4; 32]);
    let head_at = |time_ms| {
        droppen_proto::record::StreamHead {
            stream: w.stream,
            next_seq: 3,
            epoch: 0,
            link: [5; 32],
            time_ms,
        }
        .sign(&machine)
    };
    live.on_update_from(
        &mut c,
        None,
        Update::State(Box::new(Copied {
            want: w.clone(),
            head: Some(head_at(1_000)),
            head_key: None,
            at_ms: Some(1_000),
            state: r#"{"asOf":1}"#.into(),
            index: None,
        })),
    )
    .ok()
    .unwrap();
    live.flush(&mut c, true).ok().unwrap();
    // Hours later, a heartbeat: the same place, signed later.
    live.on_update_from(
        &mut c,
        None,
        Update::Fresh {
            want: w.clone(),
            head: head_at(9_000_000),
            at_ms: Some(9_000_000),
        },
    )
    .ok()
    .unwrap();
    live.flush(&mut c, false).ok().unwrap();
    let row = c.store.as_ref().unwrap().row("m-2", Kind::Status, "").unwrap().unwrap();
    assert_eq!(row.head.unwrap().head.time_ms, 9_000_000, "the cursor moved");
    assert_eq!(row.state.as_deref(), Some(r#"{"asOf":1}"#), "the state was not rewritten");
    live.report(&c).ok().unwrap();
    assert_eq!(
        c.env.status.lock().unwrap().hosts["m-2"].status_at_ms,
        Some(9_000_000),
        "statusAtMs moves"
    );
}

/// S1-7: what `copies.db` holds is in memory for the gateway as soon as the
/// store opens — a hub that is down still leaves the last copies — and a
/// session a page opens is followed ahead of the host's newest.
#[tokio::test]
async fn the_gateway_has_the_stored_copies_at_once_and_what_a_page_opens_is_followed() {
    let dir = tempfile::tempdir().unwrap();
    let paths = Paths::for_instance(dir.path().to_path_buf(), "gwtest");
    let (mut c, mut live) = live(&paths, &["m-2"]);
    let machine = ed25519_dalek::SigningKey::from_bytes(&[7; 32]);
    let head = |stream: StreamId, seq: u64, time_ms: u64| {
        droppen_proto::record::StreamHead {
            stream,
            next_seq: seq,
            epoch: 0,
            link: [5; 32],
            time_ms,
        }
        .sign(&machine)
    };
    // Seven sessions in m-2's index, the newest last; the stored index.
    let mut index = IndexCopy::default();
    for i in 0..7 {
        index.rows.insert(
            format!("claude/s{i}"),
            json!({"source": "claude", "id": format!("s{i}"), "updatedAt": format!("2026-10-19T0{i}:00:00.000Z"), "asking": i == 6}),
        );
    }
    let index_stream = droppen_proto::stream::index_stream(&[8; 32]);
    c.store
        .as_mut()
        .unwrap()
        .put(&Row {
            host: "m-2".into(),
            kind: Kind::Index,
            name: String::new(),
            stream: index_stream,
            epoch: 0,
            head: Some(head(index_stream, 12, 1_700_000_000_000)),
            state: Some(serde_json::to_string(&index).unwrap()),
            too_large: false,
            head_key: None,
            updated_ms: 1,
        })
        .unwrap();
    c.preload();
    let gateway = c.env.live.clone();
    assert_eq!(gateway.held(), 1);
    assert_eq!(gateway.dir().borrow()[0].copy_as_of_ms, Some(1_700_000_000_000));
    let (out, mut rx) = super::super::live::Outbox::new(16, 1 << 20);
    let _index = gateway.subscribe(Key::new("m-2", Kind::Index, ""), 1, &out, None, true).unwrap();
    let frame: Value = serde_json::from_str(&rx.try_recv().unwrap()).unwrap();
    assert_eq!((frame["reset"].as_bool(), frame["headSeq"].as_u64()), (Some(true), Some(12)));
    assert_eq!(frame["bodies"][0]["upserts"].as_array().map(Vec::len), Some(7));
    // The newest five are planned; a page opens the oldest: it comes first.
    live.indexes.insert("m-2".into(), index);
    live.replan(&mut c);
    let followed = |live: &Live| {
        let mut names: Vec<String> = live
            .subs
            .values()
            .filter(|s| s.want.kind == Kind::Session)
            .map(|s| s.want.name.clone())
            .collect();
        names.sort();
        names
    };
    assert_eq!(followed(&live), vec!["claude/s2", "claude/s3", "claude/s4", "claude/s5", "claude/s6"]);
    let opened = gateway
        .subscribe(Key::new("m-2", Kind::Session, "claude/s0"), 2, &out, None, true)
        .unwrap();
    live.replan(&mut c);
    assert!(followed(&live).contains(&"claude/s0".to_string()), "{:?}", followed(&live));
    // Let go of, it lingers (followed still).
    drop(opened);
    live.replan(&mut c);
    assert!(followed(&live).contains(&"claude/s0".to_string()));
    live.stop_all();
}
