//! The search: a neutral baseline run, then independent optimizing chains.

use crate::archive::Archive;
use crate::graph::Graph;
use crate::moves::{HardSeed, MoveParams, Mover};
use crate::plan::{Plan, Proposal};
use crate::rng::{Rng, stream};
use crate::score::{Baseline, Fitness, MetricVec, NM, Objective, Scorer};
#[cfg(feature = "native")]
use rayon::prelude::*;
use std::sync::OnceLock;

#[derive(Clone, Copy, Debug)]
pub enum Strategy {
    /// Walk `len` unscored steps, restart from the best plan seen.
    Bursts { len: usize },
    /// Always take improvements; take a loss of size d with probability
    /// exp(-beta * d), with beta rising linearly from `beta0` to `beta1`.
    /// The loss is in limit violation while a plan breaks the limits, and
    /// in reward once it meets them.
    Anneal { beta0: f64, beta1: f64 },
}

#[derive(Clone, Debug)]
pub struct SearchConfig {
    pub k: usize,
    /// Allowed population deviation per district, as a fraction of the ideal.
    pub tol: f64,
    pub county_bias: f64,
    pub swing: f64,
    /// Number of districts party A should carry in every election, if set.
    pub seat_target: Option<usize>,
    /// Winner-minus-loser gap below which a seat counts as unsafe (0.10 = 55% to 45%).
    pub seat_margin: f64,
    /// How the unsafe-seat penalty grows with a seat's shortfall.
    pub unsafe_shape: crate::score::Shape,
    /// Number of districts that should be competitive, if set.
    pub competitive_target: Option<usize>,
    /// Winner-minus-loser gap below which a seat counts as competitive.
    pub competitive_range: (f64, f64),
    /// Recombination steps per chain.
    pub steps: u64,
    pub chains: usize,
    pub seed: u64,
    pub strategy: Strategy,
    /// Single-unit flip attempts per chain after the main search.
    pub polish: u64,
    pub tracked: [bool; NM],
    pub archive_eps: f64,
    pub archive_cap: usize,
}

#[derive(Clone, Copy, Debug, Default)]
pub struct Counts {
    pub proposed: u64,
    /// No legal move was found (no balanced tree edge, or an illegal flip).
    pub no_move: u64,
    /// The move would have taken a plan that met the limits outside them.
    pub over_limit: u64,
    pub applied: u64,
}

pub struct ChainResult {
    pub chain: usize,
    pub best: Plan,
    pub metrics: MetricVec,
    pub fitness: Fitness,
    pub archive: Archive,
    /// (step, violation, reward) of the best plan so far, sampled through the run.
    pub trace: Vec<(u64, f64, f64)>,
    pub counts: Counts,
}

/// The baseline always uses this many chains, so the scale it sets does not
/// depend on the machine.
pub const BASELINE_CHAINS: u64 = 8;

/// The scorer a search with these settings uses.
pub fn scorer(g: &Graph, cfg: &SearchConfig) -> Scorer {
    Scorer::new(g, cfg.k, cfg.swing)
        .with_seat_target(cfg.seat_target)
        .with_seat_margin(cfg.seat_margin)
        .with_unsafe_shape(cfg.unsafe_shape)
        .with_competitive(cfg.competitive_target, cfg.competitive_range)
}

/// A starting plan that is hard to build, kept so that the baseline walks
/// and the chains of one run build it once between them. It depends only on
/// the graph, the district count, the tolerance and the seed.
pub type SharedStart = OnceLock<Result<Plan, String>>;

/// Steps a chain walks away from a shared starting plan before it begins.
const START_WALK: usize = 200;

/// The plan a chain starts from.
///
/// Each chain first tries a quick plan of its own. Where the map makes that
/// fail, the sturdier builder takes over, and it does not always succeed
/// either. A run needs a plan for every chain and for every baseline walk,
/// so the chance that all succeed separately falls fast. Instead they all
/// build the same plan, from the run's seed alone and with no county bias,
/// and succeed or fail together. Each chain then walks away from it on its
/// own random numbers and with its own bias.
fn start_plan(
    g: &Graph,
    cfg: &SearchConfig,
    county_bias: f64,
    mover: &mut Mover,
    rng: &mut Rng,
    shared: &SharedStart,
) -> Result<Plan, String> {
    if let Some(plan) = quick_start(g, cfg, county_bias, mover, rng)? {
        return Ok(plan);
    }
    let plan = shared
        .get_or_init(|| {
            let (mut mover, mut common) = hard_start_tools(g, cfg);
            mover.seed_hard(g, cfg.k, cfg.tol, 0.0, &mut common)
        })
        .clone()?;
    Ok(leave(g, cfg, county_bias, mover, rng, plan))
}

/// A chain's own quick starting plan. `None` where the map makes it fail
/// and the shared plan is needed.
fn quick_start(
    g: &Graph,
    cfg: &SearchConfig,
    county_bias: f64,
    mover: &mut Mover,
    rng: &mut Rng,
) -> Result<Option<Plan>, String> {
    if cfg.k == 0 || cfg.k > g.n() {
        return mover.seed(g, cfg.k, cfg.tol, county_bias, rng).map(Some);
    }
    Ok(mover.seed_plain(g, cfg.k, cfg.tol, county_bias, rng))
}

/// What the shared plan is built with, so that it comes out the same
/// whoever builds it.
fn hard_start_tools(g: &Graph, cfg: &SearchConfig) -> (Mover, Rng) {
    (Mover::new(g), Rng::new(cfg.seed, stream::START))
}

/// Walk a chain away from the shared plan.
fn leave(
    g: &Graph,
    cfg: &SearchConfig,
    county_bias: f64,
    mover: &mut Mover,
    rng: &mut Rng,
    mut plan: Plan,
) -> Plan {
    let params = MoveParams::new(g, cfg.k, cfg.tol, county_bias);
    for _ in 0..START_WALK {
        if let Some(p) = mover.recom(g, &plan, &params, rng) {
            plan.apply(p);
        }
    }
    plan
}

/// One chain of the unscored walk: the metrics of each plan it visits.
/// Uses no county bias, so the scale does not depend on the search settings.
pub fn baseline_chain(
    g: &Graph,
    cfg: &SearchConfig,
    steps: u64,
    c: u64,
    shared: &SharedStart,
) -> Result<Vec<MetricVec>, String> {
    let per = (steps / BASELINE_CHAINS).max(1);
    let burn = per / 10;
    let mut rng = Rng::new(cfg.seed, stream::BASELINE + c);
    let mut mover = Mover::new(g);
    let params = MoveParams::new(g, cfg.k, cfg.tol, 0.0);
    let scorer = scorer(g, cfg);
    let mut plan = start_plan(g, cfg, 0.0, &mut mover, &mut rng, shared)?;
    let mut out = Vec::with_capacity(per as usize);
    for i in 0..burn + per {
        if let Some(p) = mover.recom(g, &plan, &params, &mut rng) {
            plan.apply(p);
        }
        if i >= burn {
            out.push(scorer.of_plan(g, &plan));
        }
    }
    Ok(out)
}

/// Run the unscored walk and measure how each metric is distributed.
/// Hand the same `shared` to the chains that follow.
pub fn baseline(
    g: &Graph,
    cfg: &SearchConfig,
    steps: u64,
    shared: &SharedStart,
) -> Result<Baseline, String> {
    #[cfg(feature = "native")]
    let runs: Result<Vec<_>, String> = (0..BASELINE_CHAINS)
        .into_par_iter()
        .map(|c| baseline_chain(g, cfg, steps, c, shared))
        .collect();
    #[cfg(not(feature = "native"))]
    let runs: Result<Vec<_>, String> = (0..BASELINE_CHAINS)
        .map(|c| baseline_chain(g, cfg, steps, c, shared))
        .collect();
    Ok(Baseline::from_samples(&runs?.concat()))
}

/// How far a `BaselineRun` has got.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum BaselineStage {
    /// Building a starting plan. Nothing at first, while the quick builder
    /// has its try; then, for the hard builder, the share of the work
    /// allowed that is spent. A plan can turn up at any point before it
    /// runs out, and the last attempt goes on a while after it has.
    Building(f64),
    /// Walking: the share of the steps taken.
    Measuring(f64),
}

/// One unscored walk in progress.
struct Walk {
    rng: Rng,
    mover: Mover,
    plan: Plan,
    step: u64,
}

/// The shared starting plan in the making.
struct Building {
    job: HardSeed,
    mover: Mover,
    rng: Rng,
}

/// `baseline` a little at a time, for a caller that shows progress: the
/// walks run one after another, and so does each round of a hard starting
/// plan. Gives exactly what `baseline` gives.
pub struct BaselineRun<'a> {
    g: &'a Graph,
    cfg: SearchConfig,
    per: u64,
    burn: u64,
    params: MoveParams,
    scorer: Scorer,
    shared: SharedStart,
    /// Walks finished.
    walks: u64,
    walk: Option<Walk>,
    building: Option<Building>,
    /// The walk waiting on the shared plan: its tools, after its own try.
    waiting: Option<(Rng, Mover)>,
    samples: Vec<MetricVec>,
    /// Whom to tell from inside the hard builder, and how often, in tree work.
    tell: Option<(u64, fn(BaselineStage))>,
}

impl<'a> BaselineRun<'a> {
    pub fn new(g: &'a Graph, cfg: &SearchConfig, steps: u64) -> Self {
        let per = (steps / BASELINE_CHAINS).max(1);
        BaselineRun {
            g,
            cfg: cfg.clone(),
            per,
            burn: per / 10,
            params: MoveParams::new(g, cfg.k, cfg.tol, 0.0),
            scorer: scorer(g, cfg),
            shared: SharedStart::new(),
            walks: 0,
            walk: None,
            building: None,
            waiting: None,
            samples: Vec::new(),
            tell: None,
        }
    }

    /// Report the stage from inside `advance` too, where one call is slow:
    /// a round of the hard builder takes seconds. `every` is how much tree
    /// work goes by between reports; a few million units is a fraction of
    /// a second.
    pub fn watch(&mut self, every: u64, tell: fn(BaselineStage)) {
        self.tell = Some((every, tell));
    }

    pub fn stage(&self) -> BaselineStage {
        if let Some(b) = &self.building {
            return BaselineStage::Building(b.job.spent(&b.mover));
        }
        if self.walks == 0 && self.walk.is_none() {
            return BaselineStage::Building(0.0);
        }
        let each = self.burn + self.per;
        let done = self.walks * each + self.walk.as_ref().map_or(0, |w| w.step);
        BaselineStage::Measuring(done as f64 / (BASELINE_CHAINS * each) as f64)
    }

    pub fn is_done(&self) -> bool {
        self.walks == BASELINE_CHAINS
    }

    /// Take up to `steps` more steps, or build some more of a hard starting
    /// plan. True once the baseline is measured.
    pub fn advance(&mut self, steps: u64) -> Result<bool, String> {
        let (g, each) = (self.g, self.burn + self.per);
        let mut left = steps.max(1);
        while left > 0 && !self.is_done() {
            if let Some(b) = &mut self.building {
                // One round is the least that can be done, and it is slow.
                let Some(end) = b.job.round(&mut b.mover, g, &mut b.rng) else {
                    return Ok(false);
                };
                self.building = None;
                let _ = self.shared.set(end);
            }
            if self.walk.is_none() {
                // A walk that waited for the shared plan has had its own try.
                let (mut rng, mut mover, own) = match self.waiting.take() {
                    Some((rng, mover)) => (rng, mover, None),
                    None => {
                        let mut rng = Rng::new(self.cfg.seed, stream::BASELINE + self.walks);
                        let mut mover = Mover::new(g);
                        let own = quick_start(g, &self.cfg, 0.0, &mut mover, &mut rng)?;
                        (rng, mover, own)
                    }
                };
                let plan = match (own, self.shared.get()) {
                    (Some(plan), _) => plan,
                    (None, Some(plan)) => {
                        leave(g, &self.cfg, 0.0, &mut mover, &mut rng, plan.clone()?)
                    }
                    (None, None) => {
                        let (mut hard_mover, hard_rng) = hard_start_tools(g, &self.cfg);
                        let job = HardSeed::new(g, self.cfg.k, self.cfg.tol, 0.0, &hard_mover)?;
                        if let Some((every, tell)) = self.tell {
                            let began = hard_mover.work();
                            hard_mover.watch(every, move |work| {
                                tell(BaselineStage::Building(HardSeed::share(work - began)))
                            });
                        }
                        self.building = Some(Building {
                            job,
                            mover: hard_mover,
                            rng: hard_rng,
                        });
                        self.waiting = Some((rng, mover));
                        continue;
                    }
                };
                self.walk = Some(Walk {
                    rng,
                    mover,
                    plan,
                    step: 0,
                });
            }
            let walk = self.walk.as_mut().unwrap();
            while left > 0 && walk.step < each {
                if let Some(p) = walk.mover.recom(g, &walk.plan, &self.params, &mut walk.rng) {
                    walk.plan.apply(p);
                }
                if walk.step >= self.burn {
                    self.samples.push(self.scorer.of_plan(g, &walk.plan));
                }
                walk.step += 1;
                left -= 1;
            }
            if walk.step == each {
                self.walk = None;
                self.walks += 1;
            }
        }
        Ok(self.is_done())
    }

    /// The baseline, and the starting plan to hand to the chains.
    pub fn finish(self) -> (Baseline, SharedStart) {
        assert!(self.is_done(), "the baseline is not measured yet");
        (Baseline::from_samples(&self.samples), self.shared)
    }
}

struct Chain<'a> {
    g: &'a Graph,
    obj: &'a Objective,
    scorer: Scorer,
    params: MoveParams,
    mover: Mover,
    rng: Rng,
    archive: Archive,
    counts: Counts,
}

/// A plan together with its score.
#[derive(Clone)]
struct Scored {
    plan: Plan,
    metrics: MetricVec,
    fit: Fitness,
}

impl Chain<'_> {
    /// Generate and score one move from `at`. `None` if there was no legal
    /// move, or if `at` meets the limits and the move would not.
    fn propose(&mut self, at: &Scored, flip: bool) -> Option<(Proposal, MetricVec, Fitness)> {
        self.counts.proposed += 1;
        let p = if flip {
            self.mover
                .flip(self.g, &at.plan, &self.params, &mut self.rng)
        } else {
            self.mover
                .recom(self.g, &at.plan, &self.params, &mut self.rng)
        };
        let Some(p) = p else {
            self.counts.no_move += 1;
            return None;
        };
        let metrics = self.scorer.of_proposal(self.g, &at.plan, &p);
        let fit = self.obj.fitness(&metrics);
        if at.fit.feasible() && !fit.feasible() {
            self.counts.over_limit += 1;
            return None;
        }
        Some((p, metrics, fit))
    }

    fn apply(&mut self, at: &mut Scored, (p, metrics, fit): (Proposal, MetricVec, Fitness)) {
        at.plan.apply(p);
        at.metrics = metrics;
        at.fit = fit;
        self.counts.applied += 1;
        if fit.feasible() {
            self.archive
                .offer(&self.obj.baseline, &metrics, || at.plan.assign.clone());
        }
    }
}

/// One search chain that can be advanced a few steps at a time, so a caller
/// can show progress or stop early. Advancing in any chunk sizes gives the
/// same result as running straight through.
pub struct ChainRun<'a> {
    cfg: SearchConfig,
    chain: usize,
    c: Chain<'a>,
    /// Where the search currently stands.
    cur: Scored,
    best: Scored,
    /// Short bursts only: the plan being walked, the best seen in this burst,
    /// and how far into the burst we are.
    walk: Option<Scored>,
    burst_best: Option<Scored>,
    burst_fit: Fitness,
    burst_pos: usize,
    step: u64,
    polished: u64,
    every: u64,
    trace: Vec<(u64, f64, f64)>,
}

impl<'a> ChainRun<'a> {
    /// `shared` lets the chains of a run, and the baseline before them,
    /// build a hard starting plan once between them.
    pub fn new(
        g: &'a Graph,
        cfg: &SearchConfig,
        obj: &'a Objective,
        chain: usize,
        shared: &SharedStart,
    ) -> Result<Self, String> {
        let mut c = Chain {
            g,
            obj,
            scorer: scorer(g, cfg),
            params: MoveParams::new(g, cfg.k, cfg.tol, cfg.county_bias),
            mover: Mover::new(g),
            rng: Rng::new(cfg.seed, stream::SEARCH + chain as u64),
            archive: Archive::new(cfg.tracked, cfg.archive_eps, cfg.archive_cap),
            counts: Counts::default(),
        };
        let plan = start_plan(g, cfg, cfg.county_bias, &mut c.mover, &mut c.rng, shared)?;
        let metrics = c.scorer.of_plan(g, &plan);
        let cur = Scored {
            fit: obj.fitness(&metrics),
            metrics,
            plan,
        };
        Ok(ChainRun {
            cfg: cfg.clone(),
            chain,
            c,
            best: cur.clone(),
            burst_fit: cur.fit,
            trace: vec![(0, cur.fit.violation, cur.fit.reward)],
            cur,
            walk: None,
            burst_best: None,
            burst_pos: 0,
            step: 0,
            polished: 0,
            every: (cfg.steps / 200).max(1),
        })
    }

    /// Steps taken so far and in total, counting polish attempts.
    pub fn progress(&self) -> (u64, u64) {
        (self.step + self.polished, self.cfg.steps + self.cfg.polish)
    }

    pub fn is_done(&self) -> bool {
        self.step >= self.cfg.steps && self.polished >= self.cfg.polish
    }

    /// Take up to `n` more steps. Returns true once the chain has finished.
    pub fn advance(&mut self, n: u64) -> bool {
        for _ in 0..n {
            if self.is_done() {
                break;
            }
            if self.step < self.cfg.steps {
                match self.cfg.strategy {
                    Strategy::Bursts { len } => self.burst_step(len.max(1)),
                    Strategy::Anneal { beta0, beta1 } => self.anneal_step(beta0, beta1),
                }
            } else {
                self.polish_step();
            }
        }
        self.is_done()
    }

    fn burst_step(&mut self, len: usize) {
        if self.burst_pos == 0 {
            self.walk = Some(self.cur.clone());
            self.burst_best = None;
            self.burst_fit = self.cur.fit;
        }
        self.step += 1;
        self.burst_pos += 1;
        let walk = self.walk.as_mut().expect("a burst is in progress");
        if let Some(mv) = self.c.propose(walk, false) {
            self.c.apply(walk, mv);
            // `at_least` sends ties to the newest plan, so the search can
            // drift across plateaus.
            if walk.fit.at_least(&self.burst_fit) {
                self.burst_fit = walk.fit;
                self.burst_best = Some(walk.clone());
            }
        }
        if self.step.is_multiple_of(self.every) {
            let f = if self.burst_fit.better_than(&self.best.fit) {
                self.burst_fit
            } else {
                self.best.fit
            };
            self.trace.push((self.step, f.violation, f.reward));
        }
        if self.burst_pos >= len || self.step >= self.cfg.steps {
            if let Some(b) = self.burst_best.take() {
                self.cur = b;
            }
            if self.cur.fit.better_than(&self.best.fit) {
                self.best = self.cur.clone();
            }
            self.burst_pos = 0;
        }
    }

    fn anneal_step(&mut self, beta0: f64, beta1: f64) {
        self.step += 1;
        let t = self.step as f64 / self.cfg.steps as f64;
        let beta = beta0 + (beta1 - beta0) * t;
        if let Some(mv) = self.c.propose(&self.cur, false) {
            let fit = mv.2;
            // While outside the limits, anneal on the violation alone;
            // once inside, anneal on the reward.
            let loss = if fit.violation != self.cur.fit.violation {
                fit.violation - self.cur.fit.violation
            } else {
                self.cur.fit.reward - fit.reward
            };
            let take = loss <= 0.0 || self.c.rng.f64() < libm::exp(-beta * loss);
            if take {
                self.c.apply(&mut self.cur, mv);
                if self.cur.fit.better_than(&self.best.fit) {
                    self.best = self.cur.clone();
                }
            }
        }
        if self.step.is_multiple_of(self.every) {
            self.trace
                .push((self.step, self.best.fit.violation, self.best.fit.reward));
        }
    }

    fn polish_step(&mut self) {
        self.polished += 1;
        if let Some(mv) = self.c.propose(&self.best, true)
            && mv.2.better_than(&self.best.fit)
        {
            self.c.apply(&mut self.best, mv);
        }
        if self.polished == self.cfg.polish {
            self.trace.push((
                self.cfg.steps + self.cfg.polish,
                self.best.fit.violation,
                self.best.fit.reward,
            ));
        }
    }

    /// The best plan found so far, with its metrics and fitness.
    pub fn best(&self) -> (&Plan, &MetricVec, &Fitness) {
        (&self.best.plan, &self.best.metrics, &self.best.fit)
    }

    pub fn counts(&self) -> Counts {
        self.c.counts
    }

    pub fn scorer(&self) -> &Scorer {
        &self.c.scorer
    }

    pub fn objective(&self) -> &Objective {
        self.c.obj
    }

    pub fn finish(self) -> ChainResult {
        ChainResult {
            chain: self.chain,
            best: self.best.plan,
            metrics: self.best.metrics,
            fitness: self.best.fit,
            archive: self.c.archive,
            trace: self.trace,
            counts: self.c.counts,
        }
    }
}

/// Run every chain in parallel. Results depend only on the configuration and
/// seed, not on how many threads ran them. `on_done` is called as each chain
/// finishes.
#[cfg(feature = "native")]
pub fn run(
    g: &Graph,
    cfg: &SearchConfig,
    obj: &Objective,
    shared: &SharedStart,
    on_done: impl Fn(&ChainResult) + Sync,
) -> Result<Vec<ChainResult>, String> {
    (0..cfg.chains)
        .into_par_iter()
        .map(|chain| {
            let mut run = ChainRun::new(g, cfg, obj, chain, shared)?;
            run.advance(u64::MAX);
            let r = run.finish();
            on_done(&r);
            Ok(r)
        })
        .collect()
}

/// How differently two plans draw their lines: of the edges cut by either
/// plan, the fraction cut by only one. 0 is the same map, 1 shares no boundary.
pub fn boundary_disagreement(g: &Graph, a: &[u16], b: &[u16]) -> f64 {
    let (mut either, mut one) = (0u64, 0u64);
    for &(u, v) in &g.edges {
        let ca = a[u as usize] != a[v as usize];
        let cb = b[u as usize] != b[v as usize];
        either += (ca || cb) as u64;
        one += (ca != cb) as u64;
    }
    if either == 0 {
        0.0
    } else {
        one as f64 / either as f64
    }
}
