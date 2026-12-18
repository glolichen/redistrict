// The page: loads a state, starts one worker per chain, and shows the best
// plan found so far as the search runs.

import { Redistrict, assignmentCsv } from "./redistrict.js";
import { DistrictMap } from "./map.js";
import { chambers } from "./chambers.js";

const $ = (id) => document.getElementById(id);

// Map colours: which party leads a district and by how much. The three
// shades per party follow the safe-seat margin the reader entered: darkest
// at twice that lead, middle at that lead, lightest below it.
const SHADES = {
  D: ["#0f4a96", "#257de0", "#9dc8f7"], // darkest first
  R: ["#892223", "#d04947", "#f4b0aa"],
};
const COMPETITIVE = "#bdbdbd";
const NO_VOTES = "#e7e7e7";

// Goals in the order shown. `main` ones sit above the fold with these defaults.
const GOALS = [
  { name: "polsby_popper", label: "Compactness", main: 1, digits: 3, about: "Rewards rounder districts with smoother edges." },
  { name: "county_splits", label: "County splits", main: 0, digits: 0, about: "Rewards plans that cut fewer counties." },
  {
    name: "margin_miss", label: "Unsafe seats penalty", main: 10, digits: 3,
    about: "Charges every seat that leads by less than the safe-seat margin, by how far short it is. Competitive seats you asked for are exempt. At 0 the safe-seat margin only colours the map.",
  },
  { name: "cut_edges", label: "Cut borders", digits: 3 },
  { name: "county_entropy", label: "County split entropy", digits: 3 },
  { name: "pop_deviation", label: "Population deviation", digits: 2, percent: true },
  { name: "efficiency_gap", label: "Efficiency gap", digits: 3 },
  { name: "mean_median", label: "Mean–median gap", digits: 3 },
  { name: "disproportion", label: "Disproportion", digits: 3 },
  { name: "competitiveness", label: "Competitiveness", digits: 3 },
  { name: "seat_miss", label: "Seat requirement miss", digits: 3, fixed: true, needs: "target_seats" },
  { name: "competitive_miss", label: "Competitive requirement miss", digits: 3, fixed: true, needs: "competitive_seats" },
];

const OFFICES = {
  PRES: "President", SEN: "U.S. Senate", CONG: "U.S. House", GOV: "Governor", AG: "Attorney General",
  TREAS: "Treasurer", SOS: "Secretary of State", LTG: "Lt. Governor", AUD: "Auditor", CMPTR: "Comptroller",
  PUBLND: "Public Lands Commissioner", SC: "Supreme Court",
};
const OFFICE_ORDER = ["PRES", "SEN", "GOV", "CONG"];

/** "PRES24" -> { text: "2024 President", year: 24, office: "PRES" } */
function contest(name) {
  const m = /^(.+?)(\d\d)(?:-(\d\d))?$/.exec(name);
  if (!m) return { text: name, year: 0, office: name };
  const [, code, from, to] = m;
  if (code === "COMP") return { text: `20${from}–${to} composite`, year: Number(to), office: code };
  const parts = /^([A-Z]+?)(\d)?(?:_(SPECROFF|SPEC|ROFF))?$/.exec(code);
  let text = code;
  if (parts && OFFICES[parts[1]]) {
    const extra = { SPEC: " (special)", ROFF: " (runoff)", SPECROFF: " (special runoff)" }[parts[3]] ?? "";
    text = OFFICES[parts[1]] + (parts[2] ? ` seat ${parts[2]}` : "") + extra;
  }
  return { text: `20${from} ${text}`, year: Number(from), office: parts?.[1] ?? code };
}

const whole = (x) => Math.round(x).toLocaleString("en-US");
const percent = (x, digits = 1) => `${(100 * x).toFixed(digits)}%`;
const signed = (x, digits) => `${x > 0 ? "+" : x < 0 ? "−" : ""}${Math.abs(x).toFixed(digits)}`;

const map = new DistrictMap($("map"), $("tip"));
let rd; // the engine, on this thread, for reading graph files
let engine; // the compiled engine, shared with workers
let states = [];
let counties = {}; // county names by five-digit code
let state = null; // the loaded state: { meta, bytes, ids, info, graph, town }
let run = null; // the current search
let loads = 0;

function setStatus(text, error = false) {
  $("status").textContent = text;
  $("status").classList.toggle("error", error);
}

// ---------------------------------------------------------------- setup

async function boot() {
  for (const g of GOALS.filter((g) => !g.fixed)) {
    const label = document.createElement("label");
    label.append(g.label, " ");
    if (g.about) label.title = g.about;
    const input = document.createElement("input");
    Object.assign(input, { type: "number", min: "0", max: "1000", step: "0.25", value: String(g.main ?? 0), required: true });
    input.dataset.metric = g.name;
    label.append(input);
    $(g.main === undefined ? "more-weights" : "weights").append(label);
  }
  $("chains").value = Math.min(8, navigator.hardwareConcurrency || 4);

  try {
    const [list, compiled, names] = await Promise.all([
      fetch("data/states.json").then((r) => (r.ok ? r.json() : Promise.reject(new Error("the state list is missing")))),
      Redistrict.compile(fetch("redistrict.wasm")),
      // Only the hover box uses these; without them it shows the precinct's id.
      fetch("data/counties.json").then((r) => (r.ok ? r.json() : {})).catch(() => ({})),
    ]);
    states = list;
    counties = names;
    engine = compiled;
    rd = await Redistrict.load(engine);
  } catch (e) {
    setStatus(`Could not start: ${e.message}. Has web/data been built (scripts/build_site.py)?`, true);
    return;
  }
  for (const s of states) $("state").add(new Option(s.name, s.code));
  const wanted = location.hash.slice(1).toUpperCase();
  $("state").value = states.some((s) => s.code === wanted) ? wanted : "NJ";
  if (!$("state").value) $("state").selectedIndex = 0;
  await loadState($("state").value);
}

async function loadState(code) {
  stop();
  const token = ++loads;
  const meta = states.find((s) => s.code === code);
  const file = code.toLowerCase();
  run = null;
  showOutcome(false);
  $("run").disabled = true;
  setStatus(`Loading ${meta.name}…`);
  let bytes, topo, places, towns;
  try {
    [bytes, topo, places, towns] = await Promise.all([
      fetch(`data/${file}.rdg`).then((r) => (r.ok ? r.arrayBuffer() : Promise.reject(new Error(r.statusText)))),
      fetch(`data/${file}.topo.json`).then((r) => (r.ok ? r.json() : Promise.reject(new Error(r.statusText)))),
      // Place names are a nicety: the map works without them.
      fetch(`data/${file}.places.json`).then((r) => (r.ok ? r.json() : [])).catch(() => []),
      fetch(`data/${file}.towns.json`).then((r) => (r.ok ? r.json() : null)).catch(() => null),
    ]);
  } catch (e) {
    if (token === loads) setStatus(`Could not load ${meta.name}: ${e.message}`, true);
    return;
  }
  if (token !== loads) return; // another state was picked meanwhile
  bytes = new Uint8Array(bytes);
  const graph = rd.loadGraph(bytes);
  // The graph stays loaded here, with every election, so that a finished
  // plan can be counted again under another one.
  state?.graph.free();
  state = { meta, bytes, ids: graph.ids(), info: graph.info(), graph, town: [] };
  // Each precinct's municipality, listed in the file by sorted precinct id.
  if (towns?.of?.length === state.ids.length) {
    const sorted = state.ids.map((id, u) => [String(id), u]).sort((a, b) => (a[0] < b[0] ? -1 : a[0] > b[0] ? 1 : 0));
    sorted.forEach(([, u], i) => (state.town[u] = towns.names[towns.of[i]]));
  }
  history.replaceState(null, "", `#${code}`);

  const select = $("election");
  select.replaceChildren();
  const rank = (c) => (c.office === "COMP" ? 9 : OFFICE_ORDER.includes(c.office) ? OFFICE_ORDER.indexOf(c.office) : 5);
  state.info.elections
    .map((name) => ({ name, ...contest(name) }))
    .sort((a, b) => b.year - a.year || rank(a) - rank(b) || a.name.localeCompare(b.name))
    .forEach((c) => select.add(new Option(c.text, c.name)));
  select.value = ["PRES24", "PRES20"].find((n) => state.info.elections.includes(n)) ?? select.options[0]?.value;
  $("districts").value = Math.max(meta.seats ?? 0, 2);
  $("districts").max = Math.max(2, Math.min(400, Math.floor(state.info.units / 2)));
  drawSeatsHelp(meta);
  $("target").value = "";

  $("competitive-seats").value = "";
  drawSplit();
  // "Precinct lines", or whatever this state is built from.
  $("units-label").textContent = `${meta.level[0].toUpperCase()}${meta.level.slice(1)} lines`;

  drawLegend();
  const { missing } = map.setShapes(topo, state.ids);
  map.setPlaces(places);
  showRoads();
  $("run").disabled = false;
  setStatus(
    `${meta.name}: ${whole(state.info.units)} ${meta.level}s, ${whole(state.info.population)} people.` +
      (missing ? ` ${missing} have no outline and are not drawn.` : ""),
  );
}

/** Show or hide highways. A state's roads are fetched the first time they are asked for. */
async function showRoads() {
  const wanted = $("show-roads").checked;
  map.setRoadsShown(wanted);
  if (!wanted || !state || state.roads !== undefined) return;
  const mine = state;
  mine.roads = null; // on its way
  const roads = await fetch(`data/${mine.meta.code.toLowerCase()}.roads.json`)
    .then((r) => (r.ok ? r.json() : null))
    .catch(() => null);
  if (state === mine) map.setRoads(roads);
}

function drawLegend() {
  const legend = $("legend");
  legend.replaceChildren();
  const add = (color, text) => {
    const item = document.createElement("span");
    if (color) {
      const swatch = document.createElement("i");
      swatch.className = "swatch";
      swatch.style.background = color;
      item.append(swatch);
    }
    item.append(text);
    legend.append(item);
  };
  const cut = margins();
  const ranges = bands(cut, "D");
  add(null, `${contest((run ? run.view : $("election").value) ?? "").text}, lead in points:`);
  ranges.forEach((r, i) => r && add(SHADES.D[i], `Dem ${r}`));
  if (cut.competitive) add(COMPETITIVE, `Competitive (${rangeText(cut.competitive)})`);
  const right = bands(cut, "R");
  [2, 1, 0].forEach((i) => right[i] && add(SHADES.R[i], `Rep ${right[i]}`));
  add(null, "The darkest shade starts at twice the safe-seat margin.");
}

/** One line under the seat fields: how the districts divide as entered right now. */
// The box beside the district count: how many seats the state's U.S. House
// delegation and its own chambers have.
function drawSeatsHelp(meta) {
  const line = (name, text) => {
    const span = document.createElement("span");
    if (name) span.append(Object.assign(document.createElement("b"), { textContent: `${name}:` }));
    span.append(text);
    return span;
  };
  const house =
    meta.seats >= 2 ? `${meta.seats} seats, the number filled in to start.`
    : meta.seats === 1 ? "1 seat, the whole state. 2 is filled in to start."
    : "no voting seat. 2 is filled in to start.";
  const own = chambers(meta.code);
  $("districts-help").replaceChildren(
    line("U.S. House", house),
    ...own.map(([name, text]) => line(name, text)),
    ...(own.length ? [line("", "To draw one of these chambers, enter its number of districts. That is fewer than its seats where a district elects more than one member.")] : []),
  );
}

function drawSplit() {
  const count = (id) => ($(id).value.trim() === "" ? null : Number($(id).value));
  const [k, safe, close] = [count("districts") ?? 0, count("target"), count("competitive-seats")];
  let text = "";
  if (safe !== null && safe + (close ?? 0) > k) text = `That is more than the ${k} districts.`;
  else if (safe !== null) {
    text = `Of ${k} districts: ${safe} Democratic, ${close ? `${close} competitive, ` : ""}${k - safe - (close ?? 0)} Republican.`;
  } else if (close !== null && close <= k) {
    text = `Of ${k} districts: ${close} competitive, ${k - close} not competitive, for whichever party leads them.`;
  } else if (close !== null) text = `That is more than the ${k} districts.`;
  $("split").textContent = text;
}

// ---------------------------------------------------------------- running

function readSettings() {
  const form = $("controls");
  // A competitive seats requirement needs to know what counts as competitive.
  const close = $("competitive-seats").value.trim();
  const [from, to] = [$("competitive-from"), $("competitive-to")];
  from.required = to.required = close !== "";
  to.setCustomValidity("");
  if (from.value.trim() !== "" && to.value.trim() !== "") {
    const width = Number(to.value) - Number(from.value);
    if (width < 0) to.setCustomValidity("The range runs from the lower margin to the higher one.");
    else if (close !== "" && width < 1) to.setCustomValidity("With a number in Competitive seats, the range must be at least a point wide.");
  }
  for (const input of form.querySelectorAll("details :invalid")) input.closest("details").open = true;
  if (!form.reportValidity()) return null;
  const num = (id) => Number(form.querySelector(`#${id}`).value);
  const weights = {};
  for (const input of form.querySelectorAll("[data-metric]")) {
    if (Number(input.value) > 0) weights[input.dataset.metric] = Number(input.value);
  }
  const target = $("target").value.trim();
  return {
    districts: num("districts"),
    tol: num("tol") / 100,
    county_bias: num("bias"),
    target_seats: target === "" ? null : Number(target),
    seat_margin: num("margin"),
    unsafe_shape: $("unsafe-shape").value,
    competitive_seats: close === "" ? null : Number(close),
    ...(close === "" ? {} : { competitive_range: [num("competitive-from"), num("competitive-to")] }),
    weights,
    strategy: $("strategy").value,
    burst: num("burst"),
    // The engine takes the inverse of each temperature.
    beta: [1 / num("temp0"), 1 / num("temp1")],
    steps: num("steps"),
    chains: num("chains"),
    seed: num("seed"),
    polish: num("polish"),
  };
}

/**
 * The settings as the engine gets them. The page shows margins to a tenth
 * of a point and calls a seat competitive when the margin shown is strictly
 * inside the range. That is the range a twentieth of a point narrower at
 * each end, which is what the engine is asked for, so that a seat it counts
 * as a party's never shows as competitive.
 */
function forEngine(settings) {
  if (!settings.competitive_range) return settings;
  const [from, to] = settings.competitive_range;
  return { ...settings, competitive_range: [from + 0.05, to - 0.05] };
}

function start() {
  if (!state) return;
  const settings = readSettings();
  if (!settings) return;
  stop();
  const text = JSON.stringify(forEngine(settings));
  const mine = {
    settings,
    election: $("election").value, // the one the search scores against
    view: $("election").value, // the one the results are shown for
    districts: [],
    chains: Array.from({ length: settings.chains }, () => ({ status: null, assign: null, done: false })),
    workers: [],
    pinned: -1, // -1 follows the best chain
    shown: -1,
    drawn: null,
    phase: "baseline",
    warmup: { stage: "building", fraction: 0 }, // how far the baseline has got
    clock: 0, // keeps the seconds moving while a slow step reports nothing
    began: performance.now(),
    took: 0,
  };
  run = mine;
  for (let i = 0; i < settings.chains; i++) {
    const worker = new Worker(new URL("./worker.js", import.meta.url), { type: "module" });
    worker.onmessage = (e) => onWorker(mine, i, e.data);
    worker.onerror = (e) => fail(mine, e.message || "a worker could not start");
    worker.postMessage({ type: "init", module: engine, graph: state.bytes, elections: [mine.election], settings: text, chain: i });
    mine.workers.push(worker);
  }
  // The first worker measures what typical plans look like; every chain
  // then scores against that same yardstick.
  mine.workers[0].postMessage({ type: "baseline" });
  buildOutcome(mine);
  showOutcome(false);
  drawLegend();
  map.setPlan(null);
  $("stop").disabled = false;
  $("progress").hidden = false;
  mine.clock = setInterval(() => {
    if (mine === run && mine.phase === "baseline") refresh();
  }, 500);
  render(mine);
}

function onWorker(mine, i, m) {
  if (mine !== run) return;
  if (m.type === "error") {
    fail(mine, m.message);
  } else if (m.type === "measuring") {
    mine.warmup = m;
    refresh();
  } else if (m.type === "baseline") {
    mine.phase = "search";
    for (const w of mine.workers) w.postMessage({ type: "run", baseline: m.baseline });
    refresh();
  } else if (m.type === "progress") {
    const chain = mine.chains[i];
    chain.status = m.status;
    if (m.assign) chain.assign = m.assign;
    chain.done = m.done;
    if (mine.chains.every((c) => c.done)) finish(mine, "done");
    refresh();
  }
}

function finish(mine, phase) {
  for (const w of mine.workers) w.terminate();
  mine.workers = [];
  clearInterval(mine.clock);
  mine.phase = phase;
  mine.took = (performance.now() - mine.began) / 1000;
  $("stop").disabled = true;
}

function stop() {
  if (!run || run.workers.length === 0) return;
  finish(run, "stopped");
  refresh();
}

function fail(mine, message) {
  if (mine !== run) return;
  finish(mine, "failed");
  $("progress").hidden = true;
  setStatus(`The search could not run: ${message}`, true);
}

// ---------------------------------------------------------------- showing

/** The chain with the best plan: meeting the requirements first, then by reward. */
function bestChain(mine) {
  let best = -1;
  mine.chains.forEach((c, i) => {
    if (!c.status) return;
    const b = mine.chains[best]?.status;
    if (!b || c.status.violation < b.violation || (c.status.violation === b.violation && c.status.reward > b.reward)) best = i;
  });
  return best;
}

/**
 * The margins, in points, that decide each seat's shade, as entered right
 * now. The competitive range is two margins, below zero a Democratic lead
 * and above zero a Republican one, or null when it is switched off.
 */
function margins() {
  const field = (id) => {
    const text = $(id).value.trim();
    return text !== "" && Number.isFinite(Number(text)) ? Number(text) : null;
  };
  const safe = field("margin");
  const [from, to] = [field("competitive-from"), field("competitive-to")];
  return {
    safe: safe !== null && safe >= 0 ? safe : (run?.settings.seat_margin ?? 10),
    competitive: from !== null && to !== null && from < to ? [from, to] : null,
  };
}

/** A competitive range in words: "under 5", or "from D+3 to R+7". */
function rangeText([from, to]) {
  if (from === -to) return `under ${points(to)}`;
  const lead = (m) => (m < 0 ? `D+${points(-m)}` : m > 0 ? `R+${points(m)}` : "even");
  return `from ${lead(from)} to ${lead(to)}`;
}

/** A number of points, to at most one decimal. */
const points = (x) => String(Math.round(x * 10) / 10);

/**
 * The range of leads each of a party's shades covers, darkest first, as
 * text such as "10–20". A shade swallowed whole by the competitive range is
 * null; one the range cuts in two lists both parts.
 */
function bands(cut, party) {
  // The leads for this party that count as competitive: from c0 up to c1.
  const [from, to] = cut.competitive ?? [0, 0];
  const c0 = Math.max(0, party === "D" ? -to : from);
  const c1 = Math.max(c0, party === "D" ? -from : to);
  const words = (lo, hi) =>
    hi === Infinity ? `${points(lo)}+` : lo === 0 ? `under ${points(hi)}` : `${points(lo)}–${points(hi)}`;
  return [
    [2 * cut.safe, Infinity],
    [cut.safe, 2 * cut.safe],
    [0, cut.safe],
  ].map(([lo, hi]) => {
    const parts = [];
    if (lo < Math.min(hi, c0)) parts.push(words(lo, Math.min(hi, c0)));
    if (Math.max(lo, c1) < hi) parts.push(words(Math.max(lo, c1), hi));
    return parts.length ? parts.join(", ") : null;
  });
}

/** How one district stands: who leads, by how many points, and its shade. */
function standing(district, cut) {
  const [a, b] = district.votes[0] ?? [0, 0];
  if (a + b <= 0) return { party: null, margin: 0, shade: -1, competitive: false, color: NO_VOTES, text: "–" };
  // Shaded on the lead as shown, to one decimal, so a seat listed as +5.0
  // never falls in an "under 5" band.
  const margin = Math.round((1000 * Math.abs(a - b)) / (a + b)) / 10;
  const party = a === b ? null : a > b ? "D" : "R";
  const text = party ? `${party} +${margin.toFixed(1)}` : "Even";
  // Strictly inside the range: a seat at one of its ends belongs to the shade beyond.
  const signed = party === "D" ? -margin : margin;
  const close = cut.competitive && signed > cut.competitive[0] && signed < cut.competitive[1];
  if (close || !party) return { party, margin, shade: -1, competitive: true, color: COMPETITIVE, text };
  const shade = margin >= 2 * cut.safe ? 0 : margin >= cut.safe ? 1 : 2;
  return { party, margin, shade, competitive: false, color: SHADES[party][shade], text };
}

function showOutcome(visible) {
  $("outcome").hidden = !visible;
  if (!visible) $("progress").hidden = true;
}

/** Create the rows and buttons for a run once; `render` then only fills them in. */
function buildOutcome(mine) {
  const list = $("chain-list");
  list.replaceChildren();
  const add = (index, text) => {
    const b = document.createElement("button");
    b.type = "button";
    b.setAttribute("role", "radio");
    b.textContent = text;
    b.addEventListener("click", () => {
      mine.pinned = index;
      refresh();
    });
    list.append(b);
  };
  add(-1, "Best");
  mine.chains.forEach((_, i) => add(i, `Chain ${i + 1}`));

  const body = $("district-table").tBodies[0];
  body.replaceChildren();
  for (let d = 0; d < mine.settings.districts; d++) {
    const row = body.insertRow();
    row.innerHTML = `<td><i class="swatch"></i>${d + 1}</td><td class="num"></td><td class="num"></td><td class="num"></td>`;
    row.addEventListener("pointerenter", () => map.highlight(d));
    row.addEventListener("pointerleave", () => map.highlight(-1));
  }
  $("metrics").tBodies[0].replaceChildren();
}

let pending = 0;
function refresh() {
  if (pending) return;
  pending = requestAnimationFrame(() => {
    pending = 0;
    if (run) render(run);
  });
}

function render(mine) {
  if (mine.phase === "failed") return;
  const total = mine.chains.length;
  const seconds = Math.round(mine.took || (performance.now() - mine.began) / 1000);
  if (mine.phase === "baseline") {
    // The bar fills once for the baseline and again for the search. Where a
    // starting plan is hard to build, it first shows the effort spent on
    // that, which can end early: a plan may turn up at any point. Nothing
    // is known of how long the quick builder will take, or the last attempt.
    const { stage, fraction } = mine.warmup;
    $("progress").firstElementChild.style.width = percent(fraction, 1);
    if (stage === "measuring") setStatus(`Measuring typical plans… ${percent(fraction, 0)} after ${seconds} s`);
    else if (fraction <= 0) setStatus(`Building a starting plan… ${seconds} s`);
    else if (fraction < 1) setStatus(`Building a starting plan… ${percent(fraction, 0)} of the effort allowed, after ${seconds} s`);
    else setStatus(`Building a starting plan… last attempts, after ${seconds} s`);
    return;
  }
  const fraction = mine.chains.reduce((s, c) => s + (c.status ? c.status.step / c.status.total : 0), 0) / total;
  $("progress").firstElementChild.style.width = percent(fraction, 1);
  if (mine.phase === "search") setStatus(`Searching… ${percent(fraction, 0)} after ${seconds} s`);
  else if (mine.phase === "done") setStatus(`Finished in ${seconds} s.`);
  else if (mine.phase === "stopped") setStatus(`Stopped at ${percent(fraction, 0)} after ${seconds} s.`);

  const best = bestChain(mine);
  const shown = mine.pinned >= 0 && mine.chains[mine.pinned].status ? mine.pinned : best;
  if (shown < 0) return;
  mine.shown = shown;
  const { status, assign } = mine.chains[shown];
  // The plan can be looked at through another election than the one it was
  // drawn with: same lines, votes counted again.
  let districts = status.districts;
  let e = status.elections[0];
  const borrowed = mine.view !== mine.election && assign;
  if (borrowed) {
    if (mine.tally?.assign !== assign || mine.tally.view !== mine.view) {
      mine.tally = { assign, view: mine.view, result: state.graph.tally(assign, mine.view) };
    }
    e = mine.tally.result;
    districts = districts.map((d, i) => ({ ...d, votes: [e.districts[i] ?? [0, 0]] }));
  }
  mine.districts = districts;
  $("viewing").hidden = !borrowed;
  if (borrowed) {
    $("viewing").textContent =
      `Showing ${contest(mine.view).text} results. This plan was drawn using ${contest(mine.election).text}: ` +
      `the seat goals and the scores below still refer to that election. Run the search again to draw for ${contest(mine.view).text}.`;
  }
  const cut = margins();
  const stands = districts.map((d) => standing(d, cut));
  showOutcome(true);

  // Which chain is shown, and how each is doing.
  [...$("chain-list").children].forEach((button, j) => {
    const i = j - 1;
    const s = i < 0 ? null : mine.chains[i].status;
    button.setAttribute("aria-checked", String(i === mine.pinned || (i < 0 && mine.pinned < 0)));
    if (i < 0) {
      const top = mine.chains[best].status;
      const worth = top.feasible ? top.reward.toFixed(2) : "not met";
      button.textContent = `Best (#${best + 1}: ${worth})`;
      button.title = top.feasible
        ? `Follows whichever chain has the highest reward, now chain ${best + 1} at ${top.reward.toFixed(3)}.`
        : "Follows whichever chain is closest to the seat requirements. None meets them yet.";
    }
    else button.textContent = s ? `${i + 1}: ${s.feasible ? s.reward.toFixed(2) : "not met"}` : `${i + 1}: …`;
    if (i >= 0) {
      button.disabled = !s;
      button.title = s
        ? `Chain ${i + 1}, ${percent(s.step / s.total, 0)} done. ` +
          (s.feasible ? `Reward ${s.reward.toFixed(3)}.` : "Its best plan does not meet the seat requirements yet.")
        : "";
    }
  });

  $("download-note").textContent =
    `Downloads the plan on the map: chain ${shown + 1}, ` +
    (mine.pinned >= 0 ? "the one you selected." : "the best so far. Select another chain above to download that one instead.");

  // Headline: seats and votes, then how many seats sit in each band of leads.
  let headline = "";
  if (e) {
    headline =
      `Democrats carry ${e.seats_a} of ${districts.length} districts with ${percent(e.vote_share_a)} of the two-party vote ` +
      `(${contest(e.name).text}).`;
  }
  if (!status.feasible) {
    const where = borrowed ? ` in ${contest(mine.election).text}` : "";
    const missed = (name) => status.metrics.find((m) => m.name === name)?.value > 0;
    const clear = mine.settings.competitive_seats === null ? "" : " clear of the competitive range";
    const short = [
      missed("seat_miss") && `Democratic and Republican seats${clear}`,
      missed("competitive_miss") && "competitive seats",
    ].filter((x) => x);
    headline = `Not there yet: this plan does not have the required number of ${short.join(", or of ") || "seats"}${where}. ${headline}`;
  }
  $("headline").textContent = headline;
  // Seats per shade, in the legend's own words.
  const wanted = mine.settings.competitive_seats;
  const goal = wanted === null ? "" : ` (required: ${wanted} ${rangeText(mine.settings.competitive_range)})`;
  const side = (party) =>
    bands(cut, party)
      .map((r, i) => r && `${stands.filter((s) => s.party === party && s.shade === i).length} by ${r}`)
      .filter((part) => part)
      .join(", ");
  $("breakdown").textContent =
    `Democratic seats: ${side("D")}. Republican seats: ${side("R")}.` +
    (cut.competitive ? ` Competitive: ${stands.filter((s) => s.competitive).length}${goal}.` : "");

  // Districts.
  const ideal = districts.reduce((s, d) => s + d.population, 0) / districts.length;
  const rows = $("district-table").tBodies[0].rows;
  districts.forEach((d, i) => {
    const cells = rows[i].cells;
    cells[0].firstElementChild.style.background = stands[i].color;
    cells[1].textContent = whole(d.population);
    cells[2].textContent = `${signed((100 * (d.population - ideal)) / ideal, 2)}%`;
    cells[3].textContent = stands[i].text;
  });
  const pops = districts.map((d) => d.population);
  const range = (Math.max(...pops) - Math.min(...pops)) / ideal;
  $("range").textContent =
    `Largest to smallest district: ${percent(range, 2)} of an equal share. ` +
    (range <= 0.0075 ? "Within the 0.75% Dave's Redistricting allows." : "Dave's Redistricting flags anything over 0.75%.");

  // Scores.
  const body = $("metrics").tBodies[0];
  const scored = GOALS.map((g) => ({ g, m: status.metrics.find((m) => m.name === g.name) })).filter(
    ({ g, m }) => m && (!g.needs || mine.settings[g.needs] !== null),
  );
  while (body.rows.length < scored.length) {
    const row = body.insertRow();
    row.innerHTML = `<td></td><td class="num"></td><td class="num"></td><td class="num"></td><td class="num"></td>`;
  }
  scored.forEach(({ g, m }, i) => {
    const show = (x, extra = 0) => (g.percent ? percent(x, g.digits) : x.toFixed(g.digits + extra));
    const cells = body.rows[i].cells;
    body.rows[i].classList.toggle("off", !(m.weight > 0) && !g.fixed);
    body.rows[i].title = state.info.metrics.find((x) => x.name === g.name)?.about ?? "";
    cells[0].textContent = g.label;
    cells[1].textContent = show(m.value);
    cells[2].textContent = show(m.baseline, g.digits === 0 ? 1 : 0);
    cells[3].textContent = m.sd_better === 0 ? "–" : signed(m.sd_better, 1);
    cells[4].textContent = g.fixed ? "required" : m.weight > 0 ? String(m.weight) : "–";
  });

  // The map: redrawn when the plan on show changes, recoloured when only
  // the shading does.
  const colors = stands.map((s) => s.color);
  if (assign && mine.drawn !== assign) {
    mine.drawn = assign;
    map.setPlan(assign, colors);
  } else if (assign && colors.join() !== mine.colors) {
    map.setColors(colors);
  }
  mine.colors = colors.join();
}

map.describe = (u) => {
  // Where the precinct is: its municipality if it has one, and its county,
  // whose code is how the precinct's id begins.
  const county =
    counties[String(state.ids[u]).slice(0, 5)] ??
    `${state.meta.level[0].toUpperCase()}${state.meta.level.slice(1)} ${state.ids[u]}`;
  const unit = state.town[u] ? `${state.town[u]}, ${county}` : county;
  const chain = run && run.shown >= 0 ? run.chains[run.shown] : null;
  if (!chain?.assign || run.drawn !== chain.assign) return unit;
  const d = chain.assign[u];
  const district = run.districts[d];
  const s = standing(district, margins());
  const vote = s.text === "–" ? "no votes recorded" : s.competitive ? `${s.text} (competitive)` : s.text;
  return `District ${d + 1}: ${vote}, ${whole(district.population)} people\n${unit}`;
};

map.onHover = (district) => {
  [...$("district-table").tBodies[0].rows].forEach((row, d) => row.classList.toggle("hover", d === district));
};

function download() {
  const chain = run && run.shown >= 0 ? run.chains[run.shown] : null;
  if (!chain?.assign) return;
  const blob = new Blob([assignmentCsv(state.ids, chain.assign)], { type: "text/csv" });
  const link = document.createElement("a");
  link.href = URL.createObjectURL(blob);
  link.download = `${state.meta.code}-${run.settings.districts}-districts.csv`;
  link.click();
  setTimeout(() => URL.revokeObjectURL(link.href), 1000);
}

$("controls").addEventListener("submit", (e) => {
  e.preventDefault();
  start();
});
$("stop").addEventListener("click", stop);
$("download").addEventListener("click", download);
$("state").addEventListener("change", () => loadState($("state").value));
// Picking another election counts the plan on show again under it, at once;
// it takes a new search to draw a plan for it.
$("election").addEventListener("change", () => {
  if (run) run.view = $("election").value;
  drawLegend();
  refresh();
});
// The shading follows these two fields as they are typed, with no new search.
for (const id of ["margin", "competitive-from", "competitive-to"]) {
  $(id).addEventListener("input", () => {
    $("competitive-to").setCustomValidity("");
    drawLegend();
    refresh();
  });
}
for (const id of ["districts", "target", "competitive-seats"]) $(id).addEventListener("input", drawSplit);
$("show-names").addEventListener("change", () => map.setPlacesShown($("show-names").checked));
$("show-roads").addEventListener("change", showRoads);
$("show-units").addEventListener("change", () => map.setUnitsShown($("show-units").checked));
$("zoom-in").addEventListener("click", () => map.zoomBy(1.6));
$("zoom-out").addEventListener("click", () => map.zoomBy(1 / 1.6));
$("zoom-fit").addEventListener("click", () => map.fit());

boot();
