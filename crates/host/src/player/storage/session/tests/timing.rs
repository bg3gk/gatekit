//! Warm up the guest before measuring the service boundary.
use serde_json::{Value, json};
use std::time::Instant;

pub fn measure(samples: usize, mut action: impl FnMut()) -> Value {
    for _ in 0..samples / 8 {
        action()
    }
    let mut ns = Vec::with_capacity(samples);
    for _ in 0..samples {
        let start = Instant::now();
        action();
        ns.push(start.elapsed().as_nanos() as u64);
    }
    ns.sort_unstable();
    let quantile = |q: usize| ns[(q * samples).div_ceil(100) - 1];
    json!({"p50":quantile(50),"p95":quantile(95),"p99":quantile(99),"max":ns[samples-1]})
}
