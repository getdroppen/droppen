//! `keys::ed25519_generate` takes its seed from the RNG it is given: two
//! streams with the same seed, one into the generator and one read directly,
//! stay in step key by key.

use ed25519_dalek::SigningKey;
use rand_core::RngCore;

use crate::keys::ed25519_generate;
use crate::testing::rng;

#[test]
fn a_generated_key_is_seeded_by_the_next_32_bytes_of_its_rng() {
    let (mut drawn, mut read) = (rng(41), rng(41));
    let mut publics = Vec::new();
    for _ in 0..2 {
        let key = ed25519_generate(&mut drawn);
        let mut seed = [0u8; 32];
        read.fill_bytes(&mut seed);
        assert_eq!(key.verifying_key(), SigningKey::from_bytes(&seed).verifying_key());
        publics.push(key.verifying_key());
    }
    assert_ne!(publics[0], publics[1], "a key per draw");
    assert_eq!(drawn.next_u64(), read.next_u64(), "nothing read beyond the seeds");
}
