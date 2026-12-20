//! Offline DBI trace aggregation and differential ranking. Correlation is not causal proof.
use crate::{Result, error};
use serde::Serialize;
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::{
    collections::BTreeMap,
    io::{BufRead, BufReader, Read},
    path::Path,
};
#[derive(Default, Serialize)]
pub struct Summary {
    pub artifact_sha256: String,
    pub artifact_bytes: u64,
    pub pid: Option<u32>,
    pub creation_filetime: Option<u64>,
    pub mode: Option<String>,
    pub module: Option<String>,
    pub backend: Option<String>,
    pub scope: Scope,
    pub observed_threads: std::collections::BTreeSet<u32>,
    pub events: u64,
    pub counts: BTreeMap<String, u64>,
    pub edges: BTreeMap<String, u64>,
    pub host_dropped_messages: Option<u64>,
    pub native_statistics: Option<Value>,
    pub transport_records_missing: Option<u64>,
    pub finished: bool,
    pub complete: bool,
    pub failures: Vec<Value>,
    pub script_unloaded: Option<bool>,
    pub session_detached: Option<bool>,
    pub cleanup_errors: Vec<Value>,
    pub hot_disabled: Vec<Value>,
    pub declared_functions: Vec<u64>,
}

#[derive(Default, Debug, PartialEq, Eq, Serialize)]
pub struct Scope {
    pub duration_ms: Option<u64>,
    pub requested_threads: Option<Vec<u32>>,
    pub follow_new: Option<bool>,
    pub max_events: Option<u64>,
    pub hot_limit: Option<u64>,
    pub native_capacity: Option<u64>,
    pub native_buffer_bytes: Option<u64>,
}

fn optional_number(request: &Value, name: &str) -> Result<Option<u64>> {
    request
        .get(name)
        .map(|value| {
            value
                .as_u64()
                .ok_or_else(|| error(format!("invalid trace metadata {name}")))
        })
        .transpose()
}

impl Scope {
    fn from_request(request: &Value) -> Result<Self> {
        let requested_threads = request
            .get("tids")
            .map(|value| {
                let mut ids = value
                    .as_array()
                    .ok_or_else(|| error("invalid trace metadata tids"))?
                    .iter()
                    .map(|value| {
                        value
                            .as_u64()
                            .and_then(|n| u32::try_from(n).ok())
                            .filter(|n| *n != 0)
                            .ok_or_else(|| error("invalid trace thread ID"))
                    })
                    .collect::<Result<Vec<_>>>()?;
                ids.sort_unstable();
                ids.dedup();
                Ok::<_, Box<dyn std::error::Error + Send + Sync>>(ids)
            })
            .transpose()?;
        let follow_new = request
            .get("follow_new")
            .map(|value| {
                value
                    .as_bool()
                    .ok_or_else(|| error("invalid trace metadata follow_new"))
            })
            .transpose()?;
        Ok(Self {
            duration_ms: optional_number(request, "duration_ms")?,
            requested_threads,
            follow_new,
            max_events: optional_number(request, "max_events")?,
            hot_limit: optional_number(request, "hot_limit")?,
            native_capacity: optional_number(request, "native_capacity")?,
            native_buffer_bytes: optional_number(request, "native_buffer_bytes")?,
        })
    }
}
fn addr(v: &Value) -> Result<u64> {
    v.as_u64()
        .or_else(|| {
            v.as_str()
                .and_then(|s| u64::from_str_radix(s.trim_start_matches("0x"), 16).ok())
        })
        .ok_or_else(|| error("invalid trace address"))
}
pub fn summarize(path: &Path) -> Result<Summary> {
    let mut r = Summary::default();
    let mut reader = BufReader::new(std::fs::File::open(path)?);
    let mut digest = Sha256::new();
    let mut metadata_seen = false;
    let mut host_summary_seen = false;
    loop {
        const MAX_LINE: u64 = 8 * 1024 * 1024;
        let mut line = vec![];
        let count = reader
            .by_ref()
            .take(MAX_LINE + 1)
            .read_until(b'\n', &mut line)?;
        if count == 0 {
            break;
        }
        if count as u64 > MAX_LINE {
            return Err(error("trace JSONL line exceeds 8MiB"));
        }
        digest.update(&line);
        r.artifact_bytes += count as u64;
        if line.iter().all(u8::is_ascii_whitespace) {
            continue;
        }
        let v: Value = serde_json::from_slice(&line)?;
        match v["kind"].as_str() {
            Some("metadata") => {
                if std::mem::replace(&mut metadata_seen, true) {
                    return Err(error("duplicate trace metadata"));
                }
                r.pid = v["pid"].as_u64().and_then(|n| n.try_into().ok());
                r.creation_filetime = v["creation_filetime"].as_u64();
                r.mode = v["request"]["mode"].as_str().map(str::to_owned);
                r.module = v["request"]["module"].as_str().map(str::to_owned);
                r.backend = v["backend"].as_str().map(str::to_owned);
                r.scope = Scope::from_request(&v["request"])?;
                if let Some(functions) = v["request"]["functions"].as_array() {
                    r.declared_functions =
                        functions.iter().map(addr).collect::<Result<Vec<_>>>()?;
                    r.declared_functions.sort_unstable();
                    r.declared_functions.dedup();
                }
            }
            Some("host_summary") => {
                if std::mem::replace(&mut host_summary_seen, true) {
                    return Err(error("duplicate trace host summary"));
                }
                r.host_dropped_messages = v["queue_dropped_messages"].as_u64();
                r.script_unloaded = v["script_unloaded"].as_bool();
                r.session_detached = v["session_detached"].as_bool();
                if let Some(errors) = v["cleanup_errors"].as_array() {
                    r.cleanup_errors.extend(errors.iter().cloned());
                }
            }
            _ => {}
        }
        if v["type"] == "error" {
            r.failures.push(v);
            continue;
        }
        if v["type"] != "send" {
            continue;
        }
        let p = &v["payload"];
        match p["kind"].as_str() {
            Some("done") => {
                if std::mem::replace(&mut r.finished, true) {
                    return Err(error("duplicate trace completion"));
                }
                if p["native"].is_object() {
                    r.native_statistics = Some(p["native"].clone());
                }
                if let Some(f) = p["failures"].as_array() {
                    r.failures.extend(f.iter().cloned())
                }
            }
            Some("failure") => r.failures.push(p.clone()),
            Some("native_counts") => {
                if let Some(disabled) = p["hot_disabled"].as_array() {
                    r.hot_disabled.extend(disabled.iter().cloned());
                }
                for entry in p["counts"]
                    .as_array()
                    .ok_or_else(|| error("coverage counts array missing"))?
                {
                    let address = addr(&entry["address"])?;
                    let count = entry["count"]
                        .as_str()
                        .ok_or_else(|| error("coverage count string missing"))?
                        .parse::<u64>()?;
                    if entry["hot_disabled"] == true {
                        r.hot_disabled.push(entry.clone());
                    }
                    r.events = r
                        .events
                        .checked_add(count)
                        .ok_or_else(|| error("coverage count overflow"))?;
                    if r.counts
                        .insert(format!("coverage:0x{address:x}"), count)
                        .is_some()
                    {
                        return Err(error("duplicate coverage address counts"));
                    }
                }
            }
            Some("events") => {
                if let Some(tid) = optional_number(p, "tid")? {
                    let tid = u32::try_from(tid).map_err(|_| error("invalid event thread ID"))?;
                    if tid == 0 {
                        return Err(error("invalid event thread ID"));
                    }
                    r.observed_threads.insert(tid);
                }
                for row in p["events"]
                    .as_array()
                    .ok_or_else(|| error("trace events must be an array"))?
                {
                    let kind = row[0]
                        .as_str()
                        .ok_or_else(|| error("trace event kind missing"))?;
                    let location = addr(&row[1])?;
                    let counted = if kind == "call" {
                        addr(&row[2])?
                    } else {
                        location
                    };
                    let key = format!("{kind}:0x{counted:x}");
                    *r.counts.entry(key).or_default() += 1;
                    if kind == "call" || kind == "ret" {
                        let target = addr(&row[2])?;
                        *r.edges
                            .entry(format!("{kind}:0x{location:x}->0x{target:x}"))
                            .or_default() += 1
                    }
                    r.events += 1;
                    if r.counts.len() + r.edges.len() > 2_000_000 {
                        return Err(error(
                            "trace contains over two million unique addresses/edges; split capture",
                        ));
                    }
                }
            }
            _ => {}
        }
    }
    r.artifact_sha256 = format!("{:x}", digest.finalize());
    if let Some(stats) = &r.native_statistics {
        let drained = stats["drained"]
            .as_str()
            .and_then(|v| v.parse::<u64>().ok())
            .ok_or_else(|| error("invalid native drained count"))?;
        if r.events > drained {
            return Err(error("persisted event count exceeds native drained count"));
        }
        r.transport_records_missing = Some(drained - r.events);
    }
    Ok(r)
}
#[derive(Serialize)]
pub struct Ranked {
    pub key: String,
    pub control: u64,
    pub action: u64,
    pub delta: i128,
    pub rate_delta: f64,
}
#[derive(Serialize)]
pub struct Differential {
    pub candidates: Vec<Ranked>,
    pub control: Summary,
    pub action: Summary,
    pub evidence_limits: Vec<&'static str>,
    pub interpretation: &'static str,
}
pub fn differential(control: &Path, action: &Path, limit: usize) -> Result<Differential> {
    review_pair(control, action, limit, None, None)
}

/// Compare two artifacts and optionally require their exact recorded identities.
pub fn review_pair(
    control: &Path,
    action: &Path,
    limit: usize,
    control_sha256: Option<&str>,
    action_sha256: Option<&str>,
) -> Result<Differential> {
    if limit == 0 || limit > 100000 {
        return Err(error("limit 1..100000 required"));
    }
    let before = summarize(control)?;
    let after = summarize(action)?;
    for (role, expected, actual) in [
        ("control", control_sha256, &before.artifact_sha256),
        ("action", action_sha256, &after.artifact_sha256),
    ] {
        if let Some(expected) = expected {
            if expected.len() != 64 || !expected.bytes().all(|byte| byte.is_ascii_hexdigit()) {
                return Err(error(format!("invalid {role} SHA-256")));
            }
            if !expected.eq_ignore_ascii_case(actual) {
                return Err(error(format!("{role} trace SHA-256 mismatch")));
            }
        }
    }
    if before.pid != after.pid
        || before.creation_filetime != after.creation_filetime
        || before.pid.is_none()
        || before.creation_filetime.is_none()
    {
        return Err(error("traces require matching process lifetime metadata"));
    }
    if before.mode.is_none()
        || before.mode != after.mode
        || before.module != after.module
        || before.backend != after.backend
    {
        return Err(error(
            "trace mode, backend or module scope is missing or differs",
        ));
    }
    if before.scope != after.scope {
        return Err(error(
            "trace durations, thread scopes or capture budgets differ",
        ));
    }
    if before.mode.as_deref() == Some("coverage")
        && before.declared_functions != after.declared_functions
    {
        return Err(error(
            "coverage function sets differ; zero and unobserved are not interchangeable",
        ));
    }
    let keys: std::collections::BTreeSet<_> = before
        .counts
        .keys()
        .chain(after.counts.keys())
        .cloned()
        .collect();
    let mut ranked: Vec<_> = keys
        .into_iter()
        .map(|key| {
            let a = *before.counts.get(&key).unwrap_or(&0);
            let b = *after.counts.get(&key).unwrap_or(&0);
            Ranked {
                key,
                control: a,
                action: b,
                delta: b as i128 - a as i128,
                rate_delta: b as f64 / after.events.max(1) as f64
                    - a as f64 / before.events.max(1) as f64,
            }
        })
        .filter(|r| r.delta != 0)
        .collect();
    ranked.sort_by(|a, b| {
        b.rate_delta
            .total_cmp(&a.rate_delta)
            .then_with(|| b.delta.cmp(&a.delta))
            .then_with(|| a.key.cmp(&b.key))
    });
    ranked.truncate(limit);
    let mut evidence_limits = vec!["capture covers reported events; module name is a scope filter"];
    if before.scope.duration_ms.is_none()
        || before.scope.requested_threads.is_none()
        || before.scope.follow_new.is_none()
    {
        evidence_limits.push("capture metadata omits timing or thread selection");
    }
    if before.observed_threads != after.observed_threads {
        evidence_limits.push("different threads contributed persisted events");
    }
    for (summary, incomplete, unconfirmed_cleanup, event_loss) in [
        (
            &before,
            "control capture did not acknowledge completion",
            "control cleanup is unconfirmed",
            "control reports event loss or hook failures",
        ),
        (
            &after,
            "action capture did not acknowledge completion",
            "action cleanup is unconfirmed",
            "action reports event loss or hook failures",
        ),
    ] {
        if !summary.finished {
            evidence_limits.push(incomplete);
        }
        if summary.script_unloaded != Some(true)
            || summary.session_detached != Some(true)
            || !summary.cleanup_errors.is_empty()
        {
            evidence_limits.push(unconfirmed_cleanup);
        }
        if summary
            .host_dropped_messages
            .is_some_and(|count| count != 0)
            || summary
                .transport_records_missing
                .is_some_and(|count| count != 0)
            || !summary.failures.is_empty()
            || !summary.hot_disabled.is_empty()
            || summary.native_statistics.as_ref().is_some_and(|stats| {
                stats["accounted"] == false
                    || stats["limit_reached"] == true
                    || ["overflow", "limit_discarded", "reentrant", "unexpected"]
                        .iter()
                        .any(|key| {
                            let value = &stats[*key];
                            value
                                .as_str()
                                .and_then(|v| v.parse::<u64>().ok())
                                .or_else(|| value.as_u64())
                                .is_some_and(|count| count != 0)
                        })
            })
        {
            evidence_limits.push(event_loss);
        }
    }
    Ok(Differential {
        candidates: ranked,
        control: before,
        action: after,
        evidence_limits,
        interpretation: "ranked correlation by observed-event share; differing capture durations, lost events and concurrent work can confound; not causal attribution",
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn trace_reader_bounds_lines_and_rejects_duplicate_coverage_rows() {
        let root = crate::test_support::scratch().join(format!(
            "tadpole-trace-bounds-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir(&root).unwrap();
        let path = root.join("trace.jsonl");
        std::fs::write(&path, vec![b' '; 8 * 1024 * 1024 + 1]).unwrap();
        assert!(summarize(&path).err().unwrap().to_string().contains("8MiB"));
        let row = serde_json::json!({"type":"send","payload":{"kind":"native_counts","counts":[{"address":"0x1000","count":"2"},{"address":"0x1000","count":"3"}]}});
        std::fs::write(&path, serde_json::to_vec(&row).unwrap()).unwrap();
        assert!(
            summarize(&path)
                .err()
                .unwrap()
                .to_string()
                .contains("duplicate coverage")
        );
        crate::test_support::remove_owned_temp(&root);
    }
    #[test]
    fn trace_events_keep_addresses_and_edges() {
        let path = crate::test_support::scratch().join(format!(
            "tadpole-summary-{}-{}.jsonl",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let text = concat!(
            "{\"kind\":\"metadata\",\"pid\":1,\"creation_filetime\":2,\"request\":{\"mode\":\"call\",\"module\":\"game.exe\"}}\n",
            "{\"type\":\"send\",\"payload\":{\"kind\":\"events\",\"tid\":3,\"events\":[[\"call\",\"0x1000\",\"0x2000\",0],[\"ret\",\"0x2005\",\"0x1005\",0]]}}\n",
            "{\"type\":\"send\",\"payload\":{\"kind\":\"done\",\"failures\":[]}}\n",
            "{\"kind\":\"host_summary\",\"queue_dropped_messages\":0}\n"
        );
        std::fs::write(&path, text).unwrap();
        let s = summarize(&path).unwrap();
        assert_eq!(s.counts["call:0x2000"], 1);
        assert_eq!(s.edges["call:0x1000->0x2000"], 1);
        assert_eq!(s.events, 2);
        assert_eq!(s.observed_threads.into_iter().collect::<Vec<_>>(), [3]);
        assert!(s.finished);
        assert!(!s.complete);
        assert_eq!(s.host_dropped_messages, Some(0));
        assert!(
            differential(&path, &path, 10)
                .unwrap()
                .candidates
                .is_empty()
        );
        let changed = text.replace(
            "\"kind\":\"metadata\"",
            "\"kind\":\"metadata\",\"backend\":\"fixture\"",
        );
        let action = path.with_extension("action.jsonl");
        std::fs::write(&action, changed).unwrap();
        assert!(differential(&path, &action, 10).is_err());
        let control = text.replace(
            "\"mode\":\"call\"",
            "\"mode\":\"call\",\"tids\":[3,4],\"follow_new\":false,\"duration_ms\":20",
        );
        let delta = control.replace("[3,4]", "[4,3]").replace(
            "\"queue_dropped_messages\":0",
            "\"queue_dropped_messages\":1",
        );
        std::fs::write(&path, &control).unwrap();
        std::fs::write(&action, &delta).unwrap();
        let digest = format!("{:x}", Sha256::digest(control.as_bytes()));
        assert!(review_pair(&path, &action, 10, Some(&"0".repeat(64)), None).is_err());
        let compared = review_pair(&path, &action, 10, Some(&digest), None).unwrap();
        assert_eq!(compared.control.artifact_bytes, control.len() as u64);
        assert!(
            compared
                .evidence_limits
                .contains(&"action reports event loss or hook failures")
        );
        std::fs::write(
            &action,
            delta.replace("\"duration_ms\":20", "\"duration_ms\":21"),
        )
        .unwrap();
        assert!(
            differential(&path, &action, 10)
                .err()
                .unwrap()
                .to_string()
                .contains("durations")
        );
        std::fs::remove_file(action).unwrap();
        std::fs::remove_file(path).unwrap();
    }
}
