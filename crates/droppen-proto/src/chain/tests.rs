use super::*;
use crate::keys::DhKeypair;
use crate::testing::bytes32;

pub(crate) struct Fixture {
    pub ak: SigningKey,
    /// The recovery secret the user keeps; `recovery.signing` is RSK.
    pub rk: [u8; 16],
    pub recovery: RecoveryKeys,
    pub devices: Vec<(SigningKey, DhKeypair)>,
    pub machine: (SigningKey, DhKeypair),
}

pub(crate) fn fixture() -> Fixture {
    let rk: [u8; 16] = bytes32(150)[..16].try_into().unwrap();
    Fixture {
        ak: SigningKey::from_bytes(&bytes32(100)),
        rk,
        recovery: recovery_keys(&rk),
        devices: (0..4)
            .map(|i| (SigningKey::from_bytes(&bytes32(200 + i)), DhKeypair::from_secret(bytes32(300 + i))))
            .collect(),
        machine: (SigningKey::from_bytes(&bytes32(400)), DhKeypair::from_secret(bytes32(401))),
    }
}

pub(crate) fn device_info(f: &Fixture, i: usize, full: bool) -> DeviceInfo {
    DeviceInfo {
        id: format!("dev-{i}"),
        sign_key: f.devices[i].0.verifying_key().to_bytes(),
        dh_key: f.devices[i].1.public(),
        full,
    }
}

pub(crate) fn machine_info(f: &Fixture) -> MachineInfo {
    MachineInfo {
        id: "m-1".into(),
        sign_key: f.machine.0.verifying_key().to_bytes(),
        dh_key: f.machine.1.public(),
    }
}

pub(crate) fn h() -> ChainClock {
    ChainClock::history()
}

/// genesis(dev-0, RSK) → add dev-1 (full) → add m-1 → add dev-2 (limited) → remove dev-1.
pub(crate) fn sample_chain(f: &Fixture) -> Vec<Entry> {
    let ak = f.ak.verifying_key().to_bytes();
    let rsk = RecoveryKey::new(&f.recovery.signing, "acct-1", &ak);
    let mut entries = vec![genesis_draft("acct-1", ak, device_info(f, 0, true), Some(rsk), 1_000).sign(&f.ak)];
    let mut state = ChainState::verify(&entries, None, &mut h()).unwrap();
    let by_dev0 = Signer::Device("dev-0".into());
    for (action, ms) in [
        (Action::AddDevice(device_info(f, 1, true)), 2_000),
        (Action::AddMachine(machine_info(f)), 3_000),
        (Action::AddDevice(device_info(f, 2, false)), 4_000),
        (Action::RemoveDevice("dev-1".into()), 5_000),
    ] {
        let entry = state.draft(by_dev0.clone(), action, ms).sign(&f.devices[0].0);
        state.apply(&entry, &mut h()).unwrap();
        entries.push(entry);
    }
    entries
}

pub(crate) fn recovered_device(f: &Fixture) -> DeviceInfo {
    DeviceInfo {
        id: "dev-r".into(),
        ..device_info(f, 3, true)
    }
}

#[test]
fn a_valid_chain_verifies_and_round_trips() {
    let f = fixture();
    let entries = sample_chain(&f);
    for entry in &entries {
        assert_eq!(&Entry::decode(&entry.encode()).unwrap(), entry);
    }
    let pin = crate::identity::fingerprint(&f.ak.verifying_key().to_bytes());
    let state = ChainState::verify(&entries, Some(&pin), &mut h()).unwrap();
    assert_eq!(state.seq(), 4);
    assert!(state.device("dev-0").is_some());
    assert!(state.device("dev-1").is_none(), "removed");
    assert!(state.device("dev-2").is_some());
    assert!(state.machine("m-1").is_some());
    state.authorize_device("dev-0", &f.devices[0].1.public()).unwrap();
    assert!(
        state.authorize_device("dev-1", &f.devices[1].1.public()).is_err(),
        "a removed device cannot handshake"
    );
    assert!(
        state.authorize_device("dev-0", &f.devices[2].1.public()).is_err(),
        "the key must match the id"
    );
    assert_eq!(state.full_device_key("dev-0"), Ok(f.devices[0].1.public()));
    assert!(state.full_device_key("dev-2").is_err(), "a limited device cannot deliver keys");
    assert_eq!(state.suffix(2), &entries[3..]);
}

#[test]
fn the_pinned_account_key_is_enforced() {
    let f = fixture();
    assert_eq!(
        ChainState::verify(&sample_chain(&f), Some(&[0; 16]), &mut h()),
        Err(ChainError::PinMismatch)
    );
}

#[test]
fn an_enrolled_agent_pins_the_genesis_entry_itself() {
    let f = fixture();
    let entries = sample_chain(&f);
    let fp = crate::identity::fingerprint(&f.ak.verifying_key().to_bytes());
    let root = TrustRoot::from_fingerprint(fp);
    let first = ChainState::verify_rooted(&entries, &root, &mut h()).unwrap();
    let pinned = root.pinned_to(&first);
    assert_eq!(pinned.genesis_hash, Some(entries[0].hash()));
    ChainState::verify_rooted(&entries, &pinned, &mut h()).unwrap();
    // A second genesis under the same AK (say it leaked): same fingerprint,
    // different entry. The fingerprint alone would let it through.
    let other = genesis_draft("acct-1", f.ak.verifying_key().to_bytes(), device_info(&f, 3, true), None, 1_000).sign(&f.ak);
    ChainState::verify_rooted(std::slice::from_ref(&other), &root, &mut h()).unwrap();
    assert_eq!(
        ChainState::verify_rooted(std::slice::from_ref(&other), &pinned, &mut h()),
        Err(ChainError::GenesisMismatch)
    );
}

#[test]
fn applying_an_entry_records_when_this_verifier_first_saw_it() {
    let f = fixture();
    let entries = sample_chain(&f);
    let mut clock = ChainClock::live(5_000, 0);
    let mut state = ChainState::verify(&entries[..2], None, &mut clock).unwrap();
    clock.set_now(9_000);
    state.merge(&entries, &mut clock).unwrap();
    assert_eq!(
        clock.first_seen().iter().map(|(&s, &t)| (s, t)).collect::<Vec<_>>(),
        vec![(1, 5_000), (2, 9_000), (3, 9_000), (4, 9_000)]
    );
    clock.set_now(10_000);
    state.merge(&entries, &mut clock).unwrap();
    assert_eq!(clock.first_seen()[&2], 9_000, "a second sighting changes nothing");
    assert!(clock.is_live() && !ChainClock::history().is_live());
}

#[test]
fn tampering_with_any_entry_is_detected() {
    let f = fixture();
    let entries = sample_chain(&f);
    for i in 0..entries.len() {
        let mut bytes = entries[i].encode();
        for at in [bytes.len() - 70, bytes.len() - 1] {
            bytes[at] ^= 1;
            let mut tampered = entries.clone();
            if let Ok(entry) = Entry::decode(&bytes) {
                tampered[i] = entry;
                assert!(ChainState::verify(&tampered, None, &mut h()).is_err(), "entry {i} byte {at}");
            }
            bytes[at] ^= 1;
        }
    }
}

#[test]
fn reordering_dropping_and_splicing_are_detected() {
    let f = fixture();
    let entries = sample_chain(&f);
    let mut swapped = entries.clone();
    swapped.swap(1, 2);
    assert!(matches!(ChainState::verify(&swapped, None, &mut h()), Err(ChainError::OutOfOrder { .. })));
    let mut dropped = entries.clone();
    dropped.remove(2);
    assert!(matches!(ChainState::verify(&dropped, None, &mut h()), Err(ChainError::OutOfOrder { .. })));
    let mut state = ChainState::verify(&entries[..2], None, &mut h()).unwrap();
    let mut other = state.draft(Signer::Device("dev-0".into()), Action::AddMachine(machine_info(&f)), 0);
    other.prev = [7; 32];
    assert_eq!(
        state.apply(&other.sign(&f.devices[0].0), &mut h()),
        Err(ChainError::BrokenLink { seq: 2 })
    );
}

#[test]
fn the_account_key_signs_genesis_and_nothing_else() {
    let f = fixture();
    let mut state = ChainState::verify(&sample_chain(&f), None, &mut h()).unwrap();
    for action in [
        Action::RecoveryJoin(recovered_device(&f)),
        Action::RemoveMachine("m-1".into()),
        Action::AddDevice(recovered_device(&f)),
    ] {
        let by_ak = state.draft(Signer::Account, action, 0).sign(&f.ak);
        assert!(matches!(state.apply(&by_ak, &mut h()), Err(ChainError::NotAllowed { .. })));
    }
}

#[test]
fn only_current_active_full_devices_may_sign() {
    let f = fixture();
    let mut state = ChainState::verify(&sample_chain(&f), None, &mut h()).unwrap();
    let by_removed = state
        .draft(Signer::Device("dev-1".into()), Action::RemoveDevice("dev-0".into()), 0)
        .sign(&f.devices[1].0);
    assert!(matches!(state.apply(&by_removed, &mut h()), Err(ChainError::UnknownId { .. })));
    let by_limited = state
        .draft(Signer::Device("dev-2".into()), Action::RemoveMachine("m-1".into()), 0)
        .sign(&f.devices[2].0);
    assert!(matches!(state.apply(&by_limited, &mut h()), Err(ChainError::NotAllowed { .. })));
    let forged = state
        .draft(Signer::Device("dev-0".into()), Action::RemoveMachine("m-1".into()), 0)
        .sign(&f.devices[1].0);
    assert!(matches!(state.apply(&forged, &mut h()), Err(ChainError::BadSignature { .. })));
    let by_rsk = state
        .draft(Signer::Recovery, Action::RemoveMachine("m-1".into()), 0)
        .sign(&f.recovery.signing);
    assert!(matches!(state.apply(&by_rsk, &mut h()), Err(ChainError::NotAllowed { .. })));
}

#[test]
fn removing_the_device_that_set_the_recovery_key_or_came_back_with_it_clears_it() {
    let f = fixture();
    // Genesis (dev-0) set it; the sample chain removes only dev-1.
    let mut state = ChainState::verify(&sample_chain(&f), None, &mut h()).unwrap();
    assert!(state.recovery_key().is_some(), "dev-1 neither set it nor recovered with it");
    // A recovered device, approved, then removed: it knew RK, so RK stops counting.
    let join = state
        .draft(Signer::Recovery, Action::RecoveryJoin(recovered_device(&f)), 6_000)
        .sign(&f.recovery.signing);
    state.apply(&join, &mut h()).unwrap();
    let ok = state
        .draft(Signer::Device("dev-0".into()), Action::ApproveDevice("dev-r".into()), 6_001)
        .sign(&f.devices[0].0);
    state.apply(&ok, &mut h()).unwrap();
    let mut removed = state.clone();
    let rm = removed
        .draft(Signer::Device("dev-0".into()), Action::RemoveDevice("dev-r".into()), 6_002)
        .sign(&f.devices[0].0);
    removed.apply(&rm, &mut h()).unwrap();
    assert_eq!(removed.recovery_key(), None);
    // With RK cleared, the recovery key can no longer bring anyone in.
    let again = removed
        .draft(
            Signer::Recovery,
            Action::RecoveryJoin(DeviceInfo {
                id: "dev-q".into(),
                ..recovered_device(&f)
            }),
            6_003,
        )
        .sign(&f.recovery.signing);
    assert!(matches!(removed.apply(&again, &mut h()), Err(ChainError::NotAllowed { .. })));
    // dev-r sets a new key, then dev-0 removes dev-r: the key it set goes too.
    let new_rsk = SigningKey::from_bytes(&bytes32(160));
    let ak = f.ak.verifying_key().to_bytes();
    let set = state
        .draft(
            Signer::Device("dev-r".into()),
            Action::SetRecoveryKey(Some(RecoveryKey::new(&new_rsk, "acct-1", &ak))),
            6_004,
        )
        .sign(&f.devices[3].0);
    state.apply(&set, &mut h()).unwrap();
    assert_eq!(state.recovery_key(), Some(new_rsk.verifying_key().to_bytes()));
    let rm = state
        .draft(Signer::Device("dev-0".into()), Action::RemoveDevice("dev-r".into()), 6_005)
        .sign(&f.devices[0].0);
    state.apply(&rm, &mut h()).unwrap();
    assert_eq!(state.recovery_key(), None);
    // A key set by a device that stays is kept when another is removed.
    let f2 = fixture();
    let mut s2 = ChainState::verify(&sample_chain(&f2)[..4], None, &mut h()).unwrap();
    let set = s2
        .draft(
            Signer::Device("dev-0".into()),
            Action::SetRecoveryKey(Some(RecoveryKey::new(&new_rsk, "acct-1", &ak))),
            7_000,
        )
        .sign(&f2.devices[0].0);
    s2.apply(&set, &mut h()).unwrap();
    let rm = s2
        .draft(Signer::Device("dev-0".into()), Action::RemoveDevice("dev-1".into()), 7_001)
        .sign(&f2.devices[0].0);
    s2.apply(&rm, &mut h()).unwrap();
    assert!(s2.recovery_key().is_some());
}

#[test]
fn a_sole_full_device_vouches_for_itself_and_any_other_full_device_counts() {
    let f = fixture();
    let entries = sample_chain(&f);
    let mut clock = ChainClock::live(1_000, 0);
    let mut state = ChainState::verify(&entries[..4], None, &mut clock).unwrap();
    let day = RECOVERY_DELAY_MS;
    // dev-0 removes dev-1 and is the sole full device: its own word counts
    // at once (the M2 day of distrust is gone; alerts replace it).
    clock.set_now(10_000);
    state.apply(&entries[4], &mut clock).unwrap();
    let own = Attestation::create(&state, "dev-0", &f.devices[0].0, 10_000);
    assert_eq!(state.freshness("dev-0", std::slice::from_ref(&own), 10_000, day), Ok(Freshness::Fresh));
    // With a second full device (a recovered one, approved), each needs the other.
    let join = state
        .draft(Signer::Recovery, Action::RecoveryJoin(recovered_device(&f)), 0)
        .sign(&f.recovery.signing);
    state.apply(&join, &mut clock).unwrap();
    let ok = state
        .draft(Signer::Device("dev-0".into()), Action::ApproveDevice("dev-r".into()), 0)
        .sign(&f.devices[0].0);
    state.apply(&ok, &mut clock).unwrap();
    let t = clock.now_ms();
    let by_r = Attestation::create(&state, "dev-r", &f.devices[3].0, t);
    let by_0 = Attestation::create(&state, "dev-0", &f.devices[0].0, t);
    assert_eq!(state.freshness("dev-0", std::slice::from_ref(&by_r), t, day), Ok(Freshness::Fresh));
    assert_eq!(state.freshness("dev-r", std::slice::from_ref(&by_0), t, day), Ok(Freshness::Fresh));
    assert_eq!(
        state.freshness("dev-r", std::slice::from_ref(&by_r), t, day),
        Ok(Freshness::Stale { newest_ms: None })
    );
    // Too old an attestation does not count.
    assert_eq!(
        state.freshness("dev-0", std::slice::from_ref(&by_r), t + day + 1, day),
        Ok(Freshness::Stale { newest_ms: Some(t) })
    );
}

#[test]
fn key_epochs_go_one_at_a_time_and_keys_are_checked_against_them() {
    let f = fixture();
    let mut state = ChainState::verify(&sample_chain(&f), None, &mut h()).unwrap();
    let by0 = Signer::Device("dev-0".into());
    let uk0 = [1u8; 32];
    let mk0 = [2u8; 32];
    let commit = |user: Option<(u32, [u8; 32])>, machines: Vec<(&str, u32, [u8; 32])>| KeyCommits {
        user: user.map(|(epoch, key)| KeyCommit {
            epoch,
            hash: user_key_commit("acct-1", epoch, &key),
        }),
        machines: machines
            .into_iter()
            .map(|(m, epoch, key)| {
                (
                    m.to_string(),
                    KeyCommit {
                        epoch,
                        hash: machine_key_commit("acct-1", m, epoch, &key),
                    },
                )
            })
            .collect(),
    };
    let first = state
        .draft(by0.clone(), Action::KeyEpochs(commit(Some((0, uk0)), vec![("m-1", 0, mk0)])), 0)
        .sign(&f.devices[0].0);
    state.apply(&first, &mut h()).unwrap();
    assert_eq!(Entry::decode(&first.encode()).unwrap(), first);
    assert_eq!((state.latest_user_epoch(), state.latest_machine_epoch("m-1")), (Some(0), Some(0)));
    state.check_user_key(0, &uk0).unwrap();
    state.check_machine_key("m-1", 0, &mk0).unwrap();
    assert_eq!(
        state.check_user_key(0, &[9; 32]),
        Err(ChainError::KeyMismatch { id: String::new(), epoch: 0 })
    );
    assert_eq!(
        state.check_machine_key("m-1", 1, &mk0),
        Err(ChainError::UncommittedKey { id: "m-1".into(), epoch: 1 })
    );
    assert!(state.check_machine_key("m-1", 0, &uk0).is_err(), "a user key is not a machine key");
    // Skipping an epoch, repeating one, an unknown machine, a removed signer, nothing at all: refused.
    for bad in [
        commit(Some((2, uk0)), vec![]),
        commit(Some((0, uk0)), vec![]),
        commit(None, vec![("m-1", u32::MAX, mk0)]),
        commit(None, vec![("m-1", 1, mk0), ("m-1", 2, mk0)]),
        commit(None, vec![("m-9", 0, mk0)]),
        KeyCommits::default(),
    ] {
        let e = state.draft(by0.clone(), Action::KeyEpochs(bad), 0).sign(&f.devices[0].0);
        assert!(state.clone().apply(&e, &mut h()).is_err());
    }
    let by_removed = state
        .draft(Signer::Device("dev-1".into()), Action::KeyEpochs(commit(Some((1, uk0)), vec![])), 0)
        .sign(&f.devices[1].0);
    assert!(matches!(state.clone().apply(&by_removed, &mut h()), Err(ChainError::UnknownId { .. })));
    let next = state
        .draft(by0, Action::KeyEpochs(commit(Some((1, [3; 32])), vec![("m-1", 1, [4; 32])])), 0)
        .sign(&f.devices[0].0);
    state.apply(&next, &mut h()).unwrap();
    assert_eq!((state.user_key_epochs(), state.machine_key_epochs("m-1")), (2, 2));
}

#[test]
fn a_recovery_key_needs_its_proof_over_this_account() {
    let f = fixture();
    let ak = f.ak.verifying_key().to_bytes();
    let good = RecoveryKey::new(&f.recovery.signing, "acct-1", &ak);
    // Another account's proof, or another root's, does not hold here.
    for bad in [
        RecoveryKey::new(&f.recovery.signing, "acct-2", &ak),
        RecoveryKey::new(&f.recovery.signing, "acct-1", &[7; 32]),
        RecoveryKey { proof: [0; 64], ..good },
    ] {
        let g = genesis_draft("acct-1", ak, device_info(&f, 0, true), Some(bad), 1_000).sign(&f.ak);
        assert!(matches!(ChainState::genesis(&g, None), Err(ChainError::NotAllowed { seq: 0, .. })));
    }
    let mut state = ChainState::verify(&sample_chain(&f), None, &mut h()).unwrap();
    let bad = RecoveryKey::new(&SigningKey::from_bytes(&bytes32(161)), "acct-1", &[7; 32]);
    let set = state
        .draft(Signer::Device("dev-0".into()), Action::SetRecoveryKey(Some(bad)), 0)
        .sign(&f.devices[0].0);
    assert!(matches!(state.apply(&set, &mut h()), Err(ChainError::NotAllowed { .. })));
}

#[test]
fn a_recovered_device_stays_pending_until_approved_and_cannot_act() {
    let f = fixture();
    let mut state = ChainState::verify(&sample_chain(&f), None, &mut h()).unwrap();
    let join = state
        .draft(Signer::Recovery, Action::RecoveryJoin(recovered_device(&f)), 6_000)
        .sign(&f.recovery.signing);
    state.apply(&join, &mut h()).unwrap();
    assert_eq!(state.pending_recoveries(), vec![("dev-r", 5)]);
    assert!(
        state.authorize_device("dev-r", &f.devices[3].1.public()).is_err(),
        "pending: no handshakes"
    );
    let kick = state
        .draft(Signer::Device("dev-r".into()), Action::RemoveDevice("dev-0".into()), 6_001)
        .sign(&f.devices[3].0);
    assert!(
        matches!(state.apply(&kick, &mut h()), Err(ChainError::UnknownId { .. })),
        "pending: no signing"
    );
    let fake = state
        .draft(
            Signer::Device("dev-0".into()),
            Action::RecoveryJoin(DeviceInfo {
                id: "dev-z".into(),
                ..recovered_device(&f)
            }),
            0,
        )
        .sign(&f.devices[0].0);
    assert!(
        matches!(state.apply(&fake, &mut h()), Err(ChainError::NotAllowed { .. })),
        "only RSK signs recovery entries"
    );
    state
        .apply(
            &state
                .draft(Signer::Device("dev-0".into()), Action::ApproveDevice("dev-r".into()), 6_002)
                .sign(&f.devices[0].0),
            &mut h(),
        )
        .unwrap();
    state.authorize_device("dev-r", &f.devices[3].1.public()).unwrap();
    assert!(state.device("dev-r").unwrap().via_recovery);
}

#[test]
fn self_activation_waits_out_the_delay_on_the_verifiers_own_clock() {
    let f = fixture();
    let entries = sample_chain(&f);
    let base = ChainState::verify(&entries, None, &mut h()).unwrap();
    let join = base
        .draft(Signer::Recovery, Action::RecoveryJoin(recovered_device(&f)), 6_000)
        .sign(&f.recovery.signing);
    let mut after_join = base.clone();
    after_join.apply(&join, &mut h()).unwrap();
    let activate = after_join
        .draft(Signer::Recovery, Action::ActivateRecovered("dev-r".into()), 6_001)
        .sign(&f.recovery.signing);

    // A live verifier (an agent) first sees the join at t = 1000.
    let mut clock = ChainClock::live(1_000, 5);
    let mut state = base.clone();
    clock.observe(5);
    state.apply(&join, &mut clock).unwrap();
    clock.set_now(1_000 + RECOVERY_DELAY_MS - 1);
    assert_eq!(
        state.apply(&activate, &mut clock),
        Err(ChainError::TooEarly {
            seq: 6,
            ready_ms: 1_000 + RECOVERY_DELAY_MS
        })
    );
    assert!(state.device("dev-r").is_none(), "nothing changed");
    clock.set_now(1_000 + RECOVERY_DELAY_MS);
    state.apply(&activate, &mut clock).unwrap();
    assert!(state.device("dev-r").is_some());

    // A device bootstrapping later takes the history as it is.
    let mut history = entries.clone();
    history.extend([join.clone(), activate.clone()]);
    assert!(ChainState::verify(&history, None, &mut h()).unwrap().device("dev-r").is_some());

    // Within the window, any full device vetoes the join.
    let mut vetoed = after_join.clone();
    vetoed
        .apply(
            &vetoed
                .draft(Signer::Device("dev-0".into()), Action::RemoveDevice("dev-r".into()), 7_000)
                .sign(&f.devices[0].0),
            &mut h(),
        )
        .unwrap();
    assert!(vetoed.pending_recoveries().is_empty());
    let late = vetoed
        .draft(Signer::Recovery, Action::ActivateRecovered("dev-r".into()), 8_000)
        .sign(&f.recovery.signing);
    assert!(matches!(vetoed.apply(&late, &mut h()), Err(ChainError::NotAllowed { .. })));
}

#[test]
fn the_recovery_key_can_be_replaced_or_removed_by_a_full_device() {
    let f = fixture();
    let mut state = ChainState::verify(&sample_chain(&f), None, &mut h()).unwrap();
    let new_rk = recovery_keys(&[9; 16]);
    state
        .apply(
            &state
                .draft(
                    Signer::Device("dev-0".into()),
                    Action::SetRecoveryKey(Some(RecoveryKey::new(&new_rk.signing, "acct-1", &f.ak.verifying_key().to_bytes()))),
                    0,
                )
                .sign(&f.devices[0].0),
            &mut h(),
        )
        .unwrap();
    let old = state
        .draft(Signer::Recovery, Action::RecoveryJoin(recovered_device(&f)), 0)
        .sign(&f.recovery.signing);
    assert!(
        matches!(state.apply(&old, &mut h()), Err(ChainError::BadSignature { .. })),
        "the old RK is dead"
    );
    state
        .apply(
            &state
                .draft(Signer::Device("dev-0".into()), Action::SetRecoveryKey(None), 0)
                .sign(&f.devices[0].0),
            &mut h(),
        )
        .unwrap();
    let any = state
        .draft(Signer::Recovery, Action::RecoveryJoin(recovered_device(&f)), 0)
        .sign(&new_rk.signing);
    assert!(matches!(state.apply(&any, &mut h()), Err(ChainError::NotAllowed { .. })));
}

#[test]
fn ids_are_never_reused_and_the_last_full_device_stays() {
    let f = fixture();
    let mut state = ChainState::verify(&sample_chain(&f), None, &mut h()).unwrap();
    let reuse = state
        .draft(Signer::Device("dev-0".into()), Action::AddDevice(device_info(&f, 1, true)), 0)
        .sign(&f.devices[0].0);
    assert!(matches!(state.apply(&reuse, &mut h()), Err(ChainError::DuplicateId { .. })));
    let last = state
        .draft(Signer::Device("dev-0".into()), Action::RemoveDevice("dev-0".into()), 0)
        .sign(&f.devices[0].0);
    assert_eq!(state.apply(&last, &mut h()), Err(ChainError::LastFullDevice { seq: 5 }));
    let late = state
        .draft(
            Signer::Account,
            Action::Genesis {
                account_key: [1; 32],
                device: device_info(&f, 0, true),
                recovery_key: None,
            },
            0,
        )
        .sign(&f.ak);
    assert!(matches!(state.apply(&late, &mut h()), Err(ChainError::LateGenesis { .. })));
}

#[test]
fn weak_and_non_canonical_keys_are_refused() {
    let f = fixture();
    let mut state = ChainState::verify(&sample_chain(&f)[..1], None, &mut h()).unwrap();
    let mut identity = [0u8; 32];
    identity[0] = 1;
    let mut high_bit = f.devices[1].1.public();
    high_bit[31] |= 0x80;
    for device in [
        DeviceInfo {
            id: "w1".into(),
            sign_key: identity,
            dh_key: f.devices[1].1.public(),
            full: true,
        },
        DeviceInfo {
            id: "w2".into(),
            sign_key: f.devices[1].0.verifying_key().to_bytes(),
            dh_key: [0; 32],
            full: true,
        },
        DeviceInfo {
            id: "w3".into(),
            sign_key: f.devices[1].0.verifying_key().to_bytes(),
            dh_key: high_bit,
            full: true,
        },
    ] {
        let entry = state
            .draft(Signer::Device("dev-0".into()), Action::AddDevice(device), 0)
            .sign(&f.devices[0].0);
        assert!(matches!(state.apply(&entry, &mut h()), Err(ChainError::WeakKey { .. })));
    }
}

#[test]
fn rollback_forks_and_merges() {
    let f = fixture();
    let entries = sample_chain(&f);
    let full = ChainState::verify(&entries, None, &mut h()).unwrap();
    let seen = full.checkpoint();
    let old = ChainState::verify(&entries[..4], None, &mut h()).unwrap();
    assert_eq!(old.check_extends(&seen), Err(ChainError::Rollback { seen: 4, offered: 3 }));
    let mut fork = old.clone();
    fork.apply(
        &fork
            .draft(Signer::Device("dev-0".into()), Action::RemoveMachine("m-1".into()), 9)
            .sign(&f.devices[0].0),
        &mut h(),
    )
    .unwrap();
    assert_eq!(fork.check_extends(&seen), Err(ChainError::Fork { seq: 4 }));
    let mut lagging = old.clone();
    assert_eq!(lagging.merge(full.suffix(3), &mut h()), Ok(1));
    assert_eq!(lagging.checkpoint(), seen);
    assert_eq!(lagging.clone().merge(fork.suffix(1), &mut h()), Err(ChainError::Fork { seq: 4 }));
}

#[test]
fn attestations_say_whether_someone_else_vouched_for_this_head() {
    let f = fixture();
    let entries = sample_chain(&f);
    let mut state = ChainState::verify(&entries, None, &mut h()).unwrap();
    // dev-0 is the only full device left, so its own attestation counts for it.
    let att0 = Attestation::create(&state, "dev-0", &f.devices[0].0, 10_000);
    assert_eq!(Attestation::decode(&att0.encode()).unwrap(), att0);
    assert_eq!(
        state.freshness("dev-0", std::slice::from_ref(&att0), 11_000, 3_600_000),
        Ok(Freshness::Fresh)
    );
    assert_eq!(
        state.freshness("dev-0", std::slice::from_ref(&att0), 10_000 + 3_600_001, 3_600_000),
        Ok(Freshness::Stale { newest_ms: Some(10_000) })
    );
    // With a second full device, a requester's own attestation does not count.
    state
        .apply(
            &state
                .draft(Signer::Device("dev-0".into()), Action::AddDevice(device_info(&f, 3, true)), 0)
                .sign(&f.devices[0].0),
            &mut h(),
        )
        .unwrap();
    let own = Attestation::create(&state, "dev-0", &f.devices[0].0, 20_000);
    let other = Attestation::create(&state, "dev-3", &f.devices[3].0, 20_000);
    assert_eq!(
        state.freshness("dev-0", std::slice::from_ref(&own), 20_001, 3_600_000),
        Ok(Freshness::Stale { newest_ms: None })
    );
    assert_eq!(state.freshness("dev-0", &[own, other], 20_001, 3_600_000), Ok(Freshness::Fresh));
    // An attestation of entries this view lacks means: catch up first.
    let stale = ChainState::verify(&entries, None, &mut h()).unwrap();
    let behind = Attestation::create(&state, "dev-0", &f.devices[0].0, 20_000);
    assert_eq!(stale.freshness("dev-2", &[behind], 20_001, 3_600_000), Ok(Freshness::Behind { seq: 5 }));
    let mut forged = Attestation::create(&state, "dev-3", &f.devices[3].0, 20_000);
    forged.signature[0] ^= 1;
    assert_eq!(state.check_attestation(&forged), Err(ChainError::BadAttestation("bad signature")));
}
