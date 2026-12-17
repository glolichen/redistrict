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
        // near the edge of its range, so try again more carefully.
        for _ in 0..STURDY_ATTEMPTS {
            if let Some(plan) = self.seed_sturdy(g, k, tol, county_bias, rng) {
                return Ok(plan);
            }
        }
        // Last resort: a plan at a looser tolerance, doubling until one can
        // be built, then tightened pair by pair.
        let mut loose = tol * 2.0;
        'attempt: for _ in 0..LOOSE_ATTEMPTS {
            let plan = loop {
                if loose > LOOSEST {
                    break 'attempt;
                }
                if let Some(plan) = self.seed_sturdy(g, k, loose, county_bias, rng) {
                    break plan;
                }
                loose *= 2.0;
            };
            if let Some(plan) = self.tighten(g, plan, tol, county_bias, rng) {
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

    /// Bring every district of `plan` within `tol` of equal population by
    /// redrawing neighbouring pairs, or `None` if that stops helping.
    ///
    /// Each pass takes the neighbouring pairs, most unequal first, and cuts
    /// each merged pair again as evenly as a tree allows. A cut is kept only
    /// if it leaves the two closer in population than they were, so an
    /// excess spreads from district to district towards those with room for
    /// it, and districts already in range make room by evening out among
    /// themselves. A pair that can both be in range must end in range.
    ///
    /// Every kept cut lowers the sum of squared errors, so the plan cannot
    /// go round in circles. The work stops when a run of passes has not
    /// reduced the population still out of range.
    pub fn tighten(
        &mut self,
        g: &Graph,
        mut plan: Plan,
        tol: f64,
        county_bias: f64,
        rng: &mut Rng,
    ) -> Option<Plan> {
        let k = plan.k;
        let (lo, hi) = pop_bounds(g, k, tol);
        // People a district is outside the range by.
        let excess = |pop: u64| lo.saturating_sub(pop) + pop.saturating_sub(hi);
        let mut pairs: Vec<(u64, u16, u16)> = Vec::new();
        let mut touched = vec![false; k];
        let (mut least, mut stale) = (u64::MAX, 0);
        for _ in 0..TIGHTEN_PASSES {
            let left: u64 = plan.stats.iter().map(|s| excess(s.pop)).sum();
            if left == 0 {
                return Some(plan);
            }
            if left < least {
                (least, stale) = (left, 0);
            } else {
                stale += 1;
                if stale == TIGHTEN_STALE {
                    return None;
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
                self.region.clear();
                self.region.extend_from_slice(&plan.members[a]);
                self.region.extend_from_slice(&plan.members[b]);
                // More trees the longer nothing has helped.
                let trees = TIGHTEN_TREES << stale.min(2);
                let cut = self.tree.split(
                    g,
                    &self.region,
                    window,
                    window,
                    county_bias,
                    trees,
                    Some(both / 2),
                    rng,
                );
                let Some((x, y)) = cut else { continue };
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
                touched[a] = true;
                touched[b] = true;
            }
        }
        None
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
/// Times `seed` starts the careful method over before giving up.
const STURDY_ATTEMPTS: usize = 1;
/// Times `seed` builds a looser plan and tightens it before giving up.
const LOOSE_ATTEMPTS: usize = 4;
/// The loosest tolerance a plan is built at before tightening.
const LOOSEST: f64 = 0.5;
/// `tighten`: spanning trees drawn for one pair.
const TIGHTEN_TREES: usize = 30;
/// Passes over the pairs at most.
const TIGHTEN_PASSES: usize = 2000;
/// Passes in a row that may leave as many people out of range as before.
const TIGHTEN_STALE: usize = 5;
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
