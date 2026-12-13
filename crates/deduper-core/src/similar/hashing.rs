//! Perceptual hashes and a BK-tree for Hamming-radius search.

/// 64-bit DCT perceptual hash from a 32x32 grayscale image (row-major, 1024 bytes).
pub fn phash_32(gray: &[u8]) -> u64 {
    debug_assert_eq!(gray.len(), 1024);
    const N: usize = 32;
    // Separable 2D DCT-II, only the 8x8 low-frequency block is needed.
    let mut cos = [[0f32; N]; 8];
    for (u, row) in cos.iter_mut().enumerate() {
        for (x, c) in row.iter_mut().enumerate() {
            *c = (((2 * x + 1) as f32 * u as f32 * std::f32::consts::PI) / (2.0 * N as f32)).cos();
        }
    }
    let mut tmp = [[0f32; N]; 8]; // tmp[u][y]
    for u in 0..8 {
        for y in 0..N {
            let mut s = 0f32;
            for x in 0..N {
                s += gray[y * N + x] as f32 * cos[u][x];
            }
            tmp[u][y] = s;
        }
    }
    let mut coeffs = [0f32; 64];
    for v in 0..8 {
        for u in 0..8 {
            let mut s = 0f32;
            for y in 0..N {
                s += tmp[u][y] * cos[v][y];
            }
            coeffs[v * 8 + u] = s;
        }
    }
    // Median of the 63 AC coefficients (skip DC).
    let mut ac: Vec<f32> = coeffs[1..].to_vec();
    ac.sort_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));
    let median = ac[ac.len() / 2];
    let mut h = 0u64;
    for (i, c) in coeffs.iter().enumerate() {
        if *c > median {
            h |= 1 << i;
        }
    }
    h
}

/// 256-bit DCT perceptual hash from a 64x64 grayscale image (row-major, 4096 bytes): the 16x16
/// low-frequency block, bits set above the median of its AC coefficients. Finer than `phash_32`,
/// so it tells apart pictures that share a layout (two filled-in copies of one form).
pub fn phash_256(gray: &[u8]) -> [u64; 4] {
    debug_assert_eq!(gray.len(), 4096);
    const N: usize = 64;
    const K: usize = 16;
    let mut cos = [[0f32; N]; K];
    for (u, row) in cos.iter_mut().enumerate() {
        for (x, c) in row.iter_mut().enumerate() {
            *c = (((2 * x + 1) as f32 * u as f32 * std::f32::consts::PI) / (2.0 * N as f32)).cos();
        }
    }
    let mut tmp = [[0f32; N]; K]; // tmp[u][y]
    for u in 0..K {
        for y in 0..N {
            let row = &gray[y * N..(y + 1) * N];
            tmp[u][y] = row.iter().zip(&cos[u]).map(|(&p, &c)| p as f32 * c).sum();
        }
    }
    let mut coeffs = [0f32; K * K];
    for v in 0..K {
        for u in 0..K {
            coeffs[v * K + u] = tmp[u].iter().zip(&cos[v]).map(|(&t, &c)| t * c).sum();
        }
    }
    let mut ac: Vec<f32> = coeffs[1..].to_vec();
    ac.sort_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));
    let median = ac[ac.len() / 2];
    let mut h = [0u64; 4];
    for (i, c) in coeffs.iter().enumerate() {
        if *c > median {
            h[i / 64] |= 1 << (i % 64);
        }
    }
    h
}

/// Hamming distance between two 256-bit hashes.
pub fn hamming_256(a: &[u64; 4], b: &[u64; 4]) -> u32 {
    a.iter().zip(b).map(|(x, y)| (x ^ y).count_ones()).sum()
}

/// 64-bit difference hash from a 9x8 grayscale image.
pub fn dhash_9x8(gray: &[u8]) -> u64 {
    let mut h = 0u64;
    let mut bit = 0;
    for y in 0..8 {
        for x in 0..8 {
            if gray[y * 9 + x] < gray[y * 9 + x + 1] {
                h |= 1 << bit;
            }
            bit += 1;
        }
    }
    h
}

#[inline]
pub fn hamming(a: u64, b: u64) -> u32 {
    (a ^ b).count_ones()
}

/// BK-tree over 64-bit hashes, storing an item id per node.
pub struct BkTree {
    nodes: Vec<(u64, usize, Vec<(u32, usize)>)>,
}

impl BkTree {
    pub fn new() -> Self {
        BkTree { nodes: Vec::new() }
    }

    pub fn insert(&mut self, hash: u64, id: usize) {
        if self.nodes.is_empty() {
            self.nodes.push((hash, id, vec![]));
            return;
        }
        let mut cur = 0;
        loop {
            let d = hamming(self.nodes[cur].0, hash);
            match self.nodes[cur].2.iter().find(|(k, _)| *k == d) {
                Some(&(_, child)) => cur = child,
                None => {
                    let idx = self.nodes.len();
                    self.nodes.push((hash, id, vec![]));
                    self.nodes[cur].2.push((d, idx));
                    return;
                }
            }
        }
    }

    /// All ids within `radius` of `hash`.
    pub fn query(&self, hash: u64, radius: u32, out: &mut Vec<usize>) {
        if self.nodes.is_empty() {
            return;
        }
        let mut stack = vec![0usize];
        while let Some(n) = stack.pop() {
            let (h, id, ref children) = self.nodes[n];
            let d = hamming(h, hash);
            if d <= radius {
                out.push(id);
            }
            for &(k, c) in children {
                if k + radius >= d && k <= d + radius {
                    stack.push(c);
                }
            }
        }
    }
}

impl Default for BkTree {
    fn default() -> Self {
        Self::new()
    }
}

/// Union-find for clustering pairwise matches.
pub struct Dsu {
    parent: Vec<usize>,
}

impl Dsu {
    pub fn new(n: usize) -> Self {
        Dsu { parent: (0..n).collect() }
    }
    pub fn find(&mut self, x: usize) -> usize {
        let mut r = x;
        while self.parent[r] != r {
            r = self.parent[r];
        }
        let mut c = x;
        while self.parent[c] != r {
            let n = self.parent[c];
            self.parent[c] = r;
            c = n;
        }
        r
    }
    pub fn union(&mut self, a: usize, b: usize) {
        let (ra, rb) = (self.find(a), self.find(b));
        if ra != rb {
            self.parent[ra.max(rb)] = ra.min(rb);
        }
    }
    pub fn clusters(&mut self) -> Vec<Vec<usize>> {
        let mut m: std::collections::HashMap<usize, Vec<usize>> = std::collections::HashMap::new();
        for i in 0..self.parent.len() {
            let r = self.find(i);
            m.entry(r).or_default().push(i);
        }
        let mut v: Vec<Vec<usize>> = m.into_values().filter(|c| c.len() > 1).collect();
        v.sort();
        v
    }
}

/// Groups from direct matches, without chaining. Union-find joins A and C whenever A~B and B~C,
/// so a long enough chain of small differences put unrelated files in one group. Here every
/// group has a centre that each member matches directly: the file with the most matches becomes
/// a centre (ties: higher total score, then lower index) and takes its matches that are not in a
/// group yet, then the next. `edges` are (a, b, score), higher score = closer. Returns each
/// group's members (centre first) and its lowest member-to-centre score.
pub fn star_clusters(n: usize, edges: &[(usize, usize, u8)]) -> Vec<(Vec<usize>, u8)> {
    let mut adj: Vec<std::collections::HashMap<usize, u8>> = vec![Default::default(); n];
    for &(a, b, s) in edges {
        if a == b {
            continue;
        }
        let e = adj[a].entry(b).or_insert(s);
        *e = (*e).max(s);
        let e = adj[b].entry(a).or_insert(s);
        *e = (*e).max(s);
    }
    let mut order: Vec<usize> = (0..n).filter(|&i| !adj[i].is_empty()).collect();
    let total = |i: usize| adj[i].values().map(|&s| s as u32).sum::<u32>();
    order.sort_by(|&a, &b| adj[b].len().cmp(&adj[a].len()).then(total(b).cmp(&total(a))).then(a.cmp(&b)));
    let mut taken = vec![false; n];
    let mut out = Vec::new();
    for c in order {
        if taken[c] {
            continue;
        }
        let mut members: Vec<(usize, u8)> = adj[c].iter().filter(|(&m, _)| !taken[m]).map(|(&m, &s)| (m, s)).collect();
        if members.is_empty() {
            continue;
        }
        members.sort();
        taken[c] = true;
        let worst = members.iter().map(|&(_, s)| s).min().unwrap_or(100);
        let mut group = vec![c];
        for (m, _) in members {
            taken[m] = true;
            group.push(m);
        }
        out.push((group, worst));
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn star_clusters_do_not_chain() {
        // 0~1~2~3~4 in a line: union-find would give one group of five; 0 and 4 share nothing.
        let edges = [(0, 1, 90), (1, 2, 90), (2, 3, 90), (3, 4, 90)];
        let groups = star_clusters(5, &edges);
        for (g, _) in &groups {
            let c = g[0];
            for &m in &g[1..] {
                assert!(edges.iter().any(|&(a, b, _)| (a, b) == (c, m) || (a, b) == (m, c)), "{:?} not linked to its centre", g);
            }
        }
        assert!(groups.iter().all(|(g, _)| g.len() <= 3));
    }

    #[test]
    fn star_clusters_keep_a_burst_together() {
        // Middle frame matches both ends: one group, centred on it, scored by its weakest link.
        let groups = star_clusters(3, &[(0, 1, 95), (1, 2, 88)]);
        assert_eq!(groups, vec![(vec![1, 0, 2], 88)]);
        // A clique stays one group.
        let groups = star_clusters(4, &[(0, 1, 99), (0, 2, 99), (0, 3, 99), (1, 2, 99), (1, 3, 99), (2, 3, 99)]);
        assert_eq!(groups.len(), 1);
        assert_eq!(groups[0].0.len(), 4);
    }
    #[test]
    fn bktree_finds_within_radius() {
        let mut t = BkTree::new();
        t.insert(0, 0);
        t.insert(0b111, 1);
        t.insert(u64::MAX, 2);
        let mut out = vec![];
        t.query(1, 2, &mut out);
        out.sort();
        assert_eq!(out, vec![0, 1]);
    }
    #[test]
    fn phash_stable_on_brightness() {
        // Textured test image (a smooth gradient has near-zero AC terms and is a poor test).
        let img: Vec<u8> = (0..1024u32).map(|i| ((i.wrapping_mul(2654435761) >> 24) % 200) as u8).collect();
        let brighter: Vec<u8> = img.iter().map(|v| v.saturating_add(20)).collect();
        assert!(hamming(phash_32(&img), phash_32(&brighter)) <= 2);
    }
}
