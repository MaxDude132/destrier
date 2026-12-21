//! Hash maps and sets that the compiler uses, with a fixed hash.
//!
//! The standard library's maps start each process with a random seed, so
//! that walking one gives its entries in a different order every run. The
//! compiler walks maps while it writes a program's code (tables, cases,
//! helper functions), and that order showed in the code: the same program
//! built twice gave different LLVM code, and the cache of object parts
//! (objects.rs), keyed by each part's code, almost never served a part
//! after an edit. With a fixed hash the same source gives the same code,
//! and an edit changes only the parts it touches.
//!
//! The hash is FxHash (from rustc): a multiply and a rotate per word, much
//! cheaper than the standard SipHash for the short names and numbers the
//! compiler hashes. It does not resist chosen keys, which the compiler does
//! not need: it reads programs, not network input.

use std::hash::{BuildHasherDefault, Hasher};

/// A [`std::collections::HashMap`] walked in the same order on every run.
pub type HashMap<K, V> = std::collections::HashMap<K, V, BuildHasherDefault<FxHasher>>;

/// A [`std::collections::HashSet`] walked in the same order on every run.
pub type HashSet<T> = std::collections::HashSet<T, BuildHasherDefault<FxHasher>>;

/// FxHash: each word is mixed into the state with a rotate, an xor and a
/// multiply.
#[derive(Default, Clone, Copy)]
pub struct FxHasher {
    hash: u64,
}

const SEED: u64 = 0x51_7c_c1_b7_27_22_0a_95;

impl FxHasher {
    #[inline]
    fn add(&mut self, word: u64) {
        self.hash = (self.hash.rotate_left(5) ^ word).wrapping_mul(SEED);
    }
}

impl Hasher for FxHasher {
    #[inline]
    fn write(&mut self, bytes: &[u8]) {
        let mut chunks = bytes.chunks_exact(8);
        for chunk in &mut chunks {
            self.add(u64::from_le_bytes(chunk.try_into().expect("8 bytes")));
        }
        let rest = chunks.remainder();
        if !rest.is_empty() {
            let mut last = [0u8; 8];
            last[..rest.len()].copy_from_slice(rest);
            self.add(u64::from_le_bytes(last));
        }
    }

    #[inline]
    fn write_u8(&mut self, value: u8) {
        self.add(u64::from(value));
    }

    #[inline]
    fn write_u16(&mut self, value: u16) {
        self.add(u64::from(value));
    }

    #[inline]
    fn write_u32(&mut self, value: u32) {
        self.add(u64::from(value));
    }

    #[inline]
    fn write_u64(&mut self, value: u64) {
        self.add(value);
    }

    #[inline]
    fn write_usize(&mut self, value: usize) {
        self.add(value as u64);
    }

    #[inline]
    fn finish(&self) -> u64 {
        self.hash
    }
}
