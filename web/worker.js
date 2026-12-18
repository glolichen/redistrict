// One search chain per worker. The page sends "init" (the compiled engine,
// the state's graph and the settings), optionally "baseline", then "run".
// A running chain never pauses to read messages: the page stops it by
// terminating the worker.

import { Redistrict } from "./redistrict.js";

const POST_EVERY_MS = 250;
const STEPS_PER_CALL = 20;

let graph, settings, chainIndex;

async function handle(m) {
  if (m.type === "init") {
    const rd = await Redistrict.load(m.module);
    graph = rd.loadGraph(m.graph);
    graph.keepElections(m.elections);
    settings = m.settings;
    chainIndex = m.chain;
    postMessage({ type: "ready" });
  } else if (m.type === "baseline") {
    // Most calls return at once; one that builds a hard starting plan takes
    // seconds, and reports from inside through `tell`.
    const tell = (stage) => postMessage({ type: "measuring", ...stage });
    const run = graph.baselineRun(settings, tell);
    let done = false;
    while (!done) {
      const start = performance.now();
      do {
        done = run.advance(STEPS_PER_CALL);
      } while (!done && performance.now() - start < POST_EVERY_MS);
      if (!done) tell(run.stage());
    }
    postMessage({ type: "baseline", baseline: run.result });
    run.free();
  } else if (m.type === "run") {
    const chain = graph.chain(settings, m.baseline, chainIndex);
    let last = null;
    let done = false;
    while (!done) {
      const start = performance.now();
      do {
        done = chain.advance(STEPS_PER_CALL);
      } while (!done && performance.now() - start < POST_EVERY_MS);
      const message = { type: "progress", status: chain.status(), done };
      // The plan is only sent when the chain's best has changed.
      const assign = chain.assignment();
      if (!last || assign.some((d, i) => d !== last[i])) {
        last = assign;
        message.assign = assign.slice();
      }
      postMessage(message, message.assign ? [message.assign.buffer] : []);
    }
    chain.free();
  }
}

// Messages are handled strictly one after another, so "run" cannot overtake
// an "init" that is still loading.
let queue = Promise.resolve();
onmessage = (e) => {
  queue = queue.then(() => handle(e.data)).catch((err) => {
    const internal = err instanceof WebAssembly.RuntimeError;
    postMessage({ type: "error", message: internal ? `internal error in the search (${err.message})` : err.message });
  });
};
