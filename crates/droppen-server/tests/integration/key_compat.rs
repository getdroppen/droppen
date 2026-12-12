//! Keys stored before the move to ed25519-dalek 3, x25519-dalek 3 and p256
//! 0.14 read back as the same keys, so nothing stored needs migrating:
//!
//! - a machine seed in `agent/machine-key.json`, through
//!   [`droppen_agent::load_or_create`]: the same Ed25519 and X25519 public
//!   keys, the same signatures, the same shared secret;
//! - a raw X25519 secret, as [`DhKeypair`] keeps one (key wrapping, the key
//!   epochs);
//! - the VAPID scalar in the instance database, through
//!   `droppen_notify::push::store`: the same `applicationServerKey`, so a
//!   browser's subscription stays valid.
//!
//! Every expected value below was made from the same synthetic inputs with
//! the versions the lock had before (ed25519-dalek 2.2.0, x25519-dalek 2.0.1,
//! p256 0.13.2). Ed25519 (RFC 8032) and ECDSA with RFC 6979 nonces are
//! deterministic, so a signature must come out byte for byte the same, not
//! merely verify.

use droppen_base::text::{hex, unhex};
use droppen_instance::db::scope;
use droppen_instance::paths::Paths;
use droppen_notify::push::{ece, store};
use droppen_proto::keys::{ed25519_verify, DhKeypair};
use droppen_proto::sig;
use p256::ecdsa::signature::{Signer as _, Verifier as _};

const MESSAGE: &[u8] = b"droppen key compatibility: signed before the upgrade";

/// The X25519 public key of the secret `[0x42; 32]`: the other side of
/// both key agreements.
const PEER_DH_PUBLIC: &str = "132c442be010fbd57e72603328aa76e71fccc1503aae219327d14d9c9993f472";

const MACHINE_SIGN_PUBLIC: &str = "81e5616479be0d94086a285946f02dbef344770784668e21ccea2e548f427928";
/// `sig::sign(key, sig::HUB_LOGIN, MESSAGE)` with the machine's key.
const MACHINE_SIGNATURE: &str =
    "bdd862bb092ad53f9a108c7e7f8f6766942828d564c715c58529c441936185e9214204ac577779fe0cd46b6ecf9f5a53ebb48f2d9f7df66c07d3d445a3b3fd03";
const MACHINE_DH_PUBLIC: &str = "1244c2f0757fb3d49ce3083105e6a0c45b0ca4058fc22ecdd50109f90934aa24";
const MACHINE_DH_SHARED: &str = "83e3e1d37d6af3d619608bbd866bac625e4d92b9669286d6a9573922d650a550";

const DH_PUBLIC: &str = "dc2cca31e8e43bbd91dff7e475cca3347eb478107d5bd765aba4ae4a30c35d44";
const DH_SHARED: &str = "0da71017b35b45aaf2aa47b69a104a8f9da684c9398bc53547be4b08bdc2580e";

/// Uncompressed SEC1.
const VAPID_PUBLIC: &str =
    "044c6336e3b8b3de771b613a1c7a1734834cd69c1a4f5ffecb240c63bc0ddb1574f6896c5d14ca44e0037791c2300333259a71b901e5258575d107e5b8ac48b424";
/// ES256 over `MESSAGE`, `r || s`.
const VAPID_SIGNATURE: &str =
    "68b0a75b5cf1fb5a6682205861c9baaa07b971779846a41af532dabeb0f35bc47dcf0d88b45ab297ae8f3581cb39d8eae80c196405fa38221bb4ca6078b60b3e";

/// The machine seed: byte `i` is `7i + 3`.
fn machine_seed() -> [u8; 32] {
    core::array::from_fn(|i| (i as u8).wrapping_mul(7).wrapping_add(3))
}

/// A raw X25519 secret: byte `i` is `0xc0 ^ i`.
fn dh_secret() -> [u8; 32] {
    core::array::from_fn(|i| 0xc0 ^ (i as u8))
}

/// The VAPID scalar: byte `i` is `0x11 + i`.
fn vapid_scalar() -> [u8; 32] {
    core::array::from_fn(|i| 0x11u8.wrapping_add(i as u8))
}

fn b32(text: &str) -> [u8; 32] {
    unhex(text).and_then(|b| b.try_into().ok()).expect("32 bytes of hex")
}

fn b64(text: &str) -> [u8; 64] {
    unhex(text).and_then(|b| b.try_into().ok()).expect("64 bytes of hex")
}

#[cfg(unix)]
fn write_private(path: &std::path::Path, bytes: &[u8]) {
    use std::io::Write;
    use std::os::unix::fs::OpenOptionsExt;
    std::fs::create_dir_all(path.parent().expect("a parent")).expect("mkdir");
    let mut file = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(path)
        .expect("create");
    file.write_all(bytes).expect("write");
}

#[cfg(not(unix))]
fn write_private(path: &std::path::Path, bytes: &[u8]) {
    std::fs::create_dir_all(path.parent().expect("a parent")).expect("mkdir");
    std::fs::write(path, bytes).expect("write");
}

#[test]
fn a_machine_seed_written_before_reads_back_as_the_same_keys() {
    let home = tempfile::tempdir().expect("tempdir");
    let paths = Paths::new(home.path().to_path_buf());
    let uuid = droppen_instance::identity::ensure(&paths).expect("the instance identity").uuid;
    // `agent/machine-key.json` as every version so far writes it.
    let file = serde_json::to_vec_pretty(&serde_json::json!({ "version": 1, "uuid": uuid, "seed": hex(&machine_seed()) })).unwrap();
    write_private(&paths.instance_dir().join("agent").join("machine-key.json"), &file);

    let (identity, created) = droppen_agent::load_or_create(&paths).expect("the stored seed loads");
    assert!(!created, "the stored seed is used, not replaced");
    assert_eq!(hex(&identity.sign_public()), MACHINE_SIGN_PUBLIC);
    assert_eq!(hex(&identity.dh_public()), MACHINE_DH_PUBLIC);

    let signature = sig::sign(identity.signing_key(), sig::HUB_LOGIN, MESSAGE);
    assert_eq!(
        hex(&signature),
        MACHINE_SIGNATURE,
        "Ed25519 is deterministic: the same signature as before"
    );
    assert!(sig::verify(&b32(MACHINE_SIGN_PUBLIC), sig::HUB_LOGIN, MESSAGE, &b64(MACHINE_SIGNATURE)));
    let mut forged = b64(MACHINE_SIGNATURE);
    forged[0] ^= 1;
    assert!(!sig::verify(&b32(MACHINE_SIGN_PUBLIC), sig::HUB_LOGIN, MESSAGE, &forged));

    let shared = identity.dh().agree(&b32(PEER_DH_PUBLIC)).expect("a contributory secret");
    assert_eq!(hex(shared.as_ref()), MACHINE_DH_SHARED);

    // Loaded again, the same file is the same identity.
    let (again, created) = droppen_agent::load_or_create(&paths).expect("loads again");
    assert!(!created);
    assert_eq!(again.sign_public(), identity.sign_public());
}

#[test]
fn a_raw_dh_secret_written_before_agrees_on_the_same_secret() {
    let pair = DhKeypair::from_secret(dh_secret());
    assert_eq!(hex(&pair.public()), DH_PUBLIC);
    let shared = pair.agree(&b32(PEER_DH_PUBLIC)).expect("a contributory secret");
    assert_eq!(hex(shared.as_ref()), DH_SHARED);
    // The other way round: the peer's secret and this public key.
    let peer = DhKeypair::from_secret([0x42; 32]);
    assert_eq!(hex(&peer.public()), PEER_DH_PUBLIC);
    assert_eq!(hex(peer.agree(&b32(DH_PUBLIC)).expect("contributory").as_ref()), DH_SHARED);
    // A signature made before still verifies strictly.
    assert!(ed25519_verify(
        &b32(MACHINE_SIGN_PUBLIC),
        &[sig::HUB_LOGIN, MESSAGE].concat(),
        &b64(MACHINE_SIGNATURE)
    ));
}

#[tokio::test]
async fn a_vapid_key_stored_before_is_the_same_key_and_keeps_its_subscriptions() {
    let home = tempfile::tempdir().expect("tempdir");
    let paths = Paths::new(home.path().to_path_buf());
    // `vapidPrivate` as every version so far stores it: the raw scalar, base64url.
    let db = droppen_instance::db::at(paths.instance_db());
    db.write(|tx| droppen_instance::db::kv_set_in(tx, scope::PUSH, "vapidPrivate", &ece::b64url(&vapid_scalar())))
        .expect("store the key");
    let old_public = unhex(VAPID_PUBLIC).expect("hex");
    let subscriber = {
        use p256::elliptic_curve::sec1::ToSec1Point as _;
        let device = p256::SecretKey::from_slice(&[0x5c; 32]).expect("a scalar");
        ece::b64url(device.public_key().to_sec1_point(false).as_bytes())
    };
    store::upsert(&paths, "https://push.example/a".into(), subscriber, ece::b64url(&[9; 16]), None)
        .await
        .expect("subscribe");

    assert_eq!(store::vapid_public(&paths).await.expect("the stored key"), ece::b64url(&old_public));
    let key = store::vapid_key(&paths).await.expect("the stored key");
    assert_eq!(key.to_bytes().as_slice(), vapid_scalar().as_slice(), "read back, not made anew");

    let signature: p256::ecdsa::Signature = key.sign(MESSAGE);
    assert_eq!(hex(&signature.to_bytes()), VAPID_SIGNATURE, "RFC 6979: the same signature as before");
    let verifying = p256::ecdsa::VerifyingKey::from_sec1_bytes(&old_public).expect("the old public key");
    let before = p256::ecdsa::Signature::from_slice(&unhex(VAPID_SIGNATURE).expect("hex")).expect("r || s");
    verifying.verify(MESSAGE, &before).expect("a signature made before verifies");

    // What a push service checks: the JWT verifies under the key the browser
    // subscribed with.
    let header = ece::vapid_auth(&"https://push.example/a".parse().unwrap(), "mailto:test@example.com", &key);
    let (jwt, k) = header
        .strip_prefix("vapid t=")
        .and_then(|rest| rest.split_once(", k="))
        .expect("vapid t=…, k=…");
    assert_eq!(k, ece::b64url(&old_public));
    let (signing_input, jws) = jwt.rsplit_once('.').expect("a JWS");
    let jws = p256::ecdsa::Signature::from_slice(&ece::b64url_decode(jws).expect("base64url")).expect("r || s");
    verifying
        .verify(signing_input.as_bytes(), &jws)
        .expect("the JWT verifies under the old key");

    let subscriptions = store::subscriptions(&paths).await;
    assert_eq!(subscriptions.len(), 1, "reading the key forgets no subscription");
    assert_eq!(subscriptions[0].endpoint, "https://push.example/a");
}
