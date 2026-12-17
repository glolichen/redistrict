// Check that the WebAssembly build and the native build find the same plans.
//
//   node web/parity.mjs SETTINGS.json GRAPH.rdg
//   node web/parity.mjs SETTINGS.json --grid 40x30
//
// Runs the search both ways and compares everything each chain reports:
// plan fingerprint, reward, every metric, every district's totals.

import { execFileSync } from "node:child_process";
import { readFileSync } from "node:fs";
import { dirname, join } from "node:path";
import { fileURLToPath } from "node:url";
import { isDeepStrictEqual } from "node:util";
import { Redistrict, planHash } from "./redistrict.js";

const here = dirname(fileURLToPath(import.meta.url));
const [settingsPath, ...graphArgs] = process.argv.slice(2);
if (!settingsPath || graphArgs.length === 0) {
  console.error("usage: node web/parity.mjs SETTINGS.json (GRAPH.rdg | --grid WxH)");
  process.exit(2);
}
const settingsText = readFileSync(settingsPath, "utf8");
const settings = JSON.parse(settingsText);
const chunk = 500;

const rd = await Redistrict.load(readFileSync(join(here, "redistrict.wasm")));
let graph, nativeGraphArgs;
if (graphArgs[0] === "--grid") {
  const [w, h] = graphArgs[1].split("x").map(Number);
  graph = rd.gridGraph(w, h, 5, settings.seed ?? 1);
  nativeGraphArgs = ["--grid", graphArgs[1]];
} else {
  graph = rd.loadGraph(readFileSync(graphArgs[0]));
  nativeGraphArgs = ["--graph", graphArgs[0]];
}

let t = performance.now();
const baseline = graph.baseline(settingsText);
const baselineSecs = (performance.now() - t) / 1000;
t = performance.now();
const chains = [];
for (let i = 0; i < (settings.chains ?? 8); i++) {
  const chain = graph.chain(settingsText, baseline, i);
  while (!chain.advance(chunk));
  chains.push({ chain: i, hash: planHash(chain.assignment()), status: chain.status() });
  chain.free();
}
const wasmSecs = (performance.now() - t) / 1000;
const wasm = { baseline: JSON.parse(baseline), chains };

t = performance.now();
const native = JSON.parse(
  execFileSync(
    join(here, "..", "target", "release", "redistrict"),
    ["api-run", ...nativeGraphArgs, "--settings", settingsPath, "--chunk", String(chunk)],
    { encoding: "utf8", maxBuffer: 1 << 28, env: { ...process.env, RAYON_NUM_THREADS: "1" } },
  ),
);
const nativeSecs = (performance.now() - t) / 1000;

let ok = isDeepStrictEqual(wasm.baseline, native.baseline);
console.log(`baseline: ${ok ? "identical" : "DIFFERENT"}`);
for (let i = 0; i < chains.length; i++) {
  const a = wasm.chains[i], b = native.chains[i];
  const same = isDeepStrictEqual(a, b);
  ok &&= same;
  console.log(
    `chain ${i}: ${same ? "identical" : "DIFFERENT"}  plan ${a.hash}  reward ${a.status.reward.toFixed(3)}` +
      (same ? "" : `  (native: plan ${b?.hash}, reward ${b?.status.reward})`),
  );
}
const steps = chains.reduce((s, c) => s + c.status.moves.proposed, 0);
console.log(
  `wasm: baseline ${baselineSecs.toFixed(1)}s, search ${wasmSecs.toFixed(1)}s ` +
    `(${Math.round(steps / wasmSecs)} steps/s on one thread); ` +
    `native on one thread, baseline included: ${nativeSecs.toFixed(1)}s`,
);
console.log(ok ? "PARITY OK" : "PARITY FAILED");
process.exit(ok ? 0 : 1);
