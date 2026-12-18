//! Splitting a connected region in two by cutting one edge of a random spanning tree.

use crate::graph::Graph;
use crate::rng::Rng;

const NONE: u32 = u32::MAX;

/// Someone to tell as work is done, so that a long call can show that it
/// is getting somewhere.
struct Watch {
    every: u64,
    next: u64,
    tell: Box<dyn FnMut(u64) + Send>,
}

/// Reusable buffers for `split`. One per thread.
pub struct TreeWork {
    local: Vec<u32>,
    edges: Vec<(u32, u32, bool)>,
    late: Vec<(u32, u32)>,
    uf: Vec<u32>,
    uf_size: Vec<u32>,
    tree: Vec<(u32, u32)>,
    t_off: Vec<u32>,
    t_pos: Vec<u32>,
    t_adj: Vec<u32>,
    order: Vec<u32>,
    parent: Vec<u32>,
    subpop: Vec<u64>,
    subhome: Vec<u32>,
    /// Where units come in several parts, the tree is drawn over parts:
    /// the first tree node of each unit of `nodes`, and one past the last.
    base: Vec<u32>,
    /// Population of each tree node: a unit's is held by its first part.
    weight: Vec<u64>,
    depth: Vec<u32>,
    /// Tree nodes whose edge to their parent must not be cut, because it
    /// lies between two parts of one unit.
    locked: Vec<bool>,
    /// Units put into spanning trees so far: a measure of work done that
    /// does not depend on the machine, for callers that ration their effort.
    pub work: u64,
    watch: Option<Watch>,
    cuts: Vec<(u32, bool)>,
    in_sub: Vec<bool>,
}

fn find(p: &mut [u32], mut x: u32) -> u32 {
    while p[x as usize] != x {
        p[x as usize] = p[p[x as usize] as usize];
        x = p[x as usize];
    }
    x
}

impl TreeWork {
    pub fn new(g: &Graph) -> Self {
        TreeWork {
            local: vec![NONE; g.n()],
            edges: Vec::new(),
            late: Vec::new(),
            uf: Vec::new(),
            uf_size: Vec::new(),
            tree: Vec::new(),
            t_off: Vec::new(),
            t_pos: Vec::new(),
            t_adj: Vec::new(),
            order: Vec::new(),
            parent: Vec::new(),
            subpop: Vec::new(),
            subhome: Vec::new(),
            base: Vec::new(),
            weight: Vec::new(),
            depth: Vec::new(),
            locked: Vec::new(),
            work: 0,
            watch: None,
            cuts: Vec::new(),
            in_sub: Vec::new(),
        }
    }

    /// Call `tell` with the work count each time it has grown by `every`.
    pub fn watch(&mut self, every: u64, tell: impl FnMut(u64) + Send + 'static) {
        self.watch = Some(Watch {
            every,
            next: self.work + every,
            tell: Box::new(tell),
        });
    }

    /// Split the connected set `nodes` into two connected parts whose
    /// populations fall in `first` and `second` (inclusive ranges), returned
    /// in that order. Draws up to `max_tries` spanning trees; `None` if no
    /// tree had a usable edge.
    ///
    /// The first tree with a usable edge decides the cut: one of its usable
    /// edges at random, or with `aim` the one that brings the first part's
    /// population closest to that number.
    ///
    /// With `home` above zero, the first `home` of `nodes` are the first
    /// part's present members, and it must keep more than half of them. That
    /// rules out a cut which only hands the two parts each other's ground.
    ///
    /// `county_bias` in `[0, 1]` is the chance that an edge crossing a county
    /// line is held back until every other edge has been offered to the tree.
    /// At 1 the tree is a spanning tree of each county joined by as few
    /// crossings as possible, so a cut splits at most one county.
    ///
    /// Where units of `nodes` come in several parts that do not touch, the
    /// tree is drawn over parts and their borders, and no edge on the path
    /// between two parts of one unit is cut. Each side of a cut is then
    /// connected on the map, not just through a unit that is in two places,
    /// and every unit is whole on one side.
    #[allow(clippy::too_many_arguments)]
    pub fn split(
        &mut self,
        g: &Graph,
        nodes: &[u32],
        first: (u64, u64),
        second: (u64, u64),
        county_bias: f64,
        max_tries: usize,
        aim: Option<u64>,
        home: usize,
        rng: &mut Rng,
    ) -> Option<(Vec<u32>, Vec<u32>)> {
        let n = nodes.len();
        if n < 2 {
            return None;
        }
        for (i, &v) in nodes.iter().enumerate() {
            self.local[v as usize] = i as u32;
        }
        self.edges.clear();
        let mut total = 0u64;
        // The parts of the graph, if any unit here has more than one.
        let parts = g
            .parts
            .as_ref()
            .filter(|p| nodes.iter().any(|&v| p.count(v) > 1));
        self.base.clear();
        self.weight.clear();
        if let Some(p) = parts {
            for &v in nodes {
                self.base.push(self.weight.len() as u32);
                self.weight.push(g.pop[v as usize]);
                self.weight
                    .extend(std::iter::repeat_n(0, p.count(v) as usize - 1));
            }
            self.base.push(self.weight.len() as u32);
            for (i, &v) in nodes.iter().enumerate() {
                total += g.pop[v as usize];
                for a in p.of(v) {
                    let x = self.base[i] + (a - p.first[v as usize]);
                    for &b in p.neighbors(a) {
                        let u = p.unit[b as usize];
                        let j = self.local[u as usize];
                        if j == NONE {
                            continue;
                        }
                        let y = self.base[j as usize] + (b - p.first[u as usize]);
                        if x < y {
                            self.edges
                                .push((x, y, g.county[v as usize] != g.county[u as usize]));
                        }
                    }
                }
            }
        } else {
            for (i, &v) in nodes.iter().enumerate() {
                total += g.pop[v as usize];
                self.weight.push(g.pop[v as usize]);
                for &u in g.neighbors(v) {
                    let j = self.local[u as usize];
                    if j != NONE && (i as u32) < j {
                        self.edges.push((
                            i as u32,
                            j,
                            g.county[v as usize] != g.county[u as usize],
                        ));
                    }
                }
            }
        }
        for &v in nodes {
            self.local[v as usize] = NONE;
        }
        // Tree nodes: parts where there are any, units otherwise.
        let units = n;
        let n = self.weight.len();
        let first_of = |base: &[u32], i: usize| if base.is_empty() { i } else { base[i] as usize };

        let within = |r: (u64, u64), x: u64| r.0 <= x && x <= r.1;
        for _ in 0..max_tries {
            self.work += n as u64;
            if let Some(w) = &mut self.watch
                && self.work >= w.next
            {
                w.next = self.work + w.every;
                (w.tell)(self.work);
            }
            if !self.random_tree(n, county_bias, rng) {
                return None; // region is not connected
            }
            self.root_tree(rng.below(n) as u32);
            self.cuts.clear();
            if home > 0 {
                // How many of the first part's members each subtree holds.
                self.subhome.clear();
                self.subhome.resize(n, 0);
                for i in 0..home {
                    self.subhome[first_of(&self.base, i)] = 1;
                }
                for &v in self.order[1..].iter().rev() {
                    self.subhome[self.parent[v as usize] as usize] += self.subhome[v as usize];
                }
            }
            if let Some(p) = parts {
                self.lock_units(p, nodes);
            }
            for &v in &self.order[1..] {
                if parts.is_some() && self.locked[v as usize] {
                    continue;
                }
                let s = self.subpop[v as usize];
                let r = total - s;
                let kept = if home > 0 {
                    self.subhome[v as usize] as usize
                } else {
                    0
                };
                if within(first, s) && within(second, r) && 2 * kept >= home + (home > 0) as usize {
                    self.cuts.push((v, true));
                }
                if within(second, s)
                    && within(first, r)
                    && 2 * (home - kept) >= home + (home > 0) as usize
                {
                    self.cuts.push((v, false));
                }
            }
            if self.cuts.is_empty() {
                continue;
            }
            let (cut, subtree_is_first) = match aim {
                None => self.cuts[rng.below(self.cuts.len())],
                Some(aim) => *self
                    .cuts
                    .iter()
                    .min_by_key(|&&(v, subtree_is_first)| {
                        let s = self.subpop[v as usize];
                        (if subtree_is_first { s } else { total - s }).abs_diff(aim)
                    })
                    .unwrap(),
            };
            self.in_sub.clear();
            self.in_sub.resize(n, false);
            self.in_sub[cut as usize] = true;
            // `order` lists parents before children, so one pass marks the subtree.
            for &v in &self.order[1..] {
                if self.in_sub[self.parent[v as usize] as usize] {
                    self.in_sub[v as usize] = true;
                }
            }
            let mut sub = Vec::new();
            let mut rest = Vec::new();
            debug_assert_eq!(nodes.len(), units);
            for (i, &v) in nodes.iter().enumerate() {
                if self.in_sub[first_of(&self.base, i)] {
                    sub.push(v)
                } else {
                    rest.push(v)
                }
            }
            return Some(if subtree_is_first {
                (sub, rest)
            } else {
                (rest, sub)
            });
        }
        None
    }

    /// Kruskal's algorithm over a random edge order, which is the minimum
    /// spanning tree under random weights without the sort. Returns false if
    /// the edges do not connect all `n` nodes.
    fn random_tree(&mut self, n: usize, county_bias: f64, rng: &mut Rng) -> bool {
        rng.shuffle(&mut self.edges);
        self.uf.clear();
        self.uf.extend(0..n as u32);
        self.uf_size.clear();
        self.uf_size.resize(n, 1);
        self.tree.clear();
        self.late.clear();
        let (uf, size, tree) = (&mut self.uf, &mut self.uf_size, &mut self.tree);
        let mut join = |a: u32, b: u32| {
            let (mut ra, mut rb) = (find(uf, a), find(uf, b));
            if ra == rb {
                return;
            }
            if size[ra as usize] < size[rb as usize] {
                std::mem::swap(&mut ra, &mut rb);
            }
            uf[rb as usize] = ra;
            size[ra as usize] += size[rb as usize];
            tree.push((a, b));
        };
        for &(a, b, crosses) in &self.edges {
            if crosses && county_bias > 0.0 && (county_bias >= 1.0 || rng.f64() < county_bias) {
                self.late.push((a, b));
            } else {
                join(a, b);
            }
        }
        for &(a, b) in &self.late {
            join(a, b);
        }
        self.tree.len() == n - 1
    }

    /// Mark every tree edge on the path between two parts of one unit: a
    /// cut there would put the unit on both sides.
    fn lock_units(&mut self, p: &crate::graph::Parts, nodes: &[u32]) {
        let n = self.weight.len();
        self.depth.clear();
        self.depth.resize(n, 0);
        for &v in &self.order[1..] {
            self.depth[v as usize] = self.depth[self.parent[v as usize] as usize] + 1;
        }
        self.locked.clear();
        self.locked.resize(n, false);
        for (i, &v) in nodes.iter().enumerate() {
            let first = self.base[i];
            for other in first + 1..first + p.count(v) {
                // Climb from both until they meet.
                let (mut a, mut b) = (first, other);
                while a != b {
                    if self.depth[a as usize] >= self.depth[b as usize] {
                        self.locked[a as usize] = true;
                        a = self.parent[a as usize];
                    } else {
                        self.locked[b as usize] = true;
                        b = self.parent[b as usize];
                    }
                }
            }
        }
    }

    /// Root the tree, recording a parents-first order and the population
    /// hanging below each node.
    fn root_tree(&mut self, root: u32) {
        let n = self.weight.len();
        self.t_off.clear();
        self.t_off.resize(n + 1, 0);
        for &(a, b) in &self.tree {
            self.t_off[a as usize + 1] += 1;
            self.t_off[b as usize + 1] += 1;
        }
        for i in 0..n {
            self.t_off[i + 1] += self.t_off[i];
        }
        self.t_pos.clear();
        self.t_pos.extend_from_slice(&self.t_off[..n]);
        self.t_adj.clear();
        self.t_adj.resize(2 * (n - 1), 0);
        for &(a, b) in &self.tree {
            for (x, y) in [(a, b), (b, a)] {
                self.t_adj[self.t_pos[x as usize] as usize] = y;
                self.t_pos[x as usize] += 1;
            }
        }
        self.parent.clear();
        self.parent.resize(n, NONE);
        self.order.clear();
        self.order.push(root);
        let mut i = 0;
        while i < self.order.len() {
            let v = self.order[i] as usize;
            i += 1;
            for j in self.t_off[v]..self.t_off[v + 1] {
                let u = self.t_adj[j as usize];
                if u != self.parent[v] {
                    self.parent[u as usize] = v as u32;
                    self.order.push(u);
                }
            }
        }
        self.subpop.clear();
        self.subpop.extend_from_slice(&self.weight);
        for &v in self.order[1..].iter().rev() {
            self.subpop[self.parent[v as usize] as usize] += self.subpop[v as usize];
        }
    }
}
