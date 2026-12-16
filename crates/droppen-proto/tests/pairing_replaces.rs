//! A new device naming the device it replaces, end to end (`pairing`): a v2
//! offer carries `replaces` after the v1 fields, a numeric run carries it in
//! a claim MAC'd with the run's pairing secret — while v1 offers, the answer
//! and the delivery keep every byte they had. Public API only.

use droppen_proto::codec::{base32, DecodeError};
use droppen_proto::pairing::{Claim, Delivery, Offer, PairingError, Replaces, MAX_REPLACES_LEN, OFFER_PREFIX};
use droppen_proto::wrap::{pairing_tag, verify_pairing_tag};

/// Ids as the hub gives them out: a prefix and 16 base32 characters.
const ACCOUNT: &str = "a-abcdefghijklmnop";
const DEVICE: &str = "d-qrstuvwxyz234567";
const OLD: &str = "d-7654zyxwvutsrqpo";

/// The text a QR code of version 9 holds at medium error correction, in alphanumeric mode.
const QR_9M_ALPHANUMERIC: usize = 262;

fn offer(replaces: Option<&str>) -> Offer {
    Offer {
        account: ACCOUNT.into(),
        device: DEVICE.into(),
        sign_key: [1; 32],
        dh_key: [2; 32],
        secret: [3; 32],
        replaces: replaces.map(|id| Replaces::new(id).unwrap()),
    }
}

fn old() -> Replaces {
    Replaces::new(OLD).unwrap()
}

fn text(bytes: &[u8]) -> String {
    format!("{OFFER_PREFIX}{}", base32::encode(bytes))
}

fn str16(value: &[u8]) -> Vec<u8> {
    [&(value.len() as u16).to_be_bytes()[..], value].concat()
}

/// `offer(None)`'s bytes, as v1 has always laid them out.
fn v1_golden() -> Vec<u8> {
    [&[1u8][..], &str16(ACCOUNT.as_bytes())[..], &str16(DEVICE.as_bytes())[..], &[1; 32], &[2; 32], &[3; 32]].concat()
}

/// `bytes` with another version byte.
fn versioned(bytes: &[u8], version: u8) -> Vec<u8> {
    [&[version][..], &bytes[1..]].concat()
}

#[test]
fn an_offer_that_names_no_device_is_v1_byte_for_byte() {
    let golden = v1_golden();
    assert_eq!(offer(None).encode(), golden);
    let written = offer(None).to_text();
    assert_eq!(
        written,
        "RHP1-AEABEYJNMFRGGZDFMZTWQ2LKNNWG23TPOAABEZBNOFZHG5DVOZ3XQ6L2GIZTINJWG4AQCAIBAEAQCAIBAEAQCAIBAEAQCAIBAEAQCAIBAEAQCAIBAEAQCAQCAIBAEAQCAIBAEAQCAIBAEAQCAIBAEAQCAIBAEAQCAIBAEAQCAMBQGAYDAMBQGAYDAMBQGAYDAMBQGAYDAMBQGAYDAMBQGAYDAMBQ"
    );
    assert_eq!(Offer::from_text(&written), Ok(offer(None)));
}

#[test]
fn a_v2_offer_carries_replaces_after_the_v1_fields_and_round_trips() {
    let v2 = offer(Some(OLD));
    let bytes = v2.encode();
    assert_eq!(bytes, [&versioned(&v1_golden(), 2)[..], &str16(OLD.as_bytes())[..]].concat());
    assert_eq!(Offer::from_text(&v2.to_text()), Ok(v2.clone()));
    assert!(v2.to_text().starts_with(OFFER_PREFIX), "v2 is written with the same prefix");
    // `DRP1-`, any case, whitespace anywhere: the same v2 offer.
    let dr = format!("DRP1-{}", base32::encode(&bytes));
    assert_eq!(Offer::from_text(&dr), Ok(v2.clone()));
    assert_eq!(Offer::from_text(&format!(" {} \n", dr.to_lowercase())), Ok(v2.clone()));
    assert_eq!(Offer::from_text(&dr).unwrap().to_text(), v2.to_text());
    // The longest `replaces` there may be reads too.
    let longest = offer(Some(&"d".repeat(MAX_REPLACES_LEN)));
    assert_eq!(Offer::from_text(&longest.to_text()), Ok(longest.clone()));
}

#[test]
fn naming_the_device_keeps_a_hub_sized_offer_at_qr_version_9() {
    let v1 = offer(None).to_text().len();
    let v2 = offer(Some(OLD)).to_text().len();
    let longest = offer(Some(&"d".repeat(MAX_REPLACES_LEN))).to_text().len();
    assert_eq!((v1, v2, longest), (225, 257, 261));
    assert!(longest <= QR_9M_ALPHANUMERIC);
}

#[test]
fn replaces_must_be_a_device_id() {
    let base = versioned(&v1_golden(), 2);
    for (name, replaces) in [
        ("empty", Vec::new()),
        ("one byte too long", vec![b'd'; MAX_REPLACES_LEN + 1]),
        ("as long as any id", vec![b'd'; 64]),
        ("a space", b"d-7654 zyxwvutsrq".to_vec()),
        ("a control character", b"d-7654\nzyxwvutsrq".to_vec()),
        ("not ASCII", "d-7654é".as_bytes().to_vec()),
        ("not UTF-8", vec![b'd', 0xff]),
    ] {
        let bytes = [&base[..], &str16(&replaces)[..]].concat();
        assert!(Offer::from_text(&text(&bytes)).is_err(), "{name}");
    }
    let too_long = [&base[..], &str16(&[b'd'; MAX_REPLACES_LEN + 1])[..]].concat();
    assert!(matches!(
        Offer::from_text(&text(&too_long)),
        Err(PairingError::Decode(DecodeError::TooLarge { len, max: MAX_REPLACES_LEN, .. })) if len == MAX_REPLACES_LEN + 1
    ));
    assert_eq!(
        Offer::from_text(&text(&[&base[..], &str16(b"")[..]].concat())),
        Err(PairingError::Decode(DecodeError::Invalid("replaced device id")))
    );
}

#[test]
fn only_a_device_id_a_reader_takes_is_written() {
    for (name, id) in [
        ("empty", String::new()),
        ("one byte too long", "d".repeat(MAX_REPLACES_LEN + 1)),
        ("longer than a str16 holds", "d".repeat(usize::from(u16::MAX) + 1)),
        ("a space", "d-7654 zyxwvutsrq".into()),
        ("a control character", "d-7654\nzyxwvutsrq".into()),
        ("not ASCII", "d-7654é".into()),
    ] {
        assert_eq!(Replaces::new(&id), Err(PairingError::BadReplaces), "{name}");
    }
    // What is made is written, and read back as it was.
    for id in [OLD, "d", &"~".repeat(MAX_REPLACES_LEN)] {
        let written = offer(Some(id));
        assert_eq!(Offer::from_text(&written.to_text()), Ok(written.clone()), "{id}");
        let claim = Claim::new(Replaces::new(id).unwrap(), &[9; 32]);
        assert_eq!(Claim::decode(&claim.encode()), Ok(claim.clone()), "{id}");
        assert_eq!(claim.replaces.as_str(), id);
    }
}

#[test]
fn versions_it_does_not_know_are_refused() {
    let v2 = offer(Some(OLD)).encode();
    for version in [0u8, 3, 4, 0xff] {
        assert_eq!(Offer::from_text(&text(&versioned(&v2, version))), Err(PairingError::BadOffer), "v{version}");
        assert_eq!(Offer::from_text(&text(&versioned(&v1_golden(), version))), Err(PairingError::BadOffer), "v{version}");
    }
}

#[test]
fn both_versions_refuse_bytes_after_their_last_field() {
    let trailing = Err(PairingError::Decode(DecodeError::TrailingBytes(1)));
    assert_eq!(Offer::from_text(&text(&[&v1_golden()[..], &[0]].concat())), trailing);
    assert_eq!(Offer::from_text(&text(&[&offer(Some(OLD)).encode()[..], &[0]].concat())), trailing);
    // A v1 offer followed by a `replaces` is not a v2 one.
    let v1_naming = versioned(&offer(Some(OLD)).encode(), 1);
    assert_eq!(
        Offer::from_text(&text(&v1_naming)),
        Err(PairingError::Decode(DecodeError::TrailingBytes(2 + OLD.len())))
    );
    // A v2 offer without its `replaces` is cut short.
    assert_eq!(
        Offer::from_text(&text(&versioned(&v1_golden(), 2))),
        Err(PairingError::Decode(DecodeError::Truncated))
    );
}

#[test]
fn a_delivery_keeps_its_version_and_bytes() {
    let secret = [9u8; 32];
    let body: Vec<u8> = [
        &[1u8][..],
        &str16(ACCOUNT.as_bytes())[..],
        &[4; 16],
        &str16(b"d-0000000000000000")[..],
        &[5; 32],
        &[6; 32],
        &[0, 2],
        &[0, 0, 0, 0],
        &[0, 3],
        &[7; 3],
        &[0, 0, 0, 1],
        &[0, 2],
        &[8; 2],
    ]
    .concat();
    let tag = pairing_tag(&secret, &[b"delivery", &body]);
    let delivery = Delivery {
        account: ACCOUNT.into(),
        fingerprint: [4; 16],
        sender: "d-0000000000000000".into(),
        sender_sign: [5; 32],
        sender_dh: [6; 32],
        keys: vec![(0, vec![7; 3]), (1, vec![8; 2])],
        tag,
    };
    let golden = [&body[..], &tag].concat();
    assert_eq!(delivery.encode(), golden);
    assert_eq!(Delivery::decode(&golden), Ok(delivery.clone()));
    assert_eq!(delivery.check_tag(&secret), Ok(()));
    // A delivery of version 2 is still none.
    assert!(Delivery::decode(&versioned(&golden, 2)).is_err());
}

#[test]
fn a_claim_is_its_version_its_replaces_and_a_mac_under_its_own_label() {
    let secret = [9u8; 32];
    let claim = Claim::new(old(), &secret);
    let body = [&[1u8][..], &str16(OLD.as_bytes())[..]].concat();
    assert_eq!(claim.tag, pairing_tag(&secret, &[b"replaces", &body]));
    assert_eq!(claim.encode(), [&body[..], &claim.tag].concat());
    assert_eq!(Claim::decode(&claim.encode()), Ok(claim.clone()));
    assert_eq!(claim.check_tag(&secret), Ok(()));
}

#[test]
fn a_claim_checks_only_with_the_runs_secret_and_unchanged() {
    let secret = [9u8; 32];
    let claim = Claim::new(old(), &secret);
    // Another run's secret (or the hub, which has none).
    assert_eq!(claim.check_tag(&[8; 32]), Err(PairingError::BadClaim));
    // Another device named under the same tag.
    let swapped = Claim {
        replaces: Replaces::new("d-0000000000000000").unwrap(),
        ..claim.clone()
    };
    assert_eq!(swapped.check_tag(&secret), Err(PairingError::BadClaim));
    let mut flipped = claim.clone();
    flipped.tag[0] ^= 1;
    assert_eq!(flipped.check_tag(&secret), Err(PairingError::BadClaim));
}

#[test]
fn a_mac_under_the_delivery_label_is_no_claim_and_back() {
    let secret = [9u8; 32];
    let claim = Claim::new(old(), &secret);
    let body = &claim.encode()[..claim.encode().len() - 32];
    // The same bytes under the delivery's label do not pass for a claim…
    let relabelled = Claim {
        tag: pairing_tag(&secret, &[b"delivery", body]),
        ..claim.clone()
    };
    assert_eq!(Claim::decode(&relabelled.encode()), Ok(relabelled.clone()));
    assert_eq!(relabelled.check_tag(&secret), Err(PairingError::BadClaim));
    // …and a claim's MAC does not pass for a delivery's.
    assert!(!verify_pairing_tag(&secret, &[b"delivery", body], &claim.tag));
}

#[test]
fn a_claim_refuses_what_is_not_one() {
    let claim = Claim::new(old(), &[9; 32]).encode();
    let tag = &claim[claim.len() - 32..];
    for (name, bytes) in [
        ("a trailing byte", [&claim[..], &[0]].concat()),
        ("no tag", claim[..claim.len() - 32].to_vec()),
        ("version 0", versioned(&claim, 0)),
        ("version 2", versioned(&claim, 2)),
        ("an empty replaces", [&[1u8][..], &str16(b"")[..], tag].concat()),
        ("a replaces too long", [&[1u8][..], &str16(&[b'd'; MAX_REPLACES_LEN + 1])[..], tag].concat()),
        ("a replaces that is no id", [&[1u8][..], &str16(b"d-7654 zyxw")[..], tag].concat()),
        ("nothing", Vec::new()),
    ] {
        assert!(Claim::decode(&bytes).is_err(), "{name}");
    }
}
