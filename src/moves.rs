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
            queue: Vec::new(),
        }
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
        if !self.connected_without(g, plan, u, a) {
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

    /// Would district `d` stay connected if node `u` left it? Searches outward
    /// from one of `u`'s neighbors in `d` and stops as soon as the rest are found.
    fn connected_without(&mut self, g: &Graph, plan: &Plan, u: u32, d: usize) -> bool {
        let in_d = |n: u32| plan.assign[n as usize] as usize == d;
        let mut targets = g.neighbors(u).iter().filter(|&&n| in_d(n)).count();
        if targets <= 1 {
            return targets == 1;
        }
        if self.visit_cur == u32::MAX {
            self.visit.fill(0);
            self.visit_cur = 0;
        }
        self.visit_cur += 1;
        let cur = self.visit_cur;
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

    /// A random legal plan by recursive bisection: split the state into
    /// regions sized for ⌊k/2⌋ and ⌈k/2⌉ districts, then recurse.
    pub fn seed(
        &mut self,
        g: &Graph,
        k: usize,
        tol: f64,
        county_bias: f64,
        rng: &mut Rng,
    ) -> Result<Plan, String> {
        if k == 0 || k > u16::MAX as usize || k > g.n() {
            return Err(format!("cannot draw {k} districts from {} units", g.n()));
        }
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
            return Ok(Plan::from_assignment(g, k, assign, &mut self.stat));
        }
        // That method leaves a cut little room when the one above it landed
        // near the edge of its range. Two sturdier ones share the work,
        // because each succeeds where the other cannot: careful halving
        // when districts hold few units, and a looser plan tightened
        // afterwards when the map has necks that halving cannot cut at the
        // right place. Halving is much the quicker, so it goes every round
        // and tightening every other.
        let mut loose = tol * 2.0;
        for round in 0..SEED_ROUNDS {
            if let Some(plan) = self.seed_sturdy(g, k, tol, county_bias, rng) {
                return Ok(plan);
            }
            if round % 2 == 0 {
                continue;
            }
            // The loosest tolerance needed so far, doubling from `tol`.
            let plan = loop {
                if loose > LOOSEST {
                    break None;
                }
                if let Some(plan) = self.seed_sturdy(g, k, loose, county_bias, rng) {
                    break Some(plan);
                }
                loose *= 2.0;
            };
            if let Some(plan) = plan.and_then(|p| self.tighten(g, p, tol, county_bias, rng)) {
                return Ok(plan);
            }
        }
        // The limit as a percentage without rounding noise: 0.0035 is "0.35".
        let percent = format!("{:.3}", tol * 100.0);
        let percent = percent.trim_end_matches('0').trim_end_matches('.');
        Err(format!(
            "could not build a starting plan with {k} districts within ±{percent}% of equal population. The units may be too large to balance that finely: allow a wider population range, or ask for fewer districts"
        ))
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

    /// Bring every district of `plan` within `tol` of equal population, or
    /// `None` if that stops helping. Two tools take turns:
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
    ) -> Option<Plan> {
        let range = pop_bounds(g, plan.k, tol);
        let mut failed = 0;
        for _ in 0..TIGHTEN_ROUNDS {
            self.even_out(g, &mut plan, range, county_bias, rng);
            let before = excess(&plan, range);
            if before == 0 {
                return Some(plan);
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
                return None;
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
                return Some(plan);
            }
            failed = if after < before { 0 } else { failed + 1 };
            if failed == TIGHTEN_FAILED {
                return None;
            }
        }
        None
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
            if left < least {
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
                let both = plan.stats[a].pop + plan.stats[b].pop;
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
    /// allows. A tree moves whole blocks of units; when none fits, moving
    /// or swapping single units across the border is finer. False, with the
    /// plan untouched, if neither works.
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
        let Some((x, y)) = cut.or_else(|| self.nudge(g, plan, a, b, window_a, window_b)) else {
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

    /// New members for districts `a` and `b` after moving one unit across
    /// their border, or swapping one unit each way, so that each population
    /// falls in its window and both districts stay connected. Of the changes
    /// that fit, the one leaving the two closest in population is tried
    /// first. `None` if none of the first `NUDGE_TRIES` keeps them connected.
    fn nudge(
        &mut self,
        g: &Graph,
        plan: &mut Plan,
        a: usize,
        b: usize,
        window_a: (u64, u64),
        window_b: (u64, u64),
    ) -> Option<(Vec<u32>, Vec<u32>)> {
        let (pa, pb) = (plan.stats[a].pop, plan.stats[b].pop);
        let border = |from: usize, to: usize| -> Vec<u32> {
            let mut units: Vec<u32> = plan.members[from]
                .iter()
                .copied()
                .filter(|&u| {
                    g.neighbors(u)
                        .iter()
                        .any(|&n| plan.assign[n as usize] as usize == to)
                })
                .collect();
            units.sort_unstable();
            units
        };
        let (from_a, from_b) = (border(a, b), border(b, a));
        // (gap afterwards, unit leaving a, unit leaving b); NONE for no unit.
        const NONE: u32 = u32::MAX;
        let mut options: Vec<(u64, u32, u32)> = Vec::new();
        let weigh = |u: u32| if u == NONE { 0 } else { g.pop[u as usize] };
        for &u in from_a.iter().chain([NONE].iter()) {
            for &v in from_b.iter().chain([NONE].iter()) {
                let (out, back) = (weigh(u), weigh(v));
                if (u == NONE && v == NONE) || out == back || pa + back < out || pb + out < back {
                    continue;
                }
                let (na, nb) = (pa + back - out, pb + out - back);
                let fits = |w: (u64, u64), x: u64| w.0 <= x && x <= w.1;
                if fits(window_a, na) && fits(window_b, nb) {
                    options.push((na.abs_diff(nb), u, v));
                }
            }
        }
        options.sort_unstable();
        for &(_, u, v) in options.iter().take(NUDGE_TRIES) {
            let moved = |keep: &[u32], gone: u32, come: u32| -> Vec<u32> {
                let mut m: Vec<u32> = keep.iter().copied().filter(|&x| x != gone).collect();
                if come != NONE {
                    m.push(come);
                }
                m
            };
            let (x, y) = (moved(&plan.members[a], u, v), moved(&plan.members[b], v, u));
            if x.is_empty() || y.is_empty() {
                continue;
            }
            // Try it on the plan itself, and put it back if a district breaks.
            if u != NONE {
                plan.assign[u as usize] = b as u16;
            }
            if v != NONE {
                plan.assign[v as usize] = a as u16;
            }
            let whole = self.connected(g, plan, &x, a) && self.connected(g, plan, &y, b);
            if u != NONE {
                plan.assign[u as usize] = a as u16;
            }
            if v != NONE {
                plan.assign[v as usize] = b as u16;
            }
            if whole {
                return Some((x, y));
            }
        }
        None
    }

    /// Are `nodes`, all assigned to district `d`, in one connected piece?
    fn connected(&mut self, g: &Graph, plan: &Plan, nodes: &[u32], d: usize) -> bool {
        if self.visit_cur == u32::MAX {
            self.visit.fill(0);
            self.visit_cur = 0;
        }
        self.visit_cur += 1;
        let cur = self.visit_cur;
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
/// Times `seed` tries careful halving, with loosen-and-tighten every other time.
const SEED_ROUNDS: usize = 10;
/// The loosest tolerance a plan is built at before tightening.
const LOOSEST: f64 = 0.5;
/// `tighten`: rounds of evening out followed by sweeps, at most.
const TIGHTEN_ROUNDS: usize = 20;
/// Rounds in a row that may leave as many people out of range as before.
const TIGHTEN_FAILED: usize = 3;
/// `even_out`: spanning trees drawn for one pair.
const EVEN_TREES: usize = 30;
/// Passes over the pairs at most.
const EVEN_PASSES: usize = 2000;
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
/// Single-unit changes checked for one pair, closest to equal first.
const NUDGE_TRIES: usize = 60;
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
