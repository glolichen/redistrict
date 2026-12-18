use redistrict::io::{self, Columns};
use redistrict::moves::Mover;
use redistrict::plan::{Plan, StatScratch, pop_bounds};
use redistrict::prep::{self, Around, Land, Roads, Shape};
use redistrict::rng::Rng;
use serde_json::{Value, json};
use std::collections::HashSet;
use std::path::PathBuf;

// At 40 degrees north, 0.01 degrees is about 853.94 m east-west and 1110.35 m north-south.
const EW: f64 = 853.94;
const NS: f64 = 1110.35;

fn corner(cx: i32, cy: i32) -> Value {
    json!([-74.0 + 0.01 * cx as f64, 40.0 + 0.01 * cy as f64])
}

/// A closed rectangle of grid cells, from (x0, y0) to (x1, y1).
fn rect(x0: i32, y0: i32, x1: i32, y1: i32) -> Value {
    json!([
        corner(x0, y0),
        corner(x1, y0),
        corner(x1, y1),
        corner(x0, y1),
        corner(x0, y0)
    ])
}

fn feature(id: &str, geometry: Value) -> Value {
    json!({"type": "Feature", "properties": {"id": id}, "geometry": geometry})
}

fn cell(id: &str, cx: i32, cy: i32) -> Value {
    feature(
        id,
        json!({"type": "Polygon", "coordinates": [rect(cx, cy, cx + 1, cy + 1)]}),
    )
}

fn shapes(features: Vec<Value>) -> Vec<Shape> {
    prep::read_shapes(
        &json!({"type": "FeatureCollection", "features": features}),
        "id",
    )
    .unwrap()
}

fn close(got: f64, want: f64) -> bool {
    (got - want).abs() <= 1e-3 * want.abs().max(1.0)
}

/// A 3 by 2 mainland, a half-cell island two cells east, a two-cell island two cells north.
fn coast_map() -> Vec<Shape> {
    let mut f = Vec::new();
    for cy in 0..2 {
        for cx in 0..3 {
            f.push(cell(&format!("m{cx}{cy}"), cx, cy));
        }
    }
    // Half a cell tall and level with the middle of row 1, so that m21's
    // east edge is strictly the nearest piece of mainland.
    let (w, e, lo, hi) = (-74.0 + 0.05, -74.0 + 0.06, 40.0125, 40.0175);
    f.push(feature(
        "east",
        json!({"type": "Polygon", "coordinates": [[[w, lo], [e, lo], [e, hi], [w, hi], [w, lo]]]}),
    ));
    f.push(cell("north_a", 0, 4));
    f.push(cell("north_b", 1, 4));
    shapes(f)
}

#[test]
fn borders_areas_and_outlines_come_out_in_metres() {
    let s = coast_map();
    let b = prep::build(&s);
    let at = |id: &str| s.iter().position(|x| x.id == id).unwrap() as u32;
    let border = |u: &str, v: &str| {
        let (u, v) = (at(u).min(at(v)), at(u).max(at(v)));
        b.edges.iter().find(|e| (e.0, e.1) == (u, v)).map(|e| e.2)
    };
    // Side by side cells share a north-south edge; stacked cells an east-west one.
    assert!(close(border("m00", "m10").unwrap(), NS));
    assert!(close(border("m00", "m01").unwrap(), EW));
    // Cells that only meet at a corner are not neighbors.
    assert!(border("m00", "m11").is_none());
    for (i, a) in b.area.iter().enumerate() {
        let want = if s[i].id == "east" {
            0.5 * EW * NS
        } else {
            EW * NS
        };
        assert!(close(*a, want), "area {a}");
    }
    // A corner cell has two outside edges, a middle cell one.
    assert!(close(b.ext_perim[at("m00") as usize], EW + NS));
    assert!(close(b.ext_perim[at("m10") as usize], EW));
    assert!(close(b.ext_perim[at("east") as usize], 2.0 * EW + NS));
    assert_eq!(b.overlaps, 0);
    // 7 borders inside the mainland, 1 inside the northern island, 2 links.
    assert_eq!(b.edges.len(), 7 + 1 + 2);
}

#[test]
fn islands_attach_to_the_nearest_mainland_precinct() {
    let s = coast_map();
    let b = prep::build(&s);
    let name = |i: u32| s[i as usize].id.as_str();
    assert_eq!(b.links.len(), 2);

    let east = b.links.iter().find(|l| name(l.island) == "east").unwrap();
    assert_eq!((name(east.mainland), east.units), ("m21", 1));
    assert!(close(east.meters, 2.0 * EW), "{}", east.meters);

    let north = b
        .links
        .iter()
        .find(|l| name(l.island).starts_with("north"))
        .unwrap();
    assert_eq!(north.units, 2);
    assert!(["m01", "m11"].contains(&name(north.mainland)));
    assert!(close(north.meters, 2.0 * NS), "{}", north.meters);

    // A link has no shared border, so it adds nothing to any perimeter.
    for l in &b.links {
        let (u, v) = (l.island.min(l.mainland), l.island.max(l.mainland));
        assert_eq!(
            b.edges.iter().find(|e| (e.0, e.1) == (u, v)).unwrap().2,
            0.0
        );
    }
}

#[test]
fn a_chain_of_islands_links_island_to_island() {
    // Mainland cell at x=0, then islands at x=2 and x=4 on the same row. The
    // far island is 1 cell from the near island but 3 from the mainland.
    let s = shapes(vec![
        cell("main_a", -1, 0),
        cell("main_b", 0, 0),
        cell("near", 2, 0),
        cell("far", 4, 0),
    ]);
    let b = prep::build(&s);
    let name = |i: u32| s[i as usize].id.as_str();
    let got: Vec<(&str, &str)> = b
        .links
        .iter()
        .map(|l| (name(l.island), name(l.mainland)))
        .collect();
    assert_eq!(got, vec![("near", "main_b"), ("far", "near")]);
    assert!(close(b.links[1].meters, EW), "{}", b.links[1].meters);
}

#[test]
fn islands_across_the_date_line_are_still_neighbors() {
    // Two cells just west of 180 degrees, and an island just east of it at
    // longitude -179.98. Taken at face value those are 360 degrees apart.
    let square = |id: &str, w: f64, e: f64| {
        feature(
            id,
            json!({"type": "Polygon", "coordinates": [[[w, 52.0], [e, 52.0], [e, 52.01], [w, 52.01], [w, 52.0]]]}),
        )
    };
    let s = shapes(vec![
        square("a", 179.97, 179.98),
        square("b", 179.98, 179.99),
        square("island", -179.99, -179.98),
    ]);
    let b = prep::build(&s);
    assert_eq!(b.links.len(), 1);
    let l = &b.links[0];
    assert_eq!(
        (
            s[l.island as usize].id.as_str(),
            s[l.mainland as usize].id.as_str()
        ),
        ("island", "b")
    );
    // 0.02 degrees of longitude at 52 north is about 1.37 km.
    assert!((1300.0..1450.0).contains(&l.meters), "{}", l.meters);
}

#[test]
fn holes_and_multi_part_shapes_are_handled() {
    // "ring" is a 3x3 block with the middle cell cut out; "core" fills the hole.
    // "pair" is one precinct made of two cells that touch each other.
    let s = shapes(vec![
        feature(
            "ring",
            json!({"type": "Polygon", "coordinates": [rect(0, 0, 3, 3), rect(1, 1, 2, 2)]}),
        ),
        cell("core", 1, 1),
        feature(
            "pair",
            json!({"type": "MultiPolygon", "coordinates": [[rect(10, 0, 11, 1)], [rect(11, 0, 12, 1)]]}),
        ),
    ]);
    let b = prep::build(&s);
    assert!(close(b.area[0], 8.0 * EW * NS));
    assert!(close(b.area[1], EW * NS));
    assert!(close(b.area[2], 2.0 * EW * NS));
    // The core is surrounded: all of its outline is shared, none is outside.
    assert_eq!(b.ext_perim[1], 0.0);
    let core = b.edges.iter().find(|e| (e.0, e.1) == (0, 1)).unwrap();
    assert!(close(core.2, 2.0 * (EW + NS)));
    assert!(close(b.ext_perim[0], 6.0 * (EW + NS)));
    // The seam between the pair's two parts is inside the precinct, not outline.
    assert!(
        close(b.ext_perim[2], 4.0 * EW + 2.0 * NS),
        "{}",
        b.ext_perim[2]
    );
    assert_eq!(b.links.len(), 1, "the pair is an island");
}

fn write_tmp(name: &str, text: &str) -> PathBuf {
    let p = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join(name);
    std::fs::write(&p, text).unwrap();
    p
}

#[test]
fn tables_join_by_id_and_the_result_can_be_districted() {
    let s = coast_map();
    let b = prep::build(&s);
    let mut csv = String::from("GEOID,Name,POP,DEM,REP,Region\n");
    for (i, sh) in s.iter().enumerate() {
        csv += &format!(
            "{},\"Ward {i}, east side\",{},{},{}.5,R{}\n",
            sh.id,
            100 + i,
            30 + i,
            20,
            i % 2
        );
    }
    csv += "nowhere,Extra,1,1,1,R0\n";
    let table = prep::read_table(&write_tmp("join.csv", &csv), Some("GEOID")).unwrap();
    let (graph, notes) = prep::assemble(&s, &b, &[table], Some(1)).unwrap();
    assert!(
        notes
            .iter()
            .any(|n| n.contains("1 rows") && n.contains("dropped")),
        "{notes:?}"
    );

    let node = &graph["nodes"][1];
    assert_eq!(node["id"], "m10");
    assert_eq!(node["Name"], "Ward 1, east side");
    assert_eq!(node["POP"], 101);
    assert_eq!(node["REP"], 20.5);
    assert_eq!(node["Region"], "R1");
    assert_eq!(node["county"], "m");

    let cols = Columns {
        pop: "POP".into(),
        county: Some("Region".into()),
        area: "area".into(),
        ext_perim: "boundary_perim".into(),
        shared: "shared_perim".into(),
        elections: vec![("E".into(), "DEM".into(), "REP".into())],
    };
    let (g, _) = io::parse_graph(&graph, &cols).unwrap();
    assert!(g.has_geometry);
    assert_eq!((g.n(), g.edges.len(), g.n_counties), (9, 10, 2));
    assert_eq!(g.total_pop, (0..9).map(|i| 100 + i).sum::<u64>());
    // Islands included, the whole map splits into legal districts.
    let plan = Mover::new(&g)
        .seed(&g, 3, 0.1, 0.0, &mut Rng::new(1, 0))
        .unwrap();
    let (lo, hi) = pop_bounds(&g, 3, 0.1);
    plan.check(&g, lo, hi).unwrap();
}

#[test]
fn a_precinct_without_a_row_is_an_error() {
    let s = coast_map();
    let b = prep::build(&s);
    let table =
        prep::read_table(&write_tmp("short.csv", "id,POP\nm00,5\nB_m10_x,7\n"), None).unwrap();
    let err = prep::assemble(&s, &b, &[table], None).unwrap_err();
    assert!(
        err.contains("8 of 9 precincts have no row") && err.contains("B_m10_x"),
        "{err}"
    );
    let err = prep::read_table(&write_tmp("nokey.csv", "id,POP\n"), Some("GEOID20")).unwrap_err();
    assert!(err.contains("no column 'GEOID20'"), "{err}");
}

/// A polygon of land: its rings.
type Ground = Vec<Vec<[f64; 2]>>;

/// A box of land, in grid cells and fractions of them.
fn ground(x0: f64, y0: f64, x1: f64, y1: f64) -> Ground {
    let at = |x: f64, y: f64| [-74.0 + 0.01 * x, 40.0 + 0.01 * y];
    vec![vec![
        at(x0, y0),
        at(x1, y0),
        at(x1, y1),
        at(x0, y1),
        at(x0, y0),
    ]]
}

fn block(id: &str, x0: i32, x1: i32) -> Value {
    feature(
        id,
        json!({"type": "Polygon", "coordinates": [rect(x0, 0, x1, 1)]}),
    )
}

/// Two precincts that each run from their own shore out to the middle of a
/// bay `wide` cells across, where they meet.
fn bay(wide: i32) -> (Vec<Shape>, Vec<Ground>) {
    let s = shapes(vec![
        block("west", 0, 1 + wide / 2),
        block("east", 1 + wide / 2, 2 + wide),
    ]);
    let land = vec![
        ground(-1.0, -1.0, 1.0, 2.0),
        ground(1.0 + wide as f64, -1.0, 3.0 + wide as f64, 2.0),
    ];
    (s, land)
}

#[test]
fn precincts_that_meet_only_in_open_water_are_not_neighbors() {
    let (s, land) = bay(6);
    let land = Land::new(&land, &s);
    let b = prep::build_on(
        &s,
        &Around {
            land: Some(&land),
            ..Default::default()
        },
    );
    // The border in the bay is gone and counts as outline; what joins the
    // two is a crossing from shore to shore.
    assert_eq!(b.apart.len(), 1);
    assert!(close(b.apart[0].2, NS));
    assert_eq!(b.edges, vec![(0, 1, 0.0)]);
    assert_eq!(b.links.len(), 1);
    assert!(close(b.links[0].meters, 6.0 * EW), "{}", b.links[0].meters);
    assert!(close(b.ext_perim[0], 2.0 * 4.0 * EW + 2.0 * NS));
    assert_eq!(
        (b.water.dropped, b.water.narrow, b.water.bridged),
        (1, 0, 0)
    );
    // Without the land map the two are plain neighbors, as before.
    assert_eq!(prep::build(&s).edges.len(), 1);
    assert!(close(prep::build(&s).edges[0].2, NS));
}

#[test]
fn a_road_across_the_water_keeps_the_border() {
    let (s, land) = bay(6);
    let land = Land::new(&land, &s);
    let at = |x: f64, y: f64| [-74.0 + 0.01 * x, 40.0 + 0.01 * y];
    let bridge = Roads::new(&[vec![at(0.5, 0.5), at(3.0, 0.4), at(7.5, 0.5)]]);
    let coast_road = Roads::new(&[vec![at(0.5, -0.5), at(0.5, 1.5)]]);
    for (roads, kept) in [(&bridge, true), (&coast_road, false)] {
        let b = prep::build_on(
            &s,
            &Around {
                land: Some(&land),
                roads: Some(roads),
                ..Default::default()
            },
        );
        assert_eq!(b.links.is_empty(), kept);
        assert_eq!(b.water.bridged, kept as usize);
        if kept {
            assert!(close(b.edges[0].2, NS));
            assert_eq!(b.across, vec![(0, 1, true)]);
            assert!(b.apart.is_empty());
        }
    }
}

#[test]
fn narrow_water_does_not_separate() {
    // A channel one cell across, about 850 m.
    let (s, land) = bay(1);
    let land = Land::new(&land, &s);
    let b = prep::build_on(
        &s,
        &Around {
            land: Some(&land),
            ..Default::default()
        },
    );
    assert!(b.links.is_empty() && b.apart.is_empty());
    assert!(close(b.edges[0].2, NS));
    assert_eq!(b.across, vec![(0, 1, false)]);
    assert_eq!((b.water.dropped, b.water.narrow), (0, 1));
}

/// A precinct on each shore, and between them one or two that are water
/// from edge to edge.
fn strait(wide: i32, split: bool) -> (Vec<Shape>, Vec<Ground>) {
    let mut f = vec![block("west", 0, 1)];
    if split {
        f.push(block("water_a", 1, 2));
        f.push(block("water_b", 2, 1 + wide));
    } else {
        f.push(block("water", 1, 1 + wide));
    }
    f.push(block("east", 1 + wide, 2 + wide));
    let land = vec![
        ground(-1.0, -1.0, 1.0, 2.0),
        ground(1.0 + wide as f64, -1.0, 3.0 + wide as f64, 2.0),
    ];
    (shapes(f), land)
}

#[test]
fn a_precinct_of_water_is_a_dead_end() {
    let (s, land) = strait(5, true);
    let land = Land::new(&land, &s);
    let b = prep::build_on(
        &s,
        &Around {
            land: Some(&land),
            ..Default::default()
        },
    );
    assert_eq!(b.water.water_units, 2);
    // West and east are joined shore to shore; each stretch of water hangs
    // off one neighbor, so no district can pass from shore to shore over it.
    let (west, a, bb, east) = (0, 1, 2, 3);
    assert_eq!(b.links.len(), 1);
    assert_eq!((b.links[0].island, b.links[0].mainland), (east, west));
    assert!(close(b.links[0].meters, 5.0 * EW), "{}", b.links[0].meters);
    let pairs: Vec<(u32, u32)> = b.edges.iter().map(|e| (e.0, e.1)).collect();
    assert_eq!(pairs, vec![(west, a), (west, east), (a, bb)]);
    // The same from being told which precincts are water, with no land map.
    let named = [false, true, true, false];
    let told = prep::build_on(
        &s,
        &Around {
            water: Some(&named),
            ..Default::default()
        },
    );
    let pairs: Vec<(u32, u32)> = told.edges.iter().map(|e| (e.0, e.1)).collect();
    assert_eq!(pairs, vec![(west, a), (west, east), (a, bb)]);
}

#[test]
fn land_facing_land_across_a_narrow_precinct_of_water_is_a_neighbor() {
    let (s, land) = strait(1, false);
    let land = Land::new(&land, &s);
    let b = prep::build_on(
        &s,
        &Around {
            land: Some(&land),
            ..Default::default()
        },
    );
    let (west, water, east) = (0, 1, 2);
    assert!(b.links.is_empty());
    let pairs: Vec<(u32, u32)> = b.edges.iter().map(|e| (e.0, e.1)).collect();
    assert_eq!(pairs, vec![(west, water), (west, east)]);
    assert_eq!(b.across, vec![(west, east, false)]);
}

#[test]
fn a_precinct_in_two_places_says_which_part_each_border_touches() {
    // "split" is the two end cells of a row of three, with "mid" between
    // them and "top" along all three; it also owns an islet far to the east.
    let s = shapes(vec![
        feature(
            "split",
            json!({"type": "MultiPolygon", "coordinates": [[rect(0, 0, 1, 1)], [rect(2, 0, 3, 1)], [rect(9, 0, 10, 1)]]}),
        ),
        cell("mid", 1, 0),
        // Three cells that touch, so one part; borders are found by shared
        // corner points, which one long rectangle would not have.
        feature(
            "top",
            json!({"type": "MultiPolygon", "coordinates": [[rect(0, 1, 1, 2)], [rect(1, 1, 2, 2)], [rect(2, 1, 3, 2)]]}),
        ),
    ]);
    let b = prep::build(&s);
    // The islet has no border of its own and counts with the first part.
    assert_eq!(b.parts, vec![2, 1, 1]);
    assert_eq!(b.water.absorbed, 1);
    assert!(b.links.is_empty(), "{:?}", b.links);
    assert_eq!(
        b.joins,
        vec![
            (0, 0, 1, 0),
            (0, 1, 1, 0),
            (0, 0, 2, 0),
            (0, 1, 2, 0),
            (1, 0, 2, 0)
        ]
    );
    let csv = "id,POP\nsplit,10\nmid,10\ntop,10\n";
    let table = prep::read_table(&write_tmp("split.csv", csv), None).unwrap();
    let (graph, _) = prep::assemble(&s, &b, &[table], None).unwrap();
    let cols = Columns {
        pop: "POP".into(),
        county: None,
        area: "area".into(),
        ext_perim: "boundary_perim".into(),
        shared: "shared_perim".into(),
        elections: vec![],
    };
    let (g, notes) = io::parse_graph(&graph, &cols).unwrap();
    assert!(
        notes.iter().any(|n| n.contains("several parts")),
        "{notes:?}"
    );
    let parts = g.parts.as_ref().unwrap();
    assert_eq!((parts.count(0), parts.count(1), parts.count(2)), (2, 1, 1));
    // "split" alone is two pieces on the map; with "mid" it is one.
    let mut scratch = StatScratch::new(&g);
    let alone = Plan::from_assignment(&g, 2, vec![0, 1, 1], &mut scratch);
    assert!(alone.check(&g, 0, u64::MAX).is_err());
    let with_mid = Plan::from_assignment(&g, 2, vec![0, 0, 1], &mut scratch);
    with_mid.check(&g, 0, u64::MAX).unwrap();
}

#[test]
fn id_patterns_match_whole_ids() {
    assert!(prep::matches("*ZZZZZZ", "34009ZZZZZZ"));
    assert!(!prep::matches("*ZZZZZZ", "34009ZZZZZ1"));
    assert!(prep::matches("?????99?????", "150099900000"));
    assert!(!prep::matches("?????99?????", "150030099062"));
    assert!(!prep::matches("?????99?????", "1500999000001"));
    assert!(prep::matches("*", ""));
    assert!(!prep::matches("?", ""));
}

/// Regression check against Dave's Redistricting's own adjacency file for
/// New Jersey. Skipped when the data files are not present.
#[test]
fn new_jersey_borders_match_the_published_adjacency() {
    let dir = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("data/nj");
    let (Ok(shapes), Ok(theirs)) = (
        std::fs::read_to_string(dir.join("NJ_2020_vtd.geojson")),
        std::fs::read_to_string(dir.join("NJ_2020_dra_adjacency.json")),
    ) else {
        eprintln!("skipped: data/nj is not present");
        return;
    };
    let s = prep::read_shapes(&serde_json::from_str(&shapes).unwrap(), "id").unwrap();
    let b = prep::build(&s);
    assert!(b.links.is_empty() && b.overlaps == 0);
    // Borders, with the few left out because they belong to a sliver of a
    // precinct away from its main piece.
    let slivers = b.apart.iter().map(|e| (e.0, e.1));
    assert_eq!(b.apart.len(), 9);
    let ours: HashSet<(&str, &str)> = b
        .edges
        .iter()
        .map(|e| (e.0, e.1))
        .chain(slivers)
        .map(|e| (s[e.0 as usize].id.as_str(), s[e.1 as usize].id.as_str()))
        .map(|(u, v)| (u.min(v), u.max(v)))
        .collect();
    let theirs: Value = serde_json::from_str(&theirs).unwrap();
    let mut published = HashSet::new();
    for (u, list) in theirs.as_object().unwrap() {
        for v in list.as_array().unwrap().iter().map(|v| v.as_str().unwrap()) {
            if u != "OUT_OF_STATE" && v != "OUT_OF_STATE" {
                published.insert((u.as_str().min(v), u.as_str().max(v)));
            }
        }
    }
    assert_eq!(ours.len(), 17_884);
    assert_eq!(ours, published);
    // New Jersey's land and water area is about 22,591 sq km.
    let sq_km = b.area.iter().sum::<f64>() / 1e6;
    assert!((sq_km - 22_591.0).abs() < 25.0, "{sq_km}");
}
