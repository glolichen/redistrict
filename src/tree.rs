//! Splitting a connected region in two by cutting one edge of a random spanning tree.

use crate::graph::Graph;
use crate::rng::Rng;

const NONE: u32 = u32::MAX;

/// How many cuts of one tree are given the full check on parts, where a
/// cut can fail it, before another tree is drawn.
const PICKS: usize = 4;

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
    /// Where units come in several parts: the first part of each unit of
    /// `nodes`, counting through them in order, and one past the last.
    base: Vec<u32>,
    /// The borders between those parts, each with the two units it joins.
    joins: Vec<(u32, u32, u32, u32)>,
    /// For each part of a unit of several parts: the unit, and where in
    /// `beside` the units that the part borders are listed.
    lone: Vec<(u32, u32, u32)>,
    beside: Vec<u32>,
    /// Population of each tree node.
    weight: Vec<u64>,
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
            joins: Vec::new(),
            lone: Vec::new(),
            beside: Vec::new(),
            weight: Vec::new(),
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
    /// Where units of `nodes` come in several parts that do not touch, a
    /// cut is used only if each side holds together through the borders of
    /// its parts, not just through a unit that is in two places.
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
        self.weight.clear();
        let mut total = 0u64;
        for (i, &v) in nodes.iter().enumerate() {
            total += g.pop[v as usize];
            self.weight.push(g.pop[v as usize]);
            for &u in g.neighbors(v) {
                let j = self.local[u as usize];
                if j != NONE && (i as u32) < j {
                    self.edges
                        .push((i as u32, j, g.county[v as usize] != g.county[u as usize]));
                }
            }
        }
        // The parts of the graph, if any unit here has more than one, and
        // the borders between the parts of these units.
        let parts = g
            .parts
            .as_ref()
            .filter(|p| nodes.iter().any(|&v| p.count(v) > 1));
        self.base.clear();
        self.joins.clear();
        self.lone.clear();
        self.beside.clear();
        if let Some(p) = parts {
            let mut at = 0;
            for &v in nodes {
                self.base.push(at);
                at += p.count(v);
            }
            self.base.push(at);
            for (i, &v) in nodes.iter().enumerate() {
                let several = p.count(v) > 1;
                for a in p.of(v) {
                    let x = self.base[i] + (a - p.first[v as usize]);
                    let from = self.beside.len() as u32;
                    for &b in p.neighbors(a) {
                        let u = p.unit[b as usize];
                        let j = self.local[u as usize];
                        if j == NONE {
                            continue;
                        }
                        let y = self.base[j as usize] + (b - p.first[u as usize]);
                        if x < y {
                            self.joins.push((x, y, i as u32, j));
                        }
                        if several {
                            self.beside.push(j);
                        }
                    }
                    if several {
                        self.lone.push((i as u32, from, self.beside.len() as u32));
                    }
                }
            }
        }
        for &v in nodes {
            self.local[v as usize] = NONE;
        }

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
                self.subhome[..home].fill(1);
                for &v in self.order[1..].iter().rev() {
                    self.subhome[self.parent[v as usize] as usize] += self.subhome[v as usize];
                }
            }
            for &v in &self.order[1..] {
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
            let mut picks = 0;
            while picks < PICKS && !self.cuts.is_empty() {
                let at = match aim {
                    None => rng.below(self.cuts.len()),
                    Some(aim) => (0..self.cuts.len())
                        .min_by_key(|&k| {
                            let (v, subtree_is_first) = self.cuts[k];
                            let s = self.subpop[v as usize];
                            (if subtree_is_first { s } else { total - s }).abs_diff(aim)
                        })
                        .unwrap(),
                };
                let (cut, subtree_is_first) = self.cuts.swap_remove(at);
                self.in_sub.clear();
                self.in_sub.resize(n, false);
                self.in_sub[cut as usize] = true;
                // `order` lists parents before children, so one pass marks the subtree.
                for &v in &self.order[1..] {
                    if self.in_sub[self.parent[v as usize] as usize] {
                        self.in_sub[v as usize] = true;
                    }
                }
                if parts.is_some() {
                    if !self.parts_held() {
                        continue;
                    }
                    picks += 1;
                    if !self.sides_hold() {
                        continue;
                    }
                }
                let mut sub = Vec::new();
                let mut rest = Vec::new();
                for (i, &v) in nodes.iter().enumerate() {
                    if self.in_sub[i] {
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

    /// A quick look before `sides_hold`: whether every part of a unit of
    /// several parts borders something on the unit's own side of the cut.
    /// One that does not is cut off there.
    fn parts_held(&self) -> bool {
        self.lone.iter().all(|&(i, from, to)| {
            let side = self.in_sub[i as usize];
            self.beside[from as usize..to as usize]
                .iter()
                .any(|&j| self.in_sub[j as usize] == side)
        })
    }

    /// Whether each side of the cut in `in_sub` is in one piece when only
    /// the borders between parts on the same side count.
    fn sides_hold(&mut self) -> bool {
        let n = *self.base.last().unwrap() as usize;
        self.uf.clear();
        self.uf.extend(0..n as u32);
        let mut pieces = n;
        for &(x, y, i, j) in &self.joins {
            if self.in_sub[i as usize] != self.in_sub[j as usize] {
                continue;
            }
            let (a, b) = (find(&mut self.uf, x), find(&mut self.uf, y));
            if a != b {
                self.uf[a as usize] = b;
                pieces -= 1;
            }
        }
        pieces == 2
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
