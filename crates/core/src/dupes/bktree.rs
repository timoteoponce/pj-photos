//! BK-tree over 64-bit hashes with Hamming distance: finds all hashes within
//! distance d of a query without comparing against every photo.

use std::collections::HashMap;

pub struct BkTree {
    nodes: Vec<Node>,
}

struct Node {
    hash: i64,
    items: Vec<usize>,
    children: HashMap<u32, usize>,
}

fn dist(a: i64, b: i64) -> u32 {
    (a ^ b).count_ones()
}

impl BkTree {
    pub fn new() -> Self {
        Self { nodes: Vec::new() }
    }

    pub fn insert(&mut self, hash: i64, item: usize) {
        if self.nodes.is_empty() {
            self.nodes.push(Node { hash, items: vec![item], children: HashMap::new() });
            return;
        }
        let mut cur = 0;
        loop {
            let d = dist(self.nodes[cur].hash, hash);
            if d == 0 {
                self.nodes[cur].items.push(item);
                return;
            }
            match self.nodes[cur].children.get(&d) {
                Some(&next) => cur = next,
                None => {
                    let idx = self.nodes.len();
                    self.nodes.push(Node { hash, items: vec![item], children: HashMap::new() });
                    self.nodes[cur].children.insert(d, idx);
                    return;
                }
            }
        }
    }

    /// All items within `max` of `hash`, with their distance.
    pub fn find(&self, hash: i64, max: u32) -> Vec<(usize, u32)> {
        let mut out = Vec::new();
        if self.nodes.is_empty() {
            return out;
        }
        let mut stack = vec![0usize];
        while let Some(i) = stack.pop() {
            let n = &self.nodes[i];
            let d = dist(n.hash, hash);
            if d <= max {
                out.extend(n.items.iter().map(|&it| (it, d)));
            }
            let (lo, hi) = (d.saturating_sub(max), d + max);
            for (&k, &child) in &n.children {
                if k >= lo && k <= hi {
                    stack.push(child);
                }
            }
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn matches_brute_force() {
        let mut x: u64 = 0x9E3779B97F4A7C15;
        let hashes: Vec<i64> = (0..2000)
            .map(|_| {
                x ^= x << 13;
                x ^= x >> 7;
                x ^= x << 17;
                x as i64
            })
            .collect();
        let mut t = BkTree::new();
        for (i, &h) in hashes.iter().enumerate() {
            t.insert(h, i);
        }
        for q in hashes.iter().take(50) {
            let q = q ^ 0b1011; // 3 bits off
            let mut got: Vec<usize> = t.find(q, 20).into_iter().map(|(i, _)| i).collect();
            let mut want: Vec<usize> =
                hashes.iter().enumerate().filter(|(_, &h)| dist(h, q) <= 20).map(|(i, _)| i).collect();
            got.sort();
            want.sort();
            assert_eq!(got, want);
        }
    }
}
