//! Checksums for pages and the log: XXH64, cut to 32 bits.
//!
//! A checksum here has to catch torn writes and flipped bits, not an attacker.
//! XXH64 reads 32 bytes per step in four independent lanes, which a processor
//! runs side by side. That makes it several times faster than a CRC from
//! tables, and every commit and every page read has to wait for it.

const P1: u64 = 0x9E37_79B1_85EB_CA87;
const P2: u64 = 0xC2B2_AE3D_27D4_EB4F;
const P3: u64 = 0x1656_67B1_9E37_79F9;
const P4: u64 = 0x85EB_CA77_C2B2_AE63;
const P5: u64 = 0x27D4_EB2F_1656_67C5;

fn round(lane: u64, word: u64) -> u64 {
    lane.wrapping_add(word.wrapping_mul(P2)).rotate_left(31).wrapping_mul(P1)
}

/// Continues from `before`, which is 0 at the start.
pub fn checksum(before: u32, bytes: &[u8]) -> u32 {
    let hash = xxh64(u64::from(before), bytes);
    (hash ^ (hash >> 32)) as u32
}

fn xxh64(seed: u64, bytes: &[u8]) -> u64 {
    let (stripes, rest) = bytes.as_chunks::<32>();
    let mut hash = if stripes.is_empty() {
        seed.wrapping_add(P5)
    } else {
        let mut lanes = [
            seed.wrapping_add(P1).wrapping_add(P2),
            seed.wrapping_add(P2),
            seed,
            seed.wrapping_sub(P1),
        ];
        for stripe in stripes {
            let (words, _) = stripe.as_chunks::<8>();
            for (lane, word) in lanes.iter_mut().zip(words) {
                *lane = round(*lane, u64::from_le_bytes(*word));
            }
        }
        let [a, b, c, d] = lanes;
        let sum = a.rotate_left(1).wrapping_add(b.rotate_left(7));
        let sum = sum.wrapping_add(c.rotate_left(12)).wrapping_add(d.rotate_left(18));
        lanes
            .iter()
            .fold(sum, |hash, &lane| (hash ^ round(0, lane)).wrapping_mul(P1).wrapping_add(P4))
    };
    hash = hash.wrapping_add(bytes.len() as u64);

    let (words, rest) = rest.as_chunks::<8>();
    for word in words {
        hash ^= round(0, u64::from_le_bytes(*word));
        hash = hash.rotate_left(27).wrapping_mul(P1).wrapping_add(P4);
    }
    let (words, rest) = rest.as_chunks::<4>();
    for word in words {
        hash ^= u64::from(u32::from_le_bytes(*word)).wrapping_mul(P1);
        hash = hash.rotate_left(23).wrapping_mul(P2).wrapping_add(P3);
    }
    for &byte in rest {
        hash = (hash ^ u64::from(byte).wrapping_mul(P5)).rotate_left(11).wrapping_mul(P1);
    }
    hash = (hash ^ (hash >> 33)).wrapping_mul(P2);
    hash = (hash ^ (hash >> 29)).wrapping_mul(P3);
    hash ^ (hash >> 32)
}

#[cfg(test)]
mod tests {
    use super::{checksum, xxh64};

    /// The values come from the reference implementation.
    #[test]
    fn matches_the_published_values() {
        assert_eq!(xxh64(0, b""), 0xEF46_DB37_51D8_E999);
        assert_eq!(xxh64(0, b"a"), 0xD24E_C4F1_A98C_6E5B);
        assert_eq!(xxh64(0, b"abc"), 0x44BC_2CF5_AD77_0999);
        let bytes: Vec<u8> = (0..100).collect();
        assert_eq!(xxh64(0, &bytes[..32]), 0xCBF5_9C51_16FF_32B4);
        assert_eq!(xxh64(1, &bytes[..47]), 0x4A62_E7EB_7D41_DC14);
        assert_eq!(xxh64(42, &bytes[..100]), 0x819D_2B72_6001_D507);
    }

    #[test]
    fn notices_every_flipped_bit() {
        let mut page: Vec<u8> = (0..4080u32).map(|i| (i * 31 % 251) as u8).collect();
        let before = checksum(7, &page);
        for bit in 0..page.len() * 8 {
            page[bit / 8] ^= 1 << (bit % 8);
            assert_ne!(checksum(7, &page), before, "bit {bit}");
            page[bit / 8] ^= 1 << (bit % 8);
        }
    }
}
