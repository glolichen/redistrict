//! Metrics, their normalization against a neutral baseline, and the objective.

use crate::graph::Graph;
use crate::plan::{DistrictStats, Plan, Proposal};
use serde::{Deserialize, Serialize};

pub const NM: usize = 12;
pub type MetricVec = [f64; NM];

pub struct MetricDef {
    pub name: &'static str,
    pub higher_is_better: bool,
    pub about: &'static str,
}

pub const METRICS: [MetricDef; NM] = [
    MetricDef {
        name: "polsby_popper",
        higher_is_better: true,
        about: "mean of 4*pi*area/perimeter^2 over districts (1 is a circle)",
    },
    MetricDef {
        name: "cut_edges",
        higher_is_better: false,
        about: "fraction of graph edges that cross a district line",
    },
    MetricDef {
        name: "county_splits",
        higher_is_better: false,
        about: "county pieces beyond one per county",
    },
    MetricDef {
        name: "county_entropy",
        higher_is_better: false,
        about: "population-weighted entropy of how counties are divided (0 is no splits)",
    },
    MetricDef {
        name: "pop_deviation",
        higher_is_better: false,
        about: "largest district deviation from equal population, as a fraction",
    },
    MetricDef {
        name: "efficiency_gap",
        higher_is_better: false,
        about: "mean absolute efficiency gap over elections",
    },
    MetricDef {
        name: "mean_median",
        higher_is_better: false,
        about: "mean absolute gap between median and mean district vote share",
    },
    MetricDef {
        name: "disproportion",
        higher_is_better: false,
        about: "mean absolute gap between expected seat share and statewide vote share",
    },
    MetricDef {
        name: "competitiveness",
        higher_is_better: true,
        about: "how close districts are to a coin flip (1 is every seat a toss-up)",
    },
    MetricDef {
        name: "seat_miss",
        higher_is_better: false,
        about: "with --target-seats: total vote share by which districts fall short of the target seat count, or with --competitive-seats too, short of being won from outside the competitive range (0 means met)",
    },
    MetricDef {
        name: "margin_miss",
        higher_is_better: false,
        about: "how far districts are from clearing --seat-margin, or from their side of a seat target (0 means every seat is safe)",
    },
    MetricDef {
        name: "competitive_miss",
        higher_is_better: false,
        about: "with --competitive-seats: how far the plan is from having exactly that many districts inside the competitive range (0 means met)",
    },
];

pub const POLSBY_POPPER: usize = 0;
pub const CUT_EDGES: usize = 1;
pub const COUNTY_SPLITS: usize = 2;
pub const COUNTY_ENTROPY: usize = 3;
pub const POP_DEVIATION: usize = 4;
pub const EFFICIENCY_GAP: usize = 5;
pub const MEAN_MEDIAN: usize = 6;
pub const DISPROPORTION: usize = 7;
pub const COMPETITIVENESS: usize = 8;
pub const SEAT_MISS: usize = 9;
pub const MARGIN_MISS: usize = 10;
pub const COMPETITIVE_MISS: usize = 11;

pub fn metric_index(name: &str) -> Result<usize, String> {
    METRICS.iter().position(|m| m.name == name).ok_or_else(|| {
        let names: Vec<&str> = METRICS.iter().map(|m| m.name).collect();
        format!("unknown metric '{name}'; choose from {}", names.join(", "))
    })
}

/// One election's partisan summary for a plan. Signed values are positive
/// when the plan favors party A.
#[derive(Clone, Debug, Serialize)]
pub struct ElectionSummary {
    pub name: String,
    pub vote_share_a: f64,
    pub seats_a: usize,
    pub expected_seats_a: f64,
    pub efficiency_gap: f64,
    pub mean_median: f64,
    pub competitiveness: f64,
    /// Vote share still to move before party A carries exactly the target
    /// number of districts; 0 when it does, or when no target is set.
    pub seat_miss: f64,
    /// How far districts fall inside the unsafe band around 50%, summed
    /// over districts with the weakest counted more heavily.
    pub margin_miss: f64,
    /// How far the plan is from having exactly the wanted number of
    /// competitive districts; 0 when it does, or when no number is set.
    pub competitive_miss: f64,
}

/// What a district is meant to be, given the seat goals.
#[derive(Clone, Copy, PartialEq)]
enum Role {
    /// Carried by party A.
    A,
    /// Carried by party B.
    B,
    /// One of the wanted competitive seats.
    Close,
    /// No goal applies: judged on whichever side it is on now.
    Either,
}

/// How the unsafe-seat penalty grows with a seat's shortfall: the vote share
/// it lacks to reach the safe margin. Every shape charges nothing at the
/// margin. They differ in how much harder the weakest seats are hit, written
/// here with `r` for the shortfall as a fraction of the margin's half-width
/// (r = 1 is a tied seat).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Shape {
    /// Shortfall itself: every point short costs the same.
    #[default]
    Linear,
    /// Shortfall times (1 + r): a tied seat costs twice the linear charge.
    LinearQuadratic,
    /// Shortfall times r: nearly free just under the margin, equal to the
    /// linear charge at a tied seat.
    Quadratic,
    /// Shortfall times (e^2r - 1) / 2r: like linear just under the margin,
    /// about three times it at a tied seat, and steeper still beyond.
    Exponential,
}

impl Shape {
    pub const NAMES: [&'static str; 4] = ["linear", "linear_quadratic", "quadratic", "exponential"];

    pub fn parse(name: &str) -> Option<Shape> {
        match name {
            "linear" => Some(Shape::Linear),
            "linear_quadratic" => Some(Shape::LinearQuadratic),
            "quadratic" => Some(Shape::Quadratic),
            "exponential" => Some(Shape::Exponential),
            _ => None,
        }
    }

    /// Cost of being `short` of a lead whose half-width in vote share is `gap`.
    pub fn cost(self, short: f64, gap: f64) -> f64 {
        if short <= 0.0 || gap <= 0.0 {
            // With no margin there is no scale to curve against.
            return short.max(0.0);
        }
        let r = short / gap;
        match self {
            Shape::Linear => short,
            Shape::LinearQuadratic => short * (1.0 + r),
            Shape::Quadratic => short * r,
            Shape::Exponential => gap * (libm::exp(2.0 * r) - 1.0) / 2.0,
        }
    }
}

/// Turns district totals into metrics.
#[derive(Clone, Debug)]
pub struct Scorer {
    pub k: usize,
    ideal: f64,
    n_edges: f64,
    n_counties: f64,
    /// Scale of the logistic win-probability curve, in vote share. A district
    /// at 50% + swing is won about 73% of the time.
    pub swing: f64,
    /// How many districts party A should carry, if a target is set.
    pub seat_target: Option<usize>,
    /// Winner-minus-loser gap, as a fraction of the two-party vote, below
    /// which a seat counts as unsafe. 0.10 means 55% to 45%.
    pub seat_margin: f64,
    /// How the unsafe-seat penalty grows with a seat's shortfall.
    pub unsafe_shape: Shape,
    /// How many districts should be competitive, if a number is set. With a
    /// seat target as well, these are counted apart from both parties' seats.
    pub competitive_target: Option<usize>,
    /// The margins between which a seat counts as competitive, as fractions
    /// of the two-party vote: below zero is a lead for A, above zero a lead
    /// for B. `(-0.05, 0.05)` is anything closer than five points.
    pub competitive_range: (f64, f64),
}

impl Scorer {
    pub fn new(g: &Graph, k: usize, swing: f64) -> Self {
        Scorer {
            k,
            ideal: g.total_pop as f64 / k as f64,
            n_edges: g.edges.len().max(1) as f64,
            n_counties: g.n_counties as f64,
            swing,
            seat_target: None,
            seat_margin: 0.10,
            unsafe_shape: Shape::Linear,
            competitive_target: None,
            competitive_range: (-0.05, 0.05),
        }
    }

    pub fn with_competitive(mut self, target: Option<usize>, range: (f64, f64)) -> Self {
        self.competitive_target = target;
        self.competitive_range = range;
        self
    }

    pub fn with_unsafe_shape(mut self, shape: Shape) -> Self {
        self.unsafe_shape = shape;
        self
    }

    pub fn with_seat_margin(mut self, margin: f64) -> Self {
        self.seat_margin = margin;
        self
    }

    pub fn with_seat_target(mut self, target: Option<usize>) -> Self {
        self.seat_target = target;
        self
    }

    pub fn of_plan(&self, g: &Graph, plan: &Plan) -> MetricVec {
        self.metrics(g, |d| &plan.stats[d])
    }

    /// Metrics of `plan` as it would be after `p`, without applying it.
    pub fn of_proposal(&self, g: &Graph, plan: &Plan, p: &Proposal) -> MetricVec {
        self.metrics(g, |d| {
            if d == p.a {
                &p.stats_a
            } else if d == p.b {
                &p.stats_b
            } else {
                &plan.stats[d]
            }
        })
    }

    fn metrics<'a>(&self, g: &Graph, stat: impl Fn(usize) -> &'a DistrictStats) -> MetricVec {
        let k = self.k;
        let kf = k as f64;
        let mut m = [0.0; NM];
        let mut cut = 0u64;
        let mut pieces = 0u64;
        for d in 0..k {
            let s = stat(d);
            if s.perim > 0.0 {
                m[POLSBY_POPPER] += 4.0 * std::f64::consts::PI * s.area / (s.perim * s.perim) / kf;
            }
            cut += s.cut as u64;
            pieces += s.county_pieces as u64;
            m[COUNTY_ENTROPY] += s.county_entropy;
            m[POP_DEVIATION] = m[POP_DEVIATION].max((s.pop as f64 - self.ideal).abs() / self.ideal);
        }
        m[CUT_EDGES] = cut as f64 / 2.0 / self.n_edges;
        m[COUNTY_SPLITS] = pieces as f64 - self.n_counties;

        let ne = g.elections.len();
        if ne > 0 {
            let mut shares = Vec::with_capacity(k);
            for e in 0..ne {
                let s = self.election(e, &stat, &mut shares);
                let w = 1.0 / ne as f64;
                m[EFFICIENCY_GAP] += w * s.efficiency_gap.abs();
                m[MEAN_MEDIAN] += w * s.mean_median.abs();
                m[DISPROPORTION] += w * (s.expected_seats_a / kf - s.vote_share_a).abs();
                m[COMPETITIVENESS] += w * s.competitiveness;
                m[SEAT_MISS] += w * s.seat_miss;
                m[MARGIN_MISS] += w * s.margin_miss;
                m[COMPETITIVE_MISS] += w * s.competitive_miss;
            }
        }
        m
    }

    fn election<'a>(
        &self,
        e: usize,
        stat: &impl Fn(usize) -> &'a DistrictStats,
        shares: &mut Vec<f64>,
    ) -> ElectionSummary {
        shares.clear();
        let (mut tot_a, mut tot) = (0.0, 0.0);
        let (mut wasted_a, mut wasted_b) = (0.0, 0.0);
        let (mut seats, mut expected, mut compet) = (0usize, 0.0, 0.0);
        for d in 0..self.k {
            let [a, b] = stat(d).votes[e];
            let t = a + b;
            if t <= 0.0 {
                continue;
            }
            tot_a += a;
            tot += t;
            let share = a / t;
            shares.push(share);
            if a > b {
                seats += 1;
                wasted_a += a - t / 2.0;
                wasted_b += b;
            } else {
                wasted_a += a;
                wasted_b += b - t / 2.0;
            }
            let p = 1.0 / (1.0 + libm::exp(-(share - 0.5) / self.swing));
            expected += p;
            compet += 4.0 * p * (1.0 - p);
        }
        let nd = shares.len().max(1) as f64;
        let mean = shares.iter().sum::<f64>() / nd;
        shares.sort_unstable_by(|x, y| x.total_cmp(y));
        let median = match shares.len() {
            0 => 0.0,
            l if l % 2 == 1 => shares[l / 2],
            l => 0.5 * (shares[l / 2 - 1] + shares[l / 2]),
        };
        // Decide what each district is meant to be. Shares are in rising
        // order, so with a target of N seats the N districts where A is
        // strongest are A's, the wanted competitive ones sit just below
        // them, and the rest are B's. Without a seat target, the wanted
        // competitive ones are simply those nearest to the middle of the
        // competitive range.
        //
        // The range as shares of the vote for A: a lead of `m` for B is a
        // share of (1 - m) / 2.
        let (low, high) = (
            0.5 - self.competitive_range.1 / 2.0,
            0.5 - self.competitive_range.0 / 2.0,
        );
        let middle = (low + high) / 2.0;
        let n = shares.len();
        let mut roles = vec![Role::Either; n];
        let close = self.competitive_target.map(|c| c.min(n));
        if let Some(target) = self.seat_target {
            let first_a = n.saturating_sub(target);
            let first_close = first_a.saturating_sub(close.unwrap_or(0));
            for (i, role) in roles.iter_mut().enumerate() {
                *role = if i >= first_a {
                    Role::A
                } else if i >= first_close {
                    Role::Close
                } else {
                    Role::B
                };
            }
        } else if let Some(c) = close {
            let mut nearest: Vec<usize> = (0..n).collect();
            nearest.sort_by(|&x, &y| {
                (shares[x] - middle)
                    .abs()
                    .total_cmp(&(shares[y] - middle).abs())
                    .then(x.cmp(&y))
            });
            for &i in &nearest[..c] {
                roles[i] = Role::Close;
            }
        }
        // Three distances from the goals, each summed over districts so
        // that every district still out of place pulls on the score:
        //   seat_miss         vote share on the wrong side of 50%; with a
        //                     number of competitive seats too, also how
        //                     far a party's seat is from leaving the
        //                     competitive range by its own end
        //   margin_miss       how far inside the unsafe band, toward its
        //                     own side; competitive seats are exempt
        //   competitive_miss  how far outside the competitive range for
        //                     the wanted competitive seats, or inside it
        //                     for every other seat: A's from its upper end,
        //                     B's from its lower, the rest from the nearer
        let half = self.seat_margin / 2.0;
        let (mut seat_miss, mut margin_miss, mut competitive_miss) = (0.0, 0.0, 0.0);
        for (&s, &role) in shares.iter().zip(&roles) {
            let lead = (s - 0.5).abs();
            // How far short of a lead of `gap` on its own side.
            let short_of = |gap: f64| match role {
                Role::A => (0.5 + gap - s).max(0.0),
                Role::B => (s - (0.5 - gap)).max(0.0),
                _ => (gap - lead).max(0.0),
            };
            // A party's seat has to be won, and where competitive seats
            // are counted apart, won from outside the competitive range:
            // otherwise one seat would fill a place in both counts.
            seat_miss += match role {
                Role::A => {
                    let won = if s <= 0.5 { 0.5 - s + 1e-9 } else { 0.0 };
                    if close.is_some() {
                        won.max(high - s)
                    } else {
                        won
                    }
                }
                Role::B => {
                    let won = if s > 0.5 { s - 0.5 } else { 0.0 };
                    if close.is_some() {
                        won.max(s - low)
                    } else {
                        won
                    }
                }
                _ => 0.0,
            };
            if role == Role::Close {
                competitive_miss += (low - s).max(s - high).max(0.0);
            } else {
                margin_miss += self.unsafe_shape.cost(short_of(half), half);
                if close.is_some() {
                    competitive_miss += match role {
                        Role::A => (high - s).max(0.0),
                        Role::B => (s - low).max(0.0),
                        _ => (s - low).min(high - s).max(0.0),
                    };
                }
            }
        }
        ElectionSummary {
            name: String::new(),
            vote_share_a: if tot > 0.0 { tot_a / tot } else { 0.0 },
            seats_a: seats,
            expected_seats_a: expected,
            efficiency_gap: if tot > 0.0 {
                (wasted_b - wasted_a) / tot
            } else {
                0.0
            },
            mean_median: median - mean,
            competitiveness: compet / nd,
            seat_miss,
            margin_miss,
            competitive_miss,
        }
    }

    /// Per-election detail for reporting.
    pub fn elections(&self, g: &Graph, plan: &Plan) -> Vec<ElectionSummary> {
        let stat = |d: usize| &plan.stats[d];
        let mut shares = Vec::new();
        (0..g.elections.len())
            .map(|e| {
                let mut s = self.election(e, &stat, &mut shares);
                s.name = g.elections[e].name.clone();
                s
            })
            .collect()
    }
}

/// Mean and spread of each metric over plans drawn with no scoring at all.
/// Dividing by the spread puts every metric on the same scale, so a weight of
/// 1 means "one typical plan-to-plan difference" whatever the metric.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Baseline {
    pub mean: MetricVec,
    pub std: MetricVec,
}

impl Baseline {
    pub fn from_samples(samples: &[MetricVec]) -> Baseline {
        let n = samples.len().max(1) as f64;
        let mut mean = [0.0; NM];
        let mut std = [0.0; NM];
        for s in samples {
            for i in 0..NM {
                mean[i] += s[i] / n;
            }
        }
        for s in samples {
            for i in 0..NM {
                std[i] += (s[i] - mean[i]) * (s[i] - mean[i]) / n;
            }
        }
        for x in std.iter_mut() {
            *x = x.sqrt();
        }
        Baseline { mean, std }
    }

    /// False when a metric did not vary in the baseline, so it carries no signal.
    pub fn varies(&self, i: usize) -> bool {
        self.std[i] > 1e-12 * (1.0 + self.mean[i].abs())
    }

    /// Each metric as standard deviations better than the baseline mean.
    pub fn goodness(&self, m: &MetricVec) -> MetricVec {
        let mut z = [0.0; NM];
        for i in 0..NM {
            if self.varies(i) {
                let sign = if METRICS[i].higher_is_better {
                    1.0
                } else {
                    -1.0
                };
                z[i] = sign * (m[i] - self.mean[i]) / self.std[i];
            }
        }
        z
    }
}

/// A hard requirement on a raw metric value, such as `county_splits<=20`.
#[derive(Clone, Copy, Debug, Serialize, Deserialize)]
pub struct Limit {
    pub metric: usize,
    /// True for an upper bound (`<=`), false for a lower bound (`>=`).
    pub upper: bool,
    pub value: f64,
}

impl Limit {
    pub fn parse(s: &str) -> Result<Limit, String> {
        let (op, upper) = if s.contains("<=") {
            ("<=", true)
        } else if s.contains(">=") {
            (">=", false)
        } else {
            return Err(format!(
                "limit '{s}' needs <= or >=, as in county_splits<=20"
            ));
        };
        let (name, value) = s.split_once(op).unwrap();
        Ok(Limit {
            metric: metric_index(name.trim())?,
            upper,
            value: value
                .trim()
                .parse()
                .map_err(|_| format!("limit '{s}' has a bad number"))?,
        })
    }

    pub fn describe(&self) -> String {
        format!(
            "{}{}{}",
            METRICS[self.metric].name,
            if self.upper { "<=" } else { ">=" },
            self.value
        )
    }
}

/// How good a plan is: first how far it breaks the limits, then its reward.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Fitness {
    pub violation: f64,
    pub reward: f64,
}

impl Fitness {
    pub fn feasible(&self) -> bool {
        self.violation <= 0.0
    }
    pub fn better_than(&self, o: &Fitness) -> bool {
        self.violation < o.violation || (self.violation == o.violation && self.reward > o.reward)
    }
    pub fn at_least(&self, o: &Fitness) -> bool {
        !o.better_than(self)
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Objective {
    pub weights: MetricVec,
    pub limits: Vec<Limit>,
    pub baseline: Baseline,
}

impl Objective {
    pub fn fitness(&self, m: &MetricVec) -> Fitness {
        let z = self.baseline.goodness(m);
        let reward = (0..NM).map(|i| self.weights[i] * z[i]).sum();
        let mut violation = 0.0;
        for l in &self.limits {
            let over = if l.upper {
                m[l.metric] - l.value
            } else {
                l.value - m[l.metric]
            };
            if over > 0.0 {
                let scale = if self.baseline.varies(l.metric) {
                    self.baseline.std[l.metric]
                } else {
                    1.0
                };
                violation += over / scale;
            }
        }
        Fitness { violation, reward }
    }
}

/// Parse `name=value` weight settings into a weight vector.
pub fn parse_weights(specs: &[String]) -> Result<MetricVec, String> {
    let mut w = [0.0; NM];
    for s in specs {
        let (name, value) = s
            .split_once('=')
            .ok_or_else(|| format!("weight '{s}' should look like polsby_popper=1"))?;
        let v: f64 = value
            .trim()
            .parse()
            .map_err(|_| format!("weight '{s}' has a bad number"))?;
        if v < 0.0 {
            return Err(format!(
                "weight '{s}' is negative; every metric already knows which direction is better"
            ));
        }
        w[metric_index(name.trim())?] = v;
    }
    Ok(w)
}
