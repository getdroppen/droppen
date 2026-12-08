use super::*;
use crate::state::RotationNote;

fn staged(paths: &Paths, seed: u8, assurance: Assurance, created_ms: u64) -> StagedSeed {
    StagedSeed {
        uuid: droppen_instance::identity::ensure(paths).unwrap().uuid,
        seed: Zeroizing::new([seed; 32]),
        nonce: [3; 16],
        chain_seq: 2,
        chain_head: [4; 32],
        assurance,
        created_ms,
        // Taken by the hub as it was made.
        accepted_ms: Some(created_ms),
    }
}

/// A page whose `/rh/rotate` answer was lost asks again with a new nonce.
/// A staging the hub took stays — the hub may
/// still commit it — until it expires (only judged once the key in use
/// signed in after it, which no commit allows), at most
/// [`MAX_STAGINGS`]; one the hub never answered stays, unshown, for its
/// attempt's ten minutes ([`ATTEMPT_MS`]).
#[test]
fn stagings_the_hub_took_stay_until_they_expire() {
    let dir = tempfile::tempdir().unwrap();
    let paths = Paths::for_instance(dir.path().to_path_buf(), "rotroom");
    let files = AgentFiles::of(&paths);
    let (current, _) = super::super::load_or_create(&paths).unwrap();
    let store = FileSeedStore::for_instance(&files);
    let at = |seed: u8, nonce: u8, created: u64, accepted: Option<u64>| StagedSeed {
        nonce: [nonce; 16],
        accepted_ms: accepted,
        ..staged(&paths, seed, Assurance::Auto, created)
    };
    let now = 100 * STAGED_FOR_MS;
    let st = AgentState::enrolling("wss://hub.example", "a-1", "m-1", [9; 16], 5);
    let nonces = |store: &FileSeedStore| -> Vec<u8> { store.stagings().unwrap().iter().map(|s| s.nonce[0]).collect() };
    // What "goes" is set aside, never deleted.
    let aside = |store: &FileSeedStore| -> Vec<u8> {
        let mut n: Vec<u8> = store.expired().iter().map(|s| s.nonce[0]).collect();
        n.sort_unstable();
        n
    };
    store.stage(&at(10, 1, now - 10, Some(now - 9))).unwrap(); // taken
    store.stage(&at(11, 2, now - 8, None)).unwrap(); // not answered yet: within its attempt
    store.stage(&at(13, 4, now - ATTEMPT_MS - 1, None)).unwrap(); // never answered, its attempt over
    store.stage(&at(12, 3, now - 2 * STAGED_FOR_MS, Some(now - 2 * STAGED_FOR_MS))).unwrap(); // taken, expired
    make_room(&store, &files.staged_seeds(&current), now, now);
    assert_eq!(
        nonces(&store),
        vec![1, 2],
        "the expired ones make room; the taken one and the young unanswered one stay"
    );
    assert_eq!(aside(&store), vec![3, 4], "set aside, not deleted");
    assert!(store.expired_path(&[3; 16]).exists() && !store.staging_path(&[3; 16]).exists());
    assert!(
        files.staged_seeds(&current).iter().all(|s| s.nonce[0] != 3),
        "never tried at sign-in again"
    );
    // The unanswered one goes once its attempt is over.
    files.set_aside_expired_stagings(named_keys(&st), &current, now - 8 + ATTEMPT_MS + 1);
    assert_eq!(nonces(&store), vec![1]);
    assert_eq!(aside(&store), vec![2, 3, 4]);
    // Expired, but the key in use last signed in before it expired: kept.
    store.restore(&[3; 16]).unwrap();
    make_room(&store, &files.staged_seeds(&current), now - 2 * STAGED_FOR_MS, now);
    assert_eq!(nonces(&store), vec![3, 1]);
    files.set_aside_expired_stagings(named_keys(&st), &current, now - STAGED_FOR_MS - 1);
    assert_eq!(nonces(&store), vec![3, 1], "not expired then");
    files.set_aside_expired_stagings(named_keys(&st), &current, now);
    assert_eq!(nonces(&store), vec![1], "the key in use signed in after it expired: never committed");
    // At most four the hub took: the oldest goes for a fifth.
    for n in 4..7u8 {
        store.stage(&at(20 + n, n, now + u64::from(n), Some(now + u64::from(n)))).unwrap();
    }
    assert_eq!(nonces(&store).len(), 4);
    make_room(&store, &files.staged_seeds(&current), now, now);
    assert_eq!(nonces(&store), vec![4, 5, 6], "room for one more, the oldest gone");
    assert!(aside(&store).contains(&1), "set aside too");
    // A staging of the key in use, or of another instance, is not one.
    let in_use = store.load().unwrap().unwrap().seed;
    store
        .stage(&StagedSeed {
            seed: in_use,
            ..at(0, 9, now, None)
        })
        .unwrap();
    store
        .stage(&StagedSeed {
            uuid: "another".into(),
            ..at(30, 8, now, None)
        })
        .unwrap();
    assert_eq!(files.staged_seeds(&current).len(), 3);
    assert_eq!(nonces(&store), vec![4, 5, 6]);
}

/// §3.8 「只剩退役钥时」: "add this device again with a new
/// identity" archives the seed in use — kept, never loaded again —
/// forgets the enrollment and whatever was staged, and makes a fresh seed.
#[test]
fn re_enrolling_fresh_archives_the_retired_seed_and_forgets_the_enrollment() {
    let dir = tempfile::tempdir().unwrap();
    let paths = Paths::for_instance(dir.path().to_path_buf(), "rotfresh");
    let files = AgentFiles::of(&paths);
    let (old, _) = super::super::load_or_create(&paths).unwrap();
    AgentState::enrolling("wss://hub.example", "a-1", "m-1", [9; 16], 5).save(&files).unwrap();
    files.store_machine_key(0, &[7; 32]).unwrap();
    FileSeedStore::for_instance(&files).stage(&staged(&paths, 8, Assurance::Auto, 5)).unwrap();
    let fresh = re_enroll_fresh(&paths, 1234).unwrap();
    assert_ne!(fresh.sign_public(), old.sign_public(), "a fresh seed");
    assert_ne!(
        fresh.sign_public(),
        MachineIdentity::from_seed(&[8; 32]).sign_public(),
        "not the staged one"
    );
    let archived = files.archived_key(1234);
    assert!(archived.ends_with("agent/machine-key.retired-1234.json"));
    let kept = FileSeedStore::at(archived).load().unwrap().unwrap();
    assert_eq!(
        MachineIdentity::from_seed(&kept.seed).sign_public(),
        old.sign_public(),
        "the old seed is kept, archived"
    );
    // Never used again: the seed in use is the fresh one, for good.
    let (now, created) = super::super::load_or_create(&paths).unwrap();
    assert!(!created);
    assert_eq!(now.sign_public(), fresh.sign_public());
    // The enrollment is forgotten: no state, no machine keys, nothing staged.
    assert!(!files.has_state());
    assert!(AgentState::load(&files).unwrap().is_none());
    assert!(!files.keys().exists());
    assert!(FileSeedStore::for_instance(&files).staged().unwrap().is_none());
}

/// An archived (retired) seed is never loaded again — not
/// by `load_or_create`, not after a crash left only the archive — and
/// every enrollment signs up with a fresh seed when the one in use is
/// retired on the chain this device knows, or one it archived.
#[test]
fn a_retired_or_archived_seed_never_signs_up_again() {
    let dir = tempfile::tempdir().unwrap();
    let paths = Paths::for_instance(dir.path().to_path_buf(), "rotenrol");
    let files = AgentFiles::of(&paths);
    // Not retired: the seed in use enrolls.
    let (old, _) = super::super::load_or_create(&paths).unwrap();
    assert!(!files.seed_retired(&old));
    assert_eq!(identity_for_enrolling(&paths).unwrap().sign_public(), old.sign_public());
    // Archived, then a crash put the archive back in place (or a copy of it):
    // never loaded, and enrolling makes a fresh seed.
    let archive = files.archived_key(5);
    std::fs::copy(files.machine_key(), &archive).unwrap();
    assert!(files.seed_archived(&old));
    let refused = super::super::load_or_create(&paths).err().expect("an archived seed is not loaded");
    assert!(refused.contains("archived"), "{refused}");
    let fresh = identity_for_enrolling(&paths).unwrap();
    assert_ne!(fresh.sign_public(), old.sign_public());
    assert_eq!(super::super::load_or_create(&paths).unwrap().0.sign_public(), fresh.sign_public());
    // Only the archive left (a crash right after archiving): a fresh seed, never the archive.
    std::fs::remove_file(files.machine_key()).unwrap();
    let (made, created) = super::super::load_or_create(&paths).unwrap();
    assert!(created && made.sign_public() != old.sign_public() && made.sign_public() != fresh.sign_public());

    // Retired on the chain it knows: a v3 account renewed this seed away.
    let dir = tempfile::tempdir().unwrap();
    let paths = Paths::for_instance(dir.path().to_path_buf(), "rotenrol2");
    let files = AgentFiles::of(&paths);
    let (current, _) = super::super::load_or_create(&paths).unwrap();
    renewed_to(&current, &MachineIdentity::from_seed(&[66; 32])).save(&files).unwrap();
    assert!(files.seed_retired(&current), "retired on the chain it knows");
    let fresh = identity_for_enrolling(&paths).unwrap();
    assert_ne!(fresh.sign_public(), current.sign_public());
    assert!(files.seed_archived(&current), "the retired seed is archived, kept");
    assert!(AgentState::load(&files).unwrap().is_none(), "the old enrollment is forgotten");
    assert_eq!(
        identity_for_enrolling(&paths).unwrap().sign_public(),
        fresh.sign_public(),
        "and the fresh one stays"
    );
}

/// m-1's state with a v3 chain that added it with `current`'s keys, then
/// renewed it to `to`'s.
fn renewed_to(current: &MachineIdentity, to: &MachineIdentity) -> AgentState {
    let ak = MachineIdentity::from_seed(&[1; 32]);
    let d1 = MachineIdentity::from_seed(&[2; 32]);
    let genesis = chain::genesis_draft(
        "a-1",
        ak.sign_public(),
        chain::DeviceInfo {
            id: "d-1".into(),
            sign_key: d1.sign_public(),
            dh_key: d1.dh_public(),
            full: true,
        },
        None,
        1_000,
    )
    .sign(ak.signing_key());
    let mut hub = chain::ChainState::verify(std::slice::from_ref(&genesis), None, &mut chain::ChainClock::history()).unwrap();
    let mut entries = vec![genesis];
    let mut push = |hub: &mut chain::ChainState, action: chain::Action| {
        let e = hub
            .draft(chain::Signer::Device("d-1".into()), action, 2_000 + hub.seq())
            .sign(d1.signing_key());
        hub.apply(&e, &mut chain::ChainClock::history()).unwrap();
        entries.push(e);
    };
    let epoch = |e: u32| {
        chain::Action::KeyEpochs(chain::KeyCommits {
            user: None,
            machines: vec![(
                "m-1".into(),
                chain::KeyCommit {
                    epoch: e,
                    hash: [e as u8; 32],
                },
            )],
        })
    };
    push(
        &mut hub,
        chain::Action::AddDevice3(chain::DeviceV3 {
            id: "m-1".into(),
            sign_key: current.sign_public(),
            dh_key: current.dh_public(),
            flags: chain::Flags { host: true, admin: false },
        }),
    );
    push(&mut hub, epoch(0));
    let mut r = chain::HostRotation {
        host: "m-1".into(),
        sign_key: to.sign_public(),
        dh_key: to.dh_public(),
        staged_seq: hub.seq(),
        staged_head: hub.head(),
        nonce: [1; 16],
        assurance: Assurance::Auto,
        old_sig: [0; 64],
        new_sig: [0; 64],
    };
    let body = r.body("a-1", &current.sign_public(), &current.dh_public());
    r.old_sig = sig::sign(current.signing_key(), sig::HOST_ROTATE, &body);
    r.new_sig = sig::sign(to.signing_key(), sig::HOST_ROTATE, &body);
    push(&mut hub, chain::Action::RotateHostKey(r));
    push(&mut hub, epoch(1));
    let mut st = AgentState::enrolling(
        "wss://hub.example",
        "a-1",
        "m-1",
        droppen_proto::identity::fingerprint(&ak.sign_public()),
        5,
    );
    assert!(st.absorb(&entries, now_ms_u64()).error.is_none());
    st
}

/// An honest host whose own renewal was committed — its
/// chain names a key it staged, waiting or set aside as expired — is
/// never taken for one replaced elsewhere: no sign-in path (the local
/// settings' sign-in, `agent enroll`) and no "add again" wipes it.
#[tokio::test]
async fn an_honest_hosts_own_renewal_is_never_wiped_for_a_fresh_identity() {
    let dir = tempfile::tempdir().unwrap();
    let paths = Paths::for_instance(dir.path().to_path_buf(), "rothonest");
    let files = AgentFiles::of(&paths);
    let (current, _) = super::super::load_or_create(&paths).unwrap();
    let store = FileSeedStore::for_instance(&files);
    let mine = staged(&paths, 8, Assurance::Auto, 5);
    store.stage(&mine).unwrap();
    renewed_to(&current, &mine.identity()).save(&files).unwrap();
    let untouched = |why: &str| {
        assert!(!files.seed_retired(&current), "{why}: its own renewal");
        assert!(!files.seed_archived(&current), "{why}: nothing archived");
        assert!(files.has_state(), "{why}: the enrollment stays");
        assert_eq!(
            MachineIdentity::from_seed(&store.load().unwrap().unwrap().seed).sign_public(),
            current.sign_public(),
            "{why}: the seed in use stays (the link promotes the staged one)"
        );
        assert_eq!(kept_stagings(&store, &current).len(), 1, "{why}: the staged seed stays");
    };
    let st = AgentState::load(&files).unwrap().unwrap();
    assert_eq!(files.stored_verdict(&st, &current), Verdict::Renewed);
    assert_eq!(identity_for_enrolling(&paths).unwrap().sign_public(), current.sign_public());
    untouched("signing up");
    let refused = re_enroll_fresh(&paths, 77).err().expect("refused");
    assert!(refused.contains("staged"), "{refused}");
    untouched("adding it again");
    // The local settings' sign-in renews only a seed in use that is retired
    // (`cloud::control::Control::renew_retired_seed`, tested with the server).
    assert!(!files.seed_in_use_retired().unwrap(), "the local settings' sign-in");
    untouched("the local settings' sign-in");
    // However long ago it expired, one the chain names is never set aside (A2).
    files.set_aside_expired_stagings(named_keys(&st), &current, u64::MAX);
    assert_eq!(store.stagings().unwrap().len(), 1);
    // Set aside as expired: still its own.
    store.expire(&mine.nonce).unwrap();
    assert!(store.stagings().unwrap().is_empty());
    assert!(identity_for_enrolling(&paths).is_ok() && re_enroll_fresh(&paths, 78).is_err());
    assert!(!files.seed_in_use_retired().unwrap());
    untouched("set aside");
    // No staging of it at all: replaced elsewhere — only then a fresh one.
    store.discard_all_staged().unwrap();
    assert!(files.seed_retired(&current));
    assert!(files.seed_in_use_retired().unwrap());
    re_enroll_fresh(&paths, 79).unwrap();
    assert!(files.seed_archived(&current));
}

/// A staged seed whose file does not read, while the chain
/// renewed this device to keys it holds in no other: its own verdict,
/// never "replaced elsewhere" — the seed in use is not retired, and
/// adding the device again is refused until the file is put right.
#[test]
fn an_unreadable_staging_is_never_taken_for_a_replacement() {
    let dir = tempfile::tempdir().unwrap();
    let paths = Paths::for_instance(dir.path().to_path_buf(), "rotunread");
    let files = AgentFiles::of(&paths);
    let (current, _) = super::super::load_or_create(&paths).unwrap();
    let store = FileSeedStore::for_instance(&files);
    let mine = staged(&paths, 8, Assurance::Auto, 5);
    let st = renewed_to(&current, &mine.identity());
    st.save(&files).unwrap();
    // The staged file is damaged.
    droppen_base::fsutil::write_private_reporting_path(&store.staging_path(&mine.nonce), b"{\"version\":1,\"seed\":").unwrap();
    assert_eq!(store.unreadable().len(), 1);
    assert_eq!(verdict(&st, &current, &[], true), Verdict::Unreadable);
    assert_eq!(files.stored_verdict(&st, &current), Verdict::Unreadable);
    assert!(!files.seed_retired(&current));
    assert!(re_enroll_fresh(&paths, 5).err().is_some_and(|e| e.contains("does not read")));
    assert!(!files.seed_archived(&current) && files.has_state());
    // One set aside as expired that does not read counts the same.
    std::fs::rename(store.staging_path(&mine.nonce), store.expired_path(&mine.nonce)).unwrap();
    assert_eq!(files.stored_verdict(&st, &current), Verdict::Unreadable);
    // Put right: its own renewal.
    std::fs::remove_file(store.expired_path(&mine.nonce)).unwrap();
    store.stage(&mine).unwrap();
    assert_eq!(files.stored_verdict(&st, &current), Verdict::Renewed);
}

/// A crash inside "add this device again" — the seed
/// archived, `state.json` still there — is finished at the next start
/// (or sign-up): never the old enrollment without its seed.
#[test]
fn adding_again_cut_short_by_a_crash_is_finished_at_the_next_start() {
    let dir = tempfile::tempdir().unwrap();
    let paths = Paths::for_instance(dir.path().to_path_buf(), "rotcrash");
    let files = AgentFiles::of(&paths);
    let (old, _) = super::super::load_or_create(&paths).unwrap();
    renewed_to(&old, &MachineIdentity::from_seed(&[66; 32])).save(&files).unwrap();
    files.store_machine_key(0, &[7; 32]).unwrap();
    FileSeedStore::for_instance(&files).stage(&staged(&paths, 8, Assurance::Auto, 5)).unwrap();
    CRASH_AFTER_ARCHIVE.with(|c| c.set(true));
    assert!(re_enroll_fresh(&paths, 1234).is_err(), "crashed");
    // What the crash left: the seed archived, the enrollment still there.
    assert!(!files.machine_key().exists());
    assert!(files.seed_archived(&old));
    assert!(files.has_state());
    assert!(files.re_enroll_marker().exists());
    // The next start finishes it.
    let fresh = finish_re_enroll(&paths).unwrap().expect("finished");
    assert_ne!(fresh.sign_public(), old.sign_public());
    assert!(!files.has_state(), "the old enrollment is forgotten");
    assert!(!files.keys().exists());
    assert!(FileSeedStore::for_instance(&files).staged().unwrap().is_none());
    assert!(!files.re_enroll_marker().exists());
    assert_eq!(super::super::load_or_create(&paths).unwrap().0.sign_public(), fresh.sign_public());
    assert!(finish_re_enroll(&paths).unwrap().is_none(), "nothing left to finish");
    // Cut short again, and a sign-up comes first: it finishes it too.
    renewed_to(&fresh, &MachineIdentity::from_seed(&[67; 32])).save(&files).unwrap();
    CRASH_AFTER_ARCHIVE.with(|c| c.set(true));
    assert!(re_enroll_fresh(&paths, 1235).is_err());
    let again = identity_for_enrolling(&paths).unwrap();
    assert!(again.sign_public() != fresh.sign_public() && again.sign_public() != old.sign_public());
    assert!(!files.has_state() && !files.re_enroll_marker().exists());
    assert!(
        files.seed_archived(&old) && files.seed_archived(&fresh),
        "both archived, neither written over"
    );
}

/// A log line, kept for a test.
#[derive(Clone, Default)]
struct Logs(Arc<Mutex<Vec<u8>>>);

impl std::io::Write for Logs {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        self.0.lock().unwrap().extend_from_slice(buf);
        Ok(buf.len())
    }
    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

/// The confirmation code is never logged at WARN (nor
/// INFO) — the person reads it in the settings — only at DEBUG.
#[test]
fn the_confirmation_code_is_logged_at_debug_at_most() {
    let at = |level: tracing::Level| {
        let logs = Logs::default();
        let writer = logs.clone();
        let subscriber = tracing_subscriber::fmt()
            .with_writer(move || writer.clone())
            .with_ansi(false)
            .with_max_level(level)
            .finish();
        tracing::subscriber::with_default(subscriber, || log_code("ABCD-1234"));
        let text = String::from_utf8_lossy(&logs.0.lock().unwrap()).into_owned();
        text
    };
    let info = at(tracing::Level::INFO);
    assert!(info.contains("asks you to confirm it"), "{info}");
    assert!(!info.contains("ABCD-1234"), "{info}");
    assert!(at(tracing::Level::DEBUG).contains("ABCD-1234"));
}

/// `link.rotation` from the files: idle; staged (a code only for high
/// assurance, ten minutes); renewed for a day; foreign over everything.
#[test]
fn the_status_reads_what_the_files_say() {
    let dir = tempfile::tempdir().unwrap();
    let paths = Paths::for_instance(dir.path().to_path_buf(), "rotstatus");
    let files = AgentFiles::of(&paths);
    let (current, _) = super::super::load_or_create(&paths).unwrap();
    let mut st = AgentState::enrolling("wss://hub.example", "a-1", "m-1", [9; 16], 5);
    let now = 10_000_000;
    assert_eq!(files.rotation_status(None, now).state, "idle");
    assert_eq!(files.rotation_status(Some(&st), now).state, "idle");
    let store = FileSeedStore::for_instance(&files);
    store.stage(&staged(&paths, 8, Assurance::Auto, now - 1_000)).unwrap();
    let shown = files.rotation_status(Some(&st), now);
    assert_eq!(
        (shown.state.as_str(), shown.code.as_ref()),
        ("staged", None),
        "no code without high assurance"
    );
    let high = staged(&paths, 8, Assurance::OnDevice, now - 1_000);
    store.stage(&high).unwrap();
    let shown = files.rotation_status(Some(&st), now);
    let body = proof("a-1", "m-1", &high, &current, &high.identity());
    assert_eq!(shown.code.as_deref(), Some(chain::rotate_sas(&body).as_str()));
    assert_eq!(shown.code_expires_ms, Some(now - 1_000 + CODE_FOR_MS));
    // A staged seed older than any staging the hub keeps (and not on the chain) is not shown…
    assert_eq!(files.rotation_status(Some(&st), now + STAGED_FOR_MS).state, "idle");
    // …and is set aside once the key in use signed in after it expired.
    assert_eq!(files.staged_seeds(&current).len(), 1, "not on reading alone");
    files.set_aside_expired_stagings(named_keys(&st), &current, now + STAGED_FOR_MS);
    assert!(store.staged().unwrap().is_none());
    assert_eq!(files.rotation_status(Some(&st), now).state, "idle", "one set aside is not shown");
    st.rotation = RotationNote {
        renewed_ms: Some(now),
        previous_fingerprint: Some("aaaa".into()),
        ..RotationNote::default()
    };
    let shown = files.rotation_status(Some(&st), now + 1);
    assert_eq!(
        (shown.state.as_str(), shown.renewed_ms, shown.previous_fingerprint.as_deref()),
        ("renewed", Some(now), Some("aaaa"))
    );
    assert_eq!(files.rotation_status(Some(&st), now + RENEWED_SHOWN_MS).state, "idle", "a day later");
    st.rotation.refused_ms = Some(now);
    let shown = files.rotation_status(Some(&st), now + 1);
    assert_eq!((shown.state.as_str(), shown.reason.as_deref()), ("refused", Some(REFUSED_ROTATED)));
    st.rotation.unreadable_ms = Some(now);
    let shown = files.rotation_status(Some(&st), now + 1);
    assert_eq!((shown.state.as_str(), shown.reason.as_deref()), ("unreadable", Some(UNREADABLE_REASON)));
    st.rotation.foreign_ms = Some(now);
    st.rotation.foreign_reason = Some(FOREIGN_RENEWED_ELSEWHERE.into());
    let shown = files.rotation_status(Some(&st), now + 1);
    assert_eq!(
        (shown.state.as_str(), shown.reason.as_deref()),
        ("foreign", Some(FOREIGN_RENEWED_ELSEWHERE))
    );
    // A staged seed of another instance is not this device's.
    let mut other = staged(&paths, 8, Assurance::Auto, now);
    other.uuid = "someone-else".into();
    store.stage(&other).unwrap();
    st.rotation = RotationNote::default();
    assert_eq!(files.rotation_status(Some(&st), now).state, "idle");
}
