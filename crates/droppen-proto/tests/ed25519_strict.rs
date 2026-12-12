//! `keys::ed25519_verify` refuses what strict Ed25519 verification refuses:
//! a small-order `R` or `A`, a non-canonical `R` or `A`, and the rest of the
//! edge cases a permissive verifier lets through. Each case is one vector of
//! the C2SP CCTV Ed25519 set, as ed25519-dalek carries it for its own
//! validation test (`VALIDATIONVECTORS`, numbered as there), one per kind of
//! edge case. `verify_strict` accepts exactly the vectors whose only edge
//! cases are low-order *components* of `R` or `A`; a plain `verify` in its
//! place would also accept the small-order `R`s below (the second test shows
//! they are otherwise valid), so the first test fails then.

use droppen_proto::keys::ed25519_verify;

struct Case {
    number: u32,
    /// The public point `A`.
    point_a: &'static str,
    sig: &'static str,
    msg: &'static str,
    flags: &'static [&'static str],
}

/// The edge cases strict verification lets through.
const STRICT_ALLOWS: [&str; 2] = ["low_order_component_A", "low_order_component_R"];

const CASES: &[Case] = &[
    Case {
        number: 305,
        point_a: "ef75b20e7540e3dff77404193652ba2bd13df99c1508eee1515e27ae25f28076",
        sig: "b62cf890de42c413b11b1411c9f01f1c4d77aa87ef182258d1251f69af2a350640657f1cb030f12543549bbabd848dc6403d354e7c99c4d0dcee9f63c9033b00",
        msg: "ed25519vectors 5",
        flags: &[],
    },
    Case {
        number: 50,
        point_a: "10eb7c3acfb2bed3e0d6ab89bf5a3d6afddd1176ce4812e38d9fd485058fdb1f",
        sig: "b62cf890de42c413b11b1411c9f01f1c4d77aa87ef182258d1251f69af2a350608f32d206a7c0b7efa9a59e66546e8f1f599ef843fb502c9cc3c4ae8b7c11e05",
        msg: "ed25519vectors 5",
        flags: &["low_order_component_A"],
    },
    Case {
        number: 7,
        point_a: "10eb7c3acfb2bed3e0d6ab89bf5a3d6afddd1176ce4812e38d9fd485058fdb1f",
        sig: "36684ea91032ba5b1dbab2d02f4debc74c3327f2b3802e2e4d371aa42b12b56bbbfd00bd9c259d8d222d15e67a3d8228585050dbb9b9585be20d8fadc721da03",
        msg: "ed25519vectors",
        flags: &["low_order_component_R", "low_order_component_A"],
    },
    Case {
        number: 304,
        point_a: "ef75b20e7540e3dff77404193652ba2bd13df99c1508eee1515e27ae25f28076",
        sig: "0100000000000000000000000000000000000000000000000000000000000000330b30d6c1f07511e2208d233b6a34d4ed7109da2dea615bcd97daee3a842704",
        msg: "ed25519vectors 7",
        flags: &["low_order_R"],
    },
    Case {
        number: 48,
        point_a: "10eb7c3acfb2bed3e0d6ab89bf5a3d6afddd1176ce4812e38d9fd485058fdb1f",
        sig: "0100000000000000000000000000000000000000000000000000000000000000edfd6f478b59eab2545cf8f3d48c6574d2b4e8abd948148da5c62479113b8d0f",
        msg: "ed25519vectors 13",
        flags: &["low_order_R", "low_order_component_A"],
    },
    Case {
        number: 5,
        point_a: "10eb7c3acfb2bed3e0d6ab89bf5a3d6afddd1176ce4812e38d9fd485058fdb1f",
        sig: "00000000000000000000000000000000000000000000000000000000000000009472a69cd9a701a50d130ed52189e2455b23767db52cacb8716fb896ffeeac09",
        msg: "ed25519vectors 3",
        flags: &["low_order_R", "low_order_component_R", "low_order_component_A"],
    },
    Case {
        number: 4,
        point_a: "10eb7c3acfb2bed3e0d6ab89bf5a3d6afddd1176ce4812e38d9fd485058fdb1f",
        sig: "00000000000000000000000000000000000000000000000000000000000000005e176f12cfb0d4e6eb6929b19ae4c998ef05c1c2cf628a9b1fa1c21312627108",
        msg: "ed25519vectors 7",
        flags: &["low_order_R", "low_order_component_R", "low_order_component_A", "low_order_residue"],
    },
    Case {
        number: 303,
        point_a: "0100000000000000000000000000000000000000000000000000000000000000",
        sig: "b62cf890de42c413b11b1411c9f01f1c4d77aa87ef182258d1251f69af2a350605ba9a796274d80437afa36f1236563f2f3b0aa84cecddc3d20914615ba4fe02",
        msg: "ed25519vectors 5",
        flags: &["low_order_A"],
    },
    Case {
        number: 302,
        point_a: "0100000000000000000000000000000000000000000000000000000000000000",
        sig: "01000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000",
        msg: "ed25519vectors 23",
        flags: &["low_order_R", "low_order_A"],
    },
    Case {
        number: 307,
        point_a: "0100000000000000000000000000000000000000000000000000000000000080",
        sig: "b62cf890de42c413b11b1411c9f01f1c4d77aa87ef182258d1251f69af2a350605ba9a796274d80437afa36f1236563f2f3b0aa84cecddc3d20914615ba4fe02",
        msg: "ed25519vectors 1",
        flags: &["low_order_A", "non_canonical_A"],
    },
    Case {
        number: 11,
        point_a: "edffffffffffffffffffffffffffffffffffffffffffffffffffffffffffff7f",
        sig: "36684ea91032ba5b1dbab2d02f4debc74c3327f2b3802e2e4d371aa42b12b56b05ba9a796274d80437afa36f1236563f2f3b0aa84cecddc3d20914615ba4fe02",
        msg: "ed25519vectors",
        flags: &["low_order_A", "low_order_component_R", "low_order_component_A", "non_canonical_A"],
    },
    Case {
        number: 316,
        point_a: "ef75b20e7540e3dff77404193652ba2bd13df99c1508eee1515e27ae25f28076",
        sig: "01000000000000000000000000000000000000000000000000000000000000802d32f9eeccaa31dba2ff4ab4e196b61e2ee1648073bbb5f599dcff4f7ea02900",
        msg: "ed25519vectors 5",
        flags: &["low_order_R", "non_canonical_R"],
    },
    Case {
        number: 6,
        point_a: "10eb7c3acfb2bed3e0d6ab89bf5a3d6afddd1176ce4812e38d9fd485058fdb1f",
        sig: "36684ea91032ba5b1dbab2d02f4debc74c3327f2b3802e2e4d371aa42b12b56bc02e2b9e63e385c058bf62b14b3a2b29ccefe8e38ddb536bc3f9865320a3d801",
        msg: "ed25519vectors 10",
        flags: &["low_order_component_R", "low_order_component_A", "low_order_residue"],
    },
    Case {
        number: 267,
        point_a: "ef75b20e7540e3dff77404193652ba2bd13df99c1508eee1515e27ae25f28076",
        sig: "36684ea91032ba5b1dbab2d02f4debc74c3327f2b3802e2e4d371aa42b12b56b2d471882773a677af1e3824e757a33f8ddf7bbeaf3d28a09595eb8daa0d74a03",
        msg: "ed25519vectors 3",
        flags: &["low_order_component_R", "low_order_residue"],
    },
    Case {
        number: 317,
        point_a: "ef75b20e7540e3dff77404193652ba2bd13df99c1508eee1515e27ae25f28076",
        sig: "0100000000000000000000000000000000000000000000000000000000000080330b30d6c1f07511e2208d233b6a34d4ed7109da2dea615bcd97daee3a842704",
        msg: "ed25519vectors 7",
        flags: &["low_order_R", "non_canonical_R", "reencoded_k"],
    },
    Case {
        number: 308,
        point_a: "0100000000000000000000000000000000000000000000000000000000000080",
        sig: "b62cf890de42c413b11b1411c9f01f1c4d77aa87ef182258d1251f69af2a350605ba9a796274d80437afa36f1236563f2f3b0aa84cecddc3d20914615ba4fe02",
        msg: "ed25519vectors 5",
        flags: &["low_order_A", "non_canonical_A", "reencoded_k"],
    },
];

fn bytes<const N: usize>(text: &str) -> [u8; N] {
    hex::decode(text).ok().and_then(|b| b.try_into().ok()).expect("hex of the right length")
}

#[test]
fn verification_refuses_every_edge_case_strict_verification_refuses() {
    for case in CASES {
        let expected = case.flags.iter().all(|f| STRICT_ALLOWS.contains(f));
        let verified = ed25519_verify(&bytes(case.point_a), case.msg.as_bytes(), &bytes(case.sig));
        assert_eq!(verified, expected, "vector {} {:?}", case.number, case.flags);
    }
}

/// The small-order `R` cases with nothing else wrong are signatures a plain
/// `verify` accepts: only strictness tells them apart.
#[test]
fn the_small_order_r_cases_pass_a_plain_verify() {
    use ed25519_dalek::{Signature, Verifier, VerifyingKey};
    let only_r = |c: &&Case| c.flags.contains(&"low_order_R") && c.flags.iter().all(|f| *f == "low_order_R" || STRICT_ALLOWS.contains(f));
    let cases: Vec<&Case> = CASES.iter().filter(only_r).collect();
    assert!(cases.len() >= 3);
    for case in cases {
        let point = VerifyingKey::from_bytes(&bytes(case.point_a)).expect("a point");
        let signature = Signature::from_bytes(&bytes(case.sig));
        assert!(point.verify(case.msg.as_bytes(), &signature).is_ok(), "vector {}", case.number);
        assert!(
            !ed25519_verify(&bytes(case.point_a), case.msg.as_bytes(), &bytes(case.sig)),
            "vector {}",
            case.number
        );
    }
}
