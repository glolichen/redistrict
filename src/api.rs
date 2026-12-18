//! One description of a search's settings, shared by the command line and
//! the browser, plus the JSON views the browser reads.

use crate::graph::Graph;
use crate::plan::{Plan, StatScratch, pop_bounds};
use crate::score::{
    Baseline, COMPETITIVE_MISS, CUT_EDGES, Limit, METRICS, MetricVec, NM, Objective, POLSBY_POPPER,
    SEAT_MISS, Shape, metric_index,
};
use crate::search::{
    self, BaselineRun, BaselineStage, ChainRun, SearchConfig, SharedStart, Strategy,
};
use serde::{Deserialize, Serialize};
use serde_json::json;
use std::collections::BTreeMap;

/// Everything that determines a search besides the graph. Field names are
/// the JSON keys the browser sends; anything left out takes the default.
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Settings {
    pub districts: usize,
    /// Allowed population deviation per district, as a fraction.
    pub tol: f64,
    pub county_bias: f64,
    pub swing: f64,
    /// Districts party A must carry in every election; the districts left
    /// over, after any competitive ones, are the other party's to carry.
    /// With competitive_seats as well, a party's district only counts if it
    /// is carried from outside the competitive range.
    pub target_seats: Option<usize>,
    /// Safe-seat threshold in percentage points (10 means 55% to 45%).
    pub seat_margin: f64,
    /// How the unsafe-seat penalty grows with a seat's shortfall: linear,
    /// linear_quadratic, quadratic or exponential.
    pub unsafe_shape: String,
    /// Districts that must be competitive: exactly this many inside the
    /// competitive range and every other outside it. With target_seats as
    /// well, these are counted apart from both parties' seats.
    pub competitive_seats: Option<usize>,
    /// Lead, in percentage points, below which a seat is competitive.
    pub competitive_margin: f64,
    /// Instead of competitive_margin: the two margins, in percentage points,
    /// between which a seat is competitive. Below zero is a lead for the
    /// first party (Democrats in the packaged data), above zero a lead for
    /// the second: [-3, 7] is anything from D+3 to R+7.
    pub competitive_range: Option<[f64; 2]>,
    /// Metric name to weight. Empty means compactness alone.
    pub weights: BTreeMap<String, f64>,
    /// Hard limits, such as "county_splits<=20".
    pub limits: Vec<String>,
    /// Extra metrics to keep trade-offs for.
    pub track: Vec<String>,
    /// "bursts" or "anneal".
    pub strategy: String,
    pub burst: usize,
    pub beta: [f64; 2],
    pub steps: u64,
    pub chains: usize,
    pub seed: u64,
    pub polish: u64,
    pub baseline_steps: u64,
    pub archive_eps: f64,
    pub archive_cap: usize,
}

impl Default for Settings {
    fn default() -> Self {
        Settings {
            districts: 0,
            tol: 0.01,
            county_bias: 0.0,
            swing: 0.04,
            target_seats: None,
            seat_margin: 10.0,
            unsafe_shape: "linear".into(),
            competitive_seats: None,
            competitive_margin: 5.0,
            competitive_range: None,
            weights: BTreeMap::new(),
            limits: Vec::new(),
            track: Vec::new(),
            strategy: "bursts".into(),
            burst: 10,
            beta: [0.5, 20.0],
            steps: 20_000,
            chains: 8,
            seed: 1,
            polish: 0,
            baseline_steps: 4000,
            archive_eps: 0.25,
            archive_cap: 300,
        }
    }
}

impl Settings {
    pub fn from_json(text: &str) -> Result<Settings, String> {
        serde_json::from_str(text).map_err(|e| format!("bad settings: {e}"))
    }

    /// Weights as a vector. With none given, compactness alone: Polsby-Popper
    /// if the graph has shapes, cut edges otherwise.
    pub fn weight_vector(&self, g: &Graph) -> Result<MetricVec, String> {
        let mut w = [0.0; NM];
        for (name, &v) in &self.weights {
            if !(v >= 0.0 && v.is_finite()) {
                return Err(format!(
                    "weight on '{name}' must be zero or more; every metric already knows which direction is better"
                ));
            }
            w[metric_index(name)?] = v;
        }
        if self.weights.is_empty() {
            w[if g.has_geometry {
                POLSBY_POPPER
            } else {
                CUT_EDGES
            }] = 1.0;
        }
        Ok(w)
    }

    fn limit_list(&self, g: &Graph) -> Result<Vec<Limit>, String> {
        let mut limits = self
            .limits
            .iter()
            .map(|s| Limit::parse(s))
            .collect::<Result<Vec<_>, _>>()?;
        if let Some(t) = self.target_seats {
            if t > self.districts {
                return Err(format!(
                    "a target of {t} seats is more than the {} districts",
                    self.districts
                ));
            }
            if g.elections.is_empty() {
                return Err("a seat target needs at least one election".into());
            }
            limits.push(Limit {
                metric: SEAT_MISS,
                upper: true,
                value: 0.0,
            });
        }
        // A number of competitive seats is a requirement too. The checks on
        // it are in `search_config`.
        if self.competitive_seats.is_some() {
            limits.push(Limit {
                metric: COMPETITIVE_MISS,
                upper: true,
                value: 0.0,
            });
        }
        Ok(limits)
    }

    pub fn search_config(&self, g: &Graph) -> Result<SearchConfig, String> {
        if self.districts == 0 {
            return Err("the number of districts is not set".into());
        }
        if !(self.tol > 0.0 && self.tol < 1.0) {
            return Err("population tolerance must be between 0 and 1".into());
        }
        if !(0.0..=1.0).contains(&self.county_bias) {
            return Err("county bias must be between 0 and 1".into());
        }
        if !(0.0..100.0).contains(&self.seat_margin) {
            return Err("the seat margin is in percentage points, between 0 and 100".into());
        }
        if !(0.0..100.0).contains(&self.competitive_margin) {
            return Err("the competitive margin is in percentage points, between 0 and 100".into());
        }
        let [from, to] = self
            .competitive_range
            .unwrap_or([-self.competitive_margin, self.competitive_margin]);
        if !(from > -100.0 && from <= to && to < 100.0) {
            return Err(
                "the competitive range is two margins in percentage points, the lower first, each between -100 and 100"
                    .into(),
            );
        }
        if let Some(c) = self.competitive_seats {
            if g.elections.is_empty() {
                return Err("a competitive seats goal needs at least one election".into());
            }
            let held = self.target_seats.unwrap_or(0);
            if c + held > self.districts {
                return Err(match self.target_seats {
                    Some(_) => format!(
                        "{held} seats for one party plus {c} competitive seats is more than the {} districts",
                        self.districts
                    ),
                    None => format!(
                        "a goal of {c} competitive seats is more than the {} districts",
                        self.districts
                    ),
                });
            }
        }
        let unsafe_shape = Shape::parse(&self.unsafe_shape).ok_or_else(|| {
            format!(
                "unknown unsafe_shape '{}'; use one of {}",
                self.unsafe_shape,
                Shape::NAMES.join(", ")
            )
        })?;
        let strategy = match self.strategy.as_str() {
            "bursts" => Strategy::Bursts { len: self.burst },
            "anneal" => Strategy::Anneal {
                beta0: self.beta[0],
                beta1: self.beta[1],
            },
            other => return Err(format!("unknown strategy '{other}'; use bursts or anneal")),
        };
        let weights = self.weight_vector(g)?;
        let mut tracked = [false; NM];
        for i in 0..NM {
            tracked[i] = weights[i] > 0.0;
        }
        for t in &self.track {
            tracked[metric_index(t)?] = true;
        }
        self.limit_list(g)?;
        Ok(SearchConfig {
            k: self.districts,
            tol: self.tol,
            county_bias: self.county_bias,
            swing: self.swing,
            seat_target: self.target_seats,
            seat_margin: self.seat_margin / 100.0,
            unsafe_shape,
            competitive_target: self.competitive_seats,
            competitive_range: (from / 100.0, to / 100.0),
            steps: self.steps,
            chains: self.chains.max(1),
            seed: self.seed,
            strategy,
            polish: self.polish,
            tracked,
            archive_eps: self.archive_eps,
            archive_cap: self.archive_cap,
        })
    }

    pub fn objective(&self, g: &Graph, baseline: Baseline) -> Result<Objective, String> {
        Ok(Objective {
            weights: self.weight_vector(g)?,
            limits: self.limit_list(g)?,
            baseline,
        })
    }
}

/// What the baseline hands to the chains: the scale of each metric and,
/// where the starting plan was hard to build, that plan, so that no chain
/// has to build it again.
#[derive(Serialize, Deserialize)]
struct Measured {
    #[serde(flatten)]
    baseline: Baseline,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    start: Option<Vec<u16>>,
}

/// Run the baseline. The text goes to `measured`, once for each chain.
pub fn measure(g: &Graph, cfg: &SearchConfig, steps: u64) -> Result<String, String> {
    let shared = SharedStart::new();
    let baseline = search::baseline(g, cfg, steps, &shared)?;
    measured_text(baseline, shared)
}

/// The text `measured` reads, from a baseline and the plan built for it.
pub fn measured_text(baseline: Baseline, shared: SharedStart) -> Result<String, String> {
    let start = match shared.into_inner() {
        Some(plan) => Some(plan?.assign),
        None => None,
    };
    serde_json::to_string(&Measured { baseline, start }).map_err(|e| e.to_string())
}

/// How far a baseline has got, for a progress bar: which stage, and the
/// fraction of it that is done.
pub fn baseline_stage(run: &BaselineRun) -> String {
    let (stage, fraction) = match run.stage() {
        BaselineStage::Building(f) => ("building", f),
        BaselineStage::Measuring(f) => ("measuring", f),
    };
    json!({ "stage": stage, "fraction": fraction }).to_string()
}

/// Read what `measure` wrote, for the same graph and settings.
pub fn measured(
    g: &Graph,
    cfg: &SearchConfig,
    text: &str,
) -> Result<(Baseline, SharedStart), String> {
    let m: Measured = serde_json::from_str(text).map_err(|e| format!("bad baseline: {e}"))?;
    let shared = SharedStart::new();
    if let Some(assign) = m.start {
        if assign.len() != g.n() || assign.iter().any(|&d| d as usize >= cfg.k) {
            return Err("bad baseline: the starting plan does not fit this map".into());
        }
        let plan = Plan::from_assignment(g, cfg.k, assign, &mut StatScratch::new(g));
        let (lo, hi) = pop_bounds(g, cfg.k, cfg.tol);
        plan.check(g, lo, hi)
            .map_err(|e| format!("bad baseline: starting plan: {e}"))?;
        let _ = shared.set(Ok(plan));
    }
    Ok((m.baseline, shared))
}

/// What a page needs to know about a graph before offering settings.
pub fn graph_info(g: &Graph) -> String {
    json!({
        "units": g.n(),
        "borders": g.edges.len(),
        "counties": g.n_counties,
        "population": g.total_pop,
        "has_geometry": g.has_geometry,
        "elections": g.elections.iter().map(|e| e.name.as_str()).collect::<Vec<_>>(),
        "metrics": METRICS.iter().map(|m| json!({"name": m.name, "higher_is_better": m.higher_is_better, "about": m.about})).collect::<Vec<_>>(),
    })
    .to_string()
}

/// Progress and current best plan of a chain, as JSON.
pub fn chain_status(g: &Graph, run: &ChainRun) -> String {
    let (plan, metrics, fit) = run.best();
    let (done, total) = run.progress();
    let goodness = run.objective().baseline.goodness(metrics);
    let c = run.counts();
    json!({
        "step": done,
        "total": total,
        "done": run.is_done(),
        "feasible": fit.feasible(),
        "violation": fit.violation,
        "reward": fit.reward,
        "metrics": METRICS.iter().enumerate().map(|(i, m)| json!({
            "name": m.name,
            "value": metrics[i],
            "baseline": run.objective().baseline.mean[i],
            "sd_better": goodness[i],
            "weight": run.objective().weights[i],
        })).collect::<Vec<_>>(),
        "districts": plan.stats.iter().map(|s| json!({
            "population": s.pop,
            "area": s.area,
            "perimeter": s.perim,
            "votes": s.votes,
        })).collect::<Vec<_>>(),
        "elections": run.scorer().elections(g, plan),
        "moves": {"proposed": c.proposed, "applied": c.applied, "no_move": c.no_move, "over_limit": c.over_limit},
    })
    .to_string()
}

/// How one contest comes out under a plan, as JSON: each district's
/// two-party votes, the seats party A carries and its share of the vote.
/// This lets a finished plan be looked at through a contest other than the
/// one it was drawn with.
pub fn tally(g: &Graph, assign: &[u16], election: &str) -> Result<String, String> {
    if assign.len() != g.n() {
        return Err(format!(
            "the plan covers {} units but the graph has {}",
            assign.len(),
            g.n()
        ));
    }
    let e = g
        .elections
        .iter()
        .find(|e| e.name == election)
        .ok_or_else(|| format!("no election named '{election}'"))?;
    let k = assign.iter().map(|&d| d as usize + 1).max().unwrap_or(0);
    let mut votes = vec![[0.0f64; 2]; k];
    for (v, &d) in assign.iter().enumerate() {
        votes[d as usize][0] += e.a[v];
        votes[d as usize][1] += e.b[v];
    }
    let (a, b) = votes
        .iter()
        .fold((0.0, 0.0), |(a, b), v| (a + v[0], b + v[1]));
    Ok(json!({
        "name": e.name,
        "districts": votes,
        "seats_a": votes.iter().filter(|v| v[0] > v[1]).count(),
        "vote_share_a": if a + b > 0.0 { a / (a + b) } else { 0.0 },
    })
    .to_string())
}

/// A short, stable fingerprint of a plan, for checking that two runs agree.
pub fn plan_hash(assign: &[u16]) -> String {
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    for d in assign {
        for b in d.to_le_bytes() {
            h ^= b as u64;
            h = h.wrapping_mul(0x0000_0100_0000_01b3);
        }
    }
    format!("{h:016x}")
}
