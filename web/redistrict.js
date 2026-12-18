// A thin wrapper over redistrict.wasm. Works the same in a page, a worker,
// and Node. Everything runs in the caller's thread: to keep a page
// responsive, load this in a worker and advance each chain in small chunks.
//
//   const rd = await Redistrict.load(await fetch("redistrict.wasm"));
//   const graph = rd.loadGraph(new Uint8Array(await (await fetch("nj.rdg")).arrayBuffer()));
//   const settings = { districts: 12, weights: { polsby_popper: 1 } };
//   const baseline = graph.baseline(settings);
//   const chain = graph.chain(settings, baseline, 0);
//   while (!chain.advance(500)) show(chain.status(), chain.assignment());

const encoder = new TextEncoder();
const decoder = new TextDecoder();

export class Redistrict {
  /**
   * Compile the module once, to share between a page and its workers:
   * the result can be sent with postMessage and passed to `load`.
   * `source` is a fetch Response (or a promise of one), or the file's bytes.
   */
  static async compile(source) {
    source = await source;
    const bytes = source instanceof Uint8Array || source instanceof ArrayBuffer
      ? source
      : await source.arrayBuffer();
    return WebAssembly.compile(bytes);
  }

  /** `source` is anything `compile` takes, or a module it returned. */
  static async load(source) {
    source = await source;
    const module = source instanceof WebAssembly.Module ? source : await Redistrict.compile(source);
    // The one thing the module calls back for: how far a baseline has got,
    // from inside a call that takes a while. See BaselineRun.
    const hooks = { stage: null };
    const env = {
      rd_stage: (building, fraction) => hooks.stage?.({ stage: building ? "building" : "measuring", fraction }),
    };
    return new Redistrict((await WebAssembly.instantiate(module, { env })).exports, hooks);
  }

  constructor(exports, hooks) {
    this.x = exports;
    this.hooks = hooks;
  }

  // The module's memory can move whenever it grows, so views are made fresh
  // each time and never kept.
  _view(ptr, len) {
    return new Uint8Array(this.x.memory.buffer, ptr, len);
  }

  _resultBytes() {
    return this._view(this.x.rd_result_ptr(), this.x.rd_result_len()).slice();
  }

  _resultText() {
    return decoder.decode(this._resultBytes());
  }

  /** Copy bytes in, call `use(ptr, len)`, and release them. */
  _with(bytes, use) {
    const ptr = this.x.rd_alloc(bytes.length);
    this._view(ptr, bytes.length).set(bytes);
    try {
      return use(ptr, bytes.length);
    } finally {
      this.x.rd_free(ptr, bytes.length);
    }
  }

  _withText(text, use) {
    return this._with(encoder.encode(text), use);
  }

  /** A failed call returns 0 and leaves its reason as the result. */
  _check(value) {
    if (!value) throw new Error(this._resultText());
    return value;
  }

  /** `bytes`: a Uint8Array holding a packed graph (a .rdg file). */
  loadGraph(bytes) {
    return new Graph(this, this._check(this._with(bytes, (p, n) => this.x.rd_graph_load(p, n))));
  }

  /** A synthetic grid of w by h units, for trying things without data. */
  gridGraph(w, h, countySide = 5, seed = 1) {
    return new Graph(this, this._check(this.x.rd_graph_grid(w, h, countySide, seed)));
  }
}

export class Graph {
  constructor(rd, ptr) {
    this.rd = rd;
    this.ptr = ptr;
  }

  /** Sizes, the contests available, and the list of metrics. */
  info() {
    this.rd.x.rd_graph_info(this.ptr);
    return JSON.parse(this.rd._resultText());
  }

  /** Unit ids in the order assignments use. */
  ids() {
    this.rd.x.rd_graph_ids(this.ptr);
    return this.rd._resultText().split("\n");
  }

  /** Score against only these contests. Do this before starting chains. */
  keepElections(names) {
    this.rd._check(
      this.rd._withText(JSON.stringify(names), (p, n) => this.rd.x.rd_graph_keep_elections(this.ptr, p, n)),
    );
  }

  /**
   * How one contest comes out under a plan: { name, districts: [[a, b], ...],
   * seats_a, vote_share_a }. The graph must still hold that contest.
   */
  tally(assignment, election) {
    const rd = this.rd;
    const plan = new Uint8Array(assignment.buffer, assignment.byteOffset, assignment.byteLength);
    rd._check(rd._with(plan, (pp, pn) => rd._withText(election, (np, nn) => rd.x.rd_graph_tally(this.ptr, pp, pn, np, nn))));
    return JSON.parse(rd._resultText());
  }

  /**
   * Measure each metric's typical range. Returns text to hand to `chain`
   * unchanged; it depends on the graph and settings, so compute it once per
   * search and share it between workers. This does not return until it is
   * done: to show progress, use `baselineRun`.
   */
  baseline(settings) {
    const run = this.baselineRun(settings);
    try {
      while (!run.advance(1000));
      return run.result;
    } finally {
      run.free();
    }
  }

  /**
   * The same measurement, a little at a time. Most calls to `advance` are
   * quick, but one that builds a hard starting plan takes seconds: `onStage`,
   * if given, is called with what `stage` returns from inside those.
   */
  baselineRun(settings, onStage = null) {
    const text = typeof settings === "string" ? settings : JSON.stringify(settings);
    const rd = this.rd;
    const ptr = rd._check(rd._withText(text, (p, n) => rd.x.rd_baseline_new(this.ptr, p, n)));
    return new BaselineRun(rd, ptr, onStage);
  }

  /** Start chain number `index` (0 up to settings.chains - 1). */
  chain(settings, baseline, index) {
    const text = typeof settings === "string" ? settings : JSON.stringify(settings);
    const rd = this.rd;
    const ptr = rd._check(
      rd._withText(text, (sp, sn) =>
        rd._withText(baseline, (bp, bn) => rd.x.rd_chain_new(this.ptr, sp, sn, bp, bn, index))),
    );
    return new Chain(rd, ptr);
  }

  /** Free every chain first. */
  free() {
    this.rd.x.rd_graph_free(this.ptr);
    this.ptr = 0;
  }
}

export class BaselineRun {
  constructor(rd, ptr, onStage) {
    this.rd = rd;
    this.ptr = ptr;
    this.onStage = onStage;
    /** The text to hand to `chain`, once `advance` has returned true. */
    this.result = null;
  }

  /**
   * Take up to `steps` more steps. True once the measurement is done. Where
   * a starting plan is hard to build, a call builds some more of it instead,
   * which can take a few seconds.
   */
  advance(steps) {
    this.rd.hooks.stage = this.onStage;
    let state;
    try {
      state = this.rd.x.rd_baseline_advance(this.ptr, steps);
    } finally {
      this.rd.hooks.stage = null;
    }
    if (state === 2) throw new Error(this.rd._resultText());
    if (state === 1) this.result = this.rd._resultText();
    return state === 1;
  }

  /**
   * { stage, fraction }: "building" a starting plan, or "measuring", where
   * fraction is the share of the steps taken. While building, fraction is 0
   * until the quick builder has failed, and then the share of the effort
   * allowed to the hard one that is spent: a plan can turn up at any point,
   * and the last attempt goes on for a while at 1.
   */
  stage() {
    this.rd.x.rd_baseline_stage(this.ptr);
    return JSON.parse(this.rd._resultText());
  }

  free() {
    this.rd.x.rd_baseline_free(this.ptr);
    this.ptr = 0;
  }
}

export class Chain {
  constructor(rd, ptr) {
    this.rd = rd;
    this.ptr = ptr;
  }

  /** Take up to `steps` more steps. True once the chain has finished. */
  advance(steps) {
    return this.rd.x.rd_chain_advance(this.ptr, steps) !== 0;
  }

  /** Progress, reward, metrics and per-district totals of the best plan so far. */
  status() {
    this.rd.x.rd_chain_status(this.ptr);
    return JSON.parse(this.rd._resultText());
  }

  /** The best plan so far: district number (from 0) for each unit. */
  assignment() {
    this.rd.x.rd_chain_assignment(this.ptr);
    const bytes = this.rd._resultBytes();
    return new Uint16Array(bytes.buffer, 0, bytes.length / 2);
  }

  free() {
    this.rd.x.rd_chain_free(this.ptr);
    this.ptr = 0;
  }
}

/** The fingerprint `redistrict api-run` prints, for comparing plans. */
export function planHash(assignment) {
  let h = 0xcbf29ce484222325n;
  for (const d of assignment) {
    for (const b of [d & 0xff, d >> 8]) {
      h = BigInt.asUintN(64, (h ^ BigInt(b)) * 0x100000001b3n);
    }
  }
  return h.toString(16).padStart(16, "0");
}

/** An assignment as the CSV Dave's Redistricting imports. */
export function assignmentCsv(ids, assignment) {
  const rows = ["GEOID20,District"];
  for (let i = 0; i < ids.length; i++) rows.push(`${ids[i]},${assignment[i] + 1}`);
  return rows.join("\n");
}
