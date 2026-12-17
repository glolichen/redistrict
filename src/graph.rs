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
    pub fn build(nodes: NodeData, mut edge_list: Vec<(u32, u32, f64)>) -> Result<Graph, String> {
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

        let g = Graph {
            ids: nodes.ids,
            offsets,
            nbrs,
            nbr_len,
            edges: edge_list.iter().map(|&(u, v, _)| (u, v)).collect(),
            pop: nodes.pop,
            area: nodes.area,
            ext_perim: nodes.ext_perim,
            county: nodes.county,
            n_counties,
            county_pop,
            elections: nodes.elections,
            total_pop,
            has_geometry: nodes.has_geometry,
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

/// First bytes of a packed graph file.
pub const PACKED_MAGIC: &[u8; 4] = b"RDG1";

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
        bytes.starts_with(PACKED_MAGIC)
    }

    /// Serialize to the compact binary form used on the web: only what the
    /// search needs, a megabyte or so per state. Loading it back gives a
    /// graph identical to this one, so searches on either agree exactly.
    pub fn to_bytes(&self) -> Vec<u8> {
        let n = self.n();
        let mut out = Vec::new();
        out.extend_from_slice(PACKED_MAGIC);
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
        out
    }

    pub fn from_bytes(bytes: &[u8]) -> Result<Graph, String> {
        if !Graph::is_packed(bytes) {
            return Err("not a packed graph file".into());
        }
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
        Graph::build(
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
