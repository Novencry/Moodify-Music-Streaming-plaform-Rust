//! Fast hashes for what is looked up or compared every frame.
//!
//! The standard hash guards against someone who picks keys that collide. The
//! keys here are the app's own, so they can use one that multiplies numbers
//! out and folds the result, which mixes just as well and takes a fraction of
//! the time.

use std::collections::HashMap;
use std::hash::{BuildHasherDefault, Hasher};

/// A map with small keys that is read many times a frame.
pub(crate) type QuickMap<K, V> = HashMap<K, V, BuildHasherDefault<Quick>>;

const STEP: u64 = 0x9e37_79b9_7f4a_7c15;
const START: u64 = 0xa076_1d64_78bd_642f;

/// Both halves of the product, folded into one.
#[inline]
fn fold(a: u64, b: u64) -> u64 {
    let product = u128::from(a) * u128::from(b);
    product as u64 ^ (product >> 64) as u64
}

#[inline]
fn halves(block: &[u8; 16]) -> (u64, u64) {
    let both = u128::from_le_bytes(*block);
    (both as u64, (both >> 64) as u64)
}

/// Hash of plain data. Each block has a key of its own and is multiplied out
/// by itself, so the processor works on several of them at a time.
#[inline]
pub(crate) fn hash_bytes(seed: u64, bytes: &[u8]) -> u64 {
    let (blocks, rest) = bytes.as_chunks::<16>();
    let mut key = seed ^ START;
    let mut sum = seed.rotate_left(29) ^ bytes.len() as u64;
    let mut add = |block: &[u8; 16]| {
        key = key.wrapping_add(STEP);
        let (a, b) = halves(block);
        sum = sum.wrapping_add(fold(a ^ key, b ^ key.rotate_left(32)));
    };
    blocks.iter().for_each(&mut add);
    if !rest.is_empty() {
        let mut last = [0; 16];
        last[..rest.len()].copy_from_slice(rest);
        add(&last);
    }
    sum
}

/// The hasher of a [`QuickMap`].
#[derive(Clone, Copy)]
pub(crate) struct Quick(u64);

impl Default for Quick {
    #[inline]
    fn default() -> Self {
        Self(START)
    }
}

impl Hasher for Quick {
    #[inline]
    fn finish(&self) -> u64 {
        self.0
    }
    #[inline]
    fn write(&mut self, bytes: &[u8]) {
        self.0 = fold(hash_bytes(self.0, bytes), STEP);
    }
    #[inline]
    fn write_u64(&mut self, v: u64) {
        self.0 = fold(self.0 ^ v, STEP);
    }
    #[inline]
    fn write_u128(&mut self, v: u128) {
        self.0 = fold(self.0 ^ v as u64, (v >> 64) as u64 ^ STEP);
    }
    #[inline]
    fn write_u8(&mut self, v: u8) {
        self.write_u64(v.into());
    }
    #[inline]
    fn write_u16(&mut self, v: u16) {
        self.write_u64(v.into());
    }
    #[inline]
    fn write_u32(&mut self, v: u32) {
        self.write_u64(v.into());
    }
    #[inline]
    fn write_usize(&mut self, v: usize) {
        self.write_u64(v as u64);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashSet;
    use std::hash::Hash;

    #[test]
    fn data_that_differs_in_one_bit_hashes_apart() {
        for len in [4, 16, 48, 64, 112, 208] {
            for fill in [0u8, 0x3f] {
                let mut data = vec![fill; len];
                let mut seen = HashSet::from([hash_bytes(1, &data)]);
                for bit in 0..len * 8 {
                    data[bit / 8] ^= 1 << (bit % 8);
                    assert!(seen.insert(hash_bytes(1, &data)), "{len} bytes, bit {bit}");
                    data[bit / 8] ^= 1 << (bit % 8);
                }
                // Another seed, such as another picture, is another hash.
                assert!((2..200).all(|seed| seen.insert(hash_bytes(seed, &data))));
            }
        }
    }

    #[test]
    fn the_order_and_length_of_data_count() {
        let (a, b) = ([1u8; 16], [2u8; 16]);
        let join = |parts: &[[u8; 16]]| hash_bytes(0, &parts.concat());
        assert_ne!(join(&[a, b]), join(&[b, a]));
        assert_ne!(join(&[a, a]), join(&[a]));
        assert_ne!(hash_bytes(0, &[0; 4]), hash_bytes(0, &[0; 8]));
        assert_ne!(hash_bytes(0, &[0; 16]), hash_bytes(0, &[0; 32]));
    }

    #[test]
    fn small_keys_spread_over_the_whole_map() {
        // Neighboring glyphs, sizes and positions, as they are looked up.
        let mut all = HashSet::new();
        let mut buckets = [0u32; 1024];
        let mut tags = [0u32; 128];
        for font in 0u32..4 {
            for glyph in 0u16..512 {
                for (size, at) in [(40u32, 0u8), (40, 1), (41, 0), (0x4180_0000, 3)] {
                    let mut h = Quick::default();
                    (font, glyph, size, at).hash(&mut h);
                    let h = h.finish();
                    assert!(all.insert(h));
                    buckets[h as usize % 1024] += 1;
                    tags[(h >> 57) as usize] += 1;
                }
            }
        }
        // 8 keys in a bucket and 64 with a tag, give or take.
        assert!(buckets.iter().all(|n| *n < 28), "{:?}", buckets.iter().max());
        assert!(tags.iter().all(|n| (24..120).contains(n)), "{tags:?}");
    }
}
