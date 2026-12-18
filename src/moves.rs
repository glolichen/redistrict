//! The moves a search can make, and the seed plan it starts from.
//!
//! Every function here returns only legal plans: districts stay connected and
//! inside the population window.

use crate::graph::Graph;
use crate::plan::{Plan, Proposal, StatScratch, pop_bounds};
use crate::rng::Rng;
use crate::tree::TreeWork;

#[derive(Clone, Copy, Debug)]
pub struct MoveParams {
    /// Inclusive population window for one district.
    pub lo: u64,
    pub hi: u64,
    pub county_bias: f64,
    /// Spanning trees to try per recombination before giving up on the pair.
    pub tree_tries: usize,
}

impl MoveParams {
    pub fn new(g: &Graph, k: usize, tol: f64, county_bias: f64) -> Self {
        let (lo, hi) = pop_bounds(g, k, tol);
        MoveParams {
            lo,
            hi,
            county_bias,
            tree_tries: 8,
        }
    }
}

/// Per-thread working memory for generating moves.
pub struct Mover {
    tree: TreeWork,
    pub stat: StatScratch,
    region: Vec<u32>,
    visit: Vec<u32>,
    visit_cur: u32,
    /// As `visit`, over the parts of units, where a graph has them.
    part_visit: Vec<u32>,
    queue: Vec<u32>,
}

impl Mover {
    pub fn new(g: &Graph) -> Self {
        Mover {
            tree: TreeWork::new(g),
            stat: StatScratch::new(g),
            region: Vec::new(),
            visit: vec![0; g.n()],
            visit_cur: 0,
            part_visit: vec![0; g.parts.as_ref().map_or(0, |p| p.len())],
            queue: Vec::new(),
        }
    }

    /// Work done so far, in units put into spanning trees.
    pub fn work(&self) -> u64 {
        self.tree.work
    }

    /// Call `tell` with the work count each time it has grown by `every`,
    /// in the middle of whatever this mover is doing.
    pub fn watch(&mut self, every: u64, tell: impl FnMut(u64) + Send + 'static) {
        self.tree.watch(every, tell);
    }

    /// A random edge whose ends lie in different districts, as (u, v).
    fn random_cut_edge(g: &Graph, plan: &Plan, rng: &mut Rng) -> Option<(u32, u32)> {
        if plan.k < 2 {
            return None;
        }
        for _ in 0..100_000 {
            let (u, v) = g.edges[rng.below(g.edges.len())];
            if plan.assign[u as usize] != plan.assign[v as usize] {
                return Some((u, v));
            }
        }
        None
    }

    /// Recombination: merge the two districts on either side of a random cut
    /// edge and re-split them along a random spanning tree. `None` when no
    /// balanced split turned up, which the caller treats as a wasted step.
    pub fn recom(
        &mut self,
        g: &Graph,
        plan: &Plan,
        p: &MoveParams,
        rng: &mut Rng,
    ) -> Option<Proposal> {
        let (u, v) = Self::random_cut_edge(g, plan, rng)?;
        let a = plan.assign[u as usize] as usize;
        let b = plan.assign[v as usize] as usize;
        self.region.clear();
        self.region.extend_from_slice(&plan.members[a]);
        self.region.extend_from_slice(&plan.members[b]);
        let window = (p.lo, p.hi);
        let (x, y) = self.tree.split(
            g,
            &self.region,
            window,
            window,
            p.county_bias,
            p.tree_tries,
            None,
            0,
            rng,
        )?;
        // Keep labels where most of each old district ended up.
        let x_from_a = x
            .iter()
            .filter(|&&n| plan.assign[n as usize] as usize == a)
            .count();
        let y_from_a = plan.members[a].len() - x_from_a;
        let (nodes_a, nodes_b) = if x_from_a >= y_from_a { (x, y) } else { (y, x) };
        let stats_a = self.stat.compute(g, &nodes_a);
        let stats_b = self.stat.compute(g, &nodes_b);
        Some(Proposal {
            a,
            b,
            nodes_a,
            nodes_b,
            stats_a,
            stats_b,
        })
    }

    /// Single-unit flip: move one boundary node into a neighboring district,
    /// if that keeps both districts in the population window and the losing
    /// district connected.
    pub fn flip(
        &mut self,
        g: &Graph,
        plan: &Plan,
        p: &MoveParams,
        rng: &mut Rng,
    ) -> Option<Proposal> {
        let (mut u, mut v) = Self::random_cut_edge(g, plan, rng)?;
        if rng.u64() & 1 == 1 {
            std::mem::swap(&mut u, &mut v);
        }
        let a = plan.assign[u as usize] as usize; // loses u
        let b = plan.assign[v as usize] as usize; // gains u
        let w = g.pop[u as usize];
        if plan.members[a].len() < 2 || plan.stats[a].pop - w < p.lo || plan.stats[b].pop + w > p.hi
        {
            return None;
        }
        if !self.connected_without(g, plan, u, a) || !Self::joins_whole(g, plan, u, b) {
            return None;
        }
        let nodes_a: Vec<u32> = plan.members[a]
            .iter()
            .copied()
            .filter(|&n| n != u)
            .collect();
        let mut nodes_b = plan.members[b].clone();
        nodes_b.push(u);
        let stats_a = self.stat.compute(g, &nodes_a);
        let stats_b = self.stat.compute(g, &nodes_b);
        Some(Proposal {
            a,
            b,
            nodes_a,
            nodes_b,
            stats_a,
            stats_b,
        })
    }

    /// A fresh mark for `visit` and `part_visit`.
    fn next_mark(&mut self) -> u32 {
        // The last value is kept free: `parts_connected_without` marks with it.
        if self.visit_cur >= u32::MAX - 1 {
            self.visit.fill(0);
            self.part_visit.fill(0);
            self.visit_cur = 0;
        }
        self.visit_cur += 1;
        self.visit_cur
    }

    /// Would unit `u` sit in district `d` in one piece with it? A unit of
    /// several parts does only if each part borders the district itself:
    /// the parts do not hold on to each other.
    fn joins_whole(g: &Graph, plan: &Plan, u: u32, d: usize) -> bool {
        let Some(p) = g.parts.as_ref().filter(|p| p.count(u) > 1) else {
            return true;
        };
        p.of(u).all(|a| {
            p.neighbors(a)
                .iter()
                .any(|&b| plan.assign[p.unit[b as usize] as usize] as usize == d)
        })
    }

    /// Would district `d` stay connected if node `u` left it? Searches outward
    /// from one of `u`'s neighbors in `d` and stops as soon as the rest are found.
    fn connected_without(&mut self, g: &Graph, plan: &Plan, u: u32, d: usize) -> bool {
        if let Some(p) = &g.parts {
            return self.parts_connected_without(p, plan, u, d);
        }
        let in_d = |n: u32| plan.assign[n as usize] as usize == d;
        let mut targets = g.neighbors(u).iter().filter(|&&n| in_d(n)).count();
        if targets <= 1 {
            return targets == 1;
        }
        let cur = self.next_mark();
        // Mark u as visited so the search cannot pass through it; mark its
        // neighbors in d as targets by leaving them unvisited and counting.
        self.visit[u as usize] = cur;
        let start = *g.neighbors(u).iter().find(|&&n| in_d(n)).unwrap();
        self.visit[start as usize] = cur;
        targets -= 1;
        self.queue.clear();
        self.queue.push(start);
        let mut head = 0;
        while head < self.queue.len() {
            let x = self.queue[head];
            head += 1;
            for &y in g.neighbors(x) {
                if self.visit[y as usize] != cur && in_d(y) {
                    self.visit[y as usize] = cur;
                    if g.neighbors(y).contains(&u) {
                        targets -= 1;
                        if targets == 0 {
                            return true;
                        }
                    }
                    self.queue.push(y);
                }
            }
        }
        false
    }

    /// A random legal starting plan: `seed_plain`, and where that fails
    /// `seed_hard`, both drawing on `rng`.
    pub fn seed(
        &mut self,
        g: &Graph,
        k: usize,
        tol: f64,
        county_bias: f64,
        rng: &mut Rng,
    ) -> Result<Plan, String> {
        check_count(g, k)?;
        match self.seed_plain(g, k, tol, county_bias, rng) {
            Some(plan) => Ok(plan),
            None => self.seed_hard(g, k, tol, county_bias, rng),
        }
    }

    /// A random legal plan by recursive bisection: split the state into
    /// regions sized for ⌊k/2⌋ and ⌈k/2⌉ districts, then recurse. Quick, and
    /// enough for a handful of districts of many units each. `None` if 50
    /// tries all met a region they could not split.
    pub fn seed_plain(
        &mut self,
        g: &Graph,
        k: usize,
        tol: f64,
        county_bias: f64,
        rng: &mut Rng,
    ) -> Option<Plan> {
        let ideal = g.total_pop as f64 / k as f64;
        // A region holding j districts is held to half the tolerance, which
        // leaves room for the splits below it.
        let window = |j: usize| {
            let t = if j == 1 { tol } else { tol / 2.0 };
            let c = j as f64 * ideal;
            (
                (c * (1.0 - t)).ceil() as u64,
                (c * (1.0 + t)).floor() as u64,
            )
        };
        let all: Vec<u32> = (0..g.n() as u32).collect();
        'attempt: for _ in 0..50 {
            let mut assign = vec![0u16; g.n()];
            let mut stack = vec![(all.clone(), k, 0usize)];
            while let Some((nodes, j, label)) = stack.pop() {
                if j == 1 {
                    for &v in &nodes {
                        assign[v as usize] = label as u16;
                    }
                    continue;
                }
                let j1 = j / 2;
                let Some((x, y)) = self.tree.split(
                    g,
                    &nodes,
                    window(j1),
                    window(j - j1),
                    county_bias,
                    200,
                    None,
                    0,
                    rng,
                ) else {
                    continue 'attempt;
                };
                stack.push((x, j1, label));
                stack.push((y, j - j1, label + j1));
            }
            return Some(Plan::from_assignment(g, k, assign, &mut self.stat));
        }
        None
    }

    /// A starting plan where `seed_plain` fails. That method leaves a cut
    /// little room when the one above it landed near the edge of its range.
    /// Two sturdier ones share the work here, because each succeeds where
    /// the other cannot: careful halving when districts hold few units, and
    /// a looser plan tightened afterwards when the map has necks that
    /// halving cannot cut at the right place. Halving is much the quicker,
    /// so it goes every round and tightening every other.
    pub fn seed_hard(
        &mut self,
        g: &Graph,
        k: usize,
        tol: f64,
        county_bias: f64,
        rng: &mut Rng,
    ) -> Result<Plan, String> {
        let mut job = HardSeed::new(g, k, tol, county_bias, self)?;
        loop {
            if let Some(end) = job.round(self, g, rng) {
                return end;
            }
        }
    }

    /// A starting plan by the same halving as `seed`, built to succeed at
    /// tight tolerances:
    /// - each cut takes the edge that leaves both halves closest to their
    ///   share, instead of any edge that fits;
    /// - a region's allowed error is kept below what its two halves can
    ///   absorb between them, so a cut never leaves the next one no room;
    /// - a region that cannot be cut sends its parent back to cut again,
    ///   instead of starting the whole plan over.
    pub fn seed_sturdy(
        &mut self,
        g: &Graph,
        k: usize,
        tol: f64,
        county_bias: f64,
        rng: &mut Rng,
    ) -> Option<Plan> {
        let ideal = g.total_pop as f64 / k as f64;
        // slack[j]: how many people a region of j districts may be off by.
        let mut slack = vec![0.0; k + 1];
        slack[1] = ideal * tol;
        for j in 2..=k {
            slack[j] = STURDY_SHARE * (slack[j / 2] + slack[j - j / 2]);
        }
        let mut job = SturdyJob {
            ideal,
            slack,
            one: pop_bounds(g, k, tol),
            county_bias,
            assign: vec![0u16; g.n()],
            failures_left: STURDY_FAILURES,
        };
        let all: Vec<u32> = (0..g.n() as u32).collect();
        if !self.halve(g, all, k, 0, &mut job, rng) {
            return None;
        }
        Some(Plan::from_assignment(g, k, job.assign, &mut self.stat))
    }

    /// Bring every district of `plan` within `tol` of equal population. If
    /// that stops helping, the plan comes back as the error, as close as it
    /// got. Three tools take turns:
    /// - `even_out` redraws neighbouring pairs so that an excess spreads
    ///   out, which does the bulk of the work;
    /// - `sweep` then takes each district still out of range and walks its
    ///   error along a chain of neighbours to one with room for it, which
    ///   evening out cannot do once the neighbours are nearly as full;
    /// - `shift`, where a sweep fails, moves the error of a whole group of
    ///   districts across one border in a single cut. That is for groups
    ///   joined to the rest by a neck, such as an island, where only a few
    ///   sizes of transfer are possible.
    pub fn tighten(
        &mut self,
        g: &Graph,
        mut plan: Plan,
        tol: f64,
        county_bias: f64,
        rng: &mut Rng,
    ) -> Result<Plan, Plan> {
        let range = pop_bounds(g, plan.k, tol);
        let mut failed = 0;
        for _ in 0..TIGHTEN_ROUNDS {
            self.even_out(g, &mut plan, range, county_bias, rng);
            let before = excess(&plan, range);
            if before == 0 {
                return Ok(plan);
            }
            // Worst first. A sweep is kept only if it leaves fewer people
            // out of range than there were.
            let mut out: Vec<(u64, usize)> = (0..plan.k)
                .map(|d| (outside(plan.stats[d].pop, range), d))
                .filter(|&(e, _)| e > 0)
                .collect();
            out.sort_unstable_by(|x, y| y.cmp(x));
            // Sweeps mend a few stragglers. With many districts still out,
            // the units are too coarse for this plan to be worth the work.
            if out.len() > SWEEP_MOST {
                return Err(plan);
            }
            for (_, d) in out {
                if outside(plan.stats[d].pop, range) == 0 {
                    continue;
                }
                let saved = plan.clone();
                let was = excess(&plan, range);
                self.sweep(g, &mut plan, d, range, county_bias, rng);
                if excess(&plan, range) < was {
                    continue;
                }
                plan.clone_from(&saved);
                if self.shift(g, &mut plan, d, range, county_bias, rng) {
                    self.even_out(g, &mut plan, range, county_bias, rng);
                }
                if excess(&plan, range) >= was {
                    plan = saved;
                }
            }
            let after = excess(&plan, range);
            if after == 0 {
                return Ok(plan);
            }
            failed = if after < before { 0 } else { failed + 1 };
            if failed == TIGHTEN_FAILED {
                return Err(plan);
            }
        }
        Err(plan)
    }

    /// Passes over the neighbouring pairs, most unequal first, cutting each
    /// merged pair again as evenly as a tree allows. A cut is kept only if
    /// it leaves the two closer in population than they were, and a pair
    /// that can both be in range must end in range. Every kept cut lowers
    /// the sum of squared errors, so this cannot go round in circles. It
    /// stops once a run of passes has not reduced the people out of range.
    fn even_out(
        &mut self,
        g: &Graph,
        plan: &mut Plan,
        range: (u64, u64),
        county_bias: f64,
        rng: &mut Rng,
    ) {
        let (lo, hi) = range;
        let mut pairs: Vec<(u64, u16, u16)> = Vec::new();
        let mut touched = vec![false; plan.k];
        let (mut least, mut stale) = (u64::MAX, 0);
        for _ in 0..EVEN_PASSES {
            let left = excess(plan, range);
            if left == 0 {
                return;
            }
            // Progress is a fall of one part in a hundred, or of anyone at
            // all once few are left.
            if left * 100 <= least.saturating_mul(99) || (left < least && left < 100) {
                (least, stale) = (left, 0);
            } else {
                stale += 1;
                if stale == EVEN_STALE {
                    return;
                }
            }
            pairs.clear();
            for &(u, v) in &g.edges {
                let (a, b) = (plan.assign[u as usize], plan.assign[v as usize]);
                let gap = plan.stats[a as usize]
                    .pop
                    .abs_diff(plan.stats[b as usize].pop);
                // A gap of one person cannot be narrowed.
                if a != b && gap >= 2 {
                    pairs.push((gap, a.min(b), a.max(b)));
                }
            }
            pairs.sort_unstable_by(|x, y| y.0.cmp(&x.0).then(x.1.cmp(&y.1)).then(x.2.cmp(&y.2)));
            pairs.dedup();
            touched.fill(false);
            for &(gap, a, b) in &pairs {
                let (a, b) = (a as usize, b as usize);
                // A district already redrawn in this pass has new numbers.
                if touched[a] || touched[b] {
                    continue;
                }
                let (pa, pb) = (plan.stats[a].pop, plan.stats[b].pop);
                let both = pa + pb;
                // The fine tool is for the districts still out of range. Between
                // two in range it would grind out endless tiny gains.
                let fine = outside(pa, range) + outside(pb, range) > 0;
                // Populations that leave the two closer together than now.
                let mut window = ((both - gap + 1).div_ceil(2), (both + gap - 1) / 2);
                if 2 * lo <= both && both <= 2 * hi {
                    window = (window.0.max(lo), window.1.min(hi));
                }
                if self.redraw(
                    g,
                    plan,
                    a,
                    b,
                    window,
                    window,
                    both / 2,
                    EVEN_TREES,
                    fine,
                    county_bias,
                    rng,
                ) {
                    touched[a] = true;
                    touched[b] = true;
                }
            }
        }
    }

    /// Walk the error of district `start` to where it can be absorbed.
    ///
    /// The district in hand is redrawn with a neighbour so that it lands in
    /// range, whatever that does to the neighbour; the neighbour is then in
    /// hand, and so on. The walk heads for the nearest district with room,
    /// and ends when the district in hand and a neighbour can both be put
    /// in range. Each step has the whole range to land in, which is far
    /// easier than narrowing the gap between two nearly equal districts.
    ///
    /// The plan may be left worse if the walk gets stuck: the caller checks.
    fn sweep(
        &mut self,
        g: &Graph,
        plan: &mut Plan,
        start: usize,
        range: (u64, u64),
        county_bias: f64,
        rng: &mut Rng,
    ) {
        let (lo, hi) = range;
        let k = plan.k;
        let ideal = g.total_pop / k as u64;
        let over = plan.stats[start].pop > hi;
        // How many districts away the nearest one with room is. Room means
        // at least half the allowance to spare, or failing that any at all.
        let spare = (hi - lo) / 4;
        let has_room = |pop: u64, margin: u64| {
            if over {
                pop + margin <= ideal
            } else {
                pop >= ideal + margin
            }
        };
        let margin = if plan.stats.iter().any(|s| has_room(s.pop, spare)) {
            spare
        } else {
            0
        };
        let next_to = borders(g, plan);
        let mut far = vec![usize::MAX; k];
        let mut queue: Vec<usize> = (0..k)
            .filter(|&d| has_room(plan.stats[d].pop, margin))
            .collect();
        for &d in &queue {
            far[d] = 0;
        }
        let mut head = 0;
        while head < queue.len() {
            let d = queue[head];
            head += 1;
            for &n in &next_to[d] {
                if far[n] == usize::MAX {
                    far[n] = far[d] + 1;
                    queue.push(n);
                }
            }
        }

        let mut been = vec![false; k];
        let mut at = start;
        for _ in 0..k {
            been[at] = true;
            let pop = plan.stats[at].pop;
            if lo <= pop && pop <= hi {
                return; // the error has been absorbed along the way
            }
            // Neighbours as the plan now stands, nearest to room first and
            // then the one with most room.
            let mut options: Vec<(usize, u64, usize)> = Vec::new();
            for &u in &plan.members[at] {
                for &n in g.neighbors(u) {
                    let d = plan.assign[n as usize] as usize;
                    if d != at && !been[d] {
                        let p = plan.stats[d].pop;
                        options.push((far[d], if over { p } else { u64::MAX - p }, d));
                    }
                }
            }
            options.sort_unstable();
            options.dedup();
            // End the walk here if a neighbour can take all of it.
            let mut moved = false;
            for &(_, _, d) in &options {
                let both = pop + plan.stats[d].pop;
                if 2 * lo <= both
                    && both <= 2 * hi
                    && self.redraw(
                        g,
                        plan,
                        at,
                        d,
                        range,
                        range,
                        both / 2,
                        SWEEP_TREES,
                        true,
                        county_bias,
                        rng,
                    )
                {
                    return;
                }
            }
            // Otherwise put this district in range and carry on from the
            // neighbour. Aim half way between equal and the limit, so that
            // this district keeps some of the error itself.
            let aim = if over { ideal + spare } else { ideal - spare };
            for &(_, _, d) in options.iter().take(SWEEP_WAYS) {
                let both = pop + plan.stats[d].pop;
                if both <= lo {
                    continue;
                }
                let rest = (both.saturating_sub(hi).max(1), both - lo);
                if self.redraw(
                    g,
                    plan,
                    at,
                    d,
                    range,
                    rest,
                    aim,
                    SWEEP_TREES,
                    true,
                    county_bias,
                    rng,
                ) {
                    at = d;
                    moved = true;
                    break;
                }
            }
            if !moved {
                return;
            }
        }
    }

    /// Move the error of the group around district `start` across one of
    /// the group's borders. False, with the plan untouched, if no cut did it.
    ///
    /// The group is `start` and the districts joined to it that err the same
    /// way. One of them is redrawn with a neighbour outside the group so
    /// that about the group's whole error crosses, give or take what the
    /// group may keep within its ranges. That leaves the two districts far
    /// out of range, for `even_out` to settle on each side.
    fn shift(
        &mut self,
        g: &Graph,
        plan: &mut Plan,
        start: usize,
        range: (u64, u64),
        county_bias: f64,
        rng: &mut Rng,
    ) -> bool {
        let (lo, hi) = range;
        let k = plan.k;
        let ideal = g.total_pop / k as u64;
        let over = plan.stats[start].pop > hi;
        let same_way = |pop: u64| if over { pop > ideal } else { pop < ideal };
        let next_to = borders(g, plan);
        let mut grouped = vec![false; k];
        grouped[start] = true;
        let mut group = vec![start];
        let mut head = 0;
        while head < group.len() {
            let d = group[head];
            head += 1;
            for &n in &next_to[d] {
                if !grouped[n] && same_way(plan.stats[n].pop) {
                    grouped[n] = true;
                    group.push(n);
                }
            }
        }
        let error: u64 = group
            .iter()
            .map(|&d| plan.stats[d].pop.abs_diff(ideal))
            .sum();
        let keep = group.len() as u64 * ((hi - lo) / 2);
        // Borders out of the group, the neighbour with most room first.
        let mut ways: Vec<(u64, usize, usize)> = Vec::new();
        for &a in &group {
            for &b in &next_to[a] {
                if !grouped[b] {
                    let p = plan.stats[b].pop;
                    ways.push((if over { p } else { u64::MAX - p }, a, b));
                }
            }
        }
        ways.sort_unstable();
        ways.dedup();
        for &(_, a, b) in ways.iter().take(SHIFT_WAYS) {
            let (pa, both) = (plan.stats[a].pop, plan.stats[a].pop + plan.stats[b].pop);
            // What `a` may hold afterwards: its people less (or plus) the
            // group's error, give or take what the group may keep.
            let (window_a, aim) = if over {
                (
                    (
                        pa.saturating_sub(error + keep).max(1),
                        pa.saturating_sub(error.saturating_sub(keep)).min(pa - 1),
                    ),
                    pa.saturating_sub(error).max(1),
                )
            } else {
                (
                    (
                        (pa + error.saturating_sub(keep)).max(pa + 1),
                        (pa + error + keep).min(both - 1),
                    ),
                    (pa + error).min(both - 1),
                )
            };
            if window_a.0 > window_a.1 {
                continue;
            }
            let window_b = (both - window_a.1, both - window_a.0);
            if self.redraw(
                g,
                plan,
                a,
                b,
                window_a,
                window_b,
                aim,
                SWEEP_TREES,
                true,
                county_bias,
                rng,
            ) {
                return true;
            }
        }
        false
    }

    /// Redraw districts `a` and `b` so that their populations fall in
    /// `window_a` and `window_b`, with `a` as close to `aim` as a tree
    /// allows. A tree moves whole blocks of units; when none fits and `fine`
    /// is set, small pieces are exchanged across the border instead. False,
    /// with the plan untouched, if neither works.
    #[allow(clippy::too_many_arguments)]
    fn redraw(
        &mut self,
        g: &Graph,
        plan: &mut Plan,
        a: usize,
        b: usize,
        window_a: (u64, u64),
        window_b: (u64, u64),
        aim: u64,
        trees: usize,
        fine: bool,
        county_bias: f64,
        rng: &mut Rng,
    ) -> bool {
        if window_a.0 > window_a.1 || window_b.0 > window_b.1 {
            return false;
        }
        self.region.clear();
        self.region.extend_from_slice(&plan.members[a]);
        self.region.extend_from_slice(&plan.members[b]);
        let cut = self.tree.split(
            g,
            &self.region,
            window_a,
            window_b,
            county_bias,
            trees,
            Some(aim),
            plan.members[a].len(),
            rng,
        );
        let Some((x, y)) = cut.or_else(|| {
            if fine {
                self.nudge(g, plan, a, b, window_a, window_b, aim)
            } else {
                None
            }
        }) else {
            return false;
        };
        let stats_a = self.stat.compute(g, &x);
        let stats_b = self.stat.compute(g, &y);
        plan.apply(Proposal {
            a,
            b,
            nodes_a: x,
            nodes_b: y,
            stats_a,
            stats_b,
        });
        true
    }

    /// New members for districts `a` and `b` after handing a small piece of
    /// each to the other across their border, so that each population falls
    /// in its window and both districts stay connected. A piece is up to
    /// `PIECE_UNITS` connected units touching the border, or nothing. Of the
    /// exchanges that fit, those leaving `a` closest to `aim` are tried
    /// first. `None` if none of the first `NUDGE_TRIES` keeps both whole.
    ///
    /// This is the fine tool: the difference between two small pieces can be
    /// a few dozen people where a single unit is thousands.
    #[allow(clippy::too_many_arguments)]
    fn nudge(
        &mut self,
        g: &Graph,
        plan: &mut Plan,
        a: usize,
        b: usize,
        window_a: (u64, u64),
        window_b: (u64, u64),
        aim: u64,
    ) -> Option<(Vec<u32>, Vec<u32>)> {
        let (pa, pb) = (plan.stats[a].pop, plan.stats[b].pop);
        let from_a = pieces(g, plan, a, b);
        let from_b = pieces(g, plan, b, a);
        // (distance of a from its aim, piece leaving a, piece leaving b)
        let mut options: Vec<(u64, u32, u32)> = Vec::new();
        'all: for (i, &(out, _)) in from_a.iter().enumerate() {
            if out >= pa {
                continue;
            }
            // What must come back for both windows to hold. `from_b` is in
            // order of population, so the pieces that fit are one stretch.
            let least = (window_a.0 + out)
                .saturating_sub(pa)
                .max((pb + out).saturating_sub(window_b.1));
            let most = (window_a.1 + out)
                .checked_sub(pa)
                .map(|m| m.min((pb + out).saturating_sub(window_b.0)));
            let Some(most) = most else { continue };
            if (pb + out) < window_b.0 {
                continue;
            }
            let first = from_b.partition_point(|&(back, _)| back < least);
            for (j, &(back, _)) in from_b.iter().enumerate().skip(first) {
                if back > most {
                    break;
                }
                if back == out || back >= pb + out {
                    continue; // nothing changes, or b would be emptied
                }
                options.push(((pa + back - out).abs_diff(aim), i as u32, j as u32));
                if options.len() == NUDGE_OPTIONS {
                    break 'all;
                }
            }
        }
        options.sort_unstable();
        for &(_, i, j) in options.iter().take(NUDGE_TRIES) {
            let (gone, come) = (from_a[i as usize].1, from_b[j as usize].1);
            let has = |piece: &[u32; PIECE_UNITS], x: u32| piece.contains(&x);
            let moved = |keep: &[u32], gone: &[u32; PIECE_UNITS], come: &[u32; PIECE_UNITS]| {
                let mut m: Vec<u32> = keep.iter().copied().filter(|&x| !has(gone, x)).collect();
                m.extend(come.iter().copied().filter(|&x| x != NO_UNIT));
                m
            };
            let x = moved(&plan.members[a], &gone, &come);
            let y = moved(&plan.members[b], &come, &gone);
            if x.is_empty() || y.is_empty() {
                continue;
            }
            // Try it on the plan itself, and put it back if a district breaks.
            let put = |plan: &mut Plan, piece: &[u32; PIECE_UNITS], d: usize| {
                for &u in piece.iter().filter(|&&u| u != NO_UNIT) {
                    plan.assign[u as usize] = d as u16;
                }
            };
            put(plan, &gone, b);
            put(plan, &come, a);
            let whole = self.connected(g, plan, &x, a) && self.connected(g, plan, &y, b);
            put(plan, &gone, a);
            put(plan, &come, b);
            if whole {
                return Some((x, y));
            }
        }
        None
    }

    /// `connected_without` where units come in several parts. The district
    /// was whole, so it stays whole if the parts that bordered `u` can still
    /// reach each other without it.
    fn parts_connected_without(
        &mut self,
        p: &crate::graph::Parts,
        plan: &Plan,
        u: u32,
        d: usize,
    ) -> bool {
        let cur = self.next_mark();
        let in_d = |part: u32| {
            let v = p.unit[part as usize];
            v != u && plan.assign[v as usize] as usize == d
        };
        // The parts beside `u`, marked as wanted and counted.
        const WANTED: u32 = u32::MAX;
        let mut targets = 0;
        let mut start = None;
        for a in p.of(u) {
            for &b in p.neighbors(a) {
                if in_d(b) && self.part_visit[b as usize] != WANTED {
                    self.part_visit[b as usize] = WANTED;
                    targets += 1;
                    start = Some(b);
                }
            }
        }
        let unmark = |visit: &mut [u32]| {
            for a in p.of(u) {
                for &b in p.neighbors(a) {
                    if visit[b as usize] == WANTED {
                        visit[b as usize] = 0;
                    }
                }
            }
        };
        let Some(start) = start else {
            return false;
        };
        self.part_visit[start as usize] = cur;
        targets -= 1;
        self.queue.clear();
        self.queue.push(start);
        let mut head = 0;
        while targets > 0 && head < self.queue.len() {
            let x = self.queue[head];
            head += 1;
            for &y in p.neighbors(x) {
                let seen = self.part_visit[y as usize];
                if seen != cur && in_d(y) {
                    if seen == WANTED {
                        targets -= 1;
                    }
                    self.part_visit[y as usize] = cur;
                    self.queue.push(y);
                }
            }
        }
        unmark(&mut self.part_visit);
        targets == 0
    }

    /// Are `nodes`, all assigned to district `d`, in one connected piece?
    fn connected(&mut self, g: &Graph, plan: &Plan, nodes: &[u32], d: usize) -> bool {
        if let Some(p) = &g.parts {
            let cur = self.next_mark();
            let start = p.first[nodes[0] as usize];
            self.queue.clear();
            self.queue.push(start);
            self.part_visit[start as usize] = cur;
            let mut head = 0;
            while head < self.queue.len() {
                let x = self.queue[head];
                head += 1;
                for &y in p.neighbors(x) {
                    if self.part_visit[y as usize] != cur
                        && plan.assign[p.unit[y as usize] as usize] as usize == d
                    {
                        self.part_visit[y as usize] = cur;
                        self.queue.push(y);
                    }
                }
            }
            let parts: usize = nodes.iter().map(|&v| p.count(v) as usize).sum();
            return self.queue.len() == parts;
        }
        let cur = self.next_mark();
        self.queue.clear();
        self.queue.push(nodes[0]);
        self.visit[nodes[0] as usize] = cur;
        let mut head = 0;
        while head < self.queue.len() {
            let x = self.queue[head];
            head += 1;
            for &y in g.neighbors(x) {
                if self.visit[y as usize] != cur && plan.assign[y as usize] as usize == d {
                    self.visit[y as usize] = cur;
                    self.queue.push(y);
                }
            }
        }
        self.queue.len() == nodes.len()
    }

    /// Cut `nodes` into `j` districts labelled from `label`. False if it
    /// could not be done within the job's allowance of failed cuts.
    fn halve(
        &mut self,
        g: &Graph,
        nodes: Vec<u32>,
        j: usize,
        label: usize,
        job: &mut SturdyJob,
        rng: &mut Rng,
    ) -> bool {
        if j == 1 {
            for &v in &nodes {
                job.assign[v as usize] = label as u16;
            }
            return true;
        }
        let j1 = j / 2;
        let total: u64 = nodes.iter().map(|&v| g.pop[v as usize]).sum();
        let aim = (total as u128 * j1 as u128 / j as u128) as u64;
        for _ in 0..STURDY_RETRIES {
            if job.failures_left == 0 {
                return false;
            }
            let cut = self.tree.split(
                g,
                &nodes,
                job.window(j1),
                job.window(j - j1),
                job.county_bias,
                STURDY_TREES,
                Some(aim),
                0,
                rng,
            );
            let Some((x, y)) = cut else {
                // No tree offered a cut: the region itself is the problem.
                job.failures_left -= 1;
                return false;
            };
            if self.halve(g, x, j1, label, job, rng)
                && self.halve(g, y, j - j1, label + j1, job, rng)
            {
                return true;
            }
        }
        false
    }
}

/// `seed_sturdy`: a region's allowed error as a share of what its two halves
/// may be off by together. Below 1 so that a cut always has room left.
const STURDY_SHARE: f64 = 0.6;
/// Rounds of careful halving, with loosen-and-tighten every other round, at most.
const SEED_ROUNDS: usize = 60;
/// When no plan meets the tolerance, the nearest is tightened towards limits
/// this many times wider each time, to find one it does meet.
const NEAR_STEP: f64 = 1.5;
/// Work `seed_hard` may spend before it stops starting new rounds, in units
/// put into spanning trees (see `TreeWork::work`).
const SEED_WORK: u64 = 300_000_000;
/// The loosest tolerance a plan is built at before tightening.
const LOOSEST: f64 = 0.5;
/// `tighten`: rounds of evening out followed by sweeps, at most.
const TIGHTEN_ROUNDS: usize = 20;
/// Rounds in a row that may leave as many people out of range as before.
const TIGHTEN_FAILED: usize = 3;
/// `even_out`: spanning trees drawn for one pair.
const EVEN_TREES: usize = 30;
/// Passes over the pairs at most.
const EVEN_PASSES: usize = 300;
/// Passes in a row that may leave as many people out of range as before.
const EVEN_STALE: usize = 4;
/// Districts out of range that `tighten` will still try to mend one by one.
const SWEEP_MOST: usize = 12;
/// `sweep`: spanning trees drawn for one step.
const SWEEP_TREES: usize = 60;
/// Neighbours tried for one step.
const SWEEP_WAYS: usize = 4;
/// `shift`: borders out of the group tried.
const SHIFT_WAYS: usize = 6;
/// `nudge`: units in a piece handed across a border, at most.
const PIECE_UNITS: usize = 3;
/// Pieces listed for one side of a border, at most.
const PIECES_MOST: usize = 1500;
/// Exchanges that fit, listed for one pair at most.
const NUDGE_OPTIONS: usize = 20_000;
/// Of those, how many are checked for leaving both districts whole.
const NUDGE_TRIES: usize = 80;
/// A gap in a piece of fewer than `PIECE_UNITS` units.
const NO_UNIT: u32 = u32::MAX;
/// Spanning trees drawn for one cut.
const STURDY_TREES: usize = 400;
/// Times a region is cut again after one of its halves could not be finished.
const STURDY_RETRIES: usize = 8;
/// Cuts that may find no usable edge before the whole attempt is given up.
const STURDY_FAILURES: usize = 1000;

struct SturdyJob {
    ideal: f64,
    slack: Vec<f64>,
    /// The population range of one district.
    one: (u64, u64),
    county_bias: f64,
    assign: Vec<u16>,
    failures_left: usize,
}

impl SturdyJob {
    /// The population range of a region meant for `j` districts.
    fn window(&self, j: usize) -> (u64, u64) {
        if j == 1 {
            return self.one;
        }
        let centre = j as f64 * self.ideal;
        (
            (centre - self.slack[j]).ceil() as u64,
            (centre + self.slack[j]).floor() as u64,
        )
    }
}

/// People by which a population lies outside `range`.
fn outside(pop: u64, range: (u64, u64)) -> u64 {
    range.0.saturating_sub(pop) + pop.saturating_sub(range.1)
}

/// People out of range over the whole plan.
fn excess(plan: &Plan, range: (u64, u64)) -> u64 {
    plan.stats.iter().map(|s| outside(s.pop, range)).sum()
}

/// For each district, the districts it borders. A neighbour appears once
/// for every pair of units that touch across the border.
fn borders(g: &Graph, plan: &Plan) -> Vec<Vec<usize>> {
    let mut next_to = vec![Vec::new(); plan.k];
    for &(u, v) in &g.edges {
        let (a, b) = (
            plan.assign[u as usize] as usize,
            plan.assign[v as usize] as usize,
        );
        if a != b {
            next_to[a].push(b);
            next_to[b].push(a);
        }
    }
    next_to
}

/// The small pieces of district `from` that could be handed to `to`: every
/// connected set of up to `PIECE_UNITS` units with one touching `to`, and
/// the empty piece. Each comes with its population, smallest first.
fn pieces(g: &Graph, plan: &Plan, from: usize, to: usize) -> Vec<(u64, [u32; PIECE_UNITS])> {
    let inside = |u: u32| plan.assign[u as usize] as usize == from;
    let mut sets: Vec<[u32; PIECE_UNITS]> = vec![[NO_UNIT; PIECE_UNITS]];
    let mut edge: Vec<u32> = plan.members[from]
        .iter()
        .copied()
        .filter(|&u| {
            g.neighbors(u)
                .iter()
                .any(|&n| plan.assign[n as usize] as usize == to)
        })
        .collect();
    edge.sort_unstable();
    // Grow each set by one neighbouring unit at a time. Sets are kept sorted,
    // with the gaps last, so that the same set found twice is one entry.
    let mut grown: Vec<[u32; PIECE_UNITS]> = edge
        .iter()
        .map(|&u| {
            let mut set = [NO_UNIT; PIECE_UNITS];
            set[0] = u;
            set
        })
        .collect();
    for size in 1..=PIECE_UNITS {
        grown.sort_unstable();
        grown.dedup();
        sets.extend_from_slice(&grown);
        if size == PIECE_UNITS || sets.len() >= PIECES_MOST {
            break;
        }
        let mut next = Vec::new();
        for set in &grown {
            for &u in &set[..size] {
                for &n in g.neighbors(u) {
                    if inside(n) && !set.contains(&n) {
                        let mut bigger = *set;
                        bigger[size] = n;
                        bigger.sort_unstable();
                        next.push(bigger);
                    }
                }
            }
        }
        grown = next;
    }
    sets.truncate(PIECES_MOST);
    let mut out: Vec<(u64, [u32; PIECE_UNITS])> = sets
        .into_iter()
        .map(|set| {
            let pop = set
                .iter()
                .filter(|&&u| u != NO_UNIT)
                .map(|&u| g.pop[u as usize])
                .sum();
            (pop, set)
        })
        .collect();
    out.sort_unstable();
    out
}

/// `Mover::seed_hard` a round at a time, for a caller that reports progress
/// in between. Use one mover and one random stream from start to end.
pub struct HardSeed {
    k: usize,
    tol: f64,
    county_bias: f64,
    ideal: f64,
    /// The mover's work count when the job began.
    began: u64,
    round: usize,
    /// The loosest tolerance needed so far, doubling from `tol`.
    loose: f64,
    /// The plan that came nearest, with the tolerance it does meet.
    nearest: Option<(f64, Plan)>,
}

impl HardSeed {
    pub fn new(
        g: &Graph,
        k: usize,
        tol: f64,
        county_bias: f64,
        mover: &Mover,
    ) -> Result<Self, String> {
        check_count(g, k)?;
        Ok(HardSeed {
            k,
            tol,
            county_bias,
            ideal: g.total_pop as f64 / k as f64,
            began: mover.tree.work,
            round: 0,
            loose: tol * 2.0,
            nearest: None,
        })
    }

    /// The share of the work allowed that is spent. A plan can turn up at
    /// any point before it runs out.
    pub fn spent(&self, mover: &Mover) -> f64 {
        Self::share(mover.tree.work - self.began)
    }

    /// `spent`, for a job that has done this much work.
    pub fn share(work: u64) -> f64 {
        (work as f64 / SEED_WORK as f64).min(1.0)
    }

    fn widest(&self, plan: &Plan) -> f64 {
        plan.stats
            .iter()
            .map(|s| (s.pop as f64 - self.ideal).abs() / self.ideal)
            .fold(0.0, f64::max)
    }

    /// One more round. `None` while there is more to try.
    pub fn round(
        &mut self,
        mover: &mut Mover,
        g: &Graph,
        rng: &mut Rng,
    ) -> Option<Result<Plan, String>> {
        let (k, tol, county_bias) = (self.k, self.tol, self.county_bias);
        // Rounds are rationed by work done, not counted, so that a map
        // where each round is cheap gets many and a costly one few.
        if self.round >= SEED_ROUNDS
            || (self.round >= 2 && mover.tree.work - self.began > SEED_WORK)
        {
            return Some(Err(self.refusal(mover, g, rng)));
        }
        let round = self.round;
        self.round += 1;
        if let Some(plan) = mover.seed_sturdy(g, k, tol, county_bias, rng) {
            return Some(Ok(plan));
        }
        if round.is_multiple_of(2) {
            return None;
        }
        let plan = loop {
            if self.loose > LOOSEST {
                break None;
            }
            if let Some(plan) = mover.seed_sturdy(g, k, self.loose, county_bias, rng) {
                break Some(plan);
            }
            self.loose *= 2.0;
        };
        match plan.map(|p| mover.tighten(g, p, tol, county_bias, rng)) {
            Some(Ok(plan)) => return Some(Ok(plan)),
            Some(Err(near)) => {
                let meets = self.widest(&near);
                if self.nearest.as_ref().is_none_or(|(best, _)| meets < *best) {
                    self.nearest = Some((meets, near));
                }
            }
            None => {}
        }
        None
    }

    /// What to tell someone whose request found no plan.
    fn refusal(&mut self, mover: &mut Mover, g: &Graph, rng: &mut Rng) -> String {
        let (k, tol, county_bias) = (self.k, self.tol, self.county_bias);
        // Percentages without rounding noise: 0.0035 is "0.35". The closest
        // result is rounded up to two figures, which leaves a little room:
        // a plan that close was found once, not one that is easy to find.
        let percent = |x: f64, up: bool| {
            let mut x = x * 100.0;
            if up {
                let mut step = 0.001;
                while x / step >= 100.0 {
                    step *= 10.0;
                }
                x = (x / step).ceil() * step;
            }
            let text = format!("{x:.3}");
            text.trim_end_matches('0').trim_end_matches('.').to_string()
        };
        // Say what would work. The nearest plan was tightened towards a
        // limit it could not reach, which is not the way to get its widest
        // district as narrow as possible, so tighten it towards a few limits
        // in between and take the first that it does reach.
        let closest = self.nearest.take().map(|(mut meets, near)| {
            let mut aim = tol * NEAR_STEP;
            while aim < meets {
                if let Ok(plan) = mover.tighten(g, near.clone(), aim, county_bias, rng) {
                    meets = self.widest(&plan);
                    break;
                }
                aim *= NEAR_STEP;
            }
            meets
        });
        let advice = if let Some(closest) = closest {
            format!(
                "The closest plan found was within about ±{}%: allow that much, or ask for fewer districts",
                percent(closest, true)
            )
        } else {
            "The units are too large to balance anywhere near that finely: allow a much wider population range, or ask for fewer districts".to_string()
        };
        format!(
            "could not build a starting plan with {k} districts within ±{}% of equal population. {advice}",
            percent(tol, false)
        )
    }
}

/// Can `k` districts be drawn from this graph at all?
fn check_count(g: &Graph, k: usize) -> Result<(), String> {
    if k == 0 || k > u16::MAX as usize || k > g.n() {
        return Err(format!("cannot draw {k} districts from {} units", g.n()));
    }
    Ok(())
}
