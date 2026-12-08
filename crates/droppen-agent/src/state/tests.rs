use super::*;
use droppen_instance::paths::Paths;
use droppen_proto::chain::{genesis_draft, Action, DeviceInfo, Signer};
use droppen_proto::identity::{fingerprint, MachineIdentity};

/// genesis (AK, device) → add machine; and the machine's identity.
fn chain() -> (Vec<Entry>, [u8; 16], MachineIdentity) {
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
    let mut state = ChainState::verify(std::slice::from_ref(&genesis), None, &mut ChainClock::history()).unwrap();
    let add = state
        .draft(Signer::Device("d-1".into()), Action::AddMachine(machine.info("m-1")), 2_000)
        .sign(device.signing_key());
    state.apply(&add, &mut ChainClock::history()).unwrap();
    (vec![genesis, add], fingerprint(&ak.sign_public()), machine)
}

#[test]
fn an_enrolled_state_round_trips_and_is_re_verified_on_load() {
    let dir = tempfile::tempdir().unwrap();
    let files = AgentFiles::of(&Paths::for_instance(dir.path().to_path_buf(), "agentstate"));
    let (entries, fp, _) = chain();
    assert!(AgentState::load(&files).unwrap().is_none(), "never enrolled");
    let mut st = AgentState::enrolling("wss://hub.example", "a-1", "m-1", fp, 5_000);
    assert_eq!(st.absorb(&entries[..1], 5_000).applied, 1);
    assert!(
        !st.enrolled() && st.root.genesis_hash == Some(entries[0].hash()),
        "genesis pinned at once"
    );
    let second = st.absorb(&entries, 6_000);
    assert_eq!((second.applied, second.news.len(), second.error), (1, 1, None));
    assert!(st.enrolled());
    let mut guard = st.replay_guard(6_000);
    guard.forget("nobody");
    st.save_guard(&guard);
    st.save(&files).unwrap();
    let loaded = AgentState::load(&files).unwrap().unwrap();
    assert!(loaded.enrolled());
    assert_eq!(loaded.root, st.root);
    assert_eq!(loaded.clock.first_seen().get(&1), Some(&6_000), "the agent's own first sighting survives");

    // A saved chain that no longer verifies is refused, not trusted.
    let path = files.state();
    let mut v: serde_json::Value = serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
    let tampered = v["chain"][1].as_str().unwrap().replacen('0', "1", 1);
    v["chain"][1] = serde_json::Value::String(tampered);
    droppen_base::fsutil::write_private_reporting_path(&path, &serde_json::to_vec(&v).unwrap()).unwrap();
    assert!(AgentState::load(&files).is_err());
}

#[test]
fn a_chain_from_another_account_key_or_genesis_is_refused() {
    let (entries, fp, _) = chain();
    let mut wrong_fp = AgentState::enrolling("wss://hub.example", "a-1", "m-1", [9; 16], 0);
    assert!(wrong_fp.absorb(&entries, 0).error.is_some());
    let mut pinned = AgentState::enrolling("wss://hub.example", "a-1", "m-1", fp, 0);
    assert!(pinned.absorb(&entries, 0).error.is_none());
    // The same AK (as if it had leaked) signing a second genesis.
    let ak = MachineIdentity::from_seed(&[1; 32]);
    let intruder = MachineIdentity::from_seed(&[7; 32]);
    let other = DeviceInfo {
        id: "d-evil".into(),
        sign_key: intruder.sign_public(),
        dh_key: intruder.dh_public(),
        full: true,
    };
    let other_genesis = genesis_draft("a-1", ak.sign_public(), other, None, 1_000).sign(ak.signing_key());
    let mut unpinned = AgentState::enrolling("wss://hub.example", "a-1", "m-1", fp, 0);
    assert!(
        unpinned.absorb(std::slice::from_ref(&other_genesis), 0).error.is_none(),
        "the fingerprint alone lets it through"
    );
    let mut fresh = AgentState::enrolling("wss://hub.example", "a-1", "m-1", fp, 0);
    fresh.root = pinned.root;
    assert!(fresh.absorb(&[other_genesis], 0).error.is_some(), "the genesis hash is pinned too");
}

/// The partial-merge case, at the agent: the hub sends `[RecoveryJoin,
/// <a spoiled entry>]`. The join took effect, so it is news — alerted
/// about, saved, with this agent's own first sighting — though the batch
/// stopped short: a bare `Err` would raise nothing, close nothing and save
/// nothing.
#[test]
fn a_batch_that_stops_short_still_reports_and_keeps_what_took_effect() {
    use droppen_proto::chain::{recovery_keys, RecoveryKey};
    let dir = tempfile::tempdir().unwrap();
    let files = AgentFiles::of(&Paths::for_instance(dir.path().to_path_buf(), "agentpartial"));
    let ak = MachineIdentity::from_seed(&[1; 32]);
    let device = MachineIdentity::from_seed(&[2; 32]);
    let machine = MachineIdentity::from_seed(&[3; 32]);
    let thief = MachineIdentity::from_seed(&[4; 32]);
    let rk = recovery_keys(&[7; 16]);
    let info = |id: &str, k: &MachineIdentity| DeviceInfo {
        id: id.into(),
        sign_key: k.sign_public(),
        dh_key: k.dh_public(),
        full: true,
    };
    let genesis = genesis_draft(
        "a-1",
        ak.sign_public(),
        info("d-1", &device),
        Some(RecoveryKey::new(&rk.signing, "a-1", &ak.sign_public())),
        1_000,
    )
    .sign(ak.signing_key());
    let mut hub = ChainState::verify(std::slice::from_ref(&genesis), None, &mut ChainClock::history()).unwrap();
    let add = hub
        .draft(Signer::Device("d-1".into()), Action::AddMachine(machine.info("m-1")), 2_000)
        .sign(device.signing_key());
    hub.apply(&add, &mut ChainClock::history()).unwrap();
    let mut st = AgentState::enrolling("wss://hub.example", "a-1", "m-1", fingerprint(&ak.sign_public()), 5_000);
    assert!(st.absorb(&[genesis, add], 5_000).news.is_empty(), "enrollment's history is no alert");

    let join = hub
        .draft(Signer::Recovery, Action::RecoveryJoin(info("d-thief", &thief)), 3_000)
        .sign(&rk.signing);
    hub.apply(&join, &mut ChainClock::history()).unwrap();
    let mut bogus = hub
        .draft(Signer::Device("d-1".into()), Action::RemoveMachine("m-1".into()), 4_000)
        .sign(device.signing_key());
    bogus.signature[0] ^= 1;
    let absorbed = st.absorb(&[join.clone(), bogus], 9_000);
    assert_eq!(absorbed.applied, 1);
    assert_eq!(absorbed.news, vec![join], "the join is news to act on");
    assert!(matches!(absorbed.error, Some(droppen_proto::chain::ChainError::BadSignature { seq: 3 })));
    st.save(&files).unwrap();
    let loaded = AgentState::load(&files).unwrap().unwrap();
    assert!(loaded.chain.as_ref().unwrap().device_record("d-thief").is_some(), "kept");
    assert_eq!(loaded.clock.first_seen().get(&2), Some(&9_000), "first seen by this agent, then");
}

/// A host enrolled into an account made on chain v3, as the web app makes
/// every new account (`Genesis3`, then user key 0 as v3): the fingerprint
/// and the genesis pin it, its own enrollment (`AddDevice3{host}` and its
/// first key) is history, not news, and it hosts; the devices added after
/// are news; it admits the admin and the devices its accept list names,
/// nobody else; and the state is verified again on load.
#[test]
fn a_host_of_an_account_made_on_chain_v3_follows_it_and_admits_its_devices() {
    use droppen_proto::chain::{genesis3_draft, machine_key_commit, user_key_commit, Accept, DeviceV3, Flags, KeyCommit, KeyCommits};
    let dir = tempfile::tempdir().unwrap();
    let files = AgentFiles::of(&Paths::for_instance(dir.path().to_path_buf(), "agentv3genesis"));
    let ak = MachineIdentity::from_seed(&[1; 32]);
    let admin = MachineIdentity::from_seed(&[2; 32]);
    let machine = MachineIdentity::from_seed(&[3; 32]);
    let phone = MachineIdentity::from_seed(&[4; 32]);
    let other = MachineIdentity::from_seed(&[5; 32]);
    let device = |id: &str, k: &MachineIdentity, host: bool, admin: bool| DeviceV3 {
        id: id.into(),
        sign_key: k.sign_public(),
        dh_key: k.dh_public(),
        flags: Flags { host, admin },
    };
    let genesis = genesis3_draft("a-1", ak.sign_public(), device("d-1", &admin, false, true), None, 1_000).sign(ak.signing_key());
    let mut hub = ChainState::verify(std::slice::from_ref(&genesis), None, &mut ChainClock::history()).unwrap();
    let mut entries = vec![genesis];
    let push = |hub: &mut ChainState, entries: &mut Vec<Entry>, action: Action| {
        let e = hub
            .draft(Signer::Device("d-1".into()), action, 2_000 + hub.seq())
            .sign(admin.signing_key());
        hub.apply(&e, &mut ChainClock::history()).unwrap();
        entries.push(e);
    };
    let user_key = KeyCommit {
        epoch: 0,
        hash: user_key_commit("a-1", 0, &[7; 32]),
    };
    push(
        &mut hub,
        &mut entries,
        Action::KeyEpochs(KeyCommits {
            user: Some(user_key),
            machines: Vec::new(),
        }),
    );
    push(&mut hub, &mut entries, Action::AddDevice3(device("m-1", &machine, true, false)));
    let first_mk = KeyCommit {
        epoch: 0,
        hash: machine_key_commit("a-1", "m-1", 0, &[8; 32]),
    };
    push(
        &mut hub,
        &mut entries,
        Action::KeyEpochs(KeyCommits {
            user: None,
            machines: vec![("m-1".into(), first_mk)],
        }),
    );
    let mut st = AgentState::enrolling("wss://hub.example", "a-1", "m-1", fingerprint(&ak.sign_public()), 5_000);
    let enrolled = st.absorb(&entries, 5_000);
    assert_eq!((enrolled.applied, enrolled.news.len(), enrolled.error), (4, 0, None), "history, not news");
    assert!(st.enrolled() && st.hosting());
    assert_eq!(st.root.genesis_hash, Some(entries[0].hash()), "the v3 genesis pinned");
    let at = entries.len();
    push(&mut hub, &mut entries, Action::AddDevice3(device("d-2", &phone, false, false)));
    push(&mut hub, &mut entries, Action::AddDevice3(device("d-3", &other, false, false)));
    push(
        &mut hub,
        &mut entries,
        Action::SetAccept {
            host: "m-1".into(),
            from: Accept::Devices(vec!["d-2".into()]),
        },
    );
    let later = st.absorb(&entries[at..], 6_000);
    assert_eq!((later.applied, later.news.len(), later.error), (3, 3, None));
    assert!(entries.iter().all(Entry::is_v3), "nothing but v3");
    let chain = st.chain.as_ref().unwrap();
    assert_eq!(chain.v3_from(), Some(0));
    chain.authorize_control("d-1", &admin.dh_public(), "m-1").expect("the admin");
    chain.authorize_control("d-2", &phone.dh_public(), "m-1").expect("a device it accepts");
    assert!(chain.authorize_control("d-3", &other.dh_public(), "m-1").is_err(), "one it does not");
    assert!(chain.authorize_control("m-1", &machine.dh_public(), "m-1").is_err(), "never itself");
    st.save(&files).unwrap();
    let loaded = AgentState::load(&files).unwrap().unwrap();
    assert!(loaded.enrolled() && loaded.hosting());
    assert_eq!(loaded.seq(), Some(entries.len() as u64 - 1));
}

#[test]
fn alarms_are_kept_bounded_and_not_repeated_within_the_hour() {
    let dir = tempfile::tempdir().unwrap();
    let files = AgentFiles::of(&Paths::for_instance(dir.path().to_path_buf(), "agentalarms"));
    let (entries, fp, _) = chain();
    let mut st = AgentState::enrolling("wss://hub.example", "a-1", "m-1", fp, 0);
    st.absorb(&entries, 0);
    assert!(st.note_alarm(1_000, "the hub served a fork"));
    assert!(!st.note_alarm(2_000, "the hub served a fork"), "the same alarm within the hour");
    assert!(st.note_alarm(1_000 + ALARM_REPEAT_MS, "the hub served a fork"), "again an hour on");
    // Alarms whose text varies are still few an hour.
    let later = 10 * ALARM_REPEAT_MS;
    let raised = (0..20)
        .filter(|i| st.note_alarm(later, &format!("device d-{i}'s view conflicts")))
        .count();
    assert_eq!(raised, MAX_ALARMS_PER_WINDOW);
    for i in 0..MAX_ALARMS {
        st.note_alarm(later + (i as u64 + 1) * ALARM_REPEAT_MS, &format!("alarm {i}"));
    }
    assert_eq!(st.alarms.len(), MAX_ALARMS);
    assert_eq!(st.alarms.last().unwrap().what, format!("alarm {}", MAX_ALARMS - 1));
    st.save(&files).unwrap();
    assert_eq!(AgentState::load(&files).unwrap().unwrap().alarms, st.alarms, "they survive a restart");
}

/// Review D3: which devices ever opened a channel survives a restart, and
/// a fresh enrollment's record is whole (it starts at seq 0).
#[test]
fn the_devices_that_opened_a_channel_are_kept_and_survive_a_restart() {
    let dir = tempfile::tempdir().unwrap();
    let files = AgentFiles::of(&Paths::for_instance(dir.path().to_path_buf(), "agentcontrollers"));
    let (entries, fp, _) = chain();
    let mut st = AgentState::enrolling("wss://hub.example", "a-1", "m-1", fp, 500);
    assert_eq!(st.controllers(), None, "nothing to say before a chain");
    st.absorb(&entries, 0);
    let none = st.controllers().unwrap();
    assert_eq!(
        (none.from, none.from_ms, none.seq, none.devices.len()),
        (0, 500, 1, 0),
        "whole from enrollment on, nobody yet"
    );
    assert!(st.note_controller("d-1", 7_000).is_some(), "news");
    assert!(st.note_controller("d-1", 8_000).is_none(), "seen before");
    assert!(st.note_controller("d-0", 9_000).is_some());
    st.save(&files).unwrap();
    let loaded = AgentState::load(&files).unwrap().unwrap();
    let record = loaded.controllers().unwrap();
    assert_eq!((record.from, record.from_ms, record.seq), (0, 500, 1));
    let seen = |id: &str, first_ms| Controller { id: id.into(), first_ms };
    assert_eq!(
        record.devices,
        vec![seen("d-0", 9_000), seen("d-1", 7_000)],
        "by id, each first seen by this agent's clock"
    );
}

/// A state file from before the record was kept: whoever opened a channel
/// before is unknown, so the record starts at the chain seq it was loaded
/// at — and stays there once saved.
#[test]
fn a_state_from_before_the_record_starts_it_at_the_seq_it_was_loaded_at() {
    let dir = tempfile::tempdir().unwrap();
    let files = AgentFiles::of(&Paths::for_instance(dir.path().to_path_buf(), "agentcontrollersold"));
    let (entries, fp, _) = chain();
    let mut st = AgentState::enrolling("wss://hub.example", "a-1", "m-1", fp, 0);
    st.absorb(&entries, 0);
    st.save(&files).unwrap();
    let path = files.state();
    let mut v: serde_json::Value = serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
    let map = v.as_object_mut().unwrap();
    for key in ["controllers", "controllers_from", "controllers_from_ms"] {
        assert!(map.remove(key).is_some(), "{key}");
    }
    droppen_base::fsutil::write_private_reporting_path(&path, &serde_json::to_vec(&v).unwrap()).unwrap();
    let before = droppen_base::time::now_ms_u64();
    let mut old = AgentState::load(&files).unwrap().unwrap();
    let record = old.controllers().unwrap();
    assert_eq!((record.from, record.seq, record.devices.len()), (1, 1, 0), "complete from the upgrade on");
    assert!(record.from_ms >= before, "from the load, by this agent's clock");
    assert!(old.note_controller("d-1", 5).is_some());
    old.save(&files).unwrap();
    let again = AgentState::load(&files).unwrap().unwrap().controllers().unwrap();
    assert_eq!((again.from, again.from_ms), (1, record.from_ms), "kept where it started");
    assert_eq!(again.devices.iter().map(|d| d.id.as_str()).collect::<Vec<_>>(), vec!["d-1"]);
}

/// At [`MAX_CONTROLLERS`] the device seen first makes room, and the record
/// is then complete only from the chain's seq of then.
#[test]
fn a_full_record_evicts_the_first_seen_and_starts_again_at_the_seq_of_then() {
    let (entries, fp, _) = chain();
    let mut st = AgentState::enrolling("wss://hub.example", "a-1", "m-1", fp, 0);
    st.absorb(&entries, 0);
    for i in 0..MAX_CONTROLLERS {
        assert!(st.note_controller(&format!("d-{i:03}"), 1_000 + i as u64).is_some());
    }
    assert_eq!(st.controllers().unwrap().from, 0, "full, not over");
    let before = st.controllers().unwrap();
    // Not saved: taken back, eviction and all.
    let noted = st.note_controller("d-new", 9_999).unwrap();
    st.unnote_controller(noted);
    assert_eq!(st.controllers().unwrap(), before, "as it was");
    assert!(st.note_controller("d-new", 9_999).is_some());
    let record = st.controllers().unwrap();
    let ids: Vec<&str> = record.devices.iter().map(|d| d.id.as_str()).collect();
    assert_eq!(ids.len(), MAX_CONTROLLERS);
    assert!(!ids.contains(&"d-000") && ids.contains(&"d-new"), "the first seen went");
    assert_eq!((record.from, record.from_ms), (1, 9_999), "complete only from the seq of then");
}

/// A device new to the record whose save fails is taken back, eviction
/// and all; one on the saved record stays, the save notwithstanding.
#[test]
fn recording_a_device_saves_it_or_takes_it_back() {
    let dir = tempfile::tempdir().unwrap();
    let files = AgentFiles::of(&Paths::for_instance(dir.path().to_path_buf(), "agentrecord"));
    let (entries, fp, _) = chain();
    let mut st = AgentState::enrolling("wss://hub.example", "a-1", "m-1", fp, 0);
    st.absorb(&entries, 0);
    assert_eq!(st.record_controller(&files, "d-1", 1_000), Recorded::New);
    assert_eq!(st.record_controller(&files, "d-1", 2_000), Recorded::Known);
    let before = st.controllers().unwrap();
    // Saves fail: the file's place is taken.
    let path = files.state();
    std::fs::remove_file(&path).unwrap();
    std::fs::create_dir_all(path.join("in-the-way")).unwrap();
    assert!(matches!(st.record_controller(&files, "d-2", 3_000), Recorded::Unsaved(_)));
    assert_eq!(st.controllers().unwrap(), before, "taken back");
    assert!(matches!(st.record_controller(&files, "d-1", 4_000), Recorded::KnownUnsaved(_)));
    std::fs::remove_dir_all(&path).unwrap();
    assert_eq!(st.record_controller(&files, "d-2", 5_000), Recorded::New, "saved this time");
    let ids: Vec<String> = AgentState::load(&files)
        .unwrap()
        .unwrap()
        .controllers()
        .unwrap()
        .devices
        .into_iter()
        .map(|d| d.id)
        .collect();
    assert_eq!(ids, vec!["d-1".to_string(), "d-2".to_string()]);
}

#[test]
fn machine_keys_round_trip_by_epoch() {
    let dir = tempfile::tempdir().unwrap();
    let files = AgentFiles::of(&Paths::for_instance(dir.path().to_path_buf(), "agentkeys"));
    assert!(files.load_machine_keys().unwrap().is_empty());
    files.store_machine_key(0, &[1; 32]).unwrap();
    files.store_machine_key(2, &[2; 32]).unwrap();
    let keys = files.load_machine_keys().unwrap();
    assert_eq!(keys.keys().copied().collect::<Vec<_>>(), vec![0, 2]);
    assert_eq!(*keys[&2], [2; 32]);
}

/// A new enrollment forgets what the last one left: its
/// `machine-keys.json` (the writer would seal under that file's newest
/// epoch) and its `streams.db` with `-wal`.
#[test]
fn a_new_enrollment_forgets_the_last_ones_keys_and_streams() {
    let dir = tempfile::tempdir().unwrap();
    let files = AgentFiles::of(&Paths::for_instance(dir.path().to_path_buf(), "agentreenroll"));
    files.store_machine_key(7, &[7; 32]).unwrap();
    let store = files.streams_db();
    std::fs::write(&store, b"old").unwrap();
    std::fs::write(format!("{}-wal", store.display()), b"old").unwrap();
    files.forget_enrollment_leftovers().unwrap();
    assert!(files.load_machine_keys().unwrap().is_empty());
    assert!(!store.exists());
    assert!(!std::path::Path::new(&format!("{}-wal", store.display())).exists());
    files.forget_enrollment_leftovers().unwrap();
}

#[test]
fn hex_round_trips() {
    assert_eq!(super::unhex(&super::hex(&[1, 2, 0xfe])).unwrap(), vec![1, 2, 0xfe]);
    assert!(super::unhex("0").is_none());
}

#[test]
fn stale_enrollment_cannot_overwrite_newer_enrollment_or_resurrect_deleted_state() {
    let dir = tempfile::tempdir().unwrap();
    let files = AgentFiles::of(&Paths::for_instance(dir.path().to_path_buf(), "agentguard"));
    let (entries, fp, _) = chain();

    // First enrollment (unconfirmed).
    let st1 = AgentState::enrolling("wss://hub.example", "a-1", "m-1", fp, 1_000);
    st1.save_new_enrollment(&files).unwrap();
    let loaded1 = AgentState::load(&files).unwrap().unwrap();
    assert_eq!(loaded1.enroll_nonce(), st1.enroll_nonce());

    // Second enrollment replaces the unconfirmed first one on disk.
    let mut st2 = AgentState::enrolling("wss://hub.example", "a-1", "m-2", fp, 2_000);
    assert_ne!(st2.enroll_nonce(), st1.enroll_nonce());
    st2.save_new_enrollment(&files).unwrap();

    // Stale writer from enrollment 1 is refused and leaves enrollment 2 intact.
    assert!(matches!(loaded1.save_checked(&files), Err(SaveError::Stale(_))));
    assert!(matches!(st1.save_checked(&files), Err(SaveError::Stale(_))));
    let on_disk = AgentState::load(&files).unwrap().unwrap();
    assert_eq!(on_disk.machine, "m-2");
    assert_eq!(on_disk.enroll_nonce(), st2.enroll_nonce());

    // Same enrollment: a stale snapshot with fewer chain entries cannot roll back disk.
    st2.absorb(&entries[..1], 2_100);
    st2.save(&files).unwrap();
    let stale_early = AgentState::load(&files).unwrap().unwrap();
    st2.absorb(&entries, 2_200);
    st2.save(&files).unwrap();
    assert!(matches!(stale_early.save_checked(&files), Err(SaveError::Stale(_))));
    assert_eq!(AgentState::load(&files).unwrap().unwrap().seq(), Some(1));

    // Legacy state.json without `enroll_nonce` loads, saves updates cleanly,
    // and still refuses to overwrite a newer enrollment.
    let legacy_files = AgentFiles::of(&Paths::for_instance(dir.path().to_path_buf(), "agentlegacy"));
    let st_old = AgentState::enrolling("wss://hub.example", "a-1", "m-old", fp, 1_000);
    st_old.save_new_enrollment(&legacy_files).unwrap();
    let path = legacy_files.state();
    let mut v: serde_json::Value = serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
    v.as_object_mut().unwrap().remove("enroll_nonce");
    droppen_base::fsutil::write_private_reporting_path(&path, &serde_json::to_vec(&v).unwrap()).unwrap();
    let mut loaded_legacy = AgentState::load(&legacy_files).unwrap().unwrap();
    assert_eq!(loaded_legacy.enroll_nonce(), None);
    loaded_legacy.display_name = Some("legacy-host".into());
    loaded_legacy.save(&legacy_files).unwrap();
    assert_eq!(
        AgentState::load(&legacy_files).unwrap().unwrap().display_name.as_deref(),
        Some("legacy-host")
    );
    let st_new = AgentState::enrolling("wss://hub.example", "a-1", "m-new", fp, 2_000);
    st_new.save_new_enrollment(&legacy_files).unwrap();
    assert!(matches!(loaded_legacy.save_checked(&legacy_files), Err(SaveError::Stale(_))));
    assert!(matches!(loaded_legacy.record_controller(&legacy_files, "d-1", 2_500), Recorded::Stale(_)));
    assert_eq!(AgentState::load(&legacy_files).unwrap().unwrap().machine, "m-new");

    // Confirmed enrollment refuses save_new_enrollment and keeps leftovers intact.
    let confirmed_files = AgentFiles::of(&Paths::for_instance(dir.path().to_path_buf(), "agentconfirmed"));
    let mut confirmed = AgentState::enrolling("wss://hub.example", "a-1", "m-1", fp, 3_000);
    confirmed.absorb(&entries, 3_000);
    assert!(confirmed.enrolled());
    confirmed.save(&confirmed_files).unwrap();
    confirmed_files.store_machine_key(0, &[5; 32]).unwrap();
    let intruder = AgentState::enrolling("wss://hub.example", "a-1", "m-3", fp, 4_000);
    assert!(matches!(
        intruder.save_new_enrollment(&confirmed_files),
        Err(super::super::enroll::BeginError::Enrolled(_))
    ));
    assert_eq!(AgentState::load(&confirmed_files).unwrap().unwrap().machine, "m-1");
    assert!(!confirmed_files.load_machine_keys().unwrap().is_empty());

    // A state loaded from disk refuses to resurrect state.json after forget/unenroll.
    let loaded_confirmed = AgentState::load(&confirmed_files).unwrap().unwrap();
    confirmed_files.forget_enrollment().unwrap();
    assert!(!confirmed_files.has_state());
    assert!(matches!(loaded_confirmed.save_checked(&confirmed_files), Err(SaveError::Stale(_))));
    assert!(!confirmed_files.has_state());
}

#[test]
fn forget_enrollment_matching_only_removes_matching_unconfirmed_state() {
    let dir = tempfile::tempdir().unwrap();
    let files = AgentFiles::of(&Paths::for_instance(dir.path().to_path_buf(), "agentforgetmatch"));
    let (entries, fp, _) = chain();

    let st1 = AgentState::enrolling("wss://hub.example", "a-1", "m-1", fp, 1_000);
    let nonce1 = st1.enroll_nonce().unwrap().to_string();
    st1.save_new_enrollment(&files).unwrap();

    // Wrong nonce leaves state alone.
    assert!(!files.forget_enrollment_matching(Some("wrong-nonce")).unwrap());
    assert!(files.has_state());

    // Confirmed state is never removed even when the nonce matches.
    let mut confirmed = AgentState::load(&files).unwrap().unwrap();
    confirmed.absorb(&entries, 1_500);
    assert!(confirmed.enrolled());
    confirmed.save(&files).unwrap();
    assert!(!files.forget_enrollment_matching(Some(&nonce1)).unwrap());
    assert!(files.has_state());

    // Matching unconfirmed state is removed.
    files.forget_enrollment().unwrap();
    let st2 = AgentState::enrolling("wss://hub.example", "a-1", "m-2", fp, 2_000);
    let nonce2 = st2.enroll_nonce().unwrap().to_string();
    st2.save_new_enrollment(&files).unwrap();
    assert!(files.forget_enrollment_matching(Some(&nonce2)).unwrap());
    assert!(!files.has_state());
}
