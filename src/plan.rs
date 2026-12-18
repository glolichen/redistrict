//! A districting plan and the per-district totals every score is built from.

use crate::graph::Graph;

/// Totals for one district. Every metric is a function of these alone, so a
/// move that changes two districts only needs two of these recomputed.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct DistrictStats {
    pub pop: u64,
    pub area: f64,
    pub perim: f64,
    /// Edges leaving the district.
    pub cut: u32,
    /// Number of counties the district touches.
    pub county_pieces: u32,
    /// This district's share of the population-weighted county split entropy.
    pub county_entropy: f64,
    /// Votes for (party A, party B), one entry per election.
    pub votes: Vec<[f64; 2]>,
}

/// Reusable buffers for computing `DistrictStats` without clearing arrays.
pub struct StatScratch {
    stamp: Vec<u32>,
    cur: u32,
    county_stamp: Vec<u32>,
    county_acc: Vec<f64>,
    touched: Vec<u32>,
}

impl StatScratch {
    pub fn new(g: &Graph) -> Self {
        StatScratch {
            stamp: vec![0; g.n()],
            cur: 0,
            county_stamp: vec![0; g.n_counties],
            county_acc: vec![0.0; g.n_counties],
            touched: Vec::new(),
        }
    }

    fn next_stamp(&mut self) -> u32 {
        if self.cur == u32::MAX {
            self.stamp.fill(0);
            self.county_stamp.fill(0);
            self.cur = 0;
        }
        self.cur += 1;
        self.cur
    }

    /// Totals for the district made of exactly `nodes`.
    pub fn compute(&mut self, g: &Graph, nodes: &[u32]) -> DistrictStats {
        let cur = self.next_stamp();
        for &v in nodes {
            self.stamp[v as usize] = cur;
        }
        let mut s = DistrictStats::default();
        self.touched.clear();
        for &v in nodes {
            let vi = v as usize;
            s.pop += g.pop[vi];
            s.area += g.area[vi];
            s.perim += g.ext_perim[vi];
            for i in g.range(v) {
                if self.stamp[g.nbrs[i] as usize] != cur {
                    s.perim += g.nbr_len[i];
                    s.cut += 1;
                }
            }
            let c = g.county[vi] as usize;
            if self.county_stamp[c] != cur {
                self.county_stamp[c] = cur;
                self.county_acc[c] = 0.0;
                self.touched.push(c as u32);
            }
            self.county_acc[c] += g.pop[vi] as f64;
        }
        s.county_pieces = self.touched.len() as u32;
        let total = g.total_pop as f64;
        for &c in &self.touched {
            let p = self.county_acc[c as usize];
            if p > 0.0 {
                s.county_entropy -= p / total * libm::log(p / g.county_pop[c as usize]);
            }
        }
        s.votes = g
            .elections
            .iter()
            .map(|e| {
                let mut ab = [0.0, 0.0];
                for &v in nodes {
                    ab[0] += e.a[v as usize];
                    ab[1] += e.b[v as usize];
                }
                ab
            })
            .collect();
        s
    }
}

/// A change to two districts, computed but not yet applied.
pub struct Proposal {
    pub a: usize,
    pub b: usize,
    pub nodes_a: Vec<u32>,
    pub nodes_b: Vec<u32>,
    pub stats_a: DistrictStats,
    pub stats_b: DistrictStats,
}

#[derive(Clone, Debug)]
pub struct Plan {
    pub k: usize,
    /// District of each node, `0..k`.
    pub assign: Vec<u16>,
    pub members: Vec<Vec<u32>>,
    pub stats: Vec<DistrictStats>,
}

impl Plan {
    pub fn from_assignment(
        g: &Graph,
        k: usize,
        assign: Vec<u16>,
        scratch: &mut StatScratch,
    ) -> Plan {
        assert_eq!(assign.len(), g.n());
        let mut members = vec![Vec::new(); k];
        for (v, &d) in assign.iter().enumerate() {
            members[d as usize].push(v as u32);
        }
        let stats = members.iter().map(|m| scratch.compute(g, m)).collect();
        Plan {
            k,
            assign,
            members,
            stats,
        }
    }

    pub fn apply(&mut self, p: Proposal) {
        for &v in &p.nodes_a {
            self.assign[v as usize] = p.a as u16;
        }
        for &v in &p.nodes_b {
            self.assign[v as usize] = p.b as u16;
        }
        self.members[p.a] = p.nodes_a;
        self.members[p.b] = p.nodes_b;
        self.stats[p.a] = p.stats_a;
        self.stats[p.b] = p.stats_b;
    }

    /// Full consistency check: every district is non-empty, connected, within
    /// `[lo, hi]` population, and its cached totals match a fresh computation.
    pub fn check(&self, g: &Graph, lo: u64, hi: u64) -> Result<(), String> {
        let n = g.n();
        if self.assign.len() != n {
            return Err("assignment length does not match the graph".into());
        }
        let mut scratch = StatScratch::new(g);
        let mut seen = vec![false; n];
        let mut stack = Vec::new();
        let mut counted = 0;
        for d in 0..self.k {
            let m = &self.members[d];
            if m.is_empty() {
                return Err(format!("district {d} is empty"));
            }
            if m.iter().any(|&v| self.assign[v as usize] as usize != d) {
                return Err(format!(
                    "district {d} member list disagrees with the assignment"
                ));
            }
            counted += m.len();
            if let Some(p) = &g.parts {
                // Units in several parts: the district must hold together
                // through borders alone, part by part.
                let parts: usize = m.iter().map(|&v| p.count(v) as usize).sum();
                let reached = p.reach(p.first[m[0] as usize], |v| {
                    self.assign[v as usize] as usize == d
                });
                if reached != parts {
                    return Err(format!(
                        "district {d} is not connected ({reached} of {parts} parts of its units reachable)"
                    ));
                }
            }
            seen[m[0] as usize] = true;
            stack.push(m[0]);
            let mut reached = 0;
            while let Some(v) = stack.pop() {
                reached += 1;
                for &u in g.neighbors(v) {
                    if !seen[u as usize] && self.assign[u as usize] as usize == d {
                        seen[u as usize] = true;
                        stack.push(u);
                    }
                }
            }
            if reached != m.len() {
                return Err(format!(
                    "district {d} is not connected ({reached} of {} reachable)",
                    m.len()
                ));
            }
            let fresh = scratch.compute(g, m);
            if fresh.pop < lo || fresh.pop > hi {
                return Err(format!(
                    "district {d} population {} is outside [{lo}, {hi}]",
                    fresh.pop
                ));
            }
            let s = &self.stats[d];
            let close = |x: f64, y: f64| (x - y).abs() <= 1e-9 * (1.0 + x.abs().max(y.abs()));
            if s.pop != fresh.pop
                || s.cut != fresh.cut
                || s.county_pieces != fresh.county_pieces
                || !close(s.area, fresh.area)
                || !close(s.perim, fresh.perim)
                || !close(s.county_entropy, fresh.county_entropy)
                || s.votes.len() != fresh.votes.len()
                || s.votes
                    .iter()
                    .zip(&fresh.votes)
                    .any(|(x, y)| !close(x[0], y[0]) || !close(x[1], y[1]))
            {
                return Err(format!("district {d} cached totals are stale"));
            }
        }
        if counted != n {
            return Err("member lists do not cover every node exactly once".into());
        }
        Ok(())
    }
}

/// Population window for a single district.
pub fn pop_bounds(g: &Graph, k: usize, tol: f64) -> (u64, u64) {
    let ideal = g.total_pop as f64 / k as f64;
    (
        (ideal * (1.0 - tol)).ceil() as u64,
        (ideal * (1.0 + tol)).floor() as u64,
    )
}
