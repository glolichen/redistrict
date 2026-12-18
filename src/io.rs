//! Reading graphs and writing plans.
//!
//! Graphs are read from the JSON that GerryChain and NetworkX write
//! (`adjacency` form, or node-link form with `links`/`edges`).

use crate::archive::Archive;
use crate::graph::{Election, Graph, NodeData, PartData};
use crate::score::{METRICS, MetricVec, NM, Objective};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::HashMap;
use std::io::Write;
use std::path::Path;

/// Which attribute names to read from the graph file.
#[derive(Clone, Debug)]
pub struct Columns {
    pub pop: String,
    pub county: Option<String>,
    pub area: String,
    /// Length of a node's border with the outside of the state. May be
    /// missing on interior nodes.
    pub ext_perim: String,
    /// Shared border length, on edges.
    pub shared: String,
    /// (name, party A column, party B column).
    pub elections: Vec<(String, String, String)>,
}

fn num(v: Option<&Value>) -> Option<f64> {
    match v? {
        Value::Number(x) => x.as_f64(),
        Value::String(s) => s.trim().parse().ok(),
        _ => None,
    }
}

fn label(v: &Value) -> String {
    match v {
        Value::String(s) => s.clone(),
        other => other.to_string(),
    }
}

/// Load a graph. The second value lists things worth telling the user.
pub fn load_graph(path: &Path, cols: &Columns) -> Result<(Graph, Vec<String>), String> {
    let text = std::fs::read_to_string(path)
        .map_err(|e| format!("cannot read {}: {e}", path.display()))?;
    let root: Value = serde_json::from_str(&text)
        .map_err(|e| format!("{} is not valid JSON: {e}", path.display()))?;
    parse_graph(&root, cols)
}

pub fn parse_graph(root: &Value, cols: &Columns) -> Result<(Graph, Vec<String>), String> {
    let mut notes = Vec::new();
    let nodes = root
        .get("nodes")
        .and_then(Value::as_array)
        .ok_or("graph file has no 'nodes' list")?;
    let n = nodes.len();
    let mut index = HashMap::with_capacity(n);
    let mut data = NodeData {
        ids: Vec::with_capacity(n),
        pop: Vec::with_capacity(n),
        area: Vec::with_capacity(n),
        ext_perim: Vec::with_capacity(n),
        county: Vec::with_capacity(n),
        elections: cols
            .elections
            .iter()
            .map(|(name, _, _)| Election {
                name: name.clone(),
                a: Vec::with_capacity(n),
                b: Vec::with_capacity(n),
            })
            .collect(),
        has_geometry: true,
    };
    let mut counties: HashMap<String, u32> = HashMap::new();
    // Units drawn as several parts say how many under `parts`, and each of
    // their borders lists the pairs of parts it joins.
    let mut parts = PartData::default();
    for (i, node) in nodes.iter().enumerate() {
        let id = label(
            node.get("id")
                .ok_or_else(|| format!("node {i} has no 'id'"))?,
        );
        let need = |col: &str| {
            num(node.get(col)).ok_or_else(|| format!("node '{id}' has no numeric '{col}'"))
        };
        let pop = need(&cols.pop)?;
        if pop < 0.0 {
            return Err(format!("node '{id}' has negative population"));
        }
        data.pop.push(pop.round() as u64);
        match num(node.get(&cols.area)) {
            Some(a) => data.area.push(a),
            None => data.has_geometry = false,
        }
        data.ext_perim
            .push(num(node.get(&cols.ext_perim)).unwrap_or(0.0));
        parts.count.push(match node.get("parts") {
            None => 1,
            Some(v) => v
                .as_u64()
                .filter(|&c| c >= 1 && c < u32::MAX as u64)
                .ok_or_else(|| format!("node '{id}' has a bad 'parts' count"))?
                as u32,
        });
        let county = match &cols.county {
            Some(col) => {
                let key = label(
                    node.get(col)
                        .ok_or_else(|| format!("node '{id}' has no '{col}'"))?,
                );
                let next = counties.len() as u32;
                *counties.entry(key).or_insert(next)
            }
            None => 0,
        };
        data.county.push(county);
        for (e, (_, ca, cb)) in cols.elections.iter().enumerate() {
            data.elections[e].a.push(need(ca)?.max(0.0));
            data.elections[e].b.push(need(cb)?.max(0.0));
        }
        if index.insert(id.clone(), i as u32).is_some() {
            return Err(format!("node id '{id}' appears twice"));
        }
        data.ids.push(id);
    }

    let lookup = |v: Option<&Value>| -> Result<u32, String> {
        let key = label(v.ok_or("an edge is missing an endpoint")?);
        index
            .get(&key)
            .copied()
            .ok_or_else(|| format!("an edge refers to unknown node '{key}'"))
    };
    let mut edges = Vec::new();
    let mut add = |u: u32, v: u32, attrs: &Value, has_geometry: &mut bool| -> Result<(), String> {
        let len = num(attrs.get(&cols.shared));
        if len.is_none() {
            *has_geometry = false;
        }
        edges.push((u, v, len.unwrap_or(0.0)));
        if let Some(pairs) = attrs.get("parts") {
            let bad = || "an edge has a malformed 'parts' list".to_string();
            for pair in pairs.as_array().ok_or_else(bad)? {
                let part = |i: usize| {
                    pair.get(i)
                        .and_then(Value::as_u64)
                        .filter(|&x| x < u32::MAX as u64)
                        .ok_or_else(bad)
                };
                parts.joins.push((u, part(0)? as u32, v, part(1)? as u32));
            }
        }
        Ok(())
    };
    if let Some(adj) = root.get("adjacency").and_then(Value::as_array) {
        if adj.len() != n {
            return Err("'adjacency' and 'nodes' have different lengths".into());
        }
        for (u, list) in adj.iter().enumerate() {
            for nb in list.as_array().ok_or("'adjacency' entries must be lists")? {
                add(u as u32, lookup(nb.get("id"))?, nb, &mut data.has_geometry)?;
            }
        }
    } else if let Some(links) = root
        .get("links")
        .or_else(|| root.get("edges"))
        .and_then(Value::as_array)
    {
        for l in links {
            add(
                lookup(l.get("source"))?,
                lookup(l.get("target"))?,
                l,
                &mut data.has_geometry,
            )?;
        }
    } else {
        return Err("graph file has neither 'adjacency' nor 'links'".into());
    }

    if !data.has_geometry {
        notes.push(format!(
            "no usable '{}' / '{}' columns, so polsby_popper is unavailable; cut_edges still measures compactness",
            cols.area, cols.shared
        ));
        data.area = vec![0.0; n];
        data.ext_perim = vec![0.0; n];
        for e in edges.iter_mut() {
            e.2 = 0.0;
        }
    }
    if cols.county.is_none() {
        notes.push("no county column given, so county metrics and county bias do nothing".into());
    }
    if cols.elections.is_empty() {
        notes.push("no elections given, so partisan metrics are unavailable".into());
    }
    let zero = data.pop.iter().filter(|&&p| p == 0).count();
    if zero > 0 {
        notes.push(format!("{zero} of {n} units have zero population"));
    }
    let split = parts.count.iter().filter(|&&c| c > 1).count();
    if split > 0 {
        notes.push(format!(
            "{split} of {n} units are in several parts; a district must hold together without relying on them"
        ));
    }
    Ok((Graph::build_parts(data, edges, Some(parts))?, notes))
}

/// Write a plan as a precinct assignment file: a `GEOID20,District` header
/// (the column names Dave's Redistricting uses), then one row per unit with
/// districts numbered from 1.
pub fn write_assignment(path: &Path, ids: &[String], assign: &[u16]) -> Result<(), String> {
    let mut out = String::with_capacity(ids.len() * 12);
    out.push_str("GEOID20,District\n");
    for (id, d) in ids.iter().zip(assign) {
        if id.contains([',', '"', '\n']) {
            out.push_str(&format!("\"{}\",{}\n", id.replace('"', "\"\""), d + 1));
        } else {
            out.push_str(&format!("{id},{}\n", d + 1));
        }
    }
    // Dave's Redistricting's own files end without a final newline.
    if out.ends_with('\n') {
        out.pop();
    }
    std::fs::write(path, out).map_err(|e| format!("cannot write {}: {e}", path.display()))
}

#[derive(Serialize, Deserialize)]
pub struct ArchivePlan {
    pub metrics: MetricVec,
    pub assign: Vec<u16>,
}

/// Everything `pick` needs to choose a plan under new weights without the graph.
#[derive(Serialize, Deserialize)]
pub struct ArchiveFile {
    pub k: usize,
    pub metric_names: Vec<String>,
    pub tracked: [bool; NM],
    pub eps: f64,
    pub objective: Objective,
    pub ids: Vec<String>,
    pub plans: Vec<ArchivePlan>,
}

impl ArchiveFile {
    pub fn new(k: usize, ids: &[String], objective: &Objective, archive: Archive) -> Self {
        ArchiveFile {
            k,
            metric_names: METRICS.iter().map(|m| m.name.to_string()).collect(),
            tracked: archive.tracked,
            eps: archive.eps,
            objective: objective.clone(),
            ids: ids.to_vec(),
            plans: archive
                .entries
                .into_iter()
                .map(|e| ArchivePlan {
                    metrics: e.metrics,
                    assign: e.assign,
                })
                .collect(),
        }
    }

    pub fn save(&self, path: &Path) -> Result<(), String> {
        let f = std::fs::File::create(path)
            .map_err(|e| format!("cannot write {}: {e}", path.display()))?;
        let mut w = std::io::BufWriter::new(f);
        serde_json::to_writer(&mut w, self).map_err(|e| e.to_string())?;
        w.flush().map_err(|e| e.to_string())
    }

    pub fn load(path: &Path) -> Result<Self, String> {
        let f = std::fs::File::open(path)
            .map_err(|e| format!("cannot read {}: {e}", path.display()))?;
        let file: ArchiveFile = serde_json::from_reader(std::io::BufReader::new(f))
            .map_err(|e| format!("{}: {e}", path.display()))?;
        let names: Vec<&str> = METRICS.iter().map(|m| m.name).collect();
        if file.metric_names != names {
            return Err(format!(
                "{} was written with a different metric list",
                path.display()
            ));
        }
        Ok(file)
    }
}
