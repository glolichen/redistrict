//! The map as a graph: one node per precinct or block, one edge per shared border.

use crate::rng::{Rng, stream};

/// Two-party vote counts per node for one contest.
#[derive(Clone, Debug)]
pub struct Election {
    pub name: String,
    pub a: Vec<f64>,
    pub b: Vec<f64>,
}

#[derive(Clone, Debug)]
pub struct Graph {
    /// Node identifiers as they appeared in the input, for writing plans back out.
    pub ids: Vec<String>,
    /// Compressed adjacency: neighbors of `v` are `nbrs[offsets[v]..offsets[v + 1]]`.
    pub offsets: Vec<u32>,
    pub nbrs: Vec<u32>,
    /// Shared border length, parallel to `nbrs`.
    pub nbr_len: Vec<f64>,
    /// Each undirected edge once, with `u < v`.
    pub edges: Vec<(u32, u32)>,
    pub pop: Vec<u64>,
    pub area: Vec<f64>,
    /// Length of each node's border with the outside of the state.
    pub ext_perim: Vec<f64>,
    pub county: Vec<u32>,
    pub n_counties: usize,
    pub county_pop: Vec<f64>,
    pub elections: Vec<Election>,
    pub total_pop: u64,
    /// False when the input had no areas or border lengths.
    pub has_geometry: bool,
    /// Units drawn as several parts that do not touch each other, if there
    /// are any: `None` when every unit is in one part.
    pub parts: Option<Parts>,
}

/// Which part of a unit each border touches, where units come in several
/// parts that do not touch each other. A district is only in one piece on
/// the map if its parts connect through borders: two parts of the same unit
/// are not joined just by being the same unit.
///
/// Parts are numbered across the whole graph, each unit's in a row.
#[derive(Clone, Debug)]
pub struct Parts {
    /// Parts of unit `v` are `first[v]..first[v + 1]`.
    pub first: Vec<u32>,
    /// The unit each part belongs to.
    pub unit: Vec<u32>,
    /// Compressed adjacency over parts, as `offsets`/`nbrs` are over units.
    pub offsets: Vec<u32>,
    pub nbrs: Vec<u32>,
}

impl Parts {
    #[inline]
    pub fn of(&self, v: u32) -> std::ops::Range<u32> {
        self.first[v as usize]..self.first[v as usize + 1]
    }

    #[inline]
    pub fn count(&self, v: u32) -> u32 {
        self.first[v as usize + 1] - self.first[v as usize]
    }

    #[inline]
    pub fn neighbors(&self, p: u32) -> &[u32] {
        &self.nbrs[self.offsets[p as usize] as usize..self.offsets[p as usize + 1] as usize]
    }

    pub fn len(&self) -> usize {
        self.unit.len()
    }

    pub fn is_empty(&self) -> bool {
        self.unit.is_empty()
    }
}

/// Parts as a graph file gives them, for `Graph::build_parts`.
#[derive(Clone, Debug, Default)]
pub struct PartData {
    /// How many parts each unit has; at least 1.
    pub count: Vec<u32>,
    /// (unit, its part, neighbouring unit, its part), parts numbered from 0
    /// within their unit: the parts that a border between two units joins.
    /// A border between two one-part units needs no entry.
    pub joins: Vec<(u32, u32, u32, u32)>,
}

pub struct NodeData {
    pub ids: Vec<String>,
    pub pop: Vec<u64>,
    pub area: Vec<f64>,
    pub ext_perim: Vec<f64>,
    pub county: Vec<u32>,
    pub elections: Vec<Election>,
    pub has_geometry: bool,
}

impl Graph {
    pub fn build(nodes: NodeData, edge_list: Vec<(u32, u32, f64)>) -> Result<Graph, String> {
        Graph::build_parts(nodes, edge_list, None)
    }

    /// As `build`, for units that come in several parts.
    pub fn build_parts(
        nodes: NodeData,
        mut edge_list: Vec<(u32, u32, f64)>,
        parts: Option<PartData>,
    ) -> Result<Graph, String> {
        let n = nodes.ids.len();
        if n == 0 {
            return Err("graph has no nodes".into());
        }
        for e in edge_list.iter_mut() {
            if e.0 as usize >= n || e.1 as usize >= n {
                return Err(format!("edge ({}, {}) refers to a missing node", e.0, e.1));
            }
            if e.0 > e.1 {
                std::mem::swap(&mut e.0, &mut e.1);
            }
        }
        edge_list.retain(|e| e.0 != e.1);
        edge_list.sort_by_key(|e| (e.0, e.1));
        edge_list.dedup_by(|x, y| x.0 == y.0 && x.1 == y.1);

        let mut offsets = vec![0u32; n + 1];
        for &(u, v, _) in &edge_list {
            offsets[u as usize + 1] += 1;
            offsets[v as usize + 1] += 1;
        }
        for i in 0..n {
            offsets[i + 1] += offsets[i];
        }
        let mut cursor: Vec<u32> = offsets[..n].to_vec();
        let mut nbrs = vec![0u32; edge_list.len() * 2];
        let mut nbr_len = vec![0f64; edge_list.len() * 2];
        for &(u, v, len) in &edge_list {
            for (x, y) in [(u, v), (v, u)] {
                let c = &mut cursor[x as usize];
                nbrs[*c as usize] = y;
                nbr_len[*c as usize] = len;
                *c += 1;
            }
        }

        let n_counties = nodes
            .county
            .iter()
            .map(|&c| c as usize + 1)
            .max()
            .unwrap_or(1);
        let mut county_pop = vec![0f64; n_counties];
        for v in 0..n {
            county_pop[nodes.county[v] as usize] += nodes.pop[v] as f64;
        }
        let total_pop = nodes.pop.iter().sum();

        let edges: Vec<(u32, u32)> = edge_list.iter().map(|&(u, v, _)| (u, v)).collect();
        let parts = match parts {
            Some(data) => Parts::build(n, &edges, data)?,
            None => None,
        };
        let g = Graph {
            ids: nodes.ids,
            offsets,
            nbrs,
            nbr_len,
            edges,
            pop: nodes.pop,
            area: nodes.area,
            ext_perim: nodes.ext_perim,
            county: nodes.county,
            n_counties,
            county_pop,
            elections: nodes.elections,
            total_pop,
            has_geometry: nodes.has_geometry,
            parts,
        };
        let comps = g.component_sizes();
        if comps.len() > 1 {
            let shown: Vec<String> = comps.iter().take(8).map(|c| c.to_string()).collect();
            return Err(format!(
                "graph is not connected: {} pieces, sizes {}{}. Islands need an edge to the mainland before districts can be drawn.",
                comps.len(),
                shown.join(", "),
                if comps.len() > 8 { ", ..." } else { "" }
            ));
        }
        if let Some(p) = &g.parts {
            let reached = p.reach(0, |_| true);
            if reached != p.len() {
                return Err(format!(
                    "graph is not connected once the separate parts of units are told apart: {} of {} parts cannot be reached from the rest. Each part needs a border of its own.",
                    p.len() - reached,
                    p.len()
                ));
            }
        }
        Ok(g)
    }

    #[inline]
    pub fn n(&self) -> usize {
        self.ids.len()
    }

    #[inline]
    pub fn range(&self, v: u32) -> std::ops::Range<usize> {
        self.offsets[v as usize] as usize..self.offsets[v as usize + 1] as usize
    }

    #[inline]
    pub fn neighbors(&self, v: u32) -> &[u32] {
        &self.nbrs[self.range(v)]
    }

    /// Sizes of the connected components, largest first.
    pub fn component_sizes(&self) -> Vec<usize> {
        let n = self.n();
        let mut seen = vec![false; n];
        let mut sizes = Vec::new();
        let mut stack = Vec::new();
        for s in 0..n {
            if seen[s] {
                continue;
            }
            seen[s] = true;
            stack.push(s as u32);
            let mut size = 0;
            while let Some(v) = stack.pop() {
                size += 1;
                for &u in self.neighbors(v) {
                    if !seen[u as usize] {
                        seen[u as usize] = true;
                        stack.push(u);
                    }
                }
            }
            sizes.push(size);
        }
        sizes.sort_unstable_by(|a, b| b.cmp(a));
        sizes
    }

    /// A synthetic `w` by `h` grid for testing: unit squares, square counties
    /// of side `county_side`, denser and more party-A "cities", two elections.
    pub fn grid(w: usize, h: usize, county_side: usize, seed: u64) -> Graph {
        let mut rng = Rng::new(seed, stream::GRID);
        let n = w * h;
        let county_side = county_side.max(1);
        let counties_wide = w.div_ceil(county_side);
        let radius = (w.min(h) as f64 / 5.0).max(1.0);
        let cities: Vec<(f64, f64)> = (0..3)
            .map(|_| (rng.f64() * w as f64, rng.f64() * h as f64))
            .collect();

        let mut nodes = NodeData {
            ids: Vec::with_capacity(n),
            pop: Vec::with_capacity(n),
            area: vec![1.0; n],
            ext_perim: Vec::with_capacity(n),
            county: Vec::with_capacity(n),
            elections: vec![
                Election {
                    name: "E1".into(),
                    a: Vec::with_capacity(n),
                    b: Vec::with_capacity(n),
                },
                Election {
                    name: "E2".into(),
                    a: Vec::with_capacity(n),
                    b: Vec::with_capacity(n),
                },
            ],
            has_geometry: true,
        };
        let mut edges = Vec::with_capacity(2 * n);
        for y in 0..h {
            for x in 0..w {
                let i = (y * w + x) as u32;
                let urban = cities
                    .iter()
                    .map(|&(cx, cy)| {
                        let (dx, dy) = (x as f64 - cx, y as f64 - cy);
                        libm::exp(-(dx * dx + dy * dy) / (radius * radius))
                    })
                    .fold(0.0, f64::max);
                let pop = ((80.0 + 40.0 * rng.f64()) * (1.0 + 2.0 * urban)).round();
                nodes.ids.push(i.to_string());
                nodes.pop.push(pop as u64);
                nodes.ext_perim.push(
                    (x == 0) as u8 as f64
                        + (y == 0) as u8 as f64
                        + (x + 1 == w) as u8 as f64
                        + (y + 1 == h) as u8 as f64,
                );
                nodes
                    .county
                    .push((y / county_side * counties_wide + x / county_side) as u32);
                let turnout = 0.5 * pop;
                for (e, shift) in [(0, 0.0), (1, -0.03)] {
                    let share: f64 = 0.38 + 0.35 * urban + shift + 0.06 * (rng.f64() - 0.5);
                    let share = share.clamp(0.02, 0.98);
                    nodes.elections[e].a.push((turnout * share).round());
                    nodes.elections[e].b.push((turnout * (1.0 - share)).round());
                }
                if x + 1 < w {
                    edges.push((i, i + 1, 1.0));
                }
                if y + 1 < h {
                    edges.push((i, i + w as u32, 1.0));
                }
            }
        }
        Graph::build(nodes, edges).expect("a grid is connected")
    }
}

impl Parts {
    /// `None` if every unit has one part.
    fn build(n: usize, edges: &[(u32, u32)], data: PartData) -> Result<Option<Parts>, String> {
        if data.count.len() != n {
            return Err("the list of parts does not match the nodes".into());
        }
        if data.count.iter().all(|&c| c == 1) {
            return Ok(None);
        }
        if data.count.contains(&0) {
            return Err("a unit has no parts at all".into());
        }
        let mut first = Vec::with_capacity(n + 1);
        let mut unit = Vec::new();
        first.push(0u32);
        for (v, &c) in data.count.iter().enumerate() {
            unit.extend(std::iter::repeat_n(v as u32, c as usize));
            first.push(unit.len() as u32);
        }
        // Borders between parts. One between two one-part units is implied.
        let mut pairs: Vec<(u32, u32)> = Vec::new();
        let mut named: std::collections::HashSet<(u32, u32)> = std::collections::HashSet::new();
        for &(u, pu, v, pv) in &data.joins {
            let (u, pu, v, pv) = if u < v {
                (u, pu, v, pv)
            } else {
                (v, pv, u, pu)
            };
            if u as usize >= n || v as usize >= n || u == v {
                return Err(format!("a border between parts names units {u} and {v}"));
            }
            if pu >= data.count[u as usize] || pv >= data.count[v as usize] {
                return Err(format!(
                    "a border between units {u} and {v} names a part that does not exist"
                ));
            }
            if edges.binary_search(&(u, v)).is_err() {
                return Err(format!(
                    "parts of units {u} and {v} are joined, but the units share no border"
                ));
            }
            named.insert((u, v));
            pairs.push((first[u as usize] + pu, first[v as usize] + pv));
        }
        for &(u, v) in edges {
            if data.count[u as usize] == 1 && data.count[v as usize] == 1 {
                pairs.push((first[u as usize], first[v as usize]));
            } else if !named.contains(&(u, v)) {
                return Err(format!(
                    "units {u} and {v} share a border, but which of their parts it joins is not given"
                ));
            }
        }
        pairs.sort_unstable();
        pairs.dedup();
        let total = unit.len();
        let mut offsets = vec![0u32; total + 1];
        for &(a, b) in &pairs {
            offsets[a as usize + 1] += 1;
            offsets[b as usize + 1] += 1;
        }
        for i in 0..total {
            offsets[i + 1] += offsets[i];
        }
        let mut cursor: Vec<u32> = offsets[..total].to_vec();
        let mut nbrs = vec![0u32; pairs.len() * 2];
        for &(a, b) in &pairs {
            for (x, y) in [(a, b), (b, a)] {
                nbrs[cursor[x as usize] as usize] = y;
                cursor[x as usize] += 1;
            }
        }
        Ok(Some(Parts {
            first,
            unit,
            offsets,
            nbrs,
        }))
    }

    /// How many parts can be reached from part `start` through borders,
    /// keeping to units that `allowed` accepts.
    pub fn reach(&self, start: u32, allowed: impl Fn(u32) -> bool) -> usize {
        let mut seen = vec![false; self.len()];
        let mut stack = vec![start];
        seen[start as usize] = true;
        let mut reached = 0;
        while let Some(p) = stack.pop() {
            reached += 1;
            for &q in self.neighbors(p) {
                if !seen[q as usize] && allowed(self.unit[q as usize]) {
                    seen[q as usize] = true;
                    stack.push(q);
                }
            }
        }
        reached
    }

    /// The borders between parts, as `PartData::joins` lists them: every
    /// border that touches a unit of several parts, once.
    pub fn joins(&self) -> Vec<(u32, u32, u32, u32)> {
        let mut out = Vec::new();
        for p in 0..self.len() as u32 {
            let u = self.unit[p as usize];
            for &q in self.neighbors(p) {
                let v = self.unit[q as usize];
                if u < v && (self.count(u) > 1 || self.count(v) > 1) {
                    out.push((u, p - self.first[u as usize], v, q - self.first[v as usize]));
                }
            }
        }
        out.sort_unstable();
        out
    }
}

/// First bytes of a packed graph file, and of one that also says which
/// parts of its units each border joins.
pub const PACKED_MAGIC: &[u8; 4] = b"RDG1";
pub const PACKED_PARTS_MAGIC: &[u8; 4] = b"RDG2";

struct Reader<'a> {
    bytes: &'a [u8],
    at: usize,
}

impl<'a> Reader<'a> {
    fn take(&mut self, len: usize) -> Result<&'a [u8], String> {
        let end = self
            .at
            .checked_add(len)
            .filter(|&e| e <= self.bytes.len())
            .ok_or("packed graph is cut short")?;
        let out = &self.bytes[self.at..end];
        self.at = end;
        Ok(out)
    }
    fn u8(&mut self) -> Result<u8, String> {
        Ok(self.take(1)?[0])
    }
    fn u32(&mut self) -> Result<u32, String> {
        Ok(u32::from_le_bytes(self.take(4)?.try_into().unwrap()))
    }
    fn text(&mut self) -> Result<String, String> {
        let len = u16::from_le_bytes(self.take(2)?.try_into().unwrap()) as usize;
        String::from_utf8(self.take(len)?.to_vec())
            .map_err(|_| "packed graph has a malformed name".to_string())
    }
    fn u32s(&mut self, n: usize) -> Result<Vec<u32>, String> {
        let raw = self.take(n.checked_mul(4).ok_or("packed graph is cut short")?)?;
        Ok(raw
            .as_chunks::<4>()
            .0
            .iter()
            .map(|c| u32::from_le_bytes(*c))
            .collect())
    }
    fn f64s(&mut self, n: usize) -> Result<Vec<f64>, String> {
        let raw = self.take(n.checked_mul(8).ok_or("packed graph is cut short")?)?;
        Ok(raw
            .as_chunks::<8>()
            .0
            .iter()
            .map(|c| f64::from_le_bytes(*c))
            .collect())
    }
}

fn put_text(out: &mut Vec<u8>, s: &str) {
    let len = s.len().min(u16::MAX as usize);
    out.extend_from_slice(&(len as u16).to_le_bytes());
    out.extend_from_slice(&s.as_bytes()[..len]);
}

impl Graph {
    pub fn is_packed(bytes: &[u8]) -> bool {
        bytes.starts_with(PACKED_MAGIC) || bytes.starts_with(PACKED_PARTS_MAGIC)
    }

    /// Serialize to the compact binary form used on the web: only what the
    /// search needs, a megabyte or so per state. Loading it back gives a
    /// graph identical to this one, so searches on either agree exactly.
    pub fn to_bytes(&self) -> Vec<u8> {
        let n = self.n();
        let mut out = Vec::new();
        out.extend_from_slice(if self.parts.is_some() {
            PACKED_PARTS_MAGIC
        } else {
            PACKED_MAGIC
        });
        for x in [
            n as u32,
            self.edges.len() as u32,
            self.elections.len() as u32,
            self.has_geometry as u32,
        ] {
            out.extend_from_slice(&x.to_le_bytes());
        }
        for id in &self.ids {
            put_text(&mut out, id);
        }
        // Populations that do not fit 32 bits do not occur at precinct scale.
        for &p in &self.pop {
            out.extend_from_slice(&(p.min(u32::MAX as u64) as u32).to_le_bytes());
        }
        for &c in &self.county {
            out.extend_from_slice(&c.to_le_bytes());
        }
        for &(u, v) in &self.edges {
            out.extend_from_slice(&u.to_le_bytes());
            out.extend_from_slice(&v.to_le_bytes());
        }
        if self.has_geometry {
            for x in self.area.iter().chain(&self.ext_perim) {
                out.extend_from_slice(&x.to_le_bytes());
            }
            for &(u, v) in &self.edges {
                let i = self
                    .range(u)
                    .find(|&i| self.nbrs[i] == v)
                    .expect("edge is in the adjacency");
                out.extend_from_slice(&self.nbr_len[i].to_le_bytes());
            }
        }
        for e in &self.elections {
            put_text(&mut out, &e.name);
            // Whole-number vote counts, the usual case, take half the space.
            let whole =
                e.a.iter()
                    .chain(&e.b)
                    .all(|&x| x.fract() == 0.0 && (0.0..=u32::MAX as f64).contains(&x));
            out.push(whole as u8);
            for &x in e.a.iter().chain(&e.b) {
                if whole {
                    out.extend_from_slice(&(x as u32).to_le_bytes());
                } else {
                    out.extend_from_slice(&x.to_le_bytes());
                }
            }
        }
        if let Some(p) = &self.parts {
            // Units of several parts with how many, then the borders that
            // touch them.
            let multi: Vec<u32> = (0..n as u32).filter(|&v| p.count(v) > 1).collect();
            out.extend_from_slice(&(multi.len() as u32).to_le_bytes());
            for &v in &multi {
                out.extend_from_slice(&v.to_le_bytes());
                out.extend_from_slice(&p.count(v).to_le_bytes());
            }
            let joins = p.joins();
            out.extend_from_slice(&(joins.len() as u32).to_le_bytes());
            for (u, pu, v, pv) in joins {
                for x in [u, pu, v, pv] {
                    out.extend_from_slice(&x.to_le_bytes());
                }
            }
        }
        out
    }

    pub fn from_bytes(bytes: &[u8]) -> Result<Graph, String> {
        if !Graph::is_packed(bytes) {
            return Err("not a packed graph file".into());
        }
        let has_parts = bytes.starts_with(PACKED_PARTS_MAGIC);
        let mut r = Reader { bytes, at: 4 };
        let (n, m, ne, has_geometry) = (
            r.u32()? as usize,
            r.u32()? as usize,
            r.u32()? as usize,
            r.u32()? != 0,
        );
        let ids = (0..n).map(|_| r.text()).collect::<Result<Vec<_>, _>>()?;
        let pop = r.u32s(n)?.into_iter().map(u64::from).collect();
        let county = r.u32s(n)?;
        let ends = r.u32s(2 * m)?;
        let (area, ext_perim, lens) = if has_geometry {
            (r.f64s(n)?, r.f64s(n)?, r.f64s(m)?)
        } else {
            (vec![0.0; n], vec![0.0; n], vec![0.0; m])
        };
        let mut elections = Vec::with_capacity(ne);
        for _ in 0..ne {
            let name = r.text()?;
            let mut votes = if r.u8()? != 0 {
                r.u32s(2 * n)?.into_iter().map(f64::from).collect()
            } else {
                r.f64s(2 * n)?
            };
            let b = votes.split_off(n);
            elections.push(Election { name, a: votes, b });
        }
        let edges = (0..m)
            .map(|i| (ends[2 * i], ends[2 * i + 1], lens[i]))
            .collect();
        let parts = if has_parts {
            let mut count = vec![1u32; n];
            let multi = r.u32()? as usize;
            for pair in r.u32s(2 * multi)?.as_chunks::<2>().0 {
                *count
                    .get_mut(pair[0] as usize)
                    .ok_or("packed graph names a unit that does not exist")? = pair[1];
            }
            let joins = r.u32()? as usize;
            let joins = r
                .u32s(4 * joins)?
                .as_chunks::<4>()
                .0
                .iter()
                .map(|j| (j[0], j[1], j[2], j[3]))
                .collect();
            Some(PartData { count, joins })
        } else {
            None
        };
        Graph::build_parts(
            NodeData {
                ids,
                pop,
                area,
                ext_perim,
                county,
                elections,
                has_geometry,
            },
            edges,
            parts,
        )
    }

    /// Keep only the named elections, in the order given.
    pub fn keep_elections(&mut self, names: &[String]) -> Result<(), String> {
        let mut kept = Vec::with_capacity(names.len());
        for name in names {
            let e = self
                .elections
                .iter()
                .find(|e| &e.name == name)
                .ok_or_else(|| {
                    let have: Vec<&str> = self.elections.iter().map(|e| e.name.as_str()).collect();
                    format!(
                        "no election named '{name}'; this graph has: {}",
                        have.join(", ")
                    )
                })?;
            kept.push(e.clone());
        }
        self.elections = kept;
        Ok(())
    }
}
