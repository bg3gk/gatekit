//! Independent owner-relative fields. Schema and identity must be established for the current build.
use crate::{
    Result,
    analysis::{file_sha256, unhex},
    error,
    memory::Process,
};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
#[derive(Clone, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum Root {
    Absolute {
        #[serde(deserialize_with = "crate::numbers::u64_value")]
        address: u64,
    },
    Module {
        module: String,
        #[serde(deserialize_with = "crate::numbers::u64_value")]
        rva: u64,
        #[serde(default)]
        image_sha256: Option<String>,
    },
}
#[derive(Clone, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum Step {
    Offset { bytes: i64 },
    Deref { offset: i64 },
    Index { index: u64, stride: u64 },
}
#[derive(Clone, Serialize, Deserialize)]
pub struct Identity {
    pub offset: i64,
    pub expected: String,
}
#[derive(Clone, Serialize, Deserialize)]
pub struct Location {
    pub name: String,
    pub root: Root,
    pub steps: Vec<Step>,
    pub size: usize,
    #[serde(default)]
    pub identity: Option<Identity>,
}
#[derive(Serialize, Deserialize)]
pub struct Resolved {
    pub name: String,
    pub pid: u32,
    #[serde(deserialize_with = "crate::numbers::u64_value")]
    pub creation_filetime: u64,
    pub location_sha256: String,
    pub root: u64,
    pub address: u64,
    pub bytes: Vec<u8>,
    pub pointers: Vec<(u64, u64)>,
    pub coherence: String,
}

#[derive(Debug, Serialize)]
pub struct Comparison {
    pub root_changed: bool,
    pub address_changed: bool,
    pub pointer_chain_changed: bool,
    pub bytes_changed: bool,
    pub changed_byte_count: usize,
    pub interpretation: &'static str,
}

/// Compare two separately recorded reads with the same process lifetime and recipe.
pub fn compare(before: &Resolved, after: &Resolved) -> Result<Comparison> {
    if before.pid == 0
        || before.creation_filetime == 0
        || before.pid != after.pid
        || before.creation_filetime != after.creation_filetime
    {
        return Err(error(
            "location observations require a matching process lifetime",
        ));
    }
    if before.location_sha256 != after.location_sha256
        || before.location_sha256.len() != 64
        || !before
            .location_sha256
            .bytes()
            .all(|byte| byte.is_ascii_hexdigit())
    {
        return Err(error(
            "location observations require the same recipe digest",
        ));
    }
    if before.bytes.is_empty()
        || before.bytes.len() > 1024 * 1024
        || before.bytes.len() != after.bytes.len()
        || before.pointers.len() > 64
        || after.pointers.len() > 64
    {
        return Err(error(
            "location observation spans or pointer chains are invalid",
        ));
    }
    let changed_byte_count = before
        .bytes
        .iter()
        .zip(&after.bytes)
        .filter(|(a, b)| a != b)
        .count();
    Ok(Comparison {
        root_changed: before.root != after.root,
        address_changed: before.address != after.address,
        pointer_chain_changed: before.pointers != after.pointers,
        bytes_changed: changed_byte_count != 0,
        changed_byte_count,
        interpretation: "separate observations; equal addresses and bytes leave allocation lifetime and changes between reads unknown",
    })
}

impl Location {
    pub fn read(&self, p: &Process) -> Result<Resolved> {
        if self.size == 0 || self.size > 1024 * 1024 || self.steps.len() > 64 {
            return Err(error("location size 1..1MiB and at most 64 steps"));
        }
        let root = match &self.root {
            Root::Absolute { address } => *address,
            Root::Module {
                module,
                rva,
                image_sha256,
            } => {
                let m = p
                    .modules()?
                    .into_iter()
                    .find(|m| m.name.eq_ignore_ascii_case(module))
                    .ok_or_else(|| error("schema module not loaded"))?;
                if *rva >= m.size as u64 {
                    return Err(error("schema RVA outside module"));
                }
                if let Some(expected) = image_sha256
                    && !file_sha256(std::path::Path::new(&m.path))?.eq_ignore_ascii_case(expected)
                {
                    return Err(error("schema image hash mismatch"));
                }
                m.base + *rva
            }
        };
        let identity = if let Some(guard) = &self.identity {
            let address = root
                .checked_add_signed(guard.offset)
                .ok_or_else(|| error("identity address overflow"))?;
            let expected = unhex(&guard.expected)?;
            if expected.is_empty() || expected.len() > 4096 {
                return Err(error("identity size must be 1..4096"));
            }
            if p.read(address, expected.len())? != expected {
                return Err(error("owner identity mismatch"));
            }
            Some((address, expected))
        } else {
            None
        };
        let mut address = root;
        let mut pointers = vec![];
        for step in &self.steps {
            address = match step {
                Step::Offset { bytes } => address.checked_add_signed(*bytes),
                Step::Index { index, stride } => index
                    .checked_mul(*stride)
                    .and_then(|offset| address.checked_add(offset)),
                Step::Deref { offset } => {
                    let value = u64::from_le_bytes(p.read(address, 8)?.try_into().unwrap());
                    pointers.push((address, value));
                    value.checked_add_signed(*offset)
                }
            }
            .ok_or_else(|| error("location arithmetic overflow"))?;
        }
        let bytes = p.read(address, self.size)?;
        for (at, value) in &pointers {
            if u64::from_le_bytes(p.read(*at, 8)?.try_into().unwrap()) != *value {
                return Err(error("owner pointer moved during location read; retry"));
            }
        }
        if let Some((at, expected)) = identity
            && p.read(at, expected.len())? != expected
        {
            return Err(error("owner identity changed during read"));
        }
        Ok(Resolved {
            name: self.name.clone(),
            pid: p.pid,
            creation_filetime: p.creation_filetime,
            location_sha256: format!("{:x}", Sha256::digest(serde_json::to_vec(self)?)),
            root,
            address,
            bytes,
            pointers,
            coherence: "pointer chain and optional root identity rechecked; non-atomic, ABA and allocation reuse not excluded".to_owned(),
        })
    }
}

#[derive(Serialize)]
pub struct LocationWatchSegment {
    pub address: u64,
    pub owner_stable: bool,
    pub result: crate::debugger::WatchResult,
    pub revalidation_error: Option<String>,
}
#[derive(Serialize)]
pub struct LocationWatch {
    pub segments: Vec<LocationWatchSegment>,
    pub elapsed_ms: u128,
    pub stop_error: Option<String>,
    pub interpretation: &'static str,
}
/// Re-resolve a schema between bounded watch windows. Gaps are unavoidable during debugger reattach.
pub fn watch_location(
    pid: u32,
    location: &Location,
    duration_ms: u64,
    window_ms: u64,
    max_hits: usize,
) -> Result<LocationWatch> {
    use std::time::{Duration, Instant};
    if duration_ms == 0
        || duration_ms > 60000
        || window_ms == 0
        || window_ms > 5000
        || max_hits == 0
        || max_hits > 100000
    {
        return Err(error(
            "location watch requires duration 1..60000, window 1..5000, hits 1..100000",
        ));
    }
    if ![1, 2, 4, 8].contains(&location.size) {
        return Err(error("location watch size must be 1/2/4/8"));
    }
    let p = Process::open(pid, false)?;
    let start = Instant::now();
    let mut segments = vec![];
    let mut remaining_hits = max_hits;
    let mut stop_error = None;
    while start.elapsed() < Duration::from_millis(duration_ms) && remaining_hits > 0 {
        let resolved = match location.read(&p) {
            Ok(value) => value,
            Err(e) => {
                stop_error = Some(e.to_string());
                break;
            }
        };
        let remaining = Duration::from_millis(duration_ms)
            .saturating_sub(start.elapsed())
            .as_millis() as u64;
        if remaining == 0 {
            break;
        }
        let result = match crate::debugger::watch(
            pid,
            resolved.address,
            location.size as u64,
            false,
            window_ms.min(remaining),
            remaining_hits,
        ) {
            Ok(value) => value,
            Err(e) => {
                stop_error = Some(e.to_string());
                break;
            }
        };
        remaining_hits = remaining_hits.saturating_sub(result.hits.len());
        let revalidation = location.read(&p);
        let (owner_stable, revalidation_error) = match revalidation {
            Ok(after) => (
                after.address == resolved.address
                    && after.root == resolved.root
                    && after.pointers == resolved.pointers,
                None,
            ),
            Err(e) => (false, Some(e.to_string())),
        };
        segments.push(LocationWatchSegment {
            address: resolved.address,
            owner_stable,
            result,
            revalidation_error,
        });
    }
    Ok(LocationWatch {
        segments,
        elapsed_ms: start.elapsed().as_millis(),
        stop_error,
        interpretation: "windowed owner-relative watch; debugger reattach gaps and within-window ABA/reallocation remain; unstable segments are not field-qualified",
    })
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    #[test]
    fn location_comparison_reports_relocation_without_inferring_allocation_identity() {
        let mut session = crate::protocol::Session::default();
        let before = json!({
            "name":"fixture", "pid":123, "creation_filetime":"134406936477373462",
            "location_sha256":"a".repeat(64), "root":4096, "address":8192,
            "bytes":[10,20,30], "pointers":[[4096,8192]], "coherence":"fixture sample"
        });
        let mut after = before.clone();
        after["address"] = json!(12288);
        after["pointers"] = json!([[4096, 12288]]);
        after["bytes"] = json!([11, 20, 31]);
        let result = session
            .execute(json!({"op":"location_compare","before":before,"after":after}))
            .unwrap();
        assert_eq!(result["root_changed"], false);
        assert_eq!(result["address_changed"], true);
        assert_eq!(result["pointer_chain_changed"], true);
        assert_eq!(result["changed_byte_count"], 2);
        after["creation_filetime"] = json!(1);
        assert!(
            session
                .execute(json!({"op":"location_compare","before":before,"after":after}))
                .is_err()
        );
        after["creation_filetime"] = before["creation_filetime"].clone();
        after["location_sha256"] = json!("b".repeat(64));
        assert!(
            session
                .execute(json!({"op":"location_compare","before":before,"after":after}))
                .is_err()
        );
    }
}
