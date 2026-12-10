//! Cryptographic proofs, signatures, key commitments and recovery key derivation
//! for the device chain.

use ed25519_dalek::SigningKey;
use hkdf::Hkdf;
use sha2::{Digest, Sha256};
use zeroize::Zeroizing;

use crate::codec::{put_str16, DecodeError};
use crate::keys::ed25519_key;
use crate::sig;

#[cfg(doc)]
use super::{Entry, PASSKEY_DELAY_MS};
use super::{CONTROL_FRESHNESS_MS, KEY_COMMIT_LABEL, MANAGE_FRESHNESS_MS};

/// What a request asks a host to do, for the freshness it needs
/// (`docs/local-aggregator.md` §3.4).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Operation {
    /// Open a channel; use sessions, terminals, files: [`CONTROL_FRESHNESS_MS`].
    Control,
    /// Change keys or the host's identity: [`MANAGE_FRESHNESS_MS`].
    Manage,
}

impl Operation {
    pub fn max_age_ms(self) -> u64 {
        match self {
            Operation::Control => CONTROL_FRESHNESS_MS,
            Operation::Manage => MANAGE_FRESHNESS_MS,
        }
    }
}

/// A recovery key `RSK` as the chain holds it, with `RSK`'s own signature over
/// the account and its root key ([`recovery_proof_body`]). Without the proof
/// a hub could build a chain of its own around the account's (public) `RSK`
/// and pass it off on a device recovering with the words; with it, only
/// someone holding `RK` can put this `RSK` into a chain, and only into the
/// account whose root `AK` it signed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RecoveryKey {
    pub key: [u8; 32],
    pub proof: [u8; 64],
}

impl RecoveryKey {
    /// Sign the proof for `account` (root key `account_key`) with `rsk`.
    pub fn new(rsk: &SigningKey, account: &str, account_key: &[u8; 32]) -> Self {
        let key = rsk.verifying_key().to_bytes();
        Self {
            key,
            proof: sig::sign(rsk, sig::RECOVERY_PROOF, &recovery_proof_body(account, account_key, &key)),
        }
    }

    /// Whether the proof is `key`'s signature over this account and root.
    pub fn verify(&self, account: &str, account_key: &[u8; 32]) -> bool {
        sig::verify(
            &self.key,
            sig::RECOVERY_PROOF,
            &recovery_proof_body(account, account_key, &self.key),
            &self.proof,
        )
    }
}

/// What a recovery key's proof signs: `str16 account | AK 32 | RSK 32`.
pub fn recovery_proof_body(account: &str, account_key: &[u8; 32], rsk: &[u8; 32]) -> Vec<u8> {
    let mut out = Vec::with_capacity(2 + account.len() + 64);
    put_str16(&mut out, account);
    out.extend_from_slice(account_key);
    out.extend_from_slice(rsk);
    out
}

/// A passkey slot as `PasskeySlotSet` registers it (`docs/passkeys.md` §4.2):
/// the passkey authority key `PAK`, derived from the passkey's PRF output, with
/// `PAK`'s own proof over the account, its root `AK`, the slot, the credential
/// and the salt — so only someone who can evaluate the PRF can put this `PAK`
/// into a chain, and only into this account.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PasskeySlot {
    /// `"p-" + 12 random characters`, never reused.
    pub slot: String,
    /// `PAK`: Ed25519.
    pub key: [u8; 32],
    pub proof: [u8; 64],
    /// `SHA-256(credential id)`.
    pub cred_hash: [u8; 32],
    /// The PRF salt's random part (`docs/passkeys.md` §4.2).
    pub salt_nonce: [u8; 32],
    /// What a device joining with the slot may become: must be 0 (a plain
    /// device; passkeys never grant admin, `docs/passkeys.md` §4.10). Kept so
    /// the encoding need not change if that ever does.
    pub grants: u8,
    /// Whether a device joined with the slot may activate itself after
    /// [`PASSKEY_DELAY_MS`] (else only an admin's approval activates it).
    pub self_activate: bool,
}

impl PasskeySlot {
    /// Whether the proof is `key`'s signature over this account, root, slot,
    /// credential and salt.
    pub fn verify(&self, account: &str, account_key: &[u8; 32]) -> bool {
        sig::verify(
            &self.key,
            sig::PASSKEY_PROOF,
            &passkey_proof_body(account, account_key, &self.key, &self.slot, &self.cred_hash, &self.salt_nonce),
            &self.proof,
        )
    }
}

/// What a passkey slot's proof signs:
/// `str16 account | AK 32 | PAK 32 | str16 slot | cred_hash 32 | salt_nonce 32`.
pub fn passkey_proof_body(account: &str, account_key: &[u8; 32], pak: &[u8; 32], slot: &str, cred_hash: &[u8; 32], salt_nonce: &[u8; 32]) -> Vec<u8> {
    let mut out = Vec::with_capacity(4 + account.len() + slot.len() + 160);
    put_str16(&mut out, account);
    out.extend_from_slice(account_key);
    out.extend_from_slice(pak);
    put_str16(&mut out, slot);
    out.extend_from_slice(cred_hash);
    out.extend_from_slice(salt_nonce);
    out
}

/// What the HMAC that proves a host holds its new DH key covers after the key
/// (`docs/host-identity-rotation.md` §3.2): [`rotate_confirm_mac`].
pub const ROTATE_CONFIRM_LABEL: &[u8] = b"rh/v1 rotate-confirm\0";
/// What the high-assurance code hashes under (§3.7): [`rotate_sas`].
pub const ROTATE_SAS_LABEL: &[u8] = b"rh/v1 rotate-sas\0";

/// How a host's identity renewal was confirmed (`RotateHostKey`'s last byte
/// before the signatures; any other value does not decode).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Assurance {
    /// 0: automatic — the admin's channel to the host's current key, the
    /// hub's window (§3.3).
    #[default]
    Auto,
    /// 1: confirmed on the device itself — the code it showed was typed in
    /// on the admin device (§3.7).
    OnDevice,
}

impl Assurance {
    pub fn to_byte(self) -> u8 {
        match self {
            Assurance::Auto => 0,
            Assurance::OnDevice => 1,
        }
    }

    pub fn from_byte(b: u8) -> Result<Self, DecodeError> {
        match b {
            0 => Ok(Assurance::Auto),
            1 => Ok(Assurance::OnDevice),
            _ => Err(DecodeError::Invalid("renewal assurance")),
        }
    }
}

/// `RotateHostKey` (chain v3, kind 20): a current host renews its identity
/// key — both halves, sign and DH — and keeps its id and everything the chain
/// says about it (`docs/host-identity-rotation.md` §3.4). An admin signs the
/// entry; the host's current key **and** its new key sign the proof
/// ([`host_rotate_body`]), so neither an admin alone nor a holder of the old
/// key alone can rebind the id.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HostRotation {
    pub host: String,
    /// The new Ed25519 key.
    pub sign_key: [u8; 32],
    /// The new X25519 key.
    pub dh_key: [u8; 32],
    /// The chain view the proof was made against: `staged_head` is the hash
    /// of entry `staged_seq`.
    pub staged_seq: u64,
    pub staged_head: [u8; 32],
    /// The admin's request nonce.
    pub nonce: [u8; 16],
    pub assurance: Assurance,
    /// The host's current sign key over the proof.
    pub old_sig: [u8; 64],
    /// The new sign key over the same proof.
    pub new_sig: [u8; 64],
}

impl HostRotation {
    /// The proof this renewal's two signatures cover, for a host whose keys
    /// on the chain are `old_sign` / `old_dh`.
    pub fn body(&self, account: &str, old_sign: &[u8; 32], old_dh: &[u8; 32]) -> Vec<u8> {
        host_rotate_body(
            account,
            &self.host,
            self.staged_seq,
            &self.staged_head,
            old_sign,
            old_dh,
            &self.sign_key,
            &self.dh_key,
            &self.nonce,
            self.assurance,
        )
    }

    /// Whether `old_sig` is `old_sign`'s and `new_sig` the new key's
    /// signature over the proof: rule 5 of §3.4 (`ROTATE_PROOF`).
    pub fn verify(&self, account: &str, old_sign: &[u8; 32], old_dh: &[u8; 32]) -> bool {
        let body = self.body(account, old_sign, old_dh);
        sig::verify(old_sign, sig::HOST_ROTATE, &body, &self.old_sig) && sig::verify(&self.sign_key, sig::HOST_ROTATE, &body, &self.new_sig)
    }
}

/// What both of a host's identity keys sign when it renews them
/// (`rh/v1 host-rotate`, §3.2):
/// `str16 account | str16 host | u64 staged_seq | staged_head 32 | old_sign 32
/// | old_dh 32 | new_sign 32 | new_dh 32 | nonce 16 | u8 assurance`.
#[allow(clippy::too_many_arguments)]
pub fn host_rotate_body(
    account: &str,
    host: &str,
    staged_seq: u64,
    staged_head: &[u8; 32],
    old_sign: &[u8; 32],
    old_dh: &[u8; 32],
    new_sign: &[u8; 32],
    new_dh: &[u8; 32],
    nonce: &[u8; 16],
    assurance: Assurance,
) -> Vec<u8> {
    let mut out = Vec::with_capacity(4 + account.len() + host.len() + 8 + 32 * 5 + 16 + 1);
    put_str16(&mut out, account);
    put_str16(&mut out, host);
    out.extend_from_slice(&staged_seq.to_be_bytes());
    out.extend_from_slice(staged_head);
    out.extend_from_slice(old_sign);
    out.extend_from_slice(old_dh);
    out.extend_from_slice(new_sign);
    out.extend_from_slice(new_dh);
    out.extend_from_slice(nonce);
    out.push(assurance.to_byte());
    out
}

/// `HMAC-SHA256(shared, "rh/v1 rotate-confirm\0" ‖ body)`: the proof that the
/// host holds the new DH key's private half, which no signature can show
/// (§3.2). `shared` is `X25519(new_dh, eph)` — the host's new DH secret with
/// the admin's ephemeral public key, or the admin's ephemeral secret with the
/// new DH public key ([`host_rotate_confirm`], [`check_rotate_confirm`]).
pub fn rotate_confirm_mac(shared: &[u8; 32], body: &[u8]) -> [u8; 32] {
    use hmac::{Hmac, Mac};
    let mut mac = <Hmac<Sha256> as Mac>::new_from_slice(shared).expect("HMAC takes any key length");
    mac.update(ROTATE_CONFIRM_LABEL);
    mac.update(body);
    mac.finalize().into_bytes().into()
}

/// The host's side of [`rotate_confirm_mac`]: with its new DH key and the
/// admin's ephemeral public key. `None` when `eph` is of low order.
pub fn host_rotate_confirm(new_dh: &crate::keys::DhKeypair, eph: &[u8; 32], body: &[u8]) -> Option<[u8; 32]> {
    let shared = new_dh.agree(eph)?;
    Some(rotate_confirm_mac(&shared, body))
}

/// The admin's side: whether `mac` is [`rotate_confirm_mac`] under its
/// ephemeral key `eph` and the host's new DH public key `new_dh`.
pub fn check_rotate_confirm(eph: &crate::keys::DhKeypair, new_dh: &[u8; 32], body: &[u8], mac: &[u8; 32]) -> bool {
    use hmac::{Hmac, Mac};
    let Some(shared) = eph.agree(new_dh) else { return false };
    let mut check = <Hmac<Sha256> as Mac>::new_from_slice(&shared[..]).expect("HMAC takes any key length");
    check.update(ROTATE_CONFIRM_LABEL);
    check.update(body);
    check.verify_slice(mac).is_ok()
}

/// The code a host shows for a high-assurance renewal (§3.7): RFC 4648
/// base32 (upper case, no padding) of the first 5 bytes of
/// `SHA-256("rh/v1 rotate-sas\0" ‖ body)` — 40 bits, 8 characters — written
/// `XXXX-XXXX`.
pub fn rotate_sas(body: &[u8]) -> String {
    let mut h = Sha256::new();
    h.update(ROTATE_SAS_LABEL);
    h.update(body);
    let digest = h.finalize();
    let text = crate::codec::base32::encode(&digest[..5]);
    format!("{}-{}", &text[..4], &text[4..])
}

/// What a host's new key signs to confirm a staged renewal on a connection
/// that signed in with the old one (`rh/v1 rotate-ack`, §3.3):
/// `str16 account | str16 host | SHA-256(proof body) 32 | login nonce 32` —
/// the nonce being the hub's challenge that connection answered
/// ([`crate::sig::HubLogin::nonce`]).
pub fn rotate_ack_body(account: &str, host: &str, proof_body: &[u8], login_nonce: &[u8; 32]) -> Vec<u8> {
    let mut out = Vec::with_capacity(4 + account.len() + host.len() + 64);
    put_str16(&mut out, account);
    put_str16(&mut out, host);
    out.extend_from_slice(&Sha256::digest(proof_body));
    out.extend_from_slice(login_nonce);
    out
}

/// The new key's [`rotate_ack_body`] signature.
pub fn sign_rotate_ack(new_key: &SigningKey, account: &str, host: &str, proof_body: &[u8], login_nonce: &[u8; 32]) -> [u8; 64] {
    sig::sign(new_key, sig::ROTATE_ACK, &rotate_ack_body(account, host, proof_body, login_nonce))
}

/// Whether `signature` is `new_sign`'s [`rotate_ack_body`] signature.
pub fn verify_rotate_ack(new_sign: &[u8; 32], account: &str, host: &str, proof_body: &[u8], login_nonce: &[u8; 32], signature: &[u8; 64]) -> bool {
    sig::verify(
        new_sign,
        sig::ROTATE_ACK,
        &rotate_ack_body(account, host, proof_body, login_nonce),
        signature,
    )
}

/// What a host's retired sign key signs to dispute the renewal that retired
/// it (`rh/v1 rotate-dispute`, `docs/host-identity-rotation.md` §3.8
/// 「证据：退役钥签的争议声明」): `str16 account | str16 host | u64 seq |
/// entry_hash 32 | new_sign 32` — `seq` the disputed `RotateHostKey`,
/// `entry_hash` its chain hash ([`Entry::hash`]), `new_sign` the sign key it
/// put in.
///
/// Bound to the entry's hash, a statement can only be signed once that entry
/// exists: no comparing of two parties' clocks, and nothing signed before the
/// renewal (a login, say) can be passed off as one.
pub fn rotate_dispute_body(account: &str, host: &str, seq: u64, entry_hash: &[u8; 32], new_sign: &[u8; 32]) -> Vec<u8> {
    let mut out = Vec::with_capacity(4 + account.len() + host.len() + 8 + 64);
    put_str16(&mut out, account);
    put_str16(&mut out, host);
    out.extend_from_slice(&seq.to_be_bytes());
    out.extend_from_slice(entry_hash);
    out.extend_from_slice(new_sign);
    out
}

/// The retired key's [`rotate_dispute_body`] signature (`key`: the sign key
/// the renewal at `seq` retired, `keys_at(host, seq - 1)`).
pub fn sign_rotate_dispute(key: &SigningKey, account: &str, host: &str, seq: u64, entry_hash: &[u8; 32], new_sign: &[u8; 32]) -> [u8; 64] {
    sig::sign(key, sig::ROTATE_DISPUTE, &rotate_dispute_body(account, host, seq, entry_hash, new_sign))
}

/// One key epoch committed in the chain: the epoch and its key's hash
/// ([`user_key_commit`], [`machine_key_commit`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct KeyCommit {
    pub epoch: u32,
    pub hash: [u8; 32],
}

/// A `KeyEpochs` entry: a new user key epoch, and/or a new key epoch for each
/// of some hosts, each exactly one past the last committed. Every key a
/// device or an agent accepts — whoever delivered it, however it was wrapped —
/// must hash to what the chain committed for its epoch: a removed device (or
/// the hub, or both) can neither plant a key of its choosing nor push an
/// epoch out of reach.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct KeyCommits {
    pub user: Option<KeyCommit>,
    pub machines: Vec<(String, KeyCommit)>,
}

fn key_commit(kind: u8, account: &str, id: &str, epoch: u32, key: &[u8]) -> [u8; 32] {
    let mut h = Sha256::new();
    h.update(KEY_COMMIT_LABEL);
    h.update([kind]);
    let mut ids = Vec::new();
    put_str16(&mut ids, account);
    put_str16(&mut ids, id);
    h.update(ids);
    h.update(epoch.to_be_bytes());
    h.update(key);
    h.finalize().into()
}

/// The commitment to user key epoch `epoch`.
pub fn user_key_commit(account: &str, epoch: u32, key: &[u8]) -> [u8; 32] {
    key_commit(1, account, "", epoch, key)
}

/// The commitment to host `machine`'s key epoch `epoch`.
pub fn machine_key_commit(account: &str, machine: &str, epoch: u32, key: &[u8]) -> [u8; 32] {
    key_commit(2, account, machine, epoch, key)
}

/// The keys derived from a recovery secret `RK` (≥ 16 random bytes the user
/// keeps as words): `RSK`, which signs recovery entries, and the key that wraps
/// the recovery package of `UK`s. Nothing else derives from `RK`, and no
/// device stores it.
pub struct RecoveryKeys {
    pub signing: SigningKey,
    pub wrap: Zeroizing<[u8; 32]>,
    /// The X25519 twin of `RSK` (the same scalar on the Montgomery curve):
    /// every new `UK` epoch is sealed to its public half, which any device can
    /// compute from the `RSK` the chain holds ([`recovery_seal_public`]) — so
    /// the recovery package keeps up with rotations though no device stores `RK`.
    pub seal: crate::keys::DhKeypair,
}

pub fn recovery_keys(rk: &[u8]) -> RecoveryKeys {
    assert!(rk.len() >= 16, "a recovery secret is at least 128 bits");
    let hk = Hkdf::<Sha256>::new(Some(b"rh/v1 recovery"), rk);
    let mut seed = Zeroizing::new([0u8; 32]);
    let mut wrap = Zeroizing::new([0u8; 32]);
    hk.expand(b"signing key", seed.as_mut()).expect("32 bytes");
    hk.expand(b"wrap key", wrap.as_mut()).expect("32 bytes");
    // Ed25519's secret scalar is clamp(SHA-512(seed)[..32]); X25519 clamps the
    // same bytes, so this key pair's public half is RSK's on the u-line.
    let mut expanded = Zeroizing::new([0u8; 64]);
    expanded.copy_from_slice(&sha2::Sha512::digest(*seed));
    let mut scalar = Zeroizing::new([0u8; 32]);
    scalar.copy_from_slice(&expanded[..32]);
    RecoveryKeys {
        signing: SigningKey::from_bytes(&seed),
        wrap,
        seal: crate::keys::DhKeypair::from_secret(*scalar),
    }
}

/// The X25519 public key a `UK` epoch is sealed to for recovery, from the
/// recovery key `RSK` the chain names (Edwards to Montgomery).
pub fn recovery_seal_public(rsk: &[u8; 32]) -> Option<[u8; 32]> {
    let key = ed25519_key(rsk)?;
    Some(key.to_montgomery().to_bytes())
}
