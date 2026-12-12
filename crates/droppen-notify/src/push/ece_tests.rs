//! A message's ephemeral key is never the zero scalar, whatever the RNG
//! hands over first.

use p256::elliptic_curve::rand_core::{Infallible, TryCryptoRng, TryRng};
use p256::elliptic_curve::sec1::ToSec1Point;

use super::ece::{ephemeral_key, POINT_LEN};

/// A synthetic RNG: 32 zero bytes, then byte `i` of every later block is
/// `0x11 + i` (a scalar well below the group order). Counts what it hands out.
struct ZerosFirst {
    read: usize,
}

impl TryRng for ZerosFirst {
    type Error = Infallible;

    fn try_next_u32(&mut self) -> Result<u32, Infallible> {
        let mut b = [0u8; 4];
        self.try_fill_bytes(&mut b)?;
        Ok(u32::from_le_bytes(b))
    }

    fn try_next_u64(&mut self) -> Result<u64, Infallible> {
        let mut b = [0u8; 8];
        self.try_fill_bytes(&mut b)?;
        Ok(u64::from_le_bytes(b))
    }

    fn try_fill_bytes(&mut self, dst: &mut [u8]) -> Result<(), Infallible> {
        for b in dst {
            *b = if self.read < 32 {
                0
            } else {
                0x11u8.wrapping_add((self.read % 32) as u8)
            };
            self.read += 1;
        }
        Ok(())
    }
}

impl TryCryptoRng for ZerosFirst {}

#[test]
fn a_zero_draw_is_drawn_again_rather_than_used() {
    let mut rng = ZerosFirst { read: 0 };
    let key = ephemeral_key(&mut rng);
    assert!(rng.read > 32, "the zero block was not taken: {} bytes read", rng.read);
    let next: [u8; 32] = core::array::from_fn(|i| 0x11u8.wrapping_add(i as u8));
    assert_eq!(key.to_bytes().as_slice(), next.as_slice(), "the key is the next draw");
    // A usable key: its public point is what the record header carries.
    assert_eq!(key.public_key().to_sec1_point(false).as_bytes().len(), POINT_LEN);
}
