use serde::{Deserialize, Serialize};
use std::path::PathBuf;

fn default_events() -> u64 {
    100000
}
fn default_hot_limit() -> u64 {
    200000
}
fn default_native_capacity() -> usize {
    16384
}
fn default_native_buffer_bytes() -> usize {
    64 * 1024 * 1024
}
#[derive(Deserialize, Serialize)]
pub struct DbiRequest {
    #[serde(default)]
    pub tids: Vec<u32>,
    pub mode: String,
    pub duration_ms: u64,
    #[serde(default = "default_events")]
    pub max_events: u64,
    pub output: PathBuf,
    #[serde(default)]
    pub module: Option<String>,
    #[serde(default)]
    pub follow_new: bool,
    #[serde(default)]
    pub functions: Vec<u64>,
    #[serde(default = "default_hot_limit")]
    pub hot_limit: u64,
    #[serde(default = "default_native_capacity")]
    pub native_capacity: usize,
    #[serde(default = "default_native_buffer_bytes")]
    pub native_buffer_bytes: usize,
}
impl DbiRequest {
    pub fn validate(&self) -> crate::Result<()> {
        let r = self;
        use crate::error;
        if (r.mode != "coverage" && r.tids.is_empty())
            || r.tids.len() > 256
            || r.duration_ms == 0
            || r.duration_ms > 60000
            || r.max_events == 0
            || r.max_events > 5_000_000
            || !["exec", "block", "call", "coverage"].contains(&r.mode.as_str())
        {
            return Err(error(
                "DBI requires 1..256 tids, mode exec/block/call, duration_ms 1..60000, max_events 1..5000000",
            ));
        }
        if !(256..=65536).contains(&r.native_capacity)
            || !r.native_capacity.is_power_of_two()
            || !(1024 * 1024..=256 * 1024 * 1024).contains(&r.native_buffer_bytes)
        {
            return Err(error(
                "native_capacity must be power-of-two 256..65536; native_buffer_bytes must be 1..256MiB",
            ));
        }
        if r.hot_limit > 1_000_000_000 {
            return Err(error(
                "hot_limit must be 0..1000000000; zero disables throttling",
            ));
        }
        if r.mode == "coverage" && (r.functions.is_empty() || r.functions.len() > 16384) {
            return Err(error("coverage requires 1..16384 function addresses"));
        }
        Ok(())
    }
}
