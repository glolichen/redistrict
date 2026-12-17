//! Automated redistricting by local search over legal plans.
//!
//! Every plan the search visits has connected districts within the population
//! tolerance. Moves are random recombinations of neighboring districts; the
//! objective is a weighted sum of metrics, each normalized against a neutral
//! baseline run, with optional hard limits.

pub mod api;
pub mod archive;
pub mod graph;
pub mod io;
pub mod moves;
pub mod plan;
#[cfg(feature = "native")]
pub mod prep;
pub mod rng;
pub mod score;
pub mod search;
pub mod tree;
#[cfg(target_arch = "wasm32")]
pub mod wasm;
