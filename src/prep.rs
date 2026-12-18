//! Building a graph file from precinct shapes and tables of precinct results.
//!
//! Two precincts are neighbors when their outlines share at least one
//! boundary segment with identical end points. That is exact for shapes cut
//! from one common base map, as Census-derived precincts are. Meeting at a
//! single corner does not count.
//!
//! Two things keep a district that is connected in the graph in one piece
//! on the map:
//!
//! * A precinct drawn as several polygons that do not touch is in several
//!   parts, and every border is recorded with the parts it joins, so that
//!   the search can require a district to hold together without passing
//!   through such a precinct. Pieces too small to matter (islets with no
//!   border of their own, slivers beside a much larger main piece) are
//!   counted with the main piece and their borders left out.
//! * Given a map of the land, a border that runs through open water does
//!   not make neighbors, unless the water is narrow or a road crosses it.
//!   A precinct that is nothing but water keeps a single border. Land that
//!   this cuts off is an island, and is attached to the nearest land by
//!   one link from shore to shore.

use serde_json::{Map, Value, json};
use std::cell::RefCell;
use std::collections::HashMap;
use std::collections::hash_map::Entry;
use std::path::Path;
use std::rc::Rc;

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

/// Borders and outlines are looked at in stretches of this many metres to
/// tell land from water.
const PIECE: f64 = 50.0;
/// The shore on the land map is drawn more coarsely than precincts are, so
/// a line counts as crossing land only where the ground is land this many
/// metres to both sides of it as well as under it.
const REACH: f64 = 100.0;
/// A border with this many metres on land joins its two precincts whatever
/// water the rest of it crosses.
const LAND_ENOUGH: f64 = 250.0;
/// Water up to this many metres wide, shore to shore, does not separate the
/// precincts on its two sides.
const NARROW_WATER: f64 = 1000.0;
/// A precinct with under this share of its area on land, and either under
/// `EMPTY` people to the square kilometre or under `FEW` people in all, is
/// a stretch of water with a name: the little land in it is not somewhere
/// a district can pass through.
const WATER_SHARE: f64 = 0.2;
const EMPTY: f64 = 0.1;
const FEW: f64 = 10.0;
/// A piece of a precinct with under this share of the land of the
/// precinct's largest piece is a sliver: too little to hold a district
/// together, and too little to require the district to reach it. Its
/// borders are left out.
const SLIVER: f64 = 0.1;

/// Metres per degree of longitude and of latitude at a given latitude.
fn per_degree(lat_deg: f64) -> (f64, f64) {
    let (kx, ky) = scale(lat_deg);
    (kx.to_radians(), ky.to_radians())
}

/// A line cut into stretches no longer than `step` metres.
fn pieces(a: Point, b: Point, len: f64, step: f64) -> impl Iterator<Item = [Point; 2]> {
    let n = ((len / step).ceil() as usize).clamp(1, 100_000);
    let at = move |j: usize| {
        let t = j as f64 / n as f64;
        [a[0] + t * (b[0] - a[0]), a[1] + t * (b[1] - a[1])]
    };
    (0..n).map(move |j| [at(j), at(j + 1)])
}

/// The middle of a stretch of line, and the points `REACH` metres to its
/// left and right.
fn beside(a: Point, b: Point) -> [Point; 3] {
    let mid = [0.5 * (a[0] + b[0]), 0.5 * (a[1] + b[1])];
    let (kx, ky) = per_degree(mid[1]);
    let (dx, dy) = ((b[0] - a[0]) * kx, (b[1] - a[1]) * ky);
    let len = dx.hypot(dy);
    if len == 0.0 || kx == 0.0 {
        return [mid; 3];
    }
    let (ox, oy) = (-dy / len * REACH / kx, dx / len * REACH / ky);
    [mid, [mid[0] + ox, mid[1] + oy], [mid[0] - ox, mid[1] - oy]]
}

/// Rings with their edges sorted into bands of latitude, so that asking
/// whether a point is inside reads only the edges level with it. A point is
/// inside if a line from it crosses the rings an odd number of times, which
/// handles holes and rings that share an edge.
struct Bands {
    lo: f64,
    hi: f64,
    /// Bands per degree.
    per: f64,
    bands: Vec<Vec<[Point; 2]>>,
}

impl Bands {
    fn new<'a>(rings: impl Iterator<Item = &'a Vec<Point>> + Clone) -> Bands {
        let (mut lo, mut hi, mut count) = (f64::MAX, f64::MIN, 0usize);
        for ring in rings.clone() {
            for p in ring {
                lo = lo.min(p[1]);
                hi = hi.max(p[1]);
            }
            count += ring.len();
        }
        let n = (count / 4).clamp(1, 4096);
        let mut out = Bands {
            lo,
            hi,
            per: if hi > lo { n as f64 / (hi - lo) } else { 0.0 },
            bands: vec![Vec::new(); n],
        };
        for ring in rings {
            for (a, b) in segments(ring) {
                // A level edge never crosses a level line.
                if a[1] != b[1] {
                    for i in out.band(a[1].min(b[1]))..=out.band(a[1].max(b[1])) {
                        out.bands[i].push([a, b]);
                    }
                }
            }
        }
        out
    }

    fn band(&self, lat: f64) -> usize {
        (((lat - self.lo) * self.per) as usize).min(self.bands.len() - 1)
    }

    fn holds(&self, p: Point) -> bool {
        if !(self.lo..=self.hi).contains(&p[1]) {
            return false;
        }
        let mut inside = false;
        for [a, b] in &self.bands[self.band(p[1])] {
            if (a[1] > p[1]) != (b[1] > p[1])
                && a[0] + (p[1] - a[1]) / (b[1] - a[1]) * (b[0] - a[0]) > p[0]
            {
                inside = !inside;
            }
        }
        inside
    }
}

/// How many cells the land map is cut into each way for quick answers.
const GRID: usize = 512;

/// Where the land is: everything outside these polygons is water. Made for
/// the Census Bureau's cartographic boundary files, which stop at the shore
/// of the sea and of the Great Lakes (but run over rivers and inland lakes).
pub struct Land {
    bands: Bands,
    /// West, south, east, north of the area the grid covers.
    window: Box4,
    /// Cells per degree, each way.
    per: [f64; 2],
    /// For each cell: 0 all water, 1 all land, 2 the shore runs through it.
    grid: Vec<u8>,
    /// The shore in short stretches, cell by cell.
    coast: Vec<Vec<[Point; 2]>>,
}

fn ring_box<'a>(points: impl Iterator<Item = &'a Point>) -> Box4 {
    points.fold([f64::MAX, f64::MAX, f64::MIN, f64::MIN], |b, p| {
        [
            b[0].min(p[0]),
            b[1].min(p[1]),
            b[2].max(p[0]),
            b[3].max(p[1]),
        ]
    })
}

fn boxes_meet(a: &Box4, b: &Box4) -> bool {
    a[0] <= b[2] && b[0] <= a[2] && a[1] <= b[3] && b[1] <= a[3]
}

impl Land {
    /// Land from its polygons (each an outer ring followed by any holes),
    /// keeping what lies near `shapes`.
    pub fn new(polys: &[Vec<Vec<Point>>], shapes: &[Shape]) -> Land {
        let around = ring_box(
            shapes
                .iter()
                .flat_map(|s| s.polys.iter().flatten().flatten()),
        );
        let margin = 0.05;
        let window = [
            around[0] - margin,
            around[1] - margin,
            around[2] + margin,
            around[3] + margin,
        ];
        let near: Vec<&Vec<Vec<Point>>> = polys
            .iter()
            .filter(|poly| boxes_meet(&ring_box(poly.iter().flatten()), &window))
            .collect();
        let bands = Bands::new(near.iter().flat_map(|poly| poly.iter()));
        let per = [
            GRID as f64 / (window[2] - window[0]),
            GRID as f64 / (window[3] - window[1]),
        ];
        let mut land = Land {
            bands,
            window,
            per,
            grid: vec![0; GRID * GRID],
            coast: vec![Vec::new(); GRID * GRID],
        };
        for ring in near.iter().flat_map(|poly| poly.iter()) {
            for (a, b) in segments(ring) {
                if !boxes_meet(&ring_box([a, b].iter()), &window) {
                    continue;
                }
                for piece in pieces(a, b, segment_length(a, b), 2.0 * PIECE) {
                    let mid = [
                        0.5 * (piece[0][0] + piece[1][0]),
                        0.5 * (piece[0][1] + piece[1][1]),
                    ];
                    if let Some(c) = land.cell(mid) {
                        land.coast[c].push(piece);
                    }
                    // Every cell the stretch touches has shore in it.
                    let (Some(c0), Some(c1)) = (
                        land.cell_clamped([
                            piece[0][0].min(piece[1][0]),
                            piece[0][1].min(piece[1][1]),
                        ]),
                        land.cell_clamped([
                            piece[0][0].max(piece[1][0]),
                            piece[0][1].max(piece[1][1]),
                        ]),
                    ) else {
                        continue;
                    };
                    for y in c0 / GRID..=c1 / GRID {
                        for x in c0 % GRID..=c1 % GRID {
                            land.grid[y * GRID + x] = 2;
                        }
                    }
                }
            }
        }
        for c in 0..GRID * GRID {
            if land.grid[c] != 2 {
                let centre = [
                    window[0] + ((c % GRID) as f64 + 0.5) / per[0],
                    window[1] + ((c / GRID) as f64 + 0.5) / per[1],
                ];
                land.grid[c] = land.bands.holds(centre) as u8;
            }
        }
        land
    }

    /// Land from a GeoJSON file of polygons.
    pub fn from_geojson(root: &Value, shapes: &[Shape]) -> Result<Land, String> {
        let feats = root
            .get("features")
            .and_then(Value::as_array)
            .ok_or("land file is not a GeoJSON feature collection (no 'features' list)")?;
        let mut polys = Vec::new();
        for f in feats {
            let Some(geom) = f.get("geometry").filter(|g| !g.is_null()) else {
                continue;
            };
            let coords = geom
                .get("coordinates")
                .ok_or("land file has a shape without coordinates")?;
            match geom.get("type").and_then(Value::as_str) {
                Some("Polygon") => polys.push(parse_polygon(coords, "land")?),
                Some("MultiPolygon") => {
                    for p in coords
                        .as_array()
                        .ok_or("land file has malformed coordinates")?
                    {
                        polys.push(parse_polygon(p, "land")?);
                    }
                }
                other => {
                    return Err(format!(
                        "land file holds a {}, not a polygon",
                        other.unwrap_or("shape of no type")
                    ));
                }
            }
        }
        if polys.is_empty() {
            return Err("land file has no polygons".into());
        }
        Ok(Land::new(&polys, shapes))
    }

    fn cell(&self, p: Point) -> Option<usize> {
        let w = &self.window;
        if p[0] < w[0] || p[0] >= w[2] || p[1] < w[1] || p[1] >= w[3] {
            return None;
        }
        self.cell_clamped(p)
    }

    /// The cell holding `p`, or the nearest one if `p` is off the grid.
    fn cell_clamped(&self, p: Point) -> Option<usize> {
        let x = (((p[0] - self.window[0]) * self.per[0]).max(0.0) as usize).min(GRID - 1);
        let y = (((p[1] - self.window[1]) * self.per[1]).max(0.0) as usize).min(GRID - 1);
        Some(y * GRID + x)
    }

    pub fn holds(&self, p: Point) -> bool {
        match self.cell(p) {
            Some(c) if self.grid[c] != 2 => self.grid[c] == 1,
            _ => self.bands.holds(p),
        }
    }

    /// For a stretch of line: is the ground land under it and on both sides,
    /// and is it land at any of the three?
    fn sides(&self, a: Point, b: Point) -> (bool, bool) {
        let hits = beside(a, b).map(|p| self.holds(p));
        (hits.iter().all(|&h| h), hits.iter().any(|&h| h))
    }

    /// How many metres of a line have land on both sides.
    fn dry_length(&self, a: Point, b: Point, len: f64) -> f64 {
        let (mut dry, mut n) = (0, 0);
        for piece in pieces(a, b, len, PIECE) {
            n += 1;
            if self.sides(piece[0], piece[1]).0 {
                dry += 1;
            }
        }
        if dry == n {
            len
        } else {
            len * dry as f64 / n as f64
        }
    }

    /// The share of a shape's area that is land, from a grid of points
    /// across it. `None` for a shape too thin for any point to land in.
    fn share<'a>(&self, rings: impl Iterator<Item = &'a Vec<Point>> + Clone) -> Option<f64> {
        const ACROSS: usize = 48;
        let around = ring_box(rings.clone().flatten());
        let shape = Bands::new(rings);
        let (mut inside, mut on_land) = (0, 0);
        for i in 0..ACROSS * ACROSS {
            let p = [
                around[0] + ((i % ACROSS) as f64 + 0.5) / ACROSS as f64 * (around[2] - around[0]),
                around[1] + ((i / ACROSS) as f64 + 0.5) / ACROSS as f64 * (around[3] - around[1]),
            ];
            if shape.holds(p) {
                inside += 1;
                on_land += self.holds(p) as usize;
            }
        }
        (inside > 0).then(|| on_land as f64 / inside as f64)
    }

    /// Whether any of a line is on land or within reach of it.
    fn touches(&self, a: Point, b: Point, len: f64) -> bool {
        pieces(a, b, len, PIECE).any(|piece| self.sides(piece[0], piece[1]).1)
    }

    /// The stretches of shore inside a box.
    fn coast_in(&self, b: &Box4) -> impl Iterator<Item = &[Point; 2]> + '_ {
        let (c0, c1) = (
            self.cell_clamped([b[0], b[1]]).unwrap(),
            self.cell_clamped([b[2], b[3]]).unwrap(),
        );
        let off = !boxes_meet(b, &self.window);
        (c0 / GRID..=c1 / GRID)
            .flat_map(move |y| (c0 % GRID..=c1 % GRID).map(move |x| y * GRID + x))
            .filter(move |_| !off)
            .flat_map(move |c| self.coast[c].iter())
    }
}

/// Roads, for finding the borders in water that a bridge or causeway
/// crosses.
pub struct Roads {
    cells: HashMap<(i32, i32), Vec<[Point; 2]>>,
}

/// Degrees to a side of the squares roads are sorted into.
const ROAD_CELL: f64 = 0.01;

fn road_cell(p: Point) -> (i32, i32) {
    (
        (p[0] / ROAD_CELL).floor() as i32,
        (p[1] / ROAD_CELL).floor() as i32,
    )
}

/// Whether two lines cross or touch.
fn lines_cross(s: &[Point; 2], t: &[Point; 2]) -> bool {
    let turn = |a: Point, b: Point, c: Point| {
        (b[0] - a[0]) * (c[1] - a[1]) - (b[1] - a[1]) * (c[0] - a[0])
    };
    let (d1, d2) = (turn(t[0], t[1], s[0]), turn(t[0], t[1], s[1]));
    let (d3, d4) = (turn(s[0], s[1], t[0]), turn(s[0], s[1], t[1]));
    d1 * d2 <= 0.0 && d3 * d4 <= 0.0 && boxes_meet(&ring_box(s.iter()), &ring_box(t.iter()))
}

impl Roads {
    pub fn new(lines: &[Vec<Point>]) -> Roads {
        let mut cells: HashMap<(i32, i32), Vec<[Point; 2]>> = HashMap::new();
        for line in lines {
            for w in line.windows(2) {
                let (a, b) = (w[0], w[1]);
                // Roads come in short stretches; a long one is cut up so
                // that each lands in the few squares it passes through.
                let n = (((b[0] - a[0]).abs().max((b[1] - a[1]).abs()) / ROAD_CELL).ceil()
                    as usize)
                    .clamp(1, 10_000);
                for j in 0..n {
                    let at = |j: usize| {
                        let t = j as f64 / n as f64;
                        [a[0] + t * (b[0] - a[0]), a[1] + t * (b[1] - a[1])]
                    };
                    let piece = [at(j), at(j + 1)];
                    let (c0, c1) = (road_cell(piece[0]), road_cell(piece[1]));
                    for x in c0.0.min(c1.0)..=c0.0.max(c1.0) {
                        for y in c0.1.min(c1.1)..=c0.1.max(c1.1) {
                            cells.entry((x, y)).or_default().push(piece);
                        }
                    }
                }
            }
        }
        Roads { cells }
    }

    /// Roads from a GeoJSON file of lines.
    pub fn from_geojson(root: &Value) -> Result<Roads, String> {
        let feats = root
            .get("features")
            .and_then(Value::as_array)
            .ok_or("roads file is not a GeoJSON feature collection (no 'features' list)")?;
        let bad = || "roads file has malformed coordinates".to_string();
        let line = |v: &Value| -> Result<Vec<Point>, String> {
            v.as_array()
                .ok_or_else(bad)?
                .iter()
                .map(|p| Some([p.get(0)?.as_f64()?, p.get(1)?.as_f64()?]))
                .collect::<Option<Vec<Point>>>()
                .ok_or_else(bad)
        };
        let mut lines = Vec::new();
        for f in feats {
            let Some(geom) = f.get("geometry").filter(|g| !g.is_null()) else {
                continue;
            };
            let coords = geom.get("coordinates").ok_or_else(bad)?;
            match geom.get("type").and_then(Value::as_str) {
                Some("LineString") => lines.push(line(coords)?),
                Some("MultiLineString") => {
                    for l in coords.as_array().ok_or_else(bad)? {
                        lines.push(line(l)?);
                    }
                }
                _ => {}
            }
        }
        Ok(Roads::new(&lines))
    }

    /// Whether any road crosses the line from `s[0]` to `s[1]`.
    fn crosses(&self, s: &[Point; 2]) -> bool {
        if self.cells.is_empty() {
            return false;
        }
        let n = (((s[1][0] - s[0][0]).abs().max((s[1][1] - s[0][1]).abs()) / ROAD_CELL).ceil()
            as usize)
            .clamp(1, 100_000);
        (0..n).any(|j| {
            let at = |j: usize| {
                let t = j as f64 / n as f64;
                [
                    s[0][0] + t * (s[1][0] - s[0][0]),
                    s[0][1] + t * (s[1][1] - s[0][1]),
                ]
            };
            let piece = [at(j), at(j + 1)];
            let (c0, c1) = (road_cell(piece[0]), road_cell(piece[1]));
            (c0.0.min(c1.0)..=c0.0.max(c1.0)).any(|x| {
                (c0.1.min(c1.1)..=c0.1.max(c1.1)).any(|y| {
                    self.cells
                        .get(&(x, y))
                        .is_some_and(|roads| roads.iter().any(|r| lines_cross(&piece, r)))
                })
            })
        })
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

/// What looking at the water changed.
#[derive(Clone, Debug, Default)]
pub struct WaterCount {
    /// Borders running through water that no longer join their precincts.
    pub dropped: usize,
    /// Borders through water kept because the water is narrow.
    pub narrow: usize,
    /// Borders through water kept because a road crosses there.
    pub bridged: usize,
    /// Precincts that are water throughout. Each keeps a single border.
    pub water_units: usize,
    /// Parts of precincts with no border of their own (islets, mostly),
    /// counted with the rest of their precinct.
    pub absorbed: usize,
    /// Parts of precincts cut off from everything, joined to another part of
    /// the same precinct as the nearest land.
    pub rejoined: usize,
    /// Small pieces of precincts, away from the main piece, whose borders
    /// were left out. They are among the parts counted in `absorbed`.
    pub slivers: usize,
}

pub struct Built {
    /// Square metres.
    pub area: Vec<f64>,
    /// Metres of each precinct's outline that it shares with no neighbor:
    /// the state line, the coast, and borders that run through open water.
    pub ext_perim: Vec<f64>,
    /// (u, v, metres of shared border), u < v, sorted. Links have length 0.
    pub edges: Vec<(u32, u32, f64)>,
    pub links: Vec<Link>,
    /// Segments claimed by three or more precincts, a sign of overlapping shapes.
    pub overlaps: usize,
    /// How many parts each precinct is in: pieces of it that touch neither
    /// each other nor, through a border of their own, the same neighbors.
    pub parts: Vec<u32>,
    /// (u, part of u, v, part of v) for every border and link: which parts
    /// it joins, numbered from 0 within each precinct. u < v, in the order
    /// of `edges`.
    pub joins: Vec<(u32, u32, u32, u32)>,
    /// Pairs of precincts that touch but are not neighbors, with the metres
    /// of border between them: those that touch only in open water, or only
    /// through a sliver of one of them. u < v, sorted.
    pub apart: Vec<(u32, u32, f64)>,
    /// Pairs of precincts with a border through water that still joins
    /// them, and whether that is for a road (true) or because the water is
    /// narrow. u < v, sorted.
    pub across: Vec<(u32, u32, bool)>,
    pub water: WaterCount,
}

const NONE: u32 = u32::MAX;

fn find(p: &mut [u32], mut x: u32) -> u32 {
    while p[x as usize] != x {
        p[x as usize] = p[p[x as usize] as usize];
        x = p[x as usize];
    }
    x
}

/// Join two groups; the lower number stays the name of the group.
fn union(p: &mut [u32], a: u32, b: u32) {
    let (ra, rb) = (find(p, a), find(p, b));
    if ra != rb {
        p[ra.max(rb) as usize] = ra.min(rb);
    }
}

type Flat = [f64; 2];
type Box4 = [f64; 4]; // min x, min y, max x, max y
/// Width of a water crossing in metres, and the part at each end.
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

/// The closest approach of two segments that do not cross, and the point
/// on each where it happens.
fn segment_bridge(s: &[Flat; 2], t: &[Flat; 2]) -> (f64, Flat, Flat) {
    let foot = |p: Flat, a: Flat, b: Flat| {
        let (vx, vy) = (b[0] - a[0], b[1] - a[1]);
        let len2 = vx * vx + vy * vy;
        let u = if len2 > 0.0 {
            (((p[0] - a[0]) * vx + (p[1] - a[1]) * vy) / len2).clamp(0.0, 1.0)
        } else {
            0.0
        };
        [a[0] + u * vx, a[1] + u * vy]
    };
    [
        (s[0], foot(s[0], t[0], t[1])),
        (s[1], foot(s[1], t[0], t[1])),
        (foot(t[0], s[0], s[1]), t[0]),
        (foot(t[1], s[0], s[1]), t[1]),
    ]
    .into_iter()
    .map(|(p, q)| ((p[0] - q[0]).hypot(p[1] - q[1]), p, q))
    .min_by(|x, y| x.0.total_cmp(&y.0))
    .unwrap()
}

/// Whether two sets of short lines, in degrees, come within `limit` metres
/// of each other.
fn near(a: &[[Point; 2]], b: &[[Point; 2]], limit: f64) -> bool {
    near_through(a, b, limit, |_| true)
}

/// As `near`, counting only places where `through` holds for the point
/// midway between the two.
fn near_through(
    a: &[[Point; 2]],
    b: &[[Point; 2]],
    limit: f64,
    through: impl Fn(Point) -> bool,
) -> bool {
    if a.is_empty() || b.is_empty() {
        return false;
    }
    // A flat map centred between the two is exact enough at this range.
    let (kx, ky) = per_degree(0.5 * (a[0][0][1] + b[0][0][1]));
    let flat = |s: &[Point; 2]| [[s[0][0] * kx, s[0][1] * ky], [s[1][0] * kx, s[1][1] * ky]];
    let cell = |x: f64| (x / limit).floor() as i64;
    let mut cells: HashMap<(i64, i64), Vec<[Flat; 2]>> = HashMap::new();
    for t in b.iter().map(flat) {
        for x in cell(t[0][0].min(t[1][0]))..=cell(t[0][0].max(t[1][0])) {
            for y in cell(t[0][1].min(t[1][1]))..=cell(t[0][1].max(t[1][1])) {
                cells.entry((x, y)).or_default().push(t);
            }
        }
    }
    a.iter().map(flat).any(|s| {
        (cell(s[0][0].min(s[1][0])) - 1..=cell(s[0][0].max(s[1][0])) + 1).any(|x| {
            (cell(s[0][1].min(s[1][1])) - 1..=cell(s[0][1].max(s[1][1])) + 1).any(|y| {
                cells.get(&(x, y)).is_some_and(|ts| {
                    ts.iter().any(|t| {
                        let (gap, p, q) = segment_bridge(&s, t);
                        gap <= limit
                            && through([0.5 * (p[0] + q[0]) / kx, 0.5 * (p[1] + q[1]) / ky])
                    })
                })
            })
        })
    })
}

/// The land edge of one part of a precinct: where a crossing of the water
/// to or from it would start.
struct Shore {
    /// In degrees, for measuring short distances exactly.
    deg: Vec<[Point; 2]>,
    /// On one flat map of the whole state, for ranking crossings.
    flat: Vec<[Flat; 2]>,
    /// False if no land was found in the part and its outline stands in.
    real: bool,
}

/// The parts of every precinct as first found: its polygons, with those
/// that share an edge counted as one part.
struct Raw<'a> {
    shapes: &'a [Shape],
    land: Option<&'a Land>,
    /// The precinct each part belongs to.
    unit: Vec<u32>,
    /// Which of the precinct's polygons make up each part.
    polys: Vec<Vec<u32>>,
    /// Who uses each segment: [first part, second part]. A precinct that
    /// uses a segment twice itself owns both sides of it.
    owners: HashMap<Key, [u32; 2]>,
    /// The flat map: metres per radian each way, and whether the state lies
    /// across the 180th meridian (Alaska), so that western longitudes are
    /// moved up to keep neighbors close.
    k: (f64, f64),
    wraps: bool,
    shores: RefCell<Vec<Option<Rc<Shore>>>>,
}

impl Raw<'_> {
    fn rings(&self, p: u32) -> impl Iterator<Item = &Vec<Point>> + Clone + '_ {
        let shape = &self.shapes[self.unit[p as usize] as usize];
        self.polys[p as usize]
            .iter()
            .flat_map(move |&k| shape.polys[k as usize].iter())
    }

    fn lon(&self, x: f64) -> f64 {
        if self.wraps && x < 0.0 { x + 360.0 } else { x }
    }

    fn flat(&self, p: Point) -> Flat {
        [
            self.lon(p[0]).to_radians() * self.k.0,
            p[1].to_radians() * self.k.1,
        ]
    }

    /// The box around a part on the flat map.
    fn flat_box(&self, p: u32) -> Box4 {
        self.rings(p).flatten().map(|&q| self.flat(q)).fold(
            [f64::MAX, f64::MAX, f64::MIN, f64::MIN],
            |b, q| {
                [
                    b[0].min(q[0]),
                    b[1].min(q[1]),
                    b[2].max(q[0]),
                    b[3].max(q[1]),
                ]
            },
        )
    }

    /// The part's outline, leaving out seams between its own polygons, with
    /// whether each segment is shared with no other precinct.
    fn outline(&self, p: u32) -> impl Iterator<Item = (Point, Point, bool)> + '_ {
        self.rings(p)
            .flat_map(|ring| segments(ring))
            .filter_map(|(a, b)| {
                let [first, second] = self.owners[&key(a, b)];
                (first != second).then_some((a, b, second == NONE))
            })
    }

    fn shore(&self, p: u32) -> Rc<Shore> {
        if let Some(s) = &self.shores.borrow()[p as usize] {
            return s.clone();
        }
        let mut deg: Vec<[Point; 2]> = Vec::new();
        let mut real = true;
        if let Some(land) = self.land {
            // Outline on land: borders with land to both sides, and outer
            // edges on or beside land (a shore drawn finely is rarely
            // exactly where the land map has it).
            for (a, b, outer) in self.outline(p) {
                for piece in pieces(a, b, segment_length(a, b), PIECE) {
                    let (all, any) = land.sides(piece[0], piece[1]);
                    if if outer { any } else { all } {
                        deg.push(piece);
                    }
                }
            }
            // The shore itself where it runs through the part, clear of
            // the part's own edge.
            let around = ring_box(self.rings(p).flatten());
            let mut inside: Option<Bands> = None;
            for piece in land.coast_in(&around) {
                let [_, left, right] = beside(piece[0], piece[1]);
                let bands = inside.get_or_insert_with(|| Bands::new(self.rings(p)));
                if bands.holds(left) && bands.holds(right) {
                    deg.push(*piece);
                }
            }
            real = !deg.is_empty();
        }
        if deg.is_empty() {
            deg = self
                .outline(p)
                .filter(|s| s.2)
                .map(|(a, b, _)| [a, b])
                .collect();
        }
        if deg.is_empty() {
            deg = self.outline(p).map(|(a, b, _)| [a, b]).collect();
        }
        for s in &mut deg {
            s[0][0] = self.lon(s[0][0]);
            s[1][0] = self.lon(s[1][0]);
        }
        let flat = deg
            .iter()
            .map(|s| [self.flat(s[0]), self.flat(s[1])])
            .collect();
        let shore = Rc::new(Shore { deg, flat, real });
        self.shores.borrow_mut()[p as usize] = Some(shore.clone());
        shore
    }
}

/// A border between two parts of different precincts.
#[derive(Default)]
struct Border {
    /// Metres in all, and how many of them have land on both sides.
    len: f64,
    dry: f64,
    /// The segments that are not on land their whole length.
    wet: Vec<[Point; 2]>,
}

#[derive(Clone, Copy, PartialEq)]
enum Fate {
    Kept,
    Narrow,
    Bridged,
    Dropped,
}

/// Work out areas, borders and neighbors, then attach every island to the
/// nearest land already attached, starting from the mainland (the largest
/// connected group of precincts).
pub fn build(shapes: &[Shape]) -> Built {
    build_on(shapes, &Around::default())
}

/// What is known about the ground the precincts lie on.
#[derive(Default)]
pub struct Around<'a> {
    /// Where the land is. With it, a border that runs through water joins
    /// its two precincts only if it also runs far enough over land, the
    /// water is narrow, or a road crosses it; and a precinct that is all
    /// water keeps one border only, so that no district reaches across it.
    pub land: Option<&'a Land>,
    /// Roads, for the borders in water that a bridge crosses.
    pub roads: Option<&'a Roads>,
    /// The population of each precinct. With `land`, a precinct that is
    /// nearly all water and nearly empty is counted as water too.
    pub people: Option<&'a [f64]>,
    /// Precincts known to be water whatever the land map says of them.
    pub water: Option<&'a [bool]>,
}

/// As `build`, knowing something of the ground.
pub fn build_on(shapes: &[Shape], around: &Around) -> Built {
    let n = shapes.len();
    let (land, roads) = (around.land, around.roads);

    // Parts: a precinct's polygons, those sharing an edge counted together.
    let mut raw = Raw {
        shapes,
        land,
        unit: Vec::new(),
        polys: Vec::new(),
        owners: HashMap::new(),
        k: (0.0, 0.0),
        wraps: false,
        shores: RefCell::new(Vec::new()),
    };
    let mut first: Vec<u32> = Vec::with_capacity(n + 1);
    let mut overlaps = 0;
    let mut seen: HashMap<Key, (u32, u32)> = HashMap::new();
    for (i, shape) in shapes.iter().enumerate() {
        seen.clear();
        let count = shape.polys.len();
        let mut together: Vec<u32> = (0..count as u32).collect();
        for (k, poly) in shape.polys.iter().enumerate() {
            for (a, b) in poly.iter().flat_map(|ring| segments(ring)) {
                match seen.entry(key(a, b)) {
                    Entry::Occupied(mut e) => {
                        e.get_mut().1 += 1;
                        union(&mut together, e.get().0, k as u32);
                    }
                    Entry::Vacant(e) => {
                        e.insert((k as u32, 1));
                    }
                }
            }
        }
        first.push(raw.unit.len() as u32);
        let mut part_of = vec![NONE; count];
        for k in 0..count {
            let lead = find(&mut together, k as u32) as usize;
            if part_of[lead] == NONE {
                part_of[lead] = raw.unit.len() as u32;
                raw.unit.push(i as u32);
                raw.polys.push(Vec::new());
            }
            part_of[k] = part_of[lead];
            raw.polys[part_of[k] as usize].push(k as u32);
        }
        if count == 0 {
            raw.unit.push(i as u32);
            raw.polys.push(Vec::new());
        }
        for (k, &(poly, uses)) in &seen {
            let p = part_of[poly as usize];
            match raw.owners.get_mut(k) {
                None => {
                    raw.owners.insert(*k, [p, if uses > 1 { p } else { NONE }]);
                }
                Some(e) if e[1] == NONE => e[1] = p,
                Some(_) => overlaps += 1,
            }
        }
    }
    let total = raw.unit.len();
    first.push(total as u32);
    raw.shores = RefCell::new(vec![None; total]);
    // One flat map of the whole state is accurate enough to rank crossings.
    let extent = ring_box(
        shapes
            .iter()
            .flat_map(|s| s.polys.iter().flatten().flatten()),
    );
    raw.k = scale(0.5 * (extent[1] + extent[3]));
    raw.wraps = extent[2] - extent[0] > 180.0;
    let raw = raw;

    // Areas, outer edges and borders, in file order so that sums come out
    // the same on every run.
    let mut area = vec![0.0; n];
    let mut part_area = vec![0.0; total];
    let mut ext_perim = vec![0.0; n];
    let mut dry = vec![land.is_none(); total];
    let mut shared: HashMap<(u32, u32), Border> = HashMap::new();
    for p in 0..total as u32 {
        let i = raw.unit[p as usize] as usize;
        for &k in &raw.polys[p as usize] {
            for (r, ring) in shapes[i].polys[k as usize].iter().enumerate() {
                let a = ring_area(ring);
                area[i] += if r == 0 { a } else { -a };
                part_area[p as usize] += if r == 0 { a } else { -a };
                for (a, b) in segments(ring) {
                    let [one, two] = raw.owners[&key(a, b)];
                    let len = segment_length(a, b);
                    if two == NONE {
                        ext_perim[i] += len;
                        if !dry[p as usize] && land.is_some_and(|l| l.touches(a, b, len)) {
                            dry[p as usize] = true;
                        }
                    } else if one != two && one == p {
                        let e = shared.entry((one.min(two), one.max(two))).or_default();
                        e.len += len;
                        if let Some(land) = land {
                            let on_land = land.dry_length(a, b, len);
                            e.dry += on_land;
                            if on_land < len {
                                e.wet.push([a, b]);
                            }
                            if on_land > 0.0 {
                                dry[one as usize] = true;
                                dry[two as usize] = true;
                            }
                        }
                    }
                }
            }
        }
    }
    for a in &mut area {
        *a = a.max(0.0);
    }
    let mut borders: Vec<((u32, u32), Border)> = shared.into_iter().collect();
    borders.sort_by_key(|b| b.0);

    // Which borders join their precincts.
    let mut water = WaterCount::default();
    let mut wet: Vec<bool> = (0..total as u32)
        .map(|p| !dry[p as usize] && !raw.shore(p).real)
        .collect();
    for u in 0..n {
        let named = around.water.is_some_and(|w| w[u]);
        let empty = || {
            let (Some(land), Some(people)) = (land, around.people) else {
                return false;
            };
            (people[u] < EMPTY * area[u] / 1e6 || people[u] < FEW)
                && land
                    .share(shapes[u].polys.iter().flatten())
                    .is_some_and(|s| s < WATER_SHARE)
        };
        if named || empty() {
            wet[first[u] as usize..first[u + 1] as usize].fill(true);
        }
    }
    // Slivers: pieces with little land beside the precinct's largest.
    let mut sliver = vec![false; total];
    for u in 0..n {
        let parts: Vec<u32> = (first[u]..first[u + 1])
            .filter(|&p| !wet[p as usize])
            .collect();
        if parts.len() < 2 {
            continue;
        }
        let ground: Vec<f64> = parts
            .iter()
            .map(|&p| {
                let on_land = land.and_then(|l| l.share(raw.rings(p))).unwrap_or(1.0);
                part_area[p as usize].max(0.0) * on_land
            })
            .collect();
        let most = ground.iter().copied().fold(0.0, f64::max);
        for (&p, &g) in parts.iter().zip(&ground) {
            if g < SLIVER * most {
                sliver[p as usize] = true;
                water.slivers += 1;
            }
        }
    }
    let mut fate: Vec<Fate> = borders
        .iter()
        .map(|&((a, b), ref e)| {
            if wet[a as usize] || wet[b as usize] || sliver[a as usize] || sliver[b as usize] {
                Fate::Dropped
            } else if land.is_none() || e.dry >= LAND_ENOUGH || e.wet.is_empty() {
                Fate::Kept
            } else if near(&raw.shore(a).deg, &raw.shore(b).deg, NARROW_WATER) {
                Fate::Narrow
            } else if roads.is_some_and(|r| e.wet.iter().any(|s| r.crosses(s))) {
                Fate::Bridged
            } else {
                Fate::Dropped
            }
        })
        .collect();
    water.narrow = fate.iter().filter(|&&f| f == Fate::Narrow).count();
    water.bridged = fate.iter().filter(|&&f| f == Fate::Bridged).count();

    // `whole` groups parts counted as one part from here on; `reach` groups
    // parts that can be reached from each other.
    let mut whole: Vec<u32> = (0..total as u32).collect();
    let mut reach: Vec<u32> = (0..total as u32).collect();
    let mut joined = vec![false; total];
    for (&((a, b), _), _) in borders.iter().zip(&fate).filter(|x| *x.1 != Fate::Dropped) {
        joined[a as usize] = true;
        joined[b as usize] = true;
        union(&mut reach, a, b);
    }
    let all_water: Vec<bool> = (0..n)
        .map(|u| (first[u]..first[u + 1]).all(|p| wet[p as usize]))
        .collect();

    // Water that is a precinct of its own separates the land on its two
    // sides no more than water inside precincts does: where it is narrow,
    // the precincts facing each other across it are neighbors.
    let mut spans: Vec<(u32, u32)> = Vec::new();
    if land.is_some() {
        let mut banks: Vec<Vec<u32>> = vec![Vec::new(); n];
        let mut touching: std::collections::HashSet<(u32, u32)> = Default::default();
        for (&((a, b), _), &f) in borders.iter().zip(&fate) {
            if f != Fate::Dropped {
                touching.insert((a, b));
            }
            for (x, y) in [(a, b), (b, a)] {
                let u = raw.unit[x as usize] as usize;
                if all_water[u] && !wet[y as usize] && !sliver[y as usize] {
                    banks[u].push(y);
                }
            }
        }
        let boxes: Vec<Option<Box4>> = (0..total as u32).map(|_| None).collect();
        let boxes = RefCell::new(boxes);
        let flat_box =
            |p: u32| *boxes.borrow_mut()[p as usize].get_or_insert_with(|| raw.flat_box(p));
        for u in 0..n {
            banks[u].sort_unstable();
            banks[u].dedup();
            if banks[u].len() < 2 {
                continue;
            }
            let inside = Bands::new(shapes[u].polys.iter().flatten());
            let through = |mut mid: Point| {
                if raw.wraps && mid[0] > 180.0 {
                    mid[0] -= 360.0;
                }
                inside.holds(mid)
            };
            for (i, &a) in banks[u].iter().enumerate() {
                for &b in &banks[u][i + 1..] {
                    // The one flat map of the state stretches distances by
                    // up to a half in the far north, hence the slack.
                    if touching.contains(&(a, b))
                        || box_gap(&flat_box(a), &flat_box(b)) > 2.0 * NARROW_WATER
                        || !near_through(
                            &raw.shore(a).deg,
                            &raw.shore(b).deg,
                            NARROW_WATER,
                            through,
                        )
                    {
                        continue;
                    }
                    touching.insert((a, b));
                    joined[a as usize] = true;
                    joined[b as usize] = true;
                    union(&mut reach, a, b);
                    if raw.unit[a as usize] == raw.unit[b as usize] {
                        if find(&mut whole, a) != find(&mut whole, b) {
                            union(&mut whole, a, b);
                            water.rejoined += 1;
                        }
                    } else {
                        spans.push((a, b));
                        water.narrow += 1;
                    }
                }
            }
        }
    }
    // A part with no border of its own (an islet, a stretch of water) is
    // counted with the rest of its precinct.
    for u in 0..n {
        let parts = first[u]..first[u + 1];
        let anchor = parts
            .clone()
            .find(|&p| joined[p as usize])
            .unwrap_or(parts.start);
        for p in parts {
            if !joined[p as usize] && p != anchor {
                union(&mut whole, p, anchor);
                union(&mut reach, p, anchor);
                water.absorbed += 1;
            }
        }
    }
    // Islands: land cut off from the mainland, joined to it shore to shore.
    // Water and slivers are left out, so that no crossing starts or ends
    // in them.
    let afloat: Vec<bool> = (0..total)
        .map(|p| wet[p] || sliver[p] || all_water[raw.unit[p] as usize])
        .collect();
    let (mut links, mut crossings) =
        connect_islands(&raw, &mut reach, &mut whole, &mut water, &afloat);
    // A precinct that is water throughout keeps its longest border with a
    // precinct that is not, or with a water precinct already placed.
    water.water_units = all_water.iter().filter(|&&w| w).count();
    let mut placed: Vec<bool> = all_water.iter().map(|&w| !w).collect();
    let mut touching: Vec<Vec<usize>> = vec![Vec::new(); n];
    for (at, &((a, b), _)) in borders.iter().enumerate() {
        for u in [raw.unit[a as usize], raw.unit[b as usize]] {
            if all_water[u as usize] {
                touching[u as usize].push(at);
            }
        }
    }
    loop {
        let mut progress = false;
        for u in (0..n).filter(|&u| all_water[u]) {
            if placed[u] {
                continue;
            }
            let other = |at: usize| {
                let (a, b) = borders[at].0;
                let (ua, ub) = (raw.unit[a as usize], raw.unit[b as usize]);
                if ua as usize == u { ub } else { ua }
            };
            let best = touching[u]
                .iter()
                .copied()
                .filter(|&at| placed[other(at) as usize])
                .max_by(|&x, &y| {
                    borders[x]
                        .1
                        .len
                        .total_cmp(&borders[y].1.len)
                        .then(y.cmp(&x))
                });
            if let Some(at) = best {
                fate[at] = Fate::Kept;
                let (a, b) = borders[at].0;
                union(&mut reach, a, b);
                placed[u] = true;
                progress = true;
            }
        }
        if !progress {
            break;
        }
    }
    water.dropped = fate.iter().filter(|&&f| f == Fate::Dropped).count();

    // Water that touches nothing at all is placed like an island.
    let (more, more_crossings) = connect_islands(
        &raw,
        &mut reach,
        &mut whole,
        &mut water,
        &vec![false; total],
    );
    links.extend(more);
    crossings.extend(more_crossings);

    // Parts as they ended up, numbered within each precinct.
    let mut number = vec![NONE; total];
    let mut parts = vec![0u32; n];
    for u in 0..n {
        for p in first[u]..first[u + 1] {
            let lead = find(&mut whole, p) as usize;
            if number[lead] == NONE {
                number[lead] = parts[u];
                parts[u] += 1;
            }
            number[p as usize] = number[lead];
        }
    }
    let mut lengths: std::collections::BTreeMap<(u32, u32), f64> = Default::default();
    let mut lost: std::collections::BTreeMap<(u32, u32), f64> = Default::default();
    let mut joins = Vec::new();
    let mut join = |a: u32, b: u32, len: f64| {
        let (a, b) = if raw.unit[a as usize] < raw.unit[b as usize] {
            (a, b)
        } else {
            (b, a)
        };
        let (u, v) = (raw.unit[a as usize], raw.unit[b as usize]);
        *lengths.entry((u, v)).or_insert(0.0) += len;
        joins.push((u, number[a as usize], v, number[b as usize]));
    };
    let mut across = Vec::new();
    for (&((a, b), ref e), &f) in borders.iter().zip(&fate) {
        let (u, v) = (raw.unit[a as usize], raw.unit[b as usize]);
        if f == Fate::Dropped {
            ext_perim[u as usize] += e.len;
            ext_perim[v as usize] += e.len;
            *lost.entry((u.min(v), u.max(v))).or_insert(0.0) += e.len;
        } else {
            join(a, b, e.len);
            if f != Fate::Kept {
                across.push((u.min(v), u.max(v), f == Fate::Bridged));
            }
        }
    }
    for &(a, b) in crossings.iter().chain(&spans) {
        join(a, b, 0.0);
    }
    for &(a, b) in &spans {
        let (u, v) = (raw.unit[a as usize], raw.unit[b as usize]);
        across.push((u.min(v), u.max(v), false));
    }
    across.sort_unstable();
    across.dedup_by_key(|x| (x.0, x.1));
    joins.sort_unstable_by_key(|&(u, pu, v, pv)| (u, v, pu, pv));
    joins.dedup();
    let apart = lost
        .into_iter()
        .filter(|(pair, _)| lengths.get(pair).is_none_or(|&len| len == 0.0))
        .map(|((u, v), len)| (u, v, len))
        .collect();
    Built {
        area,
        ext_perim,
        edges: lengths
            .into_iter()
            .map(|((u, v), len)| (u, v, len))
            .collect(),
        links,
        overlaps,
        parts,
        joins,
        apart,
        across,
        water,
    }
}

/// For every group of parts cut off from the largest group, find the
/// narrowest water crossing to land already attached. A crossing between
/// two parts of one precinct makes them one part; any other is returned as
/// a link, with the two parts it joins. Parts marked in `skip` take no part:
/// nothing is attached to them and they are not attached.
fn connect_islands(
    raw: &Raw,
    reach: &mut [u32],
    whole: &mut [u32],
    water: &mut WaterCount,
    skip: &[bool],
) -> (Vec<Link>, Vec<(u32, u32)>) {
    let total = raw.unit.len();
    let root: Vec<u32> = (0..total as u32).map(|p| find(reach, p)).collect();
    let mut size = vec![0usize; total];
    for (p, &r) in root.iter().enumerate() {
        size[r as usize] += !skip[p] as usize;
    }
    let main = (0..total)
        .max_by_key(|&r| (size[r], std::cmp::Reverse(r)))
        .unwrap() as u32;
    if size[main as usize] == size.iter().sum::<usize>() {
        return (Vec::new(), Vec::new());
    }
    let boxes: Vec<Box4> = (0..total as u32).map(|p| raw.flat_box(p)).collect();
    let around = |parts: &[u32]| {
        parts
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
    // Narrowest crossing between two sets of parts, if under `best`.
    let closest = |from: &[u32], to: &[u32], mut best: Crossing| {
        let from_box = around(from);
        if from.is_empty() || to.is_empty() || box_gap(&from_box, &around(to)) >= best.0 {
            return best;
        }
        // Nearest parts first; stop once none left can do better.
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
                let (here, there) = (raw.shore(v), raw.shore(m));
                for s in &here.flat {
                    let s_box = [
                        s[0][0].min(s[1][0]),
                        s[0][1].min(s[1][1]),
                        s[0][0].max(s[1][0]),
                        s[0][1].max(s[1][1]),
                    ];
                    if box_gap(&s_box, &boxes[m as usize]) >= best.0 {
                        continue;
                    }
                    for t in &there.flat {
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
    let parts_of = |r: u32| -> Vec<u32> {
        (0..total as u32)
            .filter(|&p| root[p as usize] == r && !skip[p as usize])
            .collect()
    };
    let mut waiting: Vec<(u32, Vec<u32>, Crossing)> = (0..total as u32)
        .filter(|&r| r != main && size[r as usize] > 0)
        .map(|r| (r, parts_of(r), (f64::MAX, NONE, NONE)))
        .collect();
    let mut newest = parts_of(main);
    let mut links = Vec::new();
    let mut crossings = Vec::new();
    let unit = |p: u32| raw.unit[p as usize];
    while !waiting.is_empty() {
        for (_, parts, best) in &mut waiting {
            *best = closest(parts, &newest, *best);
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
        let (_, parts, best) = waiting.remove(next);
        if best.1 == NONE {
            break; // shapes without any outline cannot be placed
        }
        if unit(best.1) == unit(best.2) {
            union(whole, best.1, best.2);
            water.rejoined += 1;
        } else {
            let mut units: Vec<u32> = parts.iter().map(|&p| unit(p)).collect();
            units.sort_unstable();
            units.dedup();
            links.push(Link {
                island: unit(best.1),
                mainland: unit(best.2),
                meters: best.0,
                units: units.len(),
            });
            crossings.push((best.1, best.2));
        }
        // What was attached is joined up, for whoever looks next.
        union(reach, best.1, best.2);
        newest = parts;
    }
    (links, crossings)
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

/// Whether `text` fits `pattern`, in which `?` stands for any one character
/// and `*` for any run of characters.
pub fn matches(pattern: &str, text: &str) -> bool {
    let (p, t): (Vec<char>, Vec<char>) = (pattern.chars().collect(), text.chars().collect());
    // fits[j]: the pattern so far fits the first j characters of the text.
    let mut fits = vec![false; t.len() + 1];
    fits[0] = true;
    for &c in &p {
        let mut next = vec![false; t.len() + 1];
        for j in 0..=t.len() {
            next[j] = if c == '*' {
                fits[j] || (j > 0 && next[j - 1])
            } else {
                j > 0 && fits[j - 1] && (c == '?' || c == t[j - 1])
            };
        }
        fits = next;
    }
    fits[t.len()]
}

/// One numeric column for every precinct, from whichever table has it.
/// A precinct with no row or an empty cell counts as 0.
pub fn column(shapes: &[Shape], tables: &[Table], name: &str) -> Result<Vec<f64>, String> {
    let (table, at) = tables
        .iter()
        .rev()
        .find_map(|t| Some((t, t.columns.iter().position(|c| c == name)?)))
        .ok_or_else(|| format!("no --data table has a column '{name}'"))?;
    Ok(shapes
        .iter()
        .map(|s| {
            table
                .rows
                .get(&s.id)
                .and_then(|row| row.get(at)?.parse().ok())
                .unwrap_or(0.0)
        })
        .collect())
}

fn number(x: f64) -> Value {
    if x.fract() == 0.0 && x.abs() < 9e15 {
        json!(x as i64)
    } else {
        json!(x)
    }
}

const RESERVED: [&str; 5] = ["id", "area", "boundary_perim", "boundary_node", "parts"];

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
            if built.parts[i] > 1 {
                m.insert("parts".into(), json!(built.parts[i]));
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
        // Which parts the border joins, where either precinct has several.
        let split = built.parts[u as usize] > 1 || built.parts[v as usize] > 1;
        let joins = built.joins.partition_point(|j| (j.0, j.2) < (u, v));
        let joins: Vec<(u32, u32)> = built.joins[joins..]
            .iter()
            .take_while(|j| (j.0, j.2) == (u, v))
            .map(|j| (j.1, j.3))
            .collect();
        for (a, b) in [(u, v), (v, u)] {
            let mut e = json!({"id": shapes[b as usize].id, "shared_perim": len});
            // A link is a crossing of open water, not a border.
            if len == 0.0 && linked.contains(&(u, v)) {
                e["water_link"] = json!(true);
            }
            if let Ok(at) = built.across.binary_search_by_key(&(u, v), |x| (x.0, x.1)) {
                e["water"] = json!(if built.across[at].2 { "road" } else { "narrow" });
            }
            if split {
                e["parts"] = joins
                    .iter()
                    .map(|&(pu, pv)| {
                        if a == u {
                            json!([pu, pv])
                        } else {
                            json!([pv, pu])
                        }
                    })
                    .collect();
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
    let mut graph = json!({"directed": false, "multigraph": false, "graph": [], "nodes": nodes, "adjacency": adjacency});
    if !built.apart.is_empty() {
        // For the record: precincts that touch, but only in open water or
        // through a sliver of one of them.
        graph["left_out_borders"] = built
            .apart
            .iter()
            .map(|&(u, v, len)| json!([shapes[u as usize].id, shapes[v as usize].id, len.round()]))
            .collect();
    }
    Ok((graph, notes))
}
