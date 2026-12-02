//! Near-neighbour search over 64-bit perceptual hashes (Hamming distance).
//!
//! Multi-index hashing: split the 64 bits into `max + 1` chunks. Two hashes
//! within `max` bits of each other must agree exactly on at least one chunk
//! (pigeonhole), so only items sharing a chunk value are compared. Much faster
//! than a BK-tree at the radii used for photos (~6 of 64 bits), where a BK-tree
//! ends up visiting most of its nodes.

use std::collections::HashMap;

pub struct HammingIndex {
    max: u32,
    /// (bit offset, width) of each chunk.
    chunks: Vec<(u32, u32)>,
    /// One map per chunk: chunk value → items.
    tables: Vec<HashMap<u64, Vec<usize>>>,
    hashes: Vec<i64>,
}

pub fn dist(a: i64, b: i64) -> u32 {
    (a ^ b).count_ones()
}

impl HammingIndex {
    /// An index that answers queries up to `max` bits apart.
    pub fn new(max: u32) -> Self {
        let n = (max + 1).min(64);
        let (base, extra) = (64 / n, 64 % n);
        let mut chunks = Vec::with_capacity(n as usize);
        let mut off = 0;
        for i in 0..n {
            let w = base + u32::from(i < extra);
            chunks.push((off, w));
            off += w;
        }
        Self { max, tables: vec![HashMap::new(); chunks.len()], chunks, hashes: Vec::new() }
    }

    fn chunk(hash: i64, (off, w): (u32, u32)) -> u64 {
        let mask = if w == 64 { u64::MAX } else { (1u64 << w) - 1 };
        ((hash as u64) >> off) & mask
    }

    /// Adds `hash`; items are numbered in insertion order from 0.
    pub fn insert(&mut self, hash: i64) -> usize {
        let item = self.hashes.len();
        self.hashes.push(hash);
        for (t, &c) in self.tables.iter_mut().zip(&self.chunks) {
            t.entry(Self::chunk(hash, c)).or_default().push(item);
        }
        item
    }

    /// Items with a number greater than `after` that are within `max` bits of
    /// item `after`. Each close pair is reported exactly once overall.
    pub fn later_neighbours(&self, after: usize) -> Vec<usize> {
        let hash = self.hashes[after];
        let mut out: Vec<usize> = Vec::new();
        for (t, &c) in self.tables.iter().zip(&self.chunks) {
            if let Some(items) = t.get(&Self::chunk(hash, c)) {
                out.extend(items.iter().copied().filter(|&j| j > after && dist(self.hashes[j], hash) <= self.max));
            }
        }
        out.sort_unstable();
        out.dedup();
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn matches_brute_force() {
        let mut x: u64 = 0x9E3779B97F4A7C15;
        let mut hashes: Vec<i64> = (0..2000)
            .map(|_| {
                x ^= x << 13;
                x ^= x >> 7;
                x ^= x << 17;
                x as i64
            })
            .collect();
        // Plant near copies at assorted distances, including the limit.
        for i in 0..200 {
            let flips = [1u64, 0b1011, 0b11_0000_0011, 0x8000_0000_0000_0001, 0b111_1110, 0x0F0F][i % 6];
            hashes.push(hashes[i] ^ (flips << (i % 40)) as i64);
        }
        for max in [0, 3, 6, 12] {
            let mut ix = HammingIndex::new(max);
            for &h in &hashes {
                ix.insert(h);
            }
            for i in 0..hashes.len() {
                let got = ix.later_neighbours(i);
                let want: Vec<usize> = (i + 1..hashes.len()).filter(|&j| dist(hashes[i], hashes[j]) <= max).collect();
                assert_eq!(got, want, "max {max}, item {i}");
            }
        }
    }
}
