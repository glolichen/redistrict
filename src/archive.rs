//! An archive of plans none of which beats another on every tracked metric.
//!
//! Plans are compared after rounding each metric down to a grid of `eps`
//! baseline standard deviations, which bounds how many near-identical plans
//! are kept. Re-weighting the objective is then a lookup over this archive
//! rather than a fresh search.

use crate::score::{Baseline, MetricVec, NM};

#[derive(Clone, Debug)]
pub struct Entry {
    pub metrics: MetricVec,
    pub assign: Vec<u16>,
    cell: [i64; NM],
    sum: f64,
}

#[derive(Clone, Debug)]
pub struct Archive {
    pub entries: Vec<Entry>,
    /// Which metrics count when deciding whether one plan beats another.
    pub tracked: [bool; NM],
    pub eps: f64,
    pub cap: usize,
}

fn dominates(a: &[i64; NM], b: &[i64; NM]) -> bool {
    a.iter().zip(b).all(|(x, y)| x >= y) && a != b
}

impl Archive {
    pub fn new(tracked: [bool; NM], eps: f64, cap: usize) -> Self {
        Archive {
            entries: Vec::new(),
            tracked,
            eps,
            cap: cap.max(1),
        }
    }

    fn locate(&self, baseline: &Baseline, metrics: &MetricVec) -> ([i64; NM], f64) {
        let z = baseline.goodness(metrics);
        let mut cell = [0i64; NM];
        let mut sum = 0.0;
        for i in 0..NM {
            if self.tracked[i] {
                cell[i] = (z[i] / self.eps).floor() as i64;
                sum += z[i];
            }
        }
        (cell, sum)
    }

    /// Offer a plan. `assign` is only called if the plan is kept.
    pub fn offer(
        &mut self,
        baseline: &Baseline,
        metrics: &MetricVec,
        assign: impl FnOnce() -> Vec<u16>,
    ) -> bool {
        let (cell, sum) = self.locate(baseline, metrics);
        if !self.admits(&cell, sum) {
            return false;
        }
        self.insert(Entry {
            metrics: *metrics,
            assign: assign(),
            cell,
            sum,
        });
        while self.entries.len() > self.cap {
            // Too many: coarsen the grid and re-file everything.
            self.eps *= 2.0;
            for mut e in std::mem::take(&mut self.entries) {
                (e.cell, e.sum) = self.locate(baseline, &e.metrics);
                if self.admits(&e.cell, e.sum) {
                    self.insert(e);
                }
            }
        }
        true
    }

    fn admits(&self, cell: &[i64; NM], sum: f64) -> bool {
        !self
            .entries
            .iter()
            .any(|e| dominates(&e.cell, cell) || (e.cell == *cell && e.sum >= sum))
    }

    fn insert(&mut self, e: Entry) {
        self.entries
            .retain(|x| x.cell != e.cell && !dominates(&e.cell, &x.cell));
        self.entries.push(e);
    }

    pub fn merge(&mut self, baseline: &Baseline, other: Archive) {
        for e in other.entries {
            self.offer(baseline, &e.metrics, || e.assign);
        }
    }
}
