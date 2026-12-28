//! What the Tauri updater checks about a signature, for this crate's tests and
//! for `examples/updater-accepts.rs`. Not part of the signer.

use base64::Engine;

const B64: base64::engine::GeneralPurpose = base64::engine::general_purpose::STANDARD;

/// tauri-plugin-updater 2.14.1's check, with `requireSignedVersion` on: the
/// signature over `data` by `pub_key`, then the version it was signed for.
pub fn updater_verifies(data: &[u8], release_signature: &str, pub_key: &str, announced_version: &str) -> Result<(), String> {
    let to_string = |b64: &str| String::from_utf8(B64.decode(b64).map_err(|e| e.to_string())?).map_err(|e| e.to_string());
    let public_key = minisign_verify::PublicKey::decode(&to_string(pub_key)?).map_err(|e| e.to_string())?;
    let signature = minisign_verify::Signature::decode(&to_string(release_signature)?).map_err(|e| e.to_string())?;
    public_key.verify(data, &signature, true).map_err(|e| e.to_string())?;
    let signed = signature.trusted_comment().split('\t').find_map(|field| field.strip_prefix("version:"));
    match signed {
        None => Err("the signature specifies no version (requireSignedVersion)".to_string()),
        Some(v) if v.trim_start_matches('v') == announced_version.trim_start_matches('v') => Ok(()),
        Some(v) => Err(format!("signed for {v}, announced {announced_version}")),
    }
}
