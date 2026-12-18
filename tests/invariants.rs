use redistrict::archive::Archive;
use redistrict::graph::Graph;
use redistrict::io::{self, Columns};
use redistrict::moves::{MoveParams, Mover};
use redistrict::plan::pop_bounds;
use redistrict::rng::Rng;
use redistrict::score::{
    Baseline, COUNTY_SPLITS, CUT_EDGES, Limit, NM, Objective, POLSBY_POPPER, Scorer, Shape,
};
use redistrict::search::{self, SearchConfig, SharedStart, Strategy};

fn config(k: usize, strategy: Strategy) -> SearchConfig {
    let mut tracked = [false; NM];
    tracked[POLSBY_POPPER] = true;
    SearchConfig {
        k,
        tol: 0.03,
        county_bias: 0.0,
        swing: 0.04,
        seat_target: None,
        seat_margin: 0.10,
        competitive_target: None,
        competitive_range: (-0.05, 0.05),
        unsafe_shape: Shape::Linear,
        steps: 1500,
        chains: 3,
        seed: 7,
        strategy,
        polish: 300,
        tracked,
        archive_eps: 0.25,
        archive_cap: 50,
    }
}

#[test]
fn seeds_are_legal_for_many_district_counts() {
    let g = Graph::grid(24, 18, 4, 1);
    let mut mover = Mover::new(&g);
    for k in [1, 2, 3, 5, 7, 12] {
        for s in 0..5 {
            let mut rng = Rng::new(s, 0);
            let plan = mover.seed(&g, k, 0.03, 0.0, &mut rng).unwrap();
            let (lo, hi) = pop_bounds(&g, k, 0.03);
            plan.check(&g, lo, hi).unwrap();
        }
    }
}

/// The careful builder that `seed` falls back on: its plans are legal too,
/// including at a tolerance far tighter than the other tests use.
#[test]
fn sturdy_seeds_are_legal_at_tight_tolerance() {
    let g = Graph::grid(60, 40, 5, 3);
    let mut mover = Mover::new(&g);
    for (k, tol) in [(2, 0.002), (7, 0.004), (24, 0.004), (55, 0.01)] {
        for s in 0..3 {
            let plan = mover
                .seed_sturdy(&g, k, tol, 0.0, &mut Rng::new(s, 0))
                .unwrap_or_else(|| panic!("no plan for {k} districts at {tol}"));
            let (lo, hi) = pop_bounds(&g, k, tol);
            plan.check(&g, lo, hi).unwrap();
        }
    }
    // Asking for the impossible is refused, not answered with a bad plan.
    let tiny = Graph::grid(4, 4, 2, 1);
    assert!(
        Mover::new(&tiny)
            .seed(&tiny, 7, 0.0001, 0.0, &mut Rng::new(1, 0))
            .is_err()
    );
}

/// A plan built at a loose tolerance can be tightened to a strict one, and
/// what comes back is a legal plan at the strict tolerance.
#[test]
fn loose_plans_tighten_to_a_strict_tolerance() {
    let g = Graph::grid(60, 40, 5, 3);
    let mut mover = Mover::new(&g);
    for (k, s) in [(6, 1), (24, 2), (40, 3)] {
        let mut rng = Rng::new(s, 0);
        let loose = mover.seed(&g, k, 0.08, 0.0, &mut rng).unwrap();
        let (lo, hi) = pop_bounds(&g, k, 0.005);
        assert!(
            loose.check(&g, lo, hi).is_err(),
            "the loose plan should need tightening"
        );
        let tight = mover
            .tighten(&g, loose, 0.005, 0.0, &mut rng)
            .unwrap_or_else(|_| panic!("could not tighten {k} districts"));
        tight.check(&g, lo, hi).unwrap();
    }
}

/// Where the quick builder fails, a whole search still runs: the chains
/// share one sturdier plan and each walks away from it, so they end legal,
/// the same on every run, and not all alike. A request that cannot be met
/// is refused with the closest tolerance that was.
#[test]
fn a_search_runs_where_only_the_sturdy_builder_can_start() {
    let g = Graph::grid(60, 40, 5, 3);
    let mut mover = Mover::new(&g);
    // The tightest of these tolerances at which the quick builder gives up
    // on every try and the sturdy one does not.
    let k = 60;
    let tol = [0.001, 0.0015, 0.002, 0.003]
        .into_iter()
        .find(|&tol| {
            (0..4).all(|s| {
                mover
                    .seed_plain(&g, k, tol, 0.0, &mut Rng::new(s, 0))
                    .is_none()
            }) && mover
                .seed_hard(&g, k, tol, 0.0, &mut Rng::new(9, 0))
                .is_ok()
        })
        .expect("no tolerance separates the two builders on this grid");
    let mut cfg = config(
        k,
        Strategy::Anneal {
            beta0: 0.5,
            beta1: 20.0,
        },
    );
    cfg.tol = tol;
    cfg.steps = 60;
    cfg.polish = 0;
    // One plan serves the baseline walks and every chain.
    let shared = SharedStart::new();
    let baseline = search::baseline(&g, &cfg, 800, &shared).unwrap();
    assert!(matches!(shared.get(), Some(Ok(_))));
    let mut weights = [0.0; NM];
    weights[POLSBY_POPPER] = 1.0;
    let obj = Objective {
        weights,
        limits: vec![],
        baseline,
    };
    let (lo, hi) = pop_bounds(&g, k, tol);
    let first = search::run(&g, &cfg, &obj, &shared, |_| {}).unwrap();
    for r in &first {
        r.best.check(&g, lo, hi).unwrap();
    }
    // Building the plan again gives the same chains as handing it on.
    let again = search::run(&g, &cfg, &obj, &SharedStart::new(), |_| {}).unwrap();
    for (a, b) in first.iter().zip(&again) {
        assert_eq!(a.best.assign, b.best.assign, "chain {} changed", a.chain);
    }
    assert_ne!(first[0].best.assign, first[1].best.assign);

    let tiny = Graph::grid(6, 6, 2, 1);
    let refused = Mover::new(&tiny)
        .seed(&tiny, 12, 0.0001, 0.0, &mut Rng::new(1, 0))
        .unwrap_err();
    assert!(refused.contains("closest plan found"), "{refused}");
}

#[test]
fn recombinations_and_flips_keep_plans_legal() {
    let g = Graph::grid(20, 20, 5, 2);
    let k = 6;
    for bias in [0.0, 0.5, 1.0] {
        let params = MoveParams::new(&g, k, 0.03, bias);
        let mut mover = Mover::new(&g);
        let mut rng = Rng::new(3, 0);
        let mut plan = mover.seed(&g, k, 0.03, bias, &mut rng).unwrap();
        let (mut recoms, mut flips) = (0, 0);
        for i in 0..3000 {
            let p = if i % 2 == 0 {
                mover
                    .recom(&g, &plan, &params, &mut rng)
                    .inspect(|_| recoms += 1)
            } else {
                mover
                    .flip(&g, &plan, &params, &mut rng)
                    .inspect(|_| flips += 1)
            };
            if let Some(p) = p {
                plan.apply(p);
            }
            if i % 50 == 0 {
                plan.check(&g, params.lo, params.hi).unwrap();
            }
        }
        plan.check(&g, params.lo, params.hi).unwrap();
        assert!(
            recoms > 1000,
            "only {recoms} recombinations succeeded at bias {bias}"
        );
        assert!(flips > 200, "only {flips} flips succeeded at bias {bias}");
    }
}

#[test]
fn proposal_metrics_match_the_applied_plan() {
    let g = Graph::grid(16, 16, 4, 5);
    let k = 5;
    let params = MoveParams::new(&g, k, 0.05, 0.0);
    let scorer = Scorer::new(&g, k, 0.04);
    let mut mover = Mover::new(&g);
    let mut rng = Rng::new(11, 0);
    let mut plan = mover.seed(&g, k, 0.05, 0.0, &mut rng).unwrap();
    for _ in 0..200 {
        if let Some(p) = mover.recom(&g, &plan, &params, &mut rng) {
            let predicted = scorer.of_proposal(&g, &plan, &p);
            plan.apply(p);
            assert_eq!(predicted, scorer.of_plan(&g, &plan));
        }
    }
}

#[test]
fn county_bias_reduces_county_splits() {
    let g = Graph::grid(30, 30, 5, 4);
    let k = 6;
    let scorer = Scorer::new(&g, k, 0.04);
    let mean_splits = |bias: f64| {
        let params = MoveParams::new(&g, k, 0.03, bias);
        let mut mover = Mover::new(&g);
        let mut rng = Rng::new(9, 0);
        let mut plan = mover.seed(&g, k, 0.03, bias, &mut rng).unwrap();
        let mut total = 0.0;
        for _ in 0..500 {
            if let Some(p) = mover.recom(&g, &plan, &params, &mut rng) {
                plan.apply(p);
            }
            total += scorer.of_plan(&g, &plan)[COUNTY_SPLITS];
        }
        total / 500.0
    };
    let (free, biased) = (mean_splits(0.0), mean_splits(1.0));
    assert!(
        biased < 0.5 * free,
        "bias 1 gave {biased} splits against {free} without"
    );
}

fn objective(g: &Graph, cfg: &SearchConfig) -> Objective {
    let baseline = search::baseline(g, cfg, 800, &SharedStart::new()).unwrap();
    let mut weights = [0.0; NM];
    weights[POLSBY_POPPER] = 1.0;
    Objective {
        weights,
        limits: vec![],
        baseline,
    }
}

#[test]
fn both_strategies_improve_on_the_baseline_and_stay_legal() {
    let g = Graph::grid(20, 20, 5, 6);
    for strategy in [
        Strategy::Bursts { len: 10 },
        Strategy::Anneal {
            beta0: 0.5,
            beta1: 20.0,
        },
    ] {
        let cfg = config(5, strategy);
        let obj = objective(&g, &cfg);
        let (lo, hi) = pop_bounds(&g, cfg.k, cfg.tol);
        let results = search::run(&g, &cfg, &obj, &SharedStart::new(), |_| {}).unwrap();
        assert_eq!(results.len(), 3);
        for r in &results {
            r.best.check(&g, lo, hi).unwrap();
            assert!(
                r.fitness.reward > 2.0,
                "{strategy:?} only reached {}",
                r.fitness.reward
            );
            assert!(!r.archive.entries.is_empty());
        }
    }
}

#[test]
fn same_seed_gives_the_same_plans_on_any_thread_count() {
    let g = Graph::grid(18, 18, 6, 8);
    let cfg = config(4, Strategy::Bursts { len: 10 });
    let obj = objective(&g, &cfg);
    let run_with = |threads: usize| {
        rayon::ThreadPoolBuilder::new()
            .num_threads(threads)
            .build()
            .unwrap()
            .install(|| {
                let b = search::baseline(&g, &cfg, 800, &SharedStart::new()).unwrap();
                let mut r = search::run(&g, &cfg, &obj, &SharedStart::new(), |_| {}).unwrap();
                r.sort_by_key(|x| x.chain);
                (
                    b.mean,
                    r.into_iter().map(|x| x.best.assign).collect::<Vec<_>>(),
                )
            })
    };
    assert_eq!(run_with(1), run_with(4));
}

#[test]
fn limits_are_reached_and_then_never_broken() {
    let g = Graph::grid(20, 20, 5, 6);
    let mut cfg = config(5, Strategy::Bursts { len: 10 });
    cfg.county_bias = 0.8;
    let mut obj = objective(&g, &cfg);
    // Demand fewer county splits than the unscored walk typically gives.
    let cap = (obj.baseline.mean[COUNTY_SPLITS] - 2.0 * obj.baseline.std[COUNTY_SPLITS]).floor();
    obj.limits.push(Limit {
        metric: COUNTY_SPLITS,
        upper: true,
        value: cap,
    });
    for r in search::run(&g, &cfg, &obj, &SharedStart::new(), |_| {}).unwrap() {
        assert!(
            r.fitness.feasible(),
            "chain {} ended {} over the limit",
            r.chain,
            r.fitness.violation
        );
        assert!(r.metrics[COUNTY_SPLITS] <= cap);
        for e in &r.archive.entries {
            assert!(
                e.metrics[COUNTY_SPLITS] <= cap,
                "an archived plan breaks the limit"
            );
        }
    }
}

#[test]
fn archive_keeps_only_plans_that_are_not_beaten() {
    let mut mean = [0.0; NM];
    let std = [1.0; NM];
    mean[POLSBY_POPPER] = 0.0;
    let b = Baseline { mean, std };
    let mut tracked = [false; NM];
    tracked[POLSBY_POPPER] = true; // higher is better
    tracked[CUT_EDGES] = true; // lower is better
    let mut a = Archive::new(tracked, 0.5, 100);
    let plan = |pp: f64, cut: f64| {
        let mut m = [0.0; NM];
        m[POLSBY_POPPER] = pp;
        m[CUT_EDGES] = cut;
        m
    };
    assert!(a.offer(&b, &plan(1.0, 1.0), || vec![1]));
    assert!(!a.offer(&b, &plan(0.0, 2.0), || vec![2]), "worse on both");
    assert!(a.offer(&b, &plan(3.0, 2.0), || vec![3]), "a trade-off");
    assert_eq!(a.entries.len(), 2);
    assert!(a.offer(&b, &plan(4.0, 0.0), || vec![4]), "beats both");
    assert_eq!(a.entries.len(), 1);
    assert_eq!(a.entries[0].assign, vec![4]);

    // Past the cap the grid coarsens instead of growing without bound.
    let mut small = Archive::new(tracked, 0.01, 5);
    for i in 0..100 {
        small.offer(&b, &plan(i as f64, i as f64), || vec![i]);
    }
    assert!(small.entries.len() <= 5 && small.eps > 0.01);
}

#[test]
fn efficiency_gap_matches_a_hand_computed_case() {
    // Two units, two districts, 100 votes each. A wins one 60-40 and loses
    // the other 30-70. A wastes 10 + 30, B wastes 40 + 20: gap (60 - 40) / 200.
    let json = serde_json::json!({
        "nodes": [
            {"id": "p", "TOTPOP": 10, "A": 60, "B": 40},
            {"id": "q", "TOTPOP": 10, "A": 30, "B": 70}
        ],
        "adjacency": [[{"id": "q"}], [{"id": "p"}]]
    });
    let cols = Columns {
        pop: "TOTPOP".into(),
        county: None,
        area: "area".into(),
        ext_perim: "boundary_perim".into(),
        shared: "shared_perim".into(),
        elections: vec![("E".into(), "A".into(), "B".into())],
    };
    let (g, notes) = io::parse_graph(&json, &cols).unwrap();
    assert!(!g.has_geometry && !notes.is_empty());
    let mut mover = Mover::new(&g);
    let plan = mover.seed(&g, 2, 0.01, 0.0, &mut Rng::new(1, 0)).unwrap();
    let s = &Scorer::new(&g, 2, 0.04).elections(&g, &plan)[0];
    assert_eq!(s.seats_a, 1);
    assert!((s.efficiency_gap - 0.1).abs() < 1e-12);
    assert!((s.vote_share_a - 0.45).abs() < 1e-12);
}

#[test]
fn loader_reads_geometry_and_rejects_disconnected_graphs() {
    let cols = Columns {
        pop: "TOTPOP".into(),
        county: Some("COUNTY".into()),
        area: "area".into(),
        ext_perim: "boundary_perim".into(),
        shared: "shared_perim".into(),
        elections: vec![],
    };
    let ok = serde_json::json!({
        "nodes": [
            {"id": 0, "TOTPOP": "5", "COUNTY": "001", "area": 2.0, "boundary_perim": 4.0},
            {"id": 1, "TOTPOP": 7, "COUNTY": "003", "area": 3.0}
        ],
        "links": [{"source": 0, "target": 1, "shared_perim": 1.5}]
    });
    let (g, _) = io::parse_graph(&ok, &cols).unwrap();
    assert!(g.has_geometry);
    assert_eq!((g.total_pop, g.n_counties, g.edges.len()), (12, 2, 1));
    assert_eq!(g.nbr_len, vec![1.5, 1.5]);
    assert_eq!(g.ext_perim, vec![4.0, 0.0]);

    let island = serde_json::json!({
        "nodes": [{"id": 0, "TOTPOP": 5, "COUNTY": 1}, {"id": 1, "TOTPOP": 7, "COUNTY": 1}],
        "adjacency": [[], []]
    });
    let err = io::parse_graph(&island, &cols).unwrap_err();
    assert!(err.contains("not connected"), "{err}");
}

#[test]
fn check_catches_broken_plans() {
    let g = Graph::grid(12, 12, 4, 3);
    let mut mover = Mover::new(&g);
    let plan = mover.seed(&g, 4, 0.05, 0.0, &mut Rng::new(2, 0)).unwrap();
    let (lo, hi) = pop_bounds(&g, 4, 0.05);
    plan.check(&g, lo, hi).unwrap();

    // Hand one node to a district it does not touch: stale totals and a broken district.
    let mut broken = plan.clone();
    let v = (0..g.n() as u32)
        .find(|&v| {
            g.neighbors(v)
                .iter()
                .all(|&u| plan.assign[u as usize] == plan.assign[v as usize])
        })
        .unwrap();
    let from = plan.assign[v as usize] as usize;
    let to = (from + 1) % 4;
    broken.assign[v as usize] = to as u16;
    broken.members[from].retain(|&x| x != v);
    broken.members[to].push(v);
    assert!(broken.check(&g, lo, hi).is_err());

    // A window the plan cannot meet.
    assert!(
        plan.check(&g, hi + 1, hi + 2)
            .unwrap_err()
            .contains("population")
    );
}

#[test]
fn seat_miss_measures_distance_to_a_seat_target() {
    // Three one-unit districts in a row; A's share is 60%, 48% and 30%.
    let json = serde_json::json!({
        "nodes": [
            {"id": "p", "TOTPOP": 10, "A": 60, "B": 40},
            {"id": "q", "TOTPOP": 10, "A": 48, "B": 52},
            {"id": "r", "TOTPOP": 10, "A": 30, "B": 70}
        ],
        "adjacency": [[{"id": "q"}], [{"id": "p"}, {"id": "r"}], [{"id": "q"}]]
    });
    let cols = Columns {
        pop: "TOTPOP".into(),
        county: None,
        area: "area".into(),
        ext_perim: "boundary_perim".into(),
        shared: "shared_perim".into(),
        elections: vec![("E".into(), "A".into(), "B".into())],
    };
    let (g, _) = io::parse_graph(&json, &cols).unwrap();
    let plan = Mover::new(&g)
        .seed(&g, 3, 0.01, 0.0, &mut Rng::new(1, 0))
        .unwrap();
    let miss = |target| {
        Scorer::new(&g, 3, 0.04)
            .with_seat_target(target)
            .elections(&g, &plan)[0]
            .seat_miss
    };
    assert_eq!(miss(None), 0.0);
    assert_eq!(miss(Some(1)), 0.0, "A already carries exactly one district");
    assert!(
        (miss(Some(2)) - 0.02).abs() < 1e-6,
        "the 48% district is 2 points short"
    );
    assert!(
        (miss(Some(3)) - 0.22).abs() < 1e-6,
        "2 points plus 20 points short"
    );
    assert!(
        (miss(Some(0)) - 0.10).abs() < 1e-6,
        "the 60% district is 10 points over"
    );

    // Shares are 60%, 48% and 30%. With a 10-point margin only the 48%
    // district is unsafe, by 3 points; with 30 points the 60% one is too, by 5.
    let unsafe_by = |margin| {
        Scorer::new(&g, 3, 0.04)
            .with_seat_margin(margin)
            .elections(&g, &plan)[0]
            .margin_miss
    };
    assert!((unsafe_by(0.10) - 0.03).abs() < 1e-12);
    assert!((unsafe_by(0.30) - (0.13 + 0.05)).abs() < 1e-12);
    assert_eq!(unsafe_by(0.0), 0.0);

    // Other shapes charge the same 3-point shortfall differently. The margin's
    // half-width is 5 points, so the seat is 0.6 of the way to tied.
    let shaped = |shape| {
        Scorer::new(&g, 3, 0.04)
            .with_seat_margin(0.10)
            .with_unsafe_shape(shape)
            .elections(&g, &plan)[0]
            .margin_miss
    };
    assert!((shaped(Shape::LinearQuadratic) - 0.03 * 1.6).abs() < 1e-12);
    assert!((shaped(Shape::Quadratic) - 0.03 * 0.6).abs() < 1e-12);
    assert!((shaped(Shape::Exponential) - 0.05 * ((1.2f64).exp() - 1.0) / 2.0).abs() < 1e-9);
    // Every shape charges nothing at the margin and grows with the shortfall;
    // with no margin at all they fall back to the plain shortfall.
    for shape in [
        Shape::Linear,
        Shape::LinearQuadratic,
        Shape::Quadratic,
        Shape::Exponential,
    ] {
        assert_eq!(shape.cost(0.0, 0.05), 0.0);
        assert!(shape.cost(0.04, 0.05) > shape.cost(0.02, 0.05));
        assert_eq!(shape.cost(0.02, 0.0), 0.02);
    }

    // With a target of two seats, the 48% district belongs on A's side, so
    // it is 7 points short of 55%, not 3 points short of 45%.
    let toward_target = Scorer::new(&g, 3, 0.04)
        .with_seat_target(Some(2))
        .elections(&g, &plan)[0]
        .margin_miss;
    assert!((toward_target - 0.07).abs() < 1e-12);
    // With a target of zero, the 60% district is 15 points above 45%, plus the 48% one, 3.
    let toward_none = Scorer::new(&g, 3, 0.04)
        .with_seat_target(Some(0))
        .elections(&g, &plan)[0]
        .margin_miss;
    assert!((toward_none - (0.15 + 0.03)).abs() < 1e-12);

    // Competitive seats: a lead under 5 points, so a share within 2.5 points
    // of even. Only the 48% district is.
    let summary = |seats: Option<usize>, close: Option<usize>| {
        Scorer::new(&g, 3, 0.04)
            .with_seat_target(seats)
            .with_competitive(close, (-0.05, 0.05))
            .elections(&g, &plan)
            .remove(0)
    };
    assert_eq!(
        summary(None, None).competitive_miss,
        0.0,
        "no goal, no miss"
    );
    assert_eq!(
        summary(None, Some(1)).competitive_miss,
        0.0,
        "exactly one seat is competitive already"
    );
    // Two wanted: the next nearest to even is the 60% district, 7.5 points outside the band.
    assert!((summary(None, Some(2)).competitive_miss - 0.075).abs() < 1e-12);
    // None wanted: the 48% district is half a point inside the band.
    assert!((summary(None, Some(0)).competitive_miss - 0.005).abs() < 1e-12);
    // A wanted competitive seat is not also asked to be safe.
    assert!((summary(None, None).margin_miss - 0.03).abs() < 1e-12);
    assert_eq!(summary(None, Some(1)).margin_miss, 0.0);

    // With a seat target the split is three-way. One A seat and one
    // competitive seat is exactly this plan: 60% for A, 48% close, 30% for B.
    let s = summary(Some(1), Some(1));
    assert_eq!(
        (s.seat_miss, s.margin_miss, s.competitive_miss),
        (0.0, 0.0, 0.0)
    );
    // Two A seats and one competitive: A's are the 60% and 48% districts,
    // so the 48% one is 2 points short of a win and 4.5 short of leaving the
    // band, and the competitive seat has to be the 30% one, 17.5 points out.
    // A seat of A's has to be won from outside the band to count, so the
    // seat requirement is missed by the 4.5, not the 2.
    let s = summary(Some(2), Some(1));
    assert!((s.seat_miss - 0.045).abs() < 1e-12);
    // With no number of competitive seats, winning is all that is asked.
    assert!((summary(Some(2), None).seat_miss - 0.02).abs() < 1e-6);
    assert!((s.competitive_miss - (0.045 + 0.175)).abs() < 1e-12);
    assert!((s.margin_miss - 0.07).abs() < 1e-12);

    // The range need not be even-handed. From a lead of 10 for A to a lead
    // of 2 for B is a share for A between 49% and 55%.
    let ranged = |seats: Option<usize>, close: Option<usize>, range: (f64, f64)| {
        Scorer::new(&g, 3, 0.04)
            .with_seat_target(seats)
            .with_competitive(close, range)
            .elections(&g, &plan)
            .remove(0)
            .competitive_miss
    };
    // One wanted: the nearest is the 48% district, a point below the range.
    assert!((ranged(None, Some(1), (-0.10, 0.02)) - 0.01).abs() < 1e-12);
    assert!((ranged(Some(1), Some(1), (-0.10, 0.02)) - 0.01).abs() < 1e-12);
    // None wanted and two seats for A: the 48% district has to leave the
    // range by its upper end, 7 points away, though the lower end is nearer.
    assert!((ranged(Some(2), Some(0), (-0.10, 0.02)) - 0.07).abs() < 1e-12);
    assert_eq!(ranged(None, Some(0), (-0.10, 0.02)), 0.0);
    // A range wholly on B's side, leads of 2 to 10: shares from 45% to 49%.
    // The 48% district is inside it, a point from the nearer end.
    assert_eq!(ranged(None, Some(1), (0.02, 0.10)), 0.0);
    assert!((ranged(None, Some(0), (0.02, 0.10)) - 0.01).abs() < 1e-12);
}

#[test]
fn a_competitive_seats_goal_pulls_plans_toward_that_many_close_seats() {
    use redistrict::score::COMPETITIVE_MISS;
    let g = Graph::grid(24, 24, 6, 3);
    let mut cfg = config(
        6,
        Strategy::Anneal {
            beta0: 0.5,
            beta1: 20.0,
        },
    );
    cfg.steps = 4000;
    cfg.competitive_target = Some(2);
    cfg.competitive_range = (-0.04, 0.04);
    cfg.tracked = [false; NM];
    cfg.tracked[COMPETITIVE_MISS] = true;
    let baseline = search::baseline(&g, &cfg, 800, &SharedStart::new()).unwrap();
    assert!(
        baseline.varies(COMPETITIVE_MISS),
        "random plans should differ on this"
    );
    let typical = baseline.mean[COMPETITIVE_MISS];
    let mut weights = [0.0; NM];
    weights[COMPETITIVE_MISS] = 1.0;
    let obj = Objective {
        weights,
        limits: vec![],
        baseline,
    };
    let results = search::run(&g, &cfg, &obj, &SharedStart::new(), |_| {}).unwrap();
    let r = results
        .iter()
        .min_by(|x, y| x.metrics[COMPETITIVE_MISS].total_cmp(&y.metrics[COMPETITIVE_MISS]))
        .unwrap();
    let miss = r.metrics[COMPETITIVE_MISS];
    assert!(
        miss < 0.2 * typical,
        "best plan misses by {miss}, typical is {typical}"
    );
    // A miss of zero has to mean what it says: exactly two seats inside the band.
    let close = r.best.stats.iter().filter(|s| {
        let [a, b] = s.votes[0];
        ((a - b) / (a + b)).abs() < cfg.competitive_range.1
    });
    println!(
        "competitive miss {miss} (typical {typical}), seats inside the band: {}",
        close.clone().count()
    );
    if miss == 0.0 {
        assert_eq!(close.count(), 2);
    }
}

#[test]
fn seat_targets_are_reached_in_both_directions() {
    use redistrict::score::SEAT_MISS;
    let g = Graph::grid(24, 24, 6, 3);
    for strategy in [
        Strategy::Bursts { len: 10 },
        Strategy::Anneal {
            beta0: 0.5,
            beta1: 20.0,
        },
    ] {
        for target in [1, 4] {
            let mut cfg = config(6, strategy);
            cfg.steps = 6000;
            cfg.polish = 0;
            cfg.seat_target = Some(target);
            let mut obj = objective(&g, &cfg);
            obj.limits.push(Limit {
                metric: SEAT_MISS,
                upper: true,
                value: 0.0,
            });
            let scorer = Scorer::new(&g, cfg.k, cfg.swing);
            let results = search::run(&g, &cfg, &obj, &SharedStart::new(), |_| {}).unwrap();
            let met = results.iter().filter(|r| r.fitness.feasible()).count();
            assert!(
                met >= 2,
                "{strategy:?} met target {target} in only {met} of 3 chains"
            );
            for r in results.iter().filter(|r| r.fitness.feasible()) {
                for e in scorer.elections(&g, &r.best) {
                    assert_eq!(e.seats_a, target, "{strategy:?}, election {}", e.name);
                }
            }
        }
    }
}
