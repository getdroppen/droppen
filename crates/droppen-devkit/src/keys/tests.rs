use std::collections::BTreeMap;

use droppen_proto::chain::{
    genesis3_draft, genesis_draft, machine_key_commit, recovery_keys, user_key_commit, Action, ChainClock, ChainState, DeviceInfo, DeviceV3, Flags,
    KeyCommit, KeyCommits, RecoveryKey, RecoveryKeys, Signer,
};
use droppen_proto::identity::MachineIdentity;
use droppen_proto::wrap::{self, context, Purpose, SealContext, SealedKey};
use rand::rngs::OsRng;

use crate::hex;

use super::inspect::key_epochs;
use super::{held_user_key, open_machine_copies, open_recovery_package, user_key_stale};

const ACCOUNT: &str = "a-1";
const UK0: [u8; 32] = [0x10; 32];
const MK0: [u8; 32] = [0x20; 32];

struct Fixture {
    chain: ChainState,
    rk: RecoveryKeys,
    d1: MachineIdentity,
    d2: MachineIdentity,
}

fn apply(chain: &mut ChainState, by: &MachineIdentity, id: &str, action: Action) {
    let e = chain.draft(Signer::Device(id.into()), action, 2).sign(by.signing_key());
    chain.apply(&e, &mut ChainClock::history()).unwrap();
}

/// `d-1` founds the account with recovery words, admin `d-2` joins, host
/// `m-1` gets machine key epoch 0 and the account user key epoch 0 (v3
/// when `v3`).
fn fixture(v3: bool) -> Fixture {
    let ak = MachineIdentity::from_seed(&[1; 32]);
    let (d1, d2, m) = (
        MachineIdentity::from_seed(&[2; 32]),
        MachineIdentity::from_seed(&[3; 32]),
        MachineIdentity::from_seed(&[4; 32]),
    );
    let rk = recovery_keys(&[9; 16]);
    let recovery = Some(RecoveryKey::new(&rk.signing, ACCOUNT, &ak.sign_public()));
    let v3_device = |id: &str, k: &MachineIdentity, host: bool| DeviceV3 {
        id: id.into(),
        sign_key: k.sign_public(),
        dh_key: k.dh_public(),
        flags: Flags { host, admin: !host },
    };
    let genesis = if v3 {
        genesis3_draft(ACCOUNT, ak.sign_public(), v3_device("d-1", &d1, false), recovery, 1)
    } else {
        let info = DeviceInfo {
            id: "d-1".into(),
            sign_key: d1.sign_public(),
            dh_key: d1.dh_public(),
            full: true,
        };
        genesis_draft(ACCOUNT, ak.sign_public(), info, recovery, 1)
    }
    .sign(ak.signing_key());
    let mut chain = ChainState::verify(&[genesis], None, &mut ChainClock::history()).unwrap();
    let keys = KeyCommits {
        user: Some(KeyCommit {
            epoch: 0,
            hash: user_key_commit(ACCOUNT, 0, &UK0),
        }),
        machines: vec![(
            "m-1".into(),
            KeyCommit {
                epoch: 0,
                hash: machine_key_commit(ACCOUNT, "m-1", 0, &MK0),
            },
        )],
    };
    let actions = if v3 {
        vec![
            Action::AddDevice3(v3_device("d-2", &d2, false)),
            Action::AddDevice3(v3_device("m-1", &m, true)),
            Action::KeyEpochs(keys),
        ]
    } else {
        let info = DeviceInfo {
            id: "d-2".into(),
            sign_key: d2.sign_public(),
            dh_key: d2.dh_public(),
            full: true,
        };
        vec![Action::AddDevice(info), Action::AddMachine(m.info("m-1")), Action::KeyEpochs(keys)]
    };
    for action in actions {
        apply(&mut chain, &d1, "d-1", action);
    }
    Fixture { chain, rk, d1, d2 }
}

fn package(f: &Fixture, by: &MachineIdentity, sender: &str, epoch: u32, uk: &[u8; 32]) -> Vec<u8> {
    let rsk = f.chain.recovery_key().unwrap();
    wrap::seal_for_recovery(by.dh(), sender, ACCOUNT, &rsk, epoch, uk, &mut OsRng)
        .unwrap()
        .encode()
}

fn mk_copy(mk: &[u8; 32]) -> Vec<u8> {
    let ctx = context::machine_key_under_user_key(ACCOUNT, "m-1", 0, 0);
    wrap::wrap_under(&UK0, &ctx, mk, &mut OsRng).unwrap().encode()
}

/// The readers: what a writer no longer current left — a recovery
/// package, a machine-key copy — is tried, and taken when it is the key
/// the chain committed (and refused when it is not).
fn check_readers(f: &Fixture) {
    assert!(f.chain.admin("d-2").is_none() && f.chain.device_record("d-2").is_some());
    let good = package(f, &f.d2, "d-2", 0, &UK0);
    let name = format!("rk/0/d-2/{}/d-2", hex(&f.chain.recovery_key().unwrap()[..8]));
    let (epoch, uk) = open_recovery_package(&f.rk, &f.chain, &name, &good).expect("the only way back in opens");
    assert_eq!((epoch, uk.as_slice()), (0, &UK0[..]));
    // The proto's opener agrees (the readers are one rule).
    let ctx = SealContext {
        purpose: Purpose::UserKey,
        account: ACCOUNT.into(),
        sender: "d-2".into(),
        recipient: wrap::RECOVERY_RECIPIENT.into(),
        epoch: 0,
    };
    assert_eq!(
        wrap::open_from_recovery(&f.rk, &f.chain, &ctx, &SealedKey::decode(&good).unwrap())
            .unwrap()
            .as_slice(),
        &UK0[..]
    );
    // A key of its own choosing, an epoch not committed, another sender's
    // name, a device the chain never named, other words: refused.
    assert!(open_recovery_package(&f.rk, &f.chain, &name, &package(f, &f.d2, "d-2", 0, &[0x77; 32])).is_none());
    assert!(open_recovery_package(&f.rk, &f.chain, "rk/1/d-2", &package(f, &f.d2, "d-2", 1, &UK0)).is_none());
    assert!(open_recovery_package(&f.rk, &f.chain, "rk/0/d-1", &good).is_none());
    let stranger = MachineIdentity::from_seed(&[7; 32]);
    assert!(open_recovery_package(&f.rk, &f.chain, "rk/0/d-9", &package(f, &stranger, "d-9", 0, &UK0)).is_none());
    assert!(open_recovery_package(&recovery_keys(&[8; 16]), &f.chain, &name, &good).is_none());
    // A current admin's bad copy first, the good one d-2 left after it:
    // the good one is still tried, and taken.
    let user_keys = BTreeMap::from([(0, UK0)]);
    let entries = vec![
        ("mk/m-1/0/0/d-1".to_string(), mk_copy(&[0x66; 32])),
        ("mk/m-1/0/0/d-2".to_string(), mk_copy(&MK0)),
    ];
    let keys = open_machine_copies(&f.chain, &user_keys, "m-1", &entries);
    assert_eq!(keys.get(&0).map(|k| **k), Some(MK0));
    assert!(
        open_machine_copies(&f.chain, &user_keys, "m-1", &entries[..1]).is_empty(),
        "a bad copy alone opens nothing"
    );
    let only_bad = vec![("mk/m-1/0/0/d-2".to_string(), mk_copy(&[0x66; 32]))];
    assert!(open_machine_copies(&f.chain, &user_keys, "m-1", &only_bad).is_empty());
}

#[test]
fn who_held_the_user_key_and_when_it_is_stale_follow_the_chains_history() {
    let mut f = fixture(true);
    assert!(held_user_key(&f.chain, "d-1") && held_user_key(&f.chain, "d-2"));
    assert!(!held_user_key(&f.chain, "m-1") && !held_user_key(&f.chain, "d-9"));
    assert!(!user_key_stale(&f.chain));
    // A demotion leaves the user key stale; it still held it.
    apply(
        &mut f.chain,
        &f.d1,
        "d-1",
        Action::SetAdmin {
            id: "d-2".into(),
            admin: false,
        },
    );
    assert!(user_key_stale(&f.chain) && held_user_key(&f.chain, "d-2"));
    // A machine key alone does not freshen it; a new user key does.
    let commit = |user: bool| KeyCommits {
        user: user.then(|| KeyCommit {
            epoch: 1,
            hash: user_key_commit(ACCOUNT, 1, &[0x11; 32]),
        }),
        machines: vec![(
            "m-1".into(),
            KeyCommit {
                epoch: 1,
                hash: machine_key_commit(ACCOUNT, "m-1", 1, &[0x21; 32]),
            },
        )],
    };
    apply(&mut f.chain, &f.d1, "d-1", Action::KeyEpochs(commit(false)));
    assert!(user_key_stale(&f.chain));
    let mut fresh = commit(true);
    fresh.machines.clear();
    apply(&mut f.chain, &f.d1, "d-1", Action::KeyEpochs(fresh));
    assert!(!user_key_stale(&f.chain));
    // Removing a device that held it leaves it stale again; a host's removal does not.
    let mut g = fixture(true);
    apply(&mut g.chain, &g.d1, "d-1", Action::RemoveDevice3("m-1".into()));
    assert!(!user_key_stale(&g.chain));
    apply(&mut g.chain, &g.d1, "d-1", Action::RemoveDevice3("d-2".into()));
    assert!(user_key_stale(&g.chain));
}

#[test]
fn key_epochs_split_past_the_entrys_limit_as_the_web_does() {
    use droppen_proto::chain::MAX_KEY_COMMITS;
    let user = || {
        Some(KeyCommit {
            epoch: 3,
            hash: [1; 32],
        })
    };
    let machines = |n: usize| -> Vec<(String, KeyCommit)> {
        (0..n)
            .map(|i| (format!("m-{i}"), KeyCommit { epoch: 0, hash: [2; 32] }))
            .collect()
    };
    assert!(key_epochs(None, Vec::new()).is_empty());
    let shape = |actions: Vec<Action>| -> Vec<(bool, usize)> {
        actions
            .into_iter()
            .map(|a| match a {
                Action::KeyEpochs(k) => (k.user.is_some(), k.machines.len()),
                _ => panic!("only KeyEpochs"),
            })
            .collect()
    };
    assert_eq!(shape(key_epochs(user(), Vec::new())), [(true, 0)]);
    assert_eq!(shape(key_epochs(None, machines(3))), [(false, 3)]);
    assert_eq!(
        shape(key_epochs(user(), machines(MAX_KEY_COMMITS + 44))),
        [(true, MAX_KEY_COMMITS), (false, 44)]
    );
    assert_eq!(
        shape(key_epochs(None, machines(2 * MAX_KEY_COMMITS + 1))),
        [(false, MAX_KEY_COMMITS), (false, MAX_KEY_COMMITS), (false, 1)]
    );
}

#[test]
fn what_a_removed_v2_device_left_is_tried_and_taken_only_as_committed() {
    let mut f = fixture(false);
    apply(&mut f.chain, &f.d1, "d-1", Action::RemoveDevice("d-2".into()));
    check_readers(&f);
}

#[test]
fn what_a_demoted_or_removed_v3_admin_left_is_tried_and_taken_only_as_committed() {
    for action in [
        Action::SetAdmin {
            id: "d-2".into(),
            admin: false,
        },
        Action::RemoveDevice3("d-2".into()),
    ] {
        let mut f = fixture(true);
        apply(&mut f.chain, &f.d1, "d-1", action);
        check_readers(&f);
    }
}
