//! Building a graph file from precinct shapes and tables of precinct results.
//!
//! Two precincts are neighbors when their outlines share at least one
//! boundary segment with identical end points. That is exact for shapes cut
//! from one common base map, as Census-derived precincts are. Meeting at a
//! single corner does not count.

use serde_json::{Map, Value, json};
use std::collections::HashMap;
use std::path::Path;

/// Longitude and latitude, in degrees.
pub type Point = [f64; 2];

pub struct Shape {
    pub id: String,
    /// Polygons, each an outer ring followed by any holes.
    pub polys: Vec<Vec<Vec<Point>>>,
}

fn parse_polygon(v: &Value, id: &str) -> Result<Vec<Vec<Point>>, String> {
    let bad = || format!("shape '{id}' has malformed coordinates");
    let mut rings = Vec::new();
    for ring in v.as_array().ok_or_else(bad)? {
        let mut pts = Vec::new();
        for p in ring.as_array().ok_or_else(bad)? {
            let x = p.get(0).and_then(Value::as_f64).ok_or_else(bad)?;
            let y = p.get(1).and_then(Value::as_f64).ok_or_else(bad)?;
            pts.push([x, y]);
        }
        rings.push(pts);
    }
    Ok(rings)
}

/// Read polygons from a GeoJSON feature collection. `id_field` names the
/// property holding each precinct's identifier.
pub fn read_shapes(root: &Value, id_field: &str) -> Result<Vec<Shape>, String> {
    let feats = root
        .get("features")
        .and_then(Value::as_array)
        .ok_or("shapes file is not a GeoJSON feature collection (no 'features' list)")?;
    let mut shapes = Vec::with_capacity(feats.len());
    let mut seen = HashMap::new();
    for (i, f) in feats.iter().enumerate() {
        let props = f.get("properties");
        let id = match props.and_then(|p| p.get(id_field)) {
            Some(Value::String(s)) => s.clone(),
            Some(Value::Number(x)) => x.to_string(),
            _ => {
                let have: Vec<&str> = props
                    .and_then(Value::as_object)
                    .map(|o| o.keys().map(String::as_str).take(12).collect())
                    .unwrap_or_default();
                return Err(format!(
                    "shape {i} has no '{id_field}' property; it has: {}",
                    have.join(", ")
                ));
            }
        };
        let geom = f
            .get("geometry")
            .filter(|g| !g.is_null())
            .ok_or_else(|| format!("shape '{id}' has no geometry"))?;
        let coords = geom
            .get("coordinates")
            .ok_or_else(|| format!("shape '{id}' has no coordinates"))?;
        let polys = match geom.get("type").and_then(Value::as_str) {
            Some("Polygon") => vec![parse_polygon(coords, &id)?],
            Some("MultiPolygon") => coords
                .as_array()
                .ok_or_else(|| format!("shape '{id}' has malformed coordinates"))?
                .iter()
                .map(|p| parse_polygon(p, &id))
                .collect::<Result<_, _>>()?,
            other => {
                return Err(format!(
                    "shape '{id}' is a {}, not a polygon",
                    other.unwrap_or("missing type")
                ));
            }
        };
        if seen.insert(id.clone(), i).is_some() {
            return Err(format!("shape id '{id}' appears twice"));
        }
        shapes.push(Shape { id, polys });
    }
    if shapes.is_empty() {
        return Err("shapes file has no features".into());
    }
    Ok(shapes)
}

// WGS84 ellipsoid.
const EARTH_A: f64 = 6_378_137.0;
const EARTH_E2: f64 = 0.006_694_379_990_14;

/// Metres per radian of longitude and of latitude at a given latitude.
fn scale(lat_deg: f64) -> (f64, f64) {
    let (s, c) = lat_deg.to_radians().sin_cos();
    let w = 1.0 - EARTH_E2 * s * s;
    (
        EARTH_A / w.sqrt() * c,
        EARTH_A * (1.0 - EARTH_E2) / (w * w.sqrt()),
    )
}

/// Ground length of a short segment, in metres.
pub fn segment_length(a: Point, b: Point) -> f64 {
    let (kx, ky) = scale(0.5 * (a[1] + b[1]));
    ((b[0] - a[0]).to_radians() * kx).hypot((b[1] - a[1]).to_radians() * ky)
}

/// Ground area enclosed by a ring, in square metres, on a flat map centred
/// on the ring. Accurate for precinct-sized shapes.
fn ring_area(ring: &[Point]) -> f64 {
    if ring.len() < 3 {
        return 0.0;
    }
    let lat0 = ring.iter().map(|p| p[1]).sum::<f64>() / ring.len() as f64;
    let (kx, ky) = scale(lat0);
    let o = ring[0];
    let flat = |p: Point| {
        (
            (p[0] - o[0]).to_radians() * kx,
            (p[1] - o[1]).to_radians() * ky,
        )
    };
    let mut twice = 0.0;
    for i in 0..ring.len() {
        let (x1, y1) = flat(ring[i]);
        let (x2, y2) = flat(ring[(i + 1) % ring.len()]);
        twice += x1 * y2 - x2 * y1;
    }
    twice.abs() / 2.0
}

/// The segments of a ring, closing it if the file left it open.
fn segments(ring: &[Point]) -> impl Iterator<Item = (Point, Point)> + '_ {
    (0..ring.len())
        .map(|i| (ring[i], ring[(i + 1) % ring.len()]))
        .filter(|(a, b)| a != b)
}

type Key = [u64; 4];

fn key(a: Point, b: Point) -> Key {
    let (a, b) = (
        [a[0].to_bits(), a[1].to_bits()],
        [b[0].to_bits(), b[1].to_bits()],
    );
    if a <= b {
        [a[0], a[1], b[0], b[1]]
    } else {
        [b[0], b[1], a[0], a[1]]
    }
}

/// A connection added across water so that an island can be districted.
#[derive(Clone, Debug)]
pub struct Link {
    /// The island precinct nearest land already attached (the mainland, or an
    /// island attached before it), and the precinct there nearest to it.
    pub island: u32,
    pub mainland: u32,
    /// Width of the water between them, in metres.
    pub meters: f64,
    /// How many precincts the island has.
    pub units: usize,
}

pub struct Built {
    /// Square metres.
    pub area: Vec<f64>,
    /// Metres of each precinct's outline shared with no other precinct:
    /// the state line and the coast.
    pub ext_perim: Vec<f64>,
    /// (u, v, metres of shared border), u < v, sorted. Links have length 0.
    pub edges: Vec<(u32, u32, f64)>,
    pub links: Vec<Link>,
    /// Segments claimed by three or more precincts, a sign of overlapping shapes.
    pub overlaps: usize,
}

const NONE: u32 = u32::MAX;

/// Work out areas, borders and neighbors, then attach every island to the
/// nearest point of the mainland (the largest connected group of precincts).
pub fn build(shapes: &[Shape]) -> Built {
    let n = shapes.len();
    let rings = |i: usize| shapes[i].polys.iter().flatten();

    // Who uses each segment: [first shape, second shape]. A shape that uses a
    // segment twice itself (two of its own parts touching) owns both sides.
    let mut owners: HashMap<Key, [u32; 2]> = HashMap::new();
    let mut uses: HashMap<Key, u32> = HashMap::new();
    let mut overlaps = 0;
    for i in 0..n {
        uses.clear();
        for ring in rings(i) {
            for (a, b) in segments(ring) {
                *uses.entry(key(a, b)).or_insert(0) += 1;
            }
        }
        for (k, &count) in &uses {
            match owners.get_mut(k) {
                None => {
                    owners.insert(*k, [i as u32, if count > 1 { i as u32 } else { NONE }]);
                }
                Some(e) if e[1] == NONE => e[1] = i as u32,
                Some(_) => overlaps += 1,
            }
        }
    }

    // Second pass in file order, so sums come out the same on every run.
    let mut area = vec![0.0; n];
    let mut ext_perim = vec![0.0; n];
    let mut coast: Vec<Vec<[Point; 2]>> = vec![Vec::new(); n];
    let mut shared: HashMap<(u32, u32), f64> = HashMap::new();
    for i in 0..n {
        for poly in &shapes[i].polys {
            for (r, ring) in poly.iter().enumerate() {
                let a = ring_area(ring);
                area[i] += if r == 0 { a } else { -a };
                for (p, q) in segments(ring) {
                    let [first, second] = owners[&key(p, q)];
                    if second == NONE {
                        ext_perim[i] += segment_length(p, q);
                        coast[i].push([p, q]);
                    } else if first != second && first == i as u32 {
                        *shared
                            .entry((first.min(second), first.max(second)))
                            .or_insert(0.0) += segment_length(p, q);
                    }
                }
            }
        }
        area[i] = area[i].max(0.0);
    }
    let mut edges: Vec<(u32, u32, f64)> = shared
        .into_iter()
        .map(|((u, v), len)| (u, v, len))
        .collect();
    edges.sort_by_key(|e| (e.0, e.1));

    let links = connect_islands(n, &edges, &coast);
    for l in &links {
        edges.push((l.island.min(l.mainland), l.island.max(l.mainland), 0.0));
    }
    edges.sort_by_key(|e| (e.0, e.1));
    Built {
        area,
        ext_perim,
        edges,
        links,
        overlaps,
    }
}

fn find(p: &mut [u32], mut x: u32) -> u32 {
    while p[x as usize] != x {
        p[x as usize] = p[p[x as usize] as usize];
        x = p[x as usize];
    }
    x
}

type Flat = [f64; 2];
type Box4 = [f64; 4]; // min x, min y, max x, max y
/// Width of a water crossing in metres, and the precinct at each end.
type Crossing = (f64, u32, u32);

fn box_gap(a: &Box4, b: &Box4) -> f64 {
    let dx = (a[0] - b[2]).max(b[0] - a[2]).max(0.0);
    let dy = (a[1] - b[3]).max(b[1] - a[3]).max(0.0);
    dx.hypot(dy)
}

fn point_to_segment(p: Flat, a: Flat, b: Flat) -> f64 {
    let (vx, vy) = (b[0] - a[0], b[1] - a[1]);
    let len2 = vx * vx + vy * vy;
    let t = if len2 > 0.0 {
        (((p[0] - a[0]) * vx + (p[1] - a[1]) * vy) / len2).clamp(0.0, 1.0)
    } else {
        0.0
    };
    (p[0] - a[0] - t * vx).hypot(p[1] - a[1] - t * vy)
}

/// Distance between two segments that do not cross: the closest approach is
/// always at an end point of one of them.
fn segment_gap(s: &[Flat; 2], t: &[Flat; 2]) -> f64 {
    point_to_segment(s[0], t[0], t[1])
        .min(point_to_segment(s[1], t[0], t[1]))
        .min(point_to_segment(t[0], s[0], s[1]))
        .min(point_to_segment(t[1], s[0], s[1]))
}

/// For every group of precincts cut off from the largest group, find the
/// narrowest water crossing to the largest group and return it as a link.
fn connect_islands(n: usize, edges: &[(u32, u32, f64)], coast: &[Vec<[Point; 2]>]) -> Vec<Link> {
    let mut uf: Vec<u32> = (0..n as u32).collect();
    for &(u, v, _) in edges {
        let (ru, rv) = (find(&mut uf, u), find(&mut uf, v));
        if ru != rv {
            uf[ru.max(rv) as usize] = ru.min(rv);
        }
    }
    let root: Vec<u32> = (0..n as u32).map(|v| find(&mut uf, v)).collect();
    let mut size = vec![0usize; n];
    for &r in &root {
        size[r as usize] += 1;
    }
    let main = (0..n)
        .max_by_key(|&r| (size[r], std::cmp::Reverse(r)))
        .unwrap() as u32;
    if size[main as usize] == n {
        return Vec::new();
    }

    // One flat map of the whole state is accurate enough to rank crossings.
    let lats = coast.iter().flatten().flat_map(|s| [s[0][1], s[1][1]]);
    let (lo, hi) = lats.fold((f64::MAX, f64::MIN), |(lo, hi), y| (lo.min(y), hi.max(y)));
    let (kx, ky) = scale(0.5 * (lo + hi));
    // A state lying across the 180th meridian (Alaska) has longitudes near
    // both +180 and -180; move the western ones up so neighbors stay close.
    let lons = coast.iter().flatten().flat_map(|s| [s[0][0], s[1][0]]);
    let (west, east) = lons.fold((f64::MAX, f64::MIN), |(lo, hi), x| (lo.min(x), hi.max(x)));
    let wraps = east - west > 180.0;
    let flat = |p: Point| {
        let lon = if wraps && p[0] < 0.0 {
            p[0] + 360.0
        } else {
            p[0]
        };
        [lon.to_radians() * kx, p[1].to_radians() * ky]
    };
    let flat_coast: Vec<Vec<[Flat; 2]>> = coast
        .iter()
        .map(|segs| segs.iter().map(|s| [flat(s[0]), flat(s[1])]).collect())
        .collect();
    let boxes: Vec<Box4> = flat_coast
        .iter()
        .map(|segs| {
            segs.iter()
                .flatten()
                .fold([f64::MAX, f64::MAX, f64::MIN, f64::MIN], |b, p| {
                    [
                        b[0].min(p[0]),
                        b[1].min(p[1]),
                        b[2].max(p[0]),
                        b[3].max(p[1]),
                    ]
                })
        })
        .collect();
    // Narrowest crossing between two sets of precincts, if under `best`.
    let closest = |from: &[u32], to: &[u32], mut best: Crossing| {
        let around = |units: &[u32]| {
            units
                .iter()
                .fold([f64::MAX, f64::MAX, f64::MIN, f64::MIN], |b, &v| {
                    let o = &boxes[v as usize];
                    [
                        b[0].min(o[0]),
                        b[1].min(o[1]),
                        b[2].max(o[2]),
                        b[3].max(o[3]),
                    ]
                })
        };
        if box_gap(&around(from), &around(to)) >= best.0 {
            return best;
        }
        let from_box = around(from);
        // Nearest precincts first; stop once none left can do better.
        let mut order: Vec<(f64, u32)> = to
            .iter()
            .map(|&m| (box_gap(&from_box, &boxes[m as usize]), m))
            .collect();
        order.sort_by(|x, y| x.0.total_cmp(&y.0).then(x.1.cmp(&y.1)));
        for &(bound, m) in &order {
            if bound >= best.0 {
                break;
            }
            for &v in from {
                if box_gap(&boxes[v as usize], &boxes[m as usize]) >= best.0 {
                    continue;
                }
                for s in &flat_coast[v as usize] {
                    for t in &flat_coast[m as usize] {
                        let d = segment_gap(s, t);
                        if d < best.0 {
                            best = (d, v, m);
                        }
                    }
                }
            }
        }
        best
    };

    // Grow outward from the largest group: each round attaches whichever
    // remaining island is nearest to anything already attached. An island
    // chain is then linked island to island, not each one to the far shore.
    let units_of = |r: u32| -> Vec<u32> {
        (0..n as u32)
            .filter(|&v| root[v as usize] == r && !flat_coast[v as usize].is_empty())
            .collect()
    };
    let mut waiting: Vec<(u32, Vec<u32>, Crossing)> = (0..n as u32)
        .filter(|&r| r != main && size[r as usize] > 0)
        .map(|r| (r, units_of(r), (f64::MAX, NONE, NONE)))
        .collect();
    let mut newest = units_of(main);
    let mut links = Vec::new();
    while !waiting.is_empty() {
        for (_, units, best) in &mut waiting {
            *best = closest(units, &newest, *best);
        }
        let next = (0..waiting.len())
            .min_by(|&a, &b| {
                waiting[a]
                    .2
                    .0
                    .total_cmp(&waiting[b].2.0)
                    .then(waiting[a].0.cmp(&waiting[b].0))
            })
            .unwrap();
        let (r, units, best) = waiting.remove(next);
        if best.1 == NONE {
            break; // shapes without any outline cannot be placed
        }
        links.push(Link {
            island: best.1,
            mainland: best.2,
            meters: best.0,
            units: size[r as usize],
        });
        newest = units;
    }
    links
}

/// A table of per-precinct values read from a CSV file.
#[derive(Debug)]
pub struct Table {
    pub source: String,
    /// Column names, without the key column.
    pub columns: Vec<String>,
    pub rows: HashMap<String, Vec<String>>,
}

/// Read a CSV keyed by precinct id. `key` names the id column; the first
/// column is used when it is `None`.
pub fn read_table(path: &Path, key: Option<&str>) -> Result<Table, String> {
    let source = path.display().to_string();
    let mut rdr = csv::Reader::from_path(path).map_err(|e| format!("cannot read {source}: {e}"))?;
    let headers: Vec<String> = rdr
        .headers()
        .map_err(|e| format!("{source}: {e}"))?
        .iter()
        .map(|h| h.trim().to_string())
        .collect();
    let key_at = match key {
        None => 0,
        Some(k) => headers.iter().position(|h| h == k).ok_or_else(|| {
            format!(
                "{source} has no column '{k}'; it starts with: {}",
                headers
                    .iter()
                    .take(6)
                    .cloned()
                    .collect::<Vec<_>>()
                    .join(", ")
            )
        })?,
    };
    let mut rows = HashMap::new();
    for rec in rdr.records() {
        let rec = rec.map_err(|e| format!("{source}: {e}"))?;
        let id = rec.get(key_at).unwrap_or("").trim().to_string();
        let vals: Vec<String> = rec
            .iter()
            .enumerate()
            .filter(|&(i, _)| i != key_at)
            .map(|(_, v)| v.trim().to_string())
            .collect();
        if rows.insert(id.clone(), vals).is_some() {
            return Err(format!("{source} has two rows for '{id}'"));
        }
    }
    let columns = headers
        .into_iter()
        .enumerate()
        .filter(|&(i, _)| i != key_at)
        .map(|(_, h)| h)
        .collect();
    Ok(Table {
        source,
        columns,
        rows,
    })
}

fn number(x: f64) -> Value {
    if x.fract() == 0.0 && x.abs() < 9e15 {
        json!(x as i64)
    } else {
        json!(x)
    }
}

const RESERVED: [&str; 4] = ["id", "area", "boundary_perim", "boundary_node"];

/// Combine shapes, geometry and tables into the graph file `run` reads (the
/// NetworkX adjacency layout, which GerryChain also loads). `county_prefix`
/// writes a `county` attribute holding that many leading characters of each
/// id; for Census GEOIDs, 5 gives state plus county.
///
/// Every precinct must have a row in every table. The second value lists
/// things worth telling the user.
pub fn assemble(
    shapes: &[Shape],
    built: &Built,
    tables: &[Table],
    county_prefix: Option<usize>,
) -> Result<(Value, Vec<String>), String> {
    let n = shapes.len();
    let mut notes = Vec::new();
    let mut nodes: Vec<Map<String, Value>> = shapes
        .iter()
        .enumerate()
        .map(|(i, s)| {
            let mut m = Map::new();
            m.insert("id".into(), json!(s.id));
            m.insert("area".into(), json!(built.area[i]));
            m.insert("boundary_node".into(), json!(built.ext_perim[i] > 0.0));
            if built.ext_perim[i] > 0.0 {
                m.insert("boundary_perim".into(), json!(built.ext_perim[i]));
            }
            if let Some(len) = county_prefix {
                m.insert(
                    "county".into(),
                    json!(s.id.chars().take(len).collect::<String>()),
                );
            }
            m
        })
        .collect();

    for t in tables {
        let missing: Vec<&str> = shapes
            .iter()
            .filter(|s| !t.rows.contains_key(&s.id))
            .map(|s| s.id.as_str())
            .collect();
        if !missing.is_empty() {
            let unmatched: Vec<&String> = t
                .rows
                .keys()
                .filter(|k| !shapes.iter().any(|s| &&s.id == k))
                .take(3)
                .collect();
            return Err(format!(
                "{} of {n} precincts have no row in {} (for example {}). Unmatched ids in the table look like: {}",
                missing.len(),
                t.source,
                missing
                    .iter()
                    .take(3)
                    .cloned()
                    .collect::<Vec<_>>()
                    .join(", "),
                if unmatched.is_empty() {
                    "(none)".to_string()
                } else {
                    unmatched
                        .iter()
                        .map(|s| s.as_str())
                        .collect::<Vec<_>>()
                        .join(", ")
                }
            ));
        }
        if t.rows.len() > n {
            notes.push(format!(
                "{} rows in {} match no precinct and were dropped",
                t.rows.len() - n,
                t.source
            ));
        }
        for (c, name) in t.columns.iter().enumerate() {
            if RESERVED.contains(&name.as_str()) || (county_prefix.is_some() && name == "county") {
                notes.push(format!(
                    "column '{name}' in {} was skipped because prep writes its own",
                    t.source
                ));
                continue;
            }
            let cell = |i: usize| {
                t.rows[&shapes[i].id]
                    .get(c)
                    .map(String::as_str)
                    .unwrap_or("")
            };
            let numeric = (0..n)
                .all(|i| cell(i).is_empty() || cell(i).parse::<f64>().is_ok_and(f64::is_finite))
                && (0..n).any(|i| !cell(i).is_empty());
            let values: Vec<Value> = (0..n)
                .map(|i| match cell(i) {
                    "" if numeric => Value::Null,
                    v if numeric => number(v.parse().unwrap()),
                    v => json!(v),
                })
                .collect();
            if nodes[0].contains_key(name) && (0..n).any(|i| nodes[i][name] != values[i]) {
                notes.push(format!(
                    "column '{name}' from {} replaces an earlier column of the same name",
                    t.source
                ));
            }
            for (node, v) in nodes.iter_mut().zip(values) {
                node.insert(name.clone(), v);
            }
        }
    }

    let mut adjacency: Vec<Vec<Value>> = vec![Vec::new(); n];
    let linked: Vec<(u32, u32)> = built
        .links
        .iter()
        .map(|l| (l.island.min(l.mainland), l.island.max(l.mainland)))
        .collect();
    for &(u, v, len) in &built.edges {
        for (a, b) in [(u, v), (v, u)] {
            let mut e = json!({"id": shapes[b as usize].id, "shared_perim": len});
            if linked.contains(&(u, v)) {
                e["water_link"] = json!(true);
            }
            adjacency[a as usize].push(e);
        }
    }
    if built.overlaps > 0 {
        notes.push(format!(
            "{} boundary segments are claimed by three or more precincts, so some shapes overlap",
            built.overlaps
        ));
    }
    let lonely = (0..n).filter(|&i| adjacency[i].is_empty()).count();
    if lonely > 0 {
        notes.push(format!("{lonely} precincts have no neighbors at all"));
    }
    Ok((
        json!({"directed": false, "multigraph": false, "graph": [], "nodes": nodes, "adjacency": adjacency}),
        notes,
    ))
}
