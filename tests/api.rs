//! The pieces the web build relies on: the packed graph format, the shared
//! settings record, and chains that can be advanced a little at a time.

use redistrict::api::{self, Settings};
use redistrict::graph::Graph;
use redistrict::score::{COMPETITIVE_MISS, COUNTY_SPLITS, CUT_EDGES, NM, POLSBY_POPPER, SEAT_MISS};
use redistrict::search::{self, BaselineRun, BaselineStage, ChainRun, SharedStart, Strategy};
use std::sync::atomic::{AtomicUsize, Ordering};

fn settings(json: &str) -> Settings {
    Settings::from_json(json).unwrap()
}

/// Run every chain to the end, `chunk` steps per call, and return each best plan.
fn plans(g: &Graph, s: &Settings, chunk: u64) -> Vec<Vec<u16>> {
    let cfg = s.search_config(g).unwrap();
    let obj = s
        .objective(
            g,
            search::baseline(g, &cfg, s.baseline_steps, &SharedStart::new()).unwrap(),
        )
        .unwrap();
    (0..cfg.chains)
        .map(|c| {
            let mut run = ChainRun::new(g, &cfg, &obj, c, &SharedStart::new()).unwrap();
            while !run.advance(chunk) {}
            assert!(run.is_done());
            assert_eq!(run.progress().0, run.progress().1);
            run.best().0.assign.clone()
        })
        .collect()
}

const SEARCH: &str = r#"{"districts": 5, "tol": 0.03, "steps": 1200, "chains": 2, "seed": 4,
    "baseline_steps": 600, "polish": 200, "weights": {"cut_edges": 1, "county_splits": 0.5}}"#;

#[test]
fn a_packed_graph_reads_back_identically_and_searches_the_same() {
    let g = Graph::grid(20, 16, 4, 9);
    let bytes = g.to_bytes();
    assert!(Graph::is_packed(&bytes));
    let back = Graph::from_bytes(&bytes).unwrap();
    assert_eq!(back.to_bytes(), bytes);
    assert_eq!(
        (back.n(), back.edges.len(), back.total_pop, back.n_counties),
        (g.n(), g.edges.len(), g.total_pop, g.n_counties)
    );
    assert_eq!(back.ids, g.ids);
    assert_eq!(back.elections.len(), g.elections.len());
    let s = settings(SEARCH);
    assert_eq!(plans(&g, &s, u64::MAX), plans(&back, &s, u64::MAX));
}

#[test]
fn damaged_packed_graphs_are_rejected_not_misread() {
    let bytes = Graph::grid(6, 5, 2, 1).to_bytes();
    assert!(Graph::from_bytes(b"{\"nodes\": []}").is_err());
    assert!(Graph::from_bytes(&bytes[..4]).is_err());
    for cut in [bytes.len() - 1, bytes.len() / 2, 20] {
        assert!(
            Graph::from_bytes(&bytes[..cut]).is_err(),
            "accepted a file cut to {cut} bytes"
        );
    }
    // A claimed size far beyond the file must fail cleanly, not allocate.
    let mut huge = bytes.clone();
    huge[4..8].copy_from_slice(&u32::MAX.to_le_bytes());
    assert!(Graph::from_bytes(&huge).is_err());
}

#[test]
fn stepping_in_small_pieces_changes_nothing() {
    let g = Graph::grid(18, 14, 4, 3);
    for strategy in ["bursts", "anneal"] {
        let mut s = settings(SEARCH);
        s.strategy = strategy.into();
        let whole = plans(&g, &s, u64::MAX);
        assert_eq!(whole, plans(&g, &s, 1), "{strategy}, one step at a time");
        assert_eq!(whole, plans(&g, &s, 137), "{strategy}, 137 steps at a time");
    }
}

#[test]
fn settings_fill_in_defaults_and_refuse_what_they_do_not_know() {
    let g = Graph::grid(12, 12, 4, 2);
    let s = settings(r#"{"districts": 4}"#);
    let cfg = s.search_config(&g).unwrap();
    assert_eq!((cfg.k, cfg.steps, cfg.chains, cfg.seed), (4, 20_000, 8, 1));
    assert!(matches!(cfg.strategy, Strategy::Bursts { len: 10 }));
    assert!(
        (cfg.seat_margin - 0.10).abs() < 1e-12,
        "margin is given in points, stored as a share"
    );
    // With no weights, compactness alone: by shape if the graph has shapes,
    // by cut edges if it does not.
    let only = |g: &Graph| {
        let w = s.weight_vector(g).unwrap();
        (0..NM).filter(|&i| w[i] > 0.0).collect::<Vec<_>>()
    };
    assert_eq!(only(&g), vec![POLSBY_POPPER]);
    let mut bare = Graph::from_bytes(&g.to_bytes()).unwrap();
    bare.has_geometry = false;
    assert_eq!(only(&bare), vec![CUT_EDGES]);

    let s = settings(
        r#"{"districts": 4, "target_seats": 3, "limits": ["county_splits<=6"], "strategy": "anneal", "beta": [1, 30]}"#,
    );
    assert!(
        matches!(s.search_config(&g).unwrap().strategy, Strategy::Anneal { beta0, beta1 } if beta0 == 1.0 && beta1 == 30.0)
    );
    let cfg = s.search_config(&g).unwrap();
    let obj = s
        .objective(
            &g,
            search::baseline(&g, &cfg, 300, &SharedStart::new()).unwrap(),
        )
        .unwrap();
    assert_eq!(
        obj.limits.iter().map(|l| l.metric).collect::<Vec<_>>(),
        vec![COUNTY_SPLITS, SEAT_MISS]
    );

    let s = settings(
        r#"{"districts": 4, "target_seats": 2, "competitive_seats": 2, "competitive_margin": 6}"#,
    );
    let cfg = s.search_config(&g).unwrap();
    assert_eq!(cfg.competitive_target, Some(2));
    assert!((cfg.competitive_range.0 + 0.06).abs() < 1e-12);
    assert!((cfg.competitive_range.1 - 0.06).abs() < 1e-12);
    // A range of its own: from a lead of 3 for the first party to 7 for the second.
    let s = settings(r#"{"districts": 4, "competitive_seats": 1, "competitive_range": [-3, 7]}"#);
    let cfg = s.search_config(&g).unwrap();
    assert!((cfg.competitive_range.0 + 0.03).abs() < 1e-12);
    assert!((cfg.competitive_range.1 - 0.07).abs() < 1e-12);
    // A number of competitive seats is a requirement, as a seat target is.
    let obj = s
        .objective(
            &g,
            search::baseline(&g, &cfg, 300, &SharedStart::new()).unwrap(),
        )
        .unwrap();
    assert_eq!(
        obj.limits.iter().map(|l| l.metric).collect::<Vec<_>>(),
        vec![COMPETITIVE_MISS]
    );

    for bad in [
        r#"{"districts": 4, "stepz": 10}"#,
        r#"{"districts": 4, "unsafe_shape": "cubic"}"#,
        r#"{"districts": 4, "weights": {"prettiness": 1}}"#,
        r#"{"districts": 4, "weights": {"cut_edges": -1}}"#,
        r#"{"districts": 4, "strategy": "genetic"}"#,
        r#"{"districts": 4, "target_seats": 5}"#,
        r#"{"districts": 4, "competitive_seats": 5}"#,
        r#"{"districts": 4, "target_seats": 3, "competitive_seats": 2}"#,
        r#"{"districts": 4, "competitive_margin": 100}"#,
        r#"{"districts": 4, "competitive_range": [5, -5]}"#,
        r#"{"districts": 4, "competitive_range": [-100, 5]}"#,
        r#"{"districts": 4, "tol": 0}"#,
        r#"{}"#,
    ] {
        let outcome = Settings::from_json(bad).and_then(|s| s.search_config(&g).map(|_| ()));
        assert!(outcome.is_err(), "accepted {bad}");
    }
}

#[test]
fn elections_can_be_narrowed_by_name() {
    let mut g = Graph::grid(10, 10, 5, 5);
    let names: Vec<String> = g.elections.iter().map(|e| e.name.clone()).collect();
    assert!(!names.is_empty());
    assert!(g.keep_elections(&["no such contest".to_string()]).is_err());
    assert_eq!(
        g.elections.len(),
        names.len(),
        "a failed pick must leave the graph alone"
    );
    g.keep_elections(&names[..1]).unwrap();
    assert_eq!(g.elections.len(), 1);
    let info: serde_json::Value = serde_json::from_str(&api::graph_info(&g)).unwrap();
    assert_eq!(info["elections"], serde_json::json!([names[0]]));
    assert_eq!(info["units"], 100);
}

#[test]
fn a_hard_starting_plan_passes_from_the_baseline_to_the_chains() {
    let g = Graph::grid(60, 40, 5, 3);
    let s = settings(
        r#"{"districts": 60, "tol": 0.002, "steps": 40, "chains": 2, "seed": 4, "polish": 0, "baseline_steps": 400}"#,
    );
    let cfg = s.search_config(&g).unwrap();
    let text = api::measure(&g, &cfg, s.baseline_steps).unwrap();
    let (baseline, shared) = api::measured(&g, &cfg, &text).unwrap();
    assert!(
        matches!(shared.get(), Some(Ok(_))),
        "the quick builder started a plan here, so nothing was passed on"
    );
    let obj = s.objective(&g, baseline).unwrap();
    let best = |shared: &SharedStart, chain| {
        let mut run = ChainRun::new(&g, &cfg, &obj, chain, shared).unwrap();
        while !run.advance(10) {}
        run.best().0.assign.clone()
    };
    // A chain handed the plan ends where one that builds it again does.
    for chain in 0..2 {
        assert_eq!(best(&shared, chain), best(&SharedStart::new(), chain));
    }
    assert_ne!(best(&shared, 0), best(&shared, 1));

    // A plan that does not belong to this map is refused, not run.
    let mut wrong: serde_json::Value = serde_json::from_str(&text).unwrap();
    wrong["start"][0] = serde_json::json!(60);
    assert!(api::measured(&g, &cfg, &wrong.to_string()).is_err());
    wrong["start"] = serde_json::json!(vec![0; g.n()]);
    assert!(api::measured(&g, &cfg, &wrong.to_string()).is_err());
    // Where the quick builder works, the baseline carries no plan.
    let easy = settings(SEARCH);
    let small = Graph::grid(14, 12, 4, 6);
    let cfg = easy.search_config(&small).unwrap();
    let text = api::measure(&small, &cfg, 400).unwrap();
    assert!(!text.contains("start"));
    assert!(
        api::measured(&small, &cfg, &text)
            .unwrap()
            .1
            .get()
            .is_none()
    );
}

#[test]
fn a_baseline_taken_in_pieces_is_the_same_baseline() {
    let hard = r#"{"districts": 60, "tol": 0.002, "steps": 40, "chains": 2, "seed": 4, "baseline_steps": 400}"#;
    for (g, json, needs_hard_plan) in [
        (Graph::grid(14, 12, 4, 6), SEARCH, false),
        (Graph::grid(60, 40, 5, 3), hard, true),
    ] {
        let s = settings(json);
        let cfg = s.search_config(&g).unwrap();
        let whole = api::measure(&g, &cfg, s.baseline_steps).unwrap();
        for chunk in [1, 7, 5000] {
            let mut run = BaselineRun::new(&g, &cfg, s.baseline_steps);
            let (mut built, mut last) = (false, 0.0);
            while !run.advance(chunk).unwrap() {
                // The bar never runs backwards within a stage.
                match run.stage() {
                    BaselineStage::Building(f) => {
                        assert!((0.0..=1.0).contains(&f));
                        built = true;
                    }
                    BaselineStage::Measuring(f) => {
                        assert!((last..=1.0).contains(&f), "{f} after {last}");
                        last = f;
                    }
                }
            }
            assert!(run.is_done());
            assert_eq!(run.stage(), BaselineStage::Measuring(1.0));
            // Only a map that needs the hard builder shows that stage.
            assert!(!built || needs_hard_plan);
            let (baseline, shared) = run.finish();
            assert_eq!(shared.get().is_some(), needs_hard_plan);
            assert_eq!(api::measured_text(baseline, shared).unwrap(), whole);
        }
    }
    // A watched run reports from inside its slow calls, and is not changed
    // by being watched.
    static TOLD: AtomicUsize = AtomicUsize::new(0);
    fn tell(stage: BaselineStage) {
        assert!(matches!(stage, BaselineStage::Building(f) if (0.0..=1.0).contains(&f)));
        TOLD.fetch_add(1, Ordering::Relaxed);
    }
    let g = Graph::grid(60, 40, 5, 3);
    let s = settings(r#"{"districts": 60, "tol": 0.002, "seed": 4, "baseline_steps": 80}"#);
    let cfg = s.search_config(&g).unwrap();
    let mut watched = BaselineRun::new(&g, &cfg, s.baseline_steps);
    watched.watch(10_000, tell);
    assert_eq!(watched.stage(), BaselineStage::Building(0.0));
    while !watched.advance(20).unwrap() {}
    assert!(TOLD.load(Ordering::Relaxed) > 0, "nothing was reported");
    let (baseline, shared) = watched.finish();
    assert_eq!(
        api::measured_text(baseline, shared).unwrap(),
        api::measure(&g, &cfg, s.baseline_steps).unwrap()
    );

    // A request that cannot be met fails with the same message either way.
    let tiny = Graph::grid(6, 6, 2, 1);
    let s = settings(r#"{"districts": 12, "tol": 0.0001, "baseline_steps": 80}"#);
    let cfg = s.search_config(&tiny).unwrap();
    let whole = api::measure(&tiny, &cfg, 80).unwrap_err();
    let mut run = BaselineRun::new(&tiny, &cfg, 80);
    let pieces = loop {
        match run.advance(5) {
            Ok(false) => {}
            Ok(true) => panic!("a plan was found"),
            Err(e) => break e,
        }
    };
    assert_eq!(pieces, whole);
    assert!(whole.contains("closest plan found"), "{whole}");
}

#[test]
fn status_reports_the_plan_it_describes() {
    let g = Graph::grid(14, 12, 4, 6);
    let s = settings(SEARCH);
    let cfg = s.search_config(&g).unwrap();
    let obj = s
        .objective(
            &g,
            search::baseline(&g, &cfg, 400, &SharedStart::new()).unwrap(),
        )
        .unwrap();
    let mut run = ChainRun::new(&g, &cfg, &obj, 0, &SharedStart::new()).unwrap();
    run.advance(300);
    let status: serde_json::Value = serde_json::from_str(&api::chain_status(&g, &run)).unwrap();
    assert_eq!(status["step"], 300);
    assert_eq!(status["done"], false);
    let (plan, _, fit) = run.best();
    assert_eq!(status["reward"].as_f64().unwrap(), fit.reward);
    let pops: u64 = status["districts"]
        .as_array()
        .unwrap()
        .iter()
        .map(|d| d["population"].as_u64().unwrap())
        .sum();
    assert_eq!(pops, g.total_pop);
    assert_eq!(status["districts"].as_array().unwrap().len(), plan.k);
    // Counting a contest again from the plan gives what the search kept track of.
    let name = &g.elections[0].name;
    let tally: serde_json::Value =
        serde_json::from_str(&api::tally(&g, &plan.assign, name).unwrap()).unwrap();
    for (d, counted) in tally["districts"].as_array().unwrap().iter().enumerate() {
        for side in 0..2 {
            let kept = status["districts"][d]["votes"][0][side].as_f64().unwrap();
            assert!((counted[side].as_f64().unwrap() - kept).abs() < 1e-6 * kept.max(1.0));
        }
    }
    assert_eq!(tally["seats_a"], status["elections"][0]["seats_a"]);
    assert!(api::tally(&g, &plan.assign, "no such contest").is_err());
    assert!(api::tally(&g, &plan.assign[1..], name).is_err());
    assert_eq!(api::plan_hash(&plan.assign).len(), 16);
    assert_ne!(api::plan_hash(&[0, 1, 1]), api::plan_hash(&[1, 0, 1]));
}
