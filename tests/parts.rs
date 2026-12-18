//! Units drawn as several parts that do not touch: a district must hold
//! together on the map, through borders, and not through such a unit.

use redistrict::graph::{Election, Graph, NodeData, PartData};
use redistrict::moves::{MoveParams, Mover};
use redistrict::plan::{Plan, StatScratch, pop_bounds};
use redistrict::rng::Rng;
use redistrict::score::{NM, Objective, POLSBY_POPPER, Shape};
use redistrict::search::{self, SearchConfig, SharedStart, Strategy};

/// A grid in which each pair of cells given is one unit in two parts: the
/// first cell keeps its place in the list and gains the second as part 1.
fn grid_with_split_units(w: usize, h: usize, seed: u64, pairs: &[(usize, usize)]) -> Graph {
    let g = Graph::grid(w, h, 5, seed);
    let n = g.n();
    // Where each cell ends up: (unit, part).
    let mut home: Vec<(u32, u32)> = vec![(u32::MAX, 0); n];
    let absorbed: Vec<usize> = pairs.iter().map(|p| p.1).collect();
    let mut next = 0;
    for (v, slot) in home.iter_mut().enumerate() {
        if !absorbed.contains(&v) {
            *slot = (next, 0);
            next += 1;
        }
    }
    for &(a, b) in pairs {
        assert!(!absorbed.contains(&a) && a != b);
        home[b] = (home[a].0, 1);
    }
    let units = next as usize;
    let mut data = NodeData {
        ids: vec![String::new(); units],
        pop: vec![0; units],
        area: vec![0.0; units],
        ext_perim: vec![0.0; units],
        county: vec![0; units],
        elections: g
            .elections
            .iter()
            .map(|e| Election {
                name: e.name.clone(),
                a: vec![0.0; units],
                b: vec![0.0; units],
            })
            .collect(),
        has_geometry: true,
    };
    let mut count = vec![1u32; units];
    for v in 0..n {
        let (u, part) = home[v];
        let u = u as usize;
        if part == 0 {
            data.ids[u] = g.ids[v].clone();
            data.county[u] = g.county[v];
        } else {
            count[u] = 2;
        }
        data.pop[u] += g.pop[v];
        data.area[u] += g.area[v];
        data.ext_perim[u] += g.ext_perim[v];
        for (e, from) in data.elections.iter_mut().zip(&g.elections) {
            e.a[u] += from.a[v];
            e.b[u] += from.b[v];
        }
    }
    let mut edges = Vec::new();
    let mut joins = Vec::new();
    for &(a, b) in &g.edges {
        let ((u, pu), (v, pv)) = (home[a as usize], home[b as usize]);
        if u == v {
            continue; // the two cells of a pair happened to touch
        }
        edges.push((u, v, 1.0));
        if count[u as usize] > 1 || count[v as usize] > 1 {
            joins.push((u, pu, v, pv));
        }
    }
    Graph::build_parts(data, edges, Some(PartData { count, joins })).unwrap()
}

/// Pairs of cells on a `w` by `h` grid that do not touch but lie close by,
/// as the parts of a real precinct do: two to four steps apart.
fn far_pairs(w: usize, h: usize, how_many: usize) -> Vec<(usize, usize)> {
    let mut rng = Rng::new(11, 0);
    let mut used = vec![false; w * h];
    let mut out = Vec::new();
    while out.len() < how_many {
        let (a, b) = (rng.below(w * h), rng.below(w * h));
        let apart = (a % w).abs_diff(b % w) + (a / w).abs_diff(b / w);
        if used[a] || used[b] || !(2..=4).contains(&apart) {
            continue;
        }
        used[a] = true;
        used[b] = true;
        out.push((a, b));
    }
    out
}

fn config(k: usize) -> SearchConfig {
    let mut tracked = [false; NM];
    tracked[POLSBY_POPPER] = true;
    SearchConfig {
        k,
        tol: 0.05,
        county_bias: 0.0,
        swing: 0.04,
        seat_target: None,
        seat_margin: 0.10,
        competitive_target: None,
        competitive_range: (-0.05, 0.05),
        unsafe_shape: Shape::Linear,
        steps: 800,
        chains: 3,
        seed: 7,
        strategy: Strategy::Anneal {
            beta0: 0.5,
            beta1: 20.0,
        },
        polish: 300,
        tracked,
        archive_eps: 0.25,
        archive_cap: 50,
    }
}

#[test]
fn the_checker_refuses_a_district_held_together_by_a_unit_in_two_places() {
    // Cells 0..=5 in a row; cell 0 and cell 5 are one unit, X, in two parts.
    // Units after that: X = 0, then cells 1, 2, 3, 4 as units 1, 2, 3, 4.
    let g = grid_with_split_units(6, 1, 1, &[(0, 5)]);
    assert_eq!(g.n(), 5);
    let parts = g.parts.as_ref().unwrap();
    assert_eq!(parts.count(0), 2);
    let (lo, hi) = (0, u64::MAX);
    let plan = |assign: Vec<u16>| Plan::from_assignment(&g, 2, assign, &mut StatScratch::new(&g));
    // X with unit 1: its far part is stranded beside unit 4.
    let err = plan(vec![0, 0, 1, 1, 1]).check(&g, lo, hi).unwrap_err();
    assert!(err.contains("not connected"), "{err}");
    // X with units 1 and 4 only: both parts border the district, but the
    // district is two pieces on the map, and only X made it look like one.
    let err = plan(vec![0, 0, 1, 1, 0]).check(&g, lo, hi).unwrap_err();
    assert!(err.contains("not connected"), "{err}");
    // X alone cannot be a district at all, and nor can any district that
    // does not run the whole way between its parts.
    assert!(plan(vec![0, 1, 1, 1, 1]).check(&g, lo, hi).is_err());
}

#[test]
fn every_kind_of_move_keeps_districts_whole_on_the_map() {
    let (w, h) = (24, 20);
    let g = grid_with_split_units(w, h, 2, &far_pairs(w, h, 30));
    assert!(g.parts.is_some());
    let k = 8;
    let mut mover = Mover::new(&g);
    for (seed, tol) in [(1, 0.05), (2, 0.02), (3, 0.01)] {
        let params = MoveParams::new(&g, k, tol, 0.0);
        let mut rng = Rng::new(seed, 0);
        let mut plan = mover.seed(&g, k, tol, 0.0, &mut rng).unwrap();
        plan.check(&g, params.lo, params.hi).unwrap();
        let (mut recoms, mut flips) = (0, 0);
        for i in 0..4000 {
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
                if i % 20 < 2 {
                    plan.check(&g, params.lo, params.hi).unwrap();
                }
            }
        }
        plan.check(&g, params.lo, params.hi).unwrap();
        // Few single-unit moves fit a narrow population range, split units
        // or not; enough of each kind must have been tried and checked.
        assert!(recoms > 200 && flips > 50, "{recoms} recoms, {flips} flips");
    }
    // The builders that take over where the quick one fails.
    for seed in 0..4 {
        let tol = 0.004;
        let (lo, hi) = pop_bounds(&g, 24, tol);
        let plan = mover
            .seed_hard(&g, 24, tol, 0.0, &mut Rng::new(seed, 0))
            .unwrap();
        plan.check(&g, lo, hi).unwrap();
        if let Some(plan) = mover.seed_sturdy(&g, 24, tol, 0.0, &mut Rng::new(seed, 1)) {
            plan.check(&g, lo, hi).unwrap();
        }
        let loose = mover
            .seed_sturdy(&g, 24, 0.05, 0.0, &mut Rng::new(seed, 2))
            .unwrap();
        if let Ok(plan) = mover.tighten(&g, loose, tol, 0.0, &mut Rng::new(seed, 3)) {
            plan.check(&g, lo, hi).unwrap();
        }
    }
}

#[test]
fn a_search_over_split_units_is_legal_and_repeatable() {
    let (w, h) = (24, 20);
    let g = grid_with_split_units(w, h, 2, &far_pairs(w, h, 30));
    let cfg = config(8);
    let shared = SharedStart::new();
    let baseline = search::baseline(&g, &cfg, 800, &shared).unwrap();
    let mut weights = [0.0; NM];
    weights[POLSBY_POPPER] = 1.0;
    let obj = Objective {
        weights,
        limits: vec![],
        baseline,
    };
    let (lo, hi) = pop_bounds(&g, cfg.k, cfg.tol);
    let first = search::run(&g, &cfg, &obj, &shared, |_| {}).unwrap();
    for r in &first {
        r.best.check(&g, lo, hi).unwrap();
    }
    let again = search::run(&g, &cfg, &obj, &SharedStart::new(), |_| {}).unwrap();
    for (a, b) in first.iter().zip(&again) {
        assert_eq!(a.best.assign, b.best.assign);
    }
}

#[test]
fn a_packed_graph_keeps_its_parts() {
    let g = grid_with_split_units(12, 10, 3, &far_pairs(12, 10, 8));
    let bytes = g.to_bytes();
    assert!(bytes.starts_with(b"RDG2"));
    let back = Graph::from_bytes(&bytes).unwrap();
    let (a, b) = (g.parts.as_ref().unwrap(), back.parts.as_ref().unwrap());
    assert_eq!(
        (&a.first, &a.unit, &a.offsets, &a.nbrs),
        (&b.first, &b.unit, &b.offsets, &b.nbrs)
    );
    assert_eq!(back.to_bytes(), bytes);
    // A graph with no such units is written as before.
    assert!(Graph::grid(6, 6, 2, 1).to_bytes().starts_with(b"RDG1"));

    // A part with no border of its own cannot be placed, and is refused.
    let lonely = PartData {
        count: vec![2, 1],
        joins: vec![(0, 0, 1, 0)],
    };
    let data = NodeData {
        ids: vec!["a".into(), "b".into()],
        pop: vec![1, 1],
        area: vec![1.0; 2],
        ext_perim: vec![1.0; 2],
        county: vec![0; 2],
        elections: vec![],
        has_geometry: true,
    };
    let err = Graph::build_parts(data, vec![(0, 1, 1.0)], Some(lonely)).unwrap_err();
    assert!(err.contains("parts"), "{err}");
}
