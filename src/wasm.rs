//! The interface the browser calls.
//!
//! These are plain C-style exports, so the page needs no generated bindings:
//! `web/redistrict.js` wraps them. Bytes go in through `rd_alloc`; anything
//! longer than a number comes back through `rd_result_ptr`/`rd_result_len`,
//! which also carry the message when a call fails. A page runs each chain in
//! its own worker, so nothing here is shared between threads.

use crate::api::{self, Settings};
use crate::graph::Graph;
use crate::score::{Baseline, Objective};
use crate::search::{self, ChainRun};
use std::sync::Mutex;

static RESULT: Mutex<Vec<u8>> = Mutex::new(Vec::new());

fn set_result(bytes: impl Into<Vec<u8>>) {
    *RESULT.lock().unwrap() = bytes.into();
}

unsafe fn bytes<'a>(ptr: *const u8, len: usize) -> &'a [u8] {
    if len == 0 {
        &[]
    } else {
        unsafe { std::slice::from_raw_parts(ptr, len) }
    }
}

unsafe fn text<'a>(ptr: *const u8, len: usize) -> Result<&'a str, String> {
    std::str::from_utf8(unsafe { bytes(ptr, len) })
        .map_err(|_| "text is not valid UTF-8".to_string())
}

/// Report a result: the value on success, or 0/null with the message stored.
fn or_fail<T>(r: Result<T, String>, zero: T) -> T {
    r.unwrap_or_else(|e| {
        set_result(e);
        zero
    })
}

#[unsafe(no_mangle)]
pub extern "C" fn rd_alloc(len: usize) -> *mut u8 {
    let mut v = Vec::<u8>::with_capacity(len.max(1));
    let p = v.as_mut_ptr();
    std::mem::forget(v);
    p
}

/// # Safety
/// `ptr` and `len` must come from one `rd_alloc` call.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn rd_free(ptr: *mut u8, len: usize) {
    drop(unsafe { Vec::from_raw_parts(ptr, 0, len.max(1)) });
}

#[unsafe(no_mangle)]
pub extern "C" fn rd_result_ptr() -> *const u8 {
    RESULT.lock().unwrap().as_ptr()
}

#[unsafe(no_mangle)]
pub extern "C" fn rd_result_len() -> usize {
    RESULT.lock().unwrap().len()
}

/// Load a packed graph. Null on failure.
///
/// # Safety
/// `ptr..ptr+len` must be readable.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn rd_graph_load(ptr: *const u8, len: usize) -> *mut Graph {
    let g = Graph::from_bytes(unsafe { bytes(ptr, len) }).map(|g| Box::into_raw(Box::new(g)));
    or_fail(g, std::ptr::null_mut())
}

/// A synthetic grid, for demos and tests without any data file.
#[unsafe(no_mangle)]
pub extern "C" fn rd_graph_grid(w: u32, h: u32, county_side: u32, seed: u32) -> *mut Graph {
    if w == 0 || h == 0 {
        set_result("grid sides must be at least 1");
        return std::ptr::null_mut();
    }
    Box::into_raw(Box::new(Graph::grid(
        w as usize,
        h as usize,
        county_side as usize,
        seed as u64,
    )))
}

/// # Safety
/// `g` must come from `rd_graph_load` or `rd_graph_grid`, with no chains still using it.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn rd_graph_free(g: *mut Graph) {
    drop(unsafe { Box::from_raw(g) });
}

/// # Safety
/// `g` must be a live graph.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn rd_graph_info(g: *const Graph) {
    set_result(api::graph_info(unsafe { &*g }));
}

/// Unit ids, one per line, in the order assignments use.
///
/// # Safety
/// `g` must be a live graph.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn rd_graph_ids(g: *const Graph) {
    set_result(unsafe { &*g }.ids.join("\n"));
}

/// Keep only the elections named in a JSON list. Returns 1 on success.
///
/// # Safety
/// `g` must be a live graph with no chains using it; the text must be readable.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn rd_graph_keep_elections(g: *mut Graph, ptr: *const u8, len: usize) -> u32 {
    let r = unsafe { text(ptr, len) }
        .and_then(|t| {
            serde_json::from_str::<Vec<String>>(t).map_err(|e| format!("bad election list: {e}"))
        })
        .and_then(|names| unsafe { &mut *g }.keep_elections(&names))
        .map(|_| 1);
    or_fail(r, 0)
}

/// How one contest comes out under a plan. The plan is one little-endian
/// u16 district per unit. On success returns 1 with JSON as the result.
///
/// # Safety
/// `g` must be a live graph; the plan and the name must be readable.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn rd_graph_tally(
    g: *const Graph,
    plan: *const u8,
    plan_len: usize,
    name: *const u8,
    name_len: usize,
) -> u32 {
    let assign: Vec<u16> = unsafe { bytes(plan, plan_len) }
        .chunks_exact(2)
        .map(|c| u16::from_le_bytes([c[0], c[1]]))
        .collect();
    let r =
        unsafe { text(name, name_len) }.and_then(|name| api::tally(unsafe { &*g }, &assign, name));
    or_fail(
        r.map(|json| {
            set_result(json);
            1
        }),
        0,
    )
}

/// Run the unscored baseline. On success returns 1 with its JSON as the result.
///
/// # Safety
/// `g` must be a live graph; the settings text must be readable.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn rd_baseline(g: *const Graph, ptr: *const u8, len: usize) -> u32 {
    let g = unsafe { &*g };
    let r = unsafe { text(ptr, len) }
        .and_then(Settings::from_json)
        .and_then(|s| {
            let cfg = s.search_config(g)?;
            let b = search::baseline(g, &cfg, s.baseline_steps)?;
            serde_json::to_string(&b).map_err(|e| e.to_string())
        });
    or_fail(
        r.map(|json| {
            set_result(json);
            1
        }),
        0,
    )
}

pub struct ChainBox {
    run: ChainRun<'static>,
    g: &'static Graph,
    obj: *mut Objective,
}

/// Start chain number `chain`. Null on failure.
///
/// # Safety
/// `g` must stay alive until the chain is freed; both texts must be readable.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn rd_chain_new(
    g: *const Graph,
    settings: *const u8,
    settings_len: usize,
    baseline: *const u8,
    baseline_len: usize,
    chain: u32,
) -> *mut ChainBox {
    let g: &'static Graph = unsafe { &*g };
    let made = (|| {
        let s = Settings::from_json(unsafe { text(settings, settings_len) }?)?;
        let b: Baseline = serde_json::from_str(unsafe { text(baseline, baseline_len) }?)
            .map_err(|e| format!("bad baseline: {e}"))?;
        let cfg = s.search_config(g)?;
        let obj = Box::into_raw(Box::new(s.objective(g, b)?));
        match ChainRun::new(g, &cfg, unsafe { &*obj }, chain as usize) {
            Ok(run) => Ok(Box::into_raw(Box::new(ChainBox { run, g, obj }))),
            Err(e) => {
                drop(unsafe { Box::from_raw(obj) });
                Err(e)
            }
        }
    })();
    or_fail(made, std::ptr::null_mut())
}

/// Take up to `steps` more steps. Returns 1 once the chain has finished.
///
/// # Safety
/// `c` must be a live chain.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn rd_chain_advance(c: *mut ChainBox, steps: u32) -> u32 {
    unsafe { &mut *c }.run.advance(steps as u64) as u32
}

/// # Safety
/// `c` must be a live chain.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn rd_chain_status(c: *const ChainBox) {
    let c = unsafe { &*c };
    set_result(api::chain_status(c.g, &c.run));
}

/// The best plan so far: one little-endian u16 district per unit.
///
/// # Safety
/// `c` must be a live chain.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn rd_chain_assignment(c: *const ChainBox) {
    let (plan, _, _) = unsafe { &*c }.run.best();
    set_result(
        plan.assign
            .iter()
            .flat_map(|d| d.to_le_bytes())
            .collect::<Vec<u8>>(),
    );
}

/// # Safety
/// `c` must come from `rd_chain_new` and not be used again.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn rd_chain_free(c: *mut ChainBox) {
    let b = unsafe { Box::from_raw(c) };
    let obj = b.obj;
    drop(b);
    drop(unsafe { Box::from_raw(obj) });
}
