//! Reproducible random numbers.
//!
//! The bits come from ChaCha8, which is a fixed specification. The derived
//! operations (ranges, floats, shuffles) are written here rather than taken
//! from a library, so a given seed keeps producing the same plans even when
//! dependencies are upgraded.

use rand_chacha::ChaCha8Rng;
use rand_chacha::rand_core::{Rng as _, SeedableRng};

pub struct Rng(ChaCha8Rng);

/// Stream namespaces, so the seed builder, baseline and search chains never
/// share random numbers even when they share a seed.
pub mod stream {
    pub const BASELINE: u64 = 1 << 32;
    pub const SEARCH: u64 = 2 << 32;
    pub const GRID: u64 = 3 << 32;
    /// The starting plan that chains share when one is hard to build.
    pub const START: u64 = 4 << 32;
}

impl Rng {
    pub fn new(seed: u64, stream: u64) -> Self {
        let mut key = [0u8; 32];
        key[..8].copy_from_slice(&seed.to_le_bytes());
        let mut r = ChaCha8Rng::from_seed(key);
        r.set_stream(stream);
        Rng(r)
    }

    #[inline]
    pub fn u64(&mut self) -> u64 {
        self.0.next_u64()
    }

    /// Uniform integer in `0..n`. `n` must be nonzero.
    #[inline]
    pub fn below(&mut self, n: usize) -> usize {
        debug_assert!(n > 0);
        ((self.u64() as u128 * n as u128) >> 64) as usize
    }

    /// Uniform float in `[0, 1)`.
    #[inline]
    pub fn f64(&mut self) -> f64 {
        (self.u64() >> 11) as f64 * (1.0 / (1u64 << 53) as f64)
    }

    pub fn shuffle<T>(&mut self, xs: &mut [T]) {
        for i in (1..xs.len()).rev() {
            let j = self.below(i + 1);
            xs.swap(i, j);
        }
    }
}
