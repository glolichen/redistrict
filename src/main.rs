use clap::{Args, Parser, Subcommand, ValueEnum};
use rayon::prelude::*;
use redistrict::api::{self, Settings};
use redistrict::archive::Archive;
use redistrict::graph::Graph;
use redistrict::io::{self, ArchiveFile, Columns};
use redistrict::plan::pop_bounds;
use redistrict::score::{Limit, METRICS, MetricVec, NM, Objective, parse_weights};
use redistrict::search::{self, ChainRun, SharedStart};
use std::path::PathBuf;
use std::time::Instant;

#[derive(Parser)]
#[command(about = "Draw districts by local search over legal plans")]
struct Cli {
    #[command(subcommand)]
    cmd: Cmd,
}

#[derive(Subcommand)]
#[allow(clippy::large_enum_variant)]
enum Cmd {
    /// Search for plans and write the best one plus an archive of trade-offs
    Run(RunArgs),
    /// Choose a plan from an archive under new weights, without searching again
    Pick(PickArgs),
    /// List the metrics that can be weighted or limited
    Metrics,
    /// Build a graph file from precinct shapes and tables of results
    Prep(PrepArgs),
    /// Convert a graph to the compact form the web page loads
    Pack(PackArgs),
    /// Run a search from a settings file exactly as the web page would, and
    /// print the outcome as JSON, to check the two agree
    #[command(hide = true)]
    ApiRun(ApiRunArgs),
}

#[derive(Clone, Copy, ValueEnum)]
enum StrategyArg {
    Bursts,
    Anneal,
}

/// Where the graph comes from and which of its columns to read.
#[derive(Args)]
struct GraphArgs {
    /// Graph file: GerryChain / NetworkX JSON, or one written by `pack`
    #[arg(long, conflicts_with = "grid")]
    graph: Option<PathBuf>,
    /// Use a synthetic grid instead of a file, e.g. 40x30
    #[arg(long, value_name = "WxH")]
    grid: Option<String>,
    /// Side length of the square counties on a synthetic grid
    #[arg(long, default_value_t = 5)]
    grid_county: usize,
    #[arg(long, default_value = "TOTPOP")]
    pop_col: String,
    #[arg(long)]
    county_col: Option<String>,
    #[arg(long, default_value = "area")]
    area_col: String,
    /// Node column holding border length with the outside of the state
    #[arg(long, default_value = "boundary_perim")]
    perim_col: String,
    /// Edge attribute holding shared border length
    #[arg(long, default_value = "shared_perim")]
    shared_col: String,
    /// A two-party contest to score against; repeat for several. A packed
    /// graph already holds its contests, so there the name alone picks one
    #[arg(long, value_name = "NAME:A_COL:B_COL")]
    election: Vec<String>,
}

/// Everything that shapes the search itself.
#[derive(Args)]
struct SearchArgs {
    /// Number of districts
    #[arg(short = 'k', long)]
    districts: usize,
    /// Allowed population deviation per district, as a fraction
    #[arg(long, default_value_t = 0.01)]
    tol: f64,
    /// Weight on a metric, in baseline standard deviations; repeat for several
    #[arg(long, value_name = "METRIC=W")]
    weight: Vec<String>,
    /// Hard limit on a raw metric value, e.g. "county_splits<=20"
    #[arg(long, value_name = "METRIC<=X")]
    limit: Vec<String>,
    /// Extra metric to keep trade-offs for in the archive, without weighting it
    #[arg(long, value_name = "METRIC")]
    track: Vec<String>,
    #[arg(long, value_enum, default_value = "bursts")]
    strategy: StrategyArg,
    /// Steps per burst
    #[arg(long, default_value_t = 10)]
    burst: usize,
    /// Annealing strength at the start and end of the run
    #[arg(long, default_value = "0.5:20", value_name = "START:END")]
    beta: String,
    /// Recombination steps per chain
    #[arg(long, default_value_t = 20_000)]
    steps: u64,
    /// Independent searches from different starting plans
    #[arg(long, default_value_t = 8)]
    chains: usize,
    #[arg(long, default_value_t = 1)]
    seed: u64,
    /// 0 to 1: how strongly spanning trees avoid crossing county lines
    #[arg(long, default_value_t = 0.0)]
    county_bias: f64,
    /// Require party A (the first column of each --election) to carry exactly
    /// this many districts, in every election given. With --competitive-seats
    /// too, a party's district must be carried from outside the competitive
    /// range to count
    #[arg(long, value_name = "N")]
    target_seats: Option<usize>,
    /// Winner-minus-loser gap, in percentage points, below which a seat counts
    /// as unsafe for the margin_miss metric (10 means 55% to 45%)
    #[arg(long, default_value_t = 10.0, value_name = "POINTS")]
    seat_margin: f64,
    /// How the margin_miss penalty grows as a seat falls further short of
    /// --seat-margin: linear, linear_quadratic, quadratic or exponential
    #[arg(long, default_value = "linear", value_name = "SHAPE")]
    unsafe_shape: String,
    /// Require exactly this many competitive districts, and every other
    /// district outside the competitive range. With --target-seats too,
    /// these are counted apart from both parties' seats
    #[arg(long, value_name = "N")]
    competitive_seats: Option<usize>,
    /// Winner-minus-loser gap, in percentage points, below which a seat
    /// counts as competitive
    #[arg(long, default_value_t = 5.0, value_name = "POINTS")]
    competitive_margin: f64,
    /// Instead of --competitive-margin: the two margins, in percentage
    /// points, between which a seat counts as competitive. Below zero is a
    /// lead for the first party, above zero for the second: -3,7 is
    /// anything from D+3 to R+7
    #[arg(long, value_name = "FROM,TO", allow_hyphen_values = true)]
    competitive_range: Option<String>,
    /// Vote-share scale of the win-probability curve
    #[arg(long, default_value_t = 0.04)]
    swing: f64,
    /// Unscored steps used to measure each metric's typical range
    #[arg(long, default_value_t = 4000)]
    baseline_steps: u64,
    /// Single-unit flip attempts per chain after the main search
    #[arg(long, default_value_t = 0)]
    polish: u64,
    /// Archive grid size, in baseline standard deviations
    #[arg(long, default_value_t = 0.25)]
    archive_eps: f64,
    #[arg(long, default_value_t = 300)]
    archive_cap: usize,
}

impl SearchArgs {
    /// The same settings record the web page sends, so both run one code path.
    fn settings(&self) -> Result<Settings, String> {
        let beta = self
            .beta
            .split_once(':')
            .and_then(|(x, y)| Some([x.parse().ok()?, y.parse().ok()?]))
            .ok_or_else(|| format!("--beta '{}' should look like 0.5:20", self.beta))?;
        let mut weights = std::collections::BTreeMap::new();
        for w in &self.weight {
            let (name, value) = w
                .split_once('=')
                .and_then(|(n, v)| Some((n.trim(), v.trim().parse::<f64>().ok()?)))
                .ok_or_else(|| format!("--weight '{w}' should look like polsby_popper=1"))?;
            weights.insert(name.to_string(), value);
        }
        let competitive_range = match &self.competitive_range {
            None => None,
            Some(r) => Some(
                r.split_once(',')
                    .and_then(|(x, y)| Some([x.trim().parse().ok()?, y.trim().parse().ok()?]))
                    .ok_or_else(|| format!("--competitive-range '{r}' should look like -3,7"))?,
            ),
        };
        Ok(Settings {
            districts: self.districts,
            tol: self.tol,
            county_bias: self.county_bias,
            swing: self.swing,
            target_seats: self.target_seats,
            seat_margin: self.seat_margin,
            unsafe_shape: self.unsafe_shape.clone(),
            competitive_seats: self.competitive_seats,
            competitive_margin: self.competitive_margin,
            competitive_range,
            weights,
            limits: self.limit.clone(),
            track: self.track.clone(),
            strategy: match self.strategy {
                StrategyArg::Bursts => "bursts".into(),
                StrategyArg::Anneal => "anneal".into(),
            },
            burst: self.burst,
            beta,
            steps: self.steps,
            chains: self.chains,
            seed: self.seed,
            polish: self.polish,
            baseline_steps: self.baseline_steps,
            archive_eps: self.archive_eps,
            archive_cap: self.archive_cap,
        })
    }
}

#[derive(Args)]
struct RunArgs {
    #[command(flatten)]
    graph: GraphArgs,
    #[command(flatten)]
    search: SearchArgs,
    /// Output directory
    #[arg(long, default_value = "out")]
    out: PathBuf,
}

#[derive(Args)]
struct PackArgs {
    #[command(flatten)]
    graph: GraphArgs,
    /// Seed for a synthetic grid's populations and votes
    #[arg(long, default_value_t = 1)]
    seed: u64,
    /// Packed graph file to write
    #[arg(long)]
    out: PathBuf,
}

#[derive(Args)]
struct ApiRunArgs {
    #[command(flatten)]
    graph: GraphArgs,
    /// Settings as the JSON the web page sends
    #[arg(long)]
    settings: PathBuf,
    /// Steps taken per call, as a page would to stay responsive
    #[arg(long, default_value_t = 500)]
    chunk: u64,
}

#[derive(Args)]
struct PrepArgs {
    /// Precinct polygons as GeoJSON
    #[arg(long)]
    shapes: PathBuf,
    /// Property in the shapes file holding each precinct's id
    #[arg(long, default_value = "id")]
    id_field: String,
    /// CSV of per-precinct values (population, votes) to attach; repeat for several
    #[arg(long, value_name = "CSV")]
    data: Vec<PathBuf>,
    /// Id column in the CSVs; the first column if not given
    #[arg(long)]
    key: Option<String>,
    /// Write a `county` attribute from this many leading characters of the id
    /// (5 for Census GEOIDs)
    #[arg(long, value_name = "N")]
    county_from_id: Option<usize>,
    /// Land polygons as GeoJSON (the Census cartographic boundary file of
    /// states, which stops at the shore). With it, precincts that only meet
    /// in open water are not neighbors
    #[arg(long, value_name = "GEOJSON")]
    land: Option<PathBuf>,
    /// Road lines as GeoJSON: a border in open water still joins its
    /// precincts where one of these crosses it. Needs --land
    #[arg(long, value_name = "GEOJSON", requires = "land")]
    roads: Option<PathBuf>,
    /// Population column in the --data tables. With --land, a precinct
    /// that is mostly water with next to nobody in it is treated as water
    #[arg(long, value_name = "COLUMN", requires = "land")]
    pop_col: Option<String>,
    /// Ids of precincts that are water and nothing else, as a pattern in
    /// which ? stands for any one character and * for any run of them
    /// (*ZZZZZZ for the Census Bureau's water districts); repeat for several.
    /// Such a precinct keeps one border only, so no district reaches across it
    #[arg(long, value_name = "PATTERN")]
    water_id: Vec<String>,
    /// Graph file to write
    #[arg(long)]
    out: PathBuf,
}

#[derive(Args)]
struct PickArgs {
    /// archive.json written by `run`
    archive: PathBuf,
    /// New weights; defaults to the ones the archive was built with
    #[arg(long, value_name = "METRIC=W")]
    weight: Vec<String>,
    /// New hard limits; defaults to the ones the archive was built with
    #[arg(long, value_name = "METRIC<=X")]
    limit: Vec<String>,
    /// How many of the top plans to list
    #[arg(long, default_value_t = 10)]
    top: usize,
    /// Where to write the chosen plan
    #[arg(long, default_value = "picked.csv")]
    out: PathBuf,
}

fn main() {
    let cli = Cli::parse();
    let result = match cli.cmd {
        Cmd::Run(a) => run(a),
        Cmd::Pick(a) => pick(a),
        Cmd::Prep(a) => prep(a),
        Cmd::Pack(a) => pack(a),
        Cmd::ApiRun(a) => api_run(a),
        Cmd::Metrics => {
            for m in &METRICS {
                println!(
                    "{:<16} {}  {}",
                    m.name,
                    if m.higher_is_better {
                        "higher is better"
                    } else {
                        "lower is better "
                    },
                    m.about
                );
            }
            Ok(())
        }
    };
    if let Err(e) = result {
        eprintln!("error: {e}");
        std::process::exit(1);
    }
}

fn load(a: &GraphArgs, seed: u64) -> Result<(Graph, Option<(usize, usize)>), String> {
    if let Some(spec) = &a.grid {
        let dims = spec
            .split_once(['x', 'X'])
            .and_then(|(w, h)| Some((w.parse().ok()?, h.parse().ok()?)))
            .filter(|&(w, h): &(usize, usize)| w > 0 && h > 0)
            .ok_or_else(|| format!("--grid '{spec}' should look like 40x30"))?;
        return Ok((Graph::grid(dims.0, dims.1, a.grid_county, seed), Some(dims)));
    }
    let path = a.graph.as_ref().ok_or("give --graph FILE or --grid WxH")?;
    let bytes = std::fs::read(path).map_err(|e| format!("cannot read {}: {e}", path.display()))?;
    if Graph::is_packed(&bytes) {
        let mut g = Graph::from_bytes(&bytes).map_err(|e| format!("{}: {e}", path.display()))?;
        if a.election.is_empty() {
            if g.elections.len() > 1 {
                let names: Vec<&str> = g.elections.iter().map(|e| e.name.as_str()).collect();
                eprintln!(
                    "note: scoring against all {} contests in the file ({}); pick with --election NAME",
                    names.len(),
                    names.join(", ")
                );
            }
        } else {
            let names: Vec<String> = a
                .election
                .iter()
                .map(|e| e.split(':').next().unwrap_or(e).to_string())
                .collect();
            g.keep_elections(&names)?;
        }
        return Ok((g, None));
    }
    let mut elections = Vec::new();
    for e in &a.election {
        let parts: Vec<&str> = e.split(':').collect();
        let [name, ca, cb] = parts[..] else {
            return Err(format!(
                "--election '{e}' should look like PRES20:G20PREDBID:G20PRERTRU"
            ));
        };
        elections.push((name.to_string(), ca.to_string(), cb.to_string()));
    }
    let cols = Columns {
        pop: a.pop_col.clone(),
        county: a.county_col.clone(),
        area: a.area_col.clone(),
        ext_perim: a.perim_col.clone(),
        shared: a.shared_col.clone(),
        elections,
    };
    let (g, notes) = io::load_graph(path, &cols)?;
    for n in notes {
        eprintln!("note: {n}");
    }
    Ok((g, None))
}

fn pack(a: PackArgs) -> Result<(), String> {
    let (g, _) = load(&a.graph, a.seed)?;
    let bytes = g.to_bytes();
    let back = Graph::from_bytes(&bytes)?;
    if back.to_bytes() != bytes || back.total_pop != g.total_pop {
        return Err("internal error: the packed graph does not read back identically".into());
    }
    std::fs::write(&a.out, &bytes).map_err(|e| format!("cannot write {}: {e}", a.out.display()))?;
    let names: Vec<&str> = g.elections.iter().map(|e| e.name.as_str()).collect();
    println!(
        "wrote {} ({:.2} MB): {} units, {} borders, {} counties, {} contest(s){}{}",
        a.out.display(),
        bytes.len() as f64 / 1e6,
        g.n(),
        g.edges.len(),
        g.n_counties,
        names.len(),
        if names.is_empty() { "" } else { ": " },
        names.join(", ")
    );
    Ok(())
}

/// The path the web page takes: settings and baseline pass through JSON, and
/// chains advance a chunk at a time.
fn api_run(a: ApiRunArgs) -> Result<(), String> {
    let text = std::fs::read_to_string(&a.settings)
        .map_err(|e| format!("cannot read {}: {e}", a.settings.display()))?;
    let s = Settings::from_json(&text)?;
    let (g, _) = load(&a.graph, s.seed)?;
    let cfg = s.search_config(&g)?;
    let baseline_json = api::measure(&g, &cfg, s.baseline_steps)?;
    let chains = (0..cfg.chains)
        .into_par_iter()
        .map(|chain| {
            let (baseline, shared) = api::measured(&g, &cfg, &baseline_json)?;
            let obj = s.objective(&g, baseline)?;
            let mut run = ChainRun::new(&g, &cfg, &obj, chain, &shared)?;
            while !run.advance(a.chunk.max(1)) {}
            let status: serde_json::Value =
                serde_json::from_str(&api::chain_status(&g, &run)).map_err(|e| e.to_string())?;
            Ok(serde_json::json!({
                "chain": chain,
                "hash": api::plan_hash(&run.best().0.assign),
                "status": status,
            }))
        })
        .collect::<Result<Vec<_>, String>>()?;
    let baseline: serde_json::Value =
        serde_json::from_str(&baseline_json).map_err(|e| e.to_string())?;
    println!(
        "{}",
        serde_json::json!({ "baseline": baseline, "chains": chains })
    );
    Ok(())
}

fn run(a: RunArgs) -> Result<(), String> {
    let s = a.search.settings()?;
    let (g, grid) = load(&a.graph, s.seed)?;
    let k = s.districts;
    let cfg = s.search_config(&g)?;
    let tracked = cfg.tracked;
    if s.weights.is_empty() {
        let w = s.weight_vector(&g)?;
        let i = (0..NM).find(|&i| w[i] > 0.0).unwrap();
        eprintln!(
            "note: no --weight given, so optimizing {} alone",
            METRICS[i].name
        );
    }
    let (lo, hi) = pop_bounds(&g, k, s.tol);
    println!(
        "{} units, {} edges, {} counties, {} election(s), population {}",
        g.n(),
        g.edges.len(),
        g.n_counties,
        g.elections.len(),
        g.total_pop
    );
    println!("{k} districts of {lo} to {hi} people");

    let t0 = Instant::now();
    let shared = SharedStart::new();
    let baseline = search::baseline(&g, &cfg, s.baseline_steps, &shared)?;
    println!(
        "\nbaseline from {} unscored steps ({:.1}s)",
        s.baseline_steps,
        t0.elapsed().as_secs_f64()
    );
    let obj = s.objective(&g, baseline)?;
    for i in 0..NM {
        if (obj.weights[i] > 0.0 || obj.limits.iter().any(|l| l.metric == i))
            && !obj.baseline.varies(i)
        {
            eprintln!(
                "warning: {} did not vary in the baseline, so its weight has no effect",
                METRICS[i].name
            );
        }
    }

    let t1 = Instant::now();
    let mut results = search::run(&g, &cfg, &obj, &shared, |r| {
        eprintln!(
            "  chain {} done: reward {:.3}{}",
            r.chain,
            r.fitness.reward,
            violation_note(r.fitness.violation)
        );
    })?;
    let secs = t1.elapsed().as_secs_f64();
    let total_steps: u64 = results.iter().map(|r| r.counts.proposed).sum();
    println!(
        "\nsearched {} chains x {} steps in {:.1}s ({:.0} steps/s)",
        cfg.chains,
        cfg.steps + cfg.polish,
        secs,
        total_steps as f64 / secs.max(1e-9)
    );

    for r in &results {
        r.best.check(&g, lo, hi).map_err(|e| {
            format!(
                "internal error, chain {} produced an illegal plan: {e}",
                r.chain
            )
        })?;
    }
    let (mut no_move, mut over, mut applied) = (0, 0, 0);
    for r in &results {
        no_move += r.counts.no_move;
        over += r.counts.over_limit;
        applied += r.counts.applied;
    }
    let pct = |x: u64| 100.0 * x as f64 / total_steps.max(1) as f64;
    println!(
        "moves: {:.0}% applied, {:.0}% found no legal split, {:.0}% blocked by limits",
        pct(applied),
        pct(no_move),
        pct(over)
    );

    // How settled is the answer: spread of scores, and of the maps themselves.
    let mut rewards: Vec<f64> = results.iter().map(|r| r.fitness.reward).collect();
    rewards.sort_by(|x, y| x.total_cmp(y));
    println!(
        "reward across chains: min {:.3}, median {:.3}, max {:.3}",
        rewards[0],
        rewards[rewards.len() / 2],
        rewards[rewards.len() - 1]
    );
    if results.len() > 1 {
        let (mut sum, mut pairs) = (0.0, 0);
        for i in 0..results.len() {
            for j in i + 1..results.len() {
                sum += search::boundary_disagreement(
                    &g,
                    &results[i].best.assign,
                    &results[j].best.assign,
                );
                pairs += 1;
            }
        }
        println!(
            "boundary disagreement between chains' best plans: {:.2} (0 = same map, 1 = nothing shared)",
            sum / pairs as f64
        );
    }
    let infeasible = results.iter().filter(|r| !r.fitness.feasible()).count();
    if infeasible > 0 {
        eprintln!(
            "warning: {infeasible} of {} chains never met the limits",
            results.len()
        );
    }

    let best_i = (0..results.len())
        .reduce(|x, y| {
            if results[y].fitness.better_than(&results[x].fitness) {
                y
            } else {
                x
            }
        })
        .unwrap();
    let best = &results[best_i];
    println!(
        "\nbest plan (chain {}), reward {:.3}{}",
        best.chain,
        best.fitness.reward,
        violation_note(best.fitness.violation)
    );
    print_metrics(&obj, &best.metrics, &tracked);
    let scorer = search::scorer(&g, &cfg);
    for e in scorer.elections(&g, &best.best) {
        println!(
            "  {}: A has {:.1}% of votes, wins {} of {k} seats (expected {:.1}); efficiency gap {:+.3}, mean-median {:+.3}",
            e.name,
            100.0 * e.vote_share_a,
            e.seats_a,
            e.expected_seats_a,
            e.efficiency_gap,
            e.mean_median
        );
    }
    if let Some((w, h)) = grid
        && w <= 120
    {
        print_grid(w, h, &best.best.assign);
    }

    std::fs::create_dir_all(&a.out)
        .map_err(|e| format!("cannot create {}: {e}", a.out.display()))?;
    io::write_assignment(&a.out.join("best.csv"), &g.ids, &best.best.assign)?;
    let mut trace = String::from("chain,step,violation,reward\n");
    for r in &results {
        for &(s, v, x) in &r.trace {
            trace.push_str(&format!("{},{s},{v},{x}\n", r.chain));
        }
    }
    std::fs::write(a.out.join("trace.csv"), trace).map_err(|e| e.to_string())?;
    let mut archive = Archive::new(tracked, cfg.archive_eps, cfg.archive_cap);
    for r in results.drain(..) {
        archive.merge(&obj.baseline, r.archive);
    }
    let n_plans = archive.entries.len();
    ArchiveFile::new(k, &g.ids, &obj, archive).save(&a.out.join("archive.json"))?;
    println!(
        "\nwrote {0}/best.csv, {0}/trace.csv and {0}/archive.json ({n_plans} trade-off plans)",
        a.out.display()
    );
    Ok(())
}

fn violation_note(v: f64) -> String {
    if v > 0.0 {
        format!(" (breaks limits by {v:.2})")
    } else {
        String::new()
    }
}

fn print_metrics(obj: &Objective, m: &MetricVec, tracked: &[bool; NM]) {
    let z = obj.baseline.goodness(m);
    println!(
        "  {:<16} {:>10} {:>10} {:>8} {:>7}",
        "metric", "value", "baseline", "sd better", "weight"
    );
    for i in 0..NM {
        let shown = tracked[i] || obj.baseline.varies(i);
        if shown {
            println!(
                "  {:<16} {:>10.4} {:>10.4} {:>+9.2} {:>7}",
                METRICS[i].name,
                m[i],
                obj.baseline.mean[i],
                z[i],
                if obj.weights[i] > 0.0 {
                    format!("{}", obj.weights[i])
                } else {
                    "-".into()
                }
            );
        }
    }
}

fn print_grid(w: usize, h: usize, assign: &[u16]) {
    const GLYPHS: &[u8] = b"0123456789abcdefghijklmnopqrstuvwxyzABCDEFGHIJKLMNOPQRSTUVWXYZ";
    println!();
    for y in 0..h {
        let row: String = (0..w)
            .map(|x| GLYPHS[assign[y * w + x] as usize % GLYPHS.len()] as char)
            .collect();
        println!("  {row}");
    }
}

fn pick(a: PickArgs) -> Result<(), String> {
    let file = ArchiveFile::load(&a.archive)?;
    let mut obj = file.objective.clone();
    if !a.weight.is_empty() {
        obj.weights = parse_weights(&a.weight)?;
    }
    if !a.limit.is_empty() {
        obj.limits = a
            .limit
            .iter()
            .map(|s| Limit::parse(s))
            .collect::<Result<Vec<_>, _>>()?;
    }
    for i in 0..NM {
        if obj.weights[i] > 0.0 && !file.tracked[i] {
            eprintln!(
                "warning: {} was not tracked when this archive was built, so its best plans may be missing; rerun with --track {0}",
                METRICS[i].name
            );
        }
    }
    if file.plans.is_empty() {
        return Err("the archive holds no plans (no plan met the limits during the search)".into());
    }
    let mut order: Vec<(usize, redistrict::score::Fitness)> = file
        .plans
        .iter()
        .enumerate()
        .map(|(i, p)| (i, obj.fitness(&p.metrics)))
        .collect();
    order.sort_by(|x, y| {
        x.1.violation
            .total_cmp(&y.1.violation)
            .then(y.1.reward.total_cmp(&x.1.reward))
    });
    let cols: Vec<usize> = (0..NM)
        .filter(|&i| file.tracked[i] || obj.weights[i] > 0.0)
        .collect();
    print!("{:>4} {:>9}", "plan", "reward");
    for &i in &cols {
        print!(" {:>15}", METRICS[i].name);
    }
    println!();
    for &(i, f) in order.iter().take(a.top) {
        print!("{:>4} {:>9.3}", i, f.reward);
        for &c in &cols {
            print!(" {:>15.4}", file.plans[i].metrics[c]);
        }
        println!("{}", violation_note(f.violation));
    }
    let (best, fit) = order[0];
    if !fit.feasible() {
        eprintln!("warning: no archived plan meets these limits; writing the closest");
    }
    io::write_assignment(&a.out, &file.ids, &file.plans[best].assign)?;
    println!(
        "\nwrote plan {best} of {} to {}",
        file.plans.len(),
        a.out.display()
    );
    Ok(())
}

fn prep(a: PrepArgs) -> Result<(), String> {
    use redistrict::prep;
    let text = std::fs::read_to_string(&a.shapes)
        .map_err(|e| format!("cannot read {}: {e}", a.shapes.display()))?;
    let root = serde_json::from_str(&text)
        .map_err(|e| format!("{} is not valid JSON: {e}", a.shapes.display()))?;
    let shapes = prep::read_shapes(&root, &a.id_field)?;
    drop((text, root));
    let json = |path: &PathBuf| -> Result<serde_json::Value, String> {
        let text = std::fs::read_to_string(path)
            .map_err(|e| format!("cannot read {}: {e}", path.display()))?;
        serde_json::from_str(&text)
            .map_err(|e| format!("{} is not valid JSON: {e}", path.display()))
    };
    let land = match &a.land {
        Some(path) => Some(prep::Land::from_geojson(&json(path)?, &shapes)?),
        None => None,
    };
    let roads = match &a.roads {
        Some(path) => Some(prep::Roads::from_geojson(&json(path)?)?),
        None => None,
    };
    let tables = a
        .data
        .iter()
        .map(|p| prep::read_table(p, a.key.as_deref()))
        .collect::<Result<Vec<_>, _>>()?;
    let people = match &a.pop_col {
        Some(col) => Some(prep::column(&shapes, &tables, col)?),
        None => None,
    };
    let named: Vec<bool> = shapes
        .iter()
        .map(|s| a.water_id.iter().any(|p| prep::matches(p, &s.id)))
        .collect();
    let built = prep::build_on(
        &shapes,
        &prep::Around {
            land: land.as_ref(),
            roads: roads.as_ref(),
            people: people.as_deref(),
            water: (!a.water_id.is_empty()).then_some(&named),
        },
    );
    let (graph, notes) = prep::assemble(&shapes, &built, &tables, a.county_from_id)?;

    let borders = built.edges.iter().filter(|e| e.2 > 0.0).count();
    println!(
        "{} precincts, {borders} shared borders, total area {:.0} sq km",
        shapes.len(),
        built.area.iter().sum::<f64>() / 1e6
    );
    let split = built.parts.iter().filter(|&&c| c > 1).count();
    let w = &built.water;
    println!(
        "{split} precinct(s) in several parts; {} part(s) with no border of their own counted with the rest of their precinct ({} of them slivers whose borders were left out), {} rejoined to it across water",
        w.absorbed, w.slivers, w.rejoined
    );
    if land.is_some() || !a.water_id.is_empty() {
        println!(
            "water: {} border(s) through open water dropped ({} pair(s) of precincts no longer neighbors), {} kept as narrow water, {} kept for a road, {} precinct(s) all water",
            w.dropped,
            built.apart.len(),
            w.narrow,
            w.bridged,
            w.water_units
        );
    }
    if built.links.is_empty() {
        println!("no islands: every precinct is reachable from every other");
    } else {
        println!(
            "{} island(s) attached to the mainland across water:",
            built.links.len()
        );
        for l in &built.links {
            println!(
                "  {} ({} precinct{}) to {}, {:.0} m apart",
                shapes[l.island as usize].id,
                l.units,
                if l.units == 1 { "" } else { "s" },
                shapes[l.mainland as usize].id,
                l.meters
            );
        }
    }
    for t in &tables {
        println!("{} columns from {}", t.columns.len(), t.source);
    }
    for n in notes {
        eprintln!("note: {n}");
    }
    let f = std::fs::File::create(&a.out)
        .map_err(|e| format!("cannot write {}: {e}", a.out.display()))?;
    let mut w = std::io::BufWriter::new(f);
    serde_json::to_writer(&mut w, &graph).map_err(|e| e.to_string())?;
    std::io::Write::flush(&mut w).map_err(|e| e.to_string())?;
    println!("wrote {}", a.out.display());
    Ok(())
}
