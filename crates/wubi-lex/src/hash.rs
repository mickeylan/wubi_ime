//! Small deterministic hasher for short lexicon words in per-query sets.
//!
//! Candidate deduplication hashes tens of thousands of short UTF-8 words on
//! every keypress. A fixed Fx-style hash avoids SipHash's per-query key setup
//! and is substantially cheaper for these short keys while HashSet still
//! checks full equality.

use std::collections::HashSet;
use std::hash::{BuildHasherDefault, Hasher};

#[derive(Default)]
pub struct FastHasher {
    hash: u64,
}

impl FastHasher {
    fn add(&mut self, word: u64) {
        self.hash = (self.hash.rotate_left(5) ^ word).wrapping_mul(0x517c_c1b7_2722_0a95);
    }
}

impl Hasher for FastHasher {
    fn finish(&self) -> u64 {
        self.hash
    }

    fn write(&mut self, bytes: &[u8]) {
        let mut chunks = bytes.chunks_exact(8);
        for chunk in &mut chunks {
            let mut word = [0u8; 8];
            word.copy_from_slice(chunk);
            self.add(u64::from_ne_bytes(word));
        }
        let rest = chunks.remainder();
        if !rest.is_empty() {
            let mut word = [0u8; 8];
            word[..rest.len()].copy_from_slice(rest);
            self.add(u64::from_ne_bytes(word));
        }
    }

    fn write_u8(&mut self, value: u8) {
        self.add(u64::from(value));
    }

    fn write_u16(&mut self, value: u16) {
        self.add(u64::from(value));
    }

    fn write_u32(&mut self, value: u32) {
        self.add(u64::from(value));
    }

    fn write_u64(&mut self, value: u64) {
        self.add(value);
    }

    fn write_usize(&mut self, value: usize) {
        self.add(value as u64);
    }
}

pub type FastSet<T> = HashSet<T, BuildHasherDefault<FastHasher>>;

/// Build a `FastSet` with capacity for `capacity` entries.
pub fn fast_set<T>(capacity: usize) -> FastSet<T> {
    FastSet::with_capacity_and_hasher(capacity, BuildHasherDefault::default())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fast_set_preserves_equality_and_handles_non_ascii() {
        let mut set = fast_set::<&str>(4);
        for word in ["工作", "工伤", "工作", "你"] {
            set.insert(word);
        }
        assert_eq!(set.len(), 3);
        assert!(set.contains("工伤"));
        assert!(!set.contains("共做"));
    }
}
