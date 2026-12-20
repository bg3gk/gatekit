//! Recompute observable statistics offline. Pair only non-overlapping
//! windows taken one control and one trial at a time on the same route.
use super::*;
use gatekit_game::capture::transport::timing::Recording;
use sha2::{Digest, Sha256};
use std::io::Read;

#[derive(clap::Args)]
pub(crate) struct Options {
    /// Saved measurements in chronological pair order.
    #[arg(required=true,num_args=1..=50)]
    control: Vec<PathBuf>,
    /// One trial for each control. Requires at least five pairs.
    #[arg(long,num_args=1..=50)]
    trial: Vec<PathBuf>,
}

pub(super) fn number(data: &Value, key: &str) -> Result<u64> {
    data[key]
        .as_u64()
        .ok_or_else(|| format!("Missing unsigned field {key}").into())
}
fn check(got: &Value, expected: &Value, label: &str) -> Result<()> {
    if got != expected {
        return Err(format!("Inconsistent {label}").into());
    }
    Ok(())
}

fn verify_points(data: &Value, first: i64, end: i64) -> Result<()> {
    let updates: Vec<(i64, Clock)> = serde_json::from_value(data["updates"].clone())?;
    let mut clock = Timeline {
        conflicts: serde_json::from_value(data["conflicting_counters"].clone())?,
        ..Default::default()
    };
    if updates.len() > 30000
        || (updates.len() as u64)
            .checked_add(number(data, "unstable_polls")?)
            .is_none_or(|polls| {
                data["clock_pair_read_ns"]["n"]
                    .as_u64()
                    .is_none_or(|n| n < polls)
            })
    {
        return Err("Excess updates".into());
    }
    for (q, c) in updates {
        if q < first
            || q > end
            || !c.seconds.is_finite()
            || c.seconds < 0.
            || !c.delta.is_finite()
            || c.delta <= 0.
            || clock
                .updates
                .last()
                .is_some_and(|(t, p)| q <= *t || c.counter <= p.counter)
        {
            return Err("Invalid update clock or counter order".into());
        }
        clock.updates.push((q, c));
    }
    let summary = clock.summary();
    for field in [
        "observed_transitions",
        "elapsed_updates",
        "missed_updates",
        "application_delta_ns",
    ] {
        check(&data[field], &summary[field], field)?;
    }
    // A decimal round-trip of seconds can move the subtraction across a
    // nanosecond rounding boundary. The f32 deltas above must match exactly.
    for field in ["application_elapsed_ns", "absolute_difference_ns"] {
        if summary[field].is_null() {
            check(&data[field], &Value::Null, field)?;
            continue;
        }
        check(&data[field]["n"], &summary[field]["n"], field)?;
        for q in ["p50", "p95", "p99", "max"] {
            if number(&data[field], q)?.abs_diff(number(&summary[field], q)?) > 1 {
                return Err(format!("Changed {field}/{q}").into());
            }
        }
    }
    if let Some(expected) = summary["comparable_fraction"].as_f64() {
        if data["comparable_fraction"]
            .as_f64()
            .is_none_or(|v| (v - expected).abs() > f64::EPSILON)
        {
            return Err("Incorrect clock coverage".into());
        }
    } else {
        check(&data["comparable_fraction"], &Value::Null, "empty clock")?;
    }
    Ok(())
}

fn verify_frames(data: &Value, vulkan: bool, start: i64, end: i64) -> Result<bool> {
    let owner = number(data, "owner")?;
    let rows: Vec<[u64; 8]> = serde_json::from_value(data["rows"].clone())?;
    if owner == 0 || rows.len() > 512 * 242 {
        return Err("Invalid timing owner or record count".into());
    }
    for r in &rows {
        if r[1] != owner || r[2] == 0 || r[3] == 0 || r[3] > u32::MAX as u64 {
            return Err("Invalid marker identity".into());
        }
        match r[0] {
            1 if r[4] > 0
                && r[4] <= end as u64
                && r[4] <= r[5]
                && r[5] <= r[6]
                && r[6] >= start as u64
                && r[6] <= u64::MAX / 100
                && r[7] < 4 => {}
            257..=320
                if r[6] > r[3]
                    && r[7] != 0
                    && f64::from_bits(r[5]).is_finite()
                    && f64::from_bits(r[5]) > 0. => {}
            513..=576
                if f64::from_bits(r[6]).is_finite()
                    && f64::from_bits(r[6]) > 0.
                    && r[7] >= start as u64
                    && r[7] <= end as u64 => {}
            _ => return Err("Invalid marker time, clock or flags".into()),
        }
    }
    let recomputed = frames::summarize(
        Recording {
            owner,
            rows,
            overwritten: number(data, "overwritten")?,
            contended: number(data, "contended")?,
        },
        vulkan,
    );
    if data.get("copy_markers").is_some() != recomputed.get("copy_markers").is_some() {
        return Err("Copy marker evidence mismatch".into());
    }
    for (field, v) in recomputed.as_object().unwrap() {
        if let Some(expected) = v.as_f64().filter(|_| v.is_f64()) {
            if data[field]
                .as_f64()
                .is_none_or(|n| (expected - n).abs() > f64::EPSILON)
            {
                return Err(format!("Incorrect frame coverage {field}").into());
            }
        } else {
            check(&data[field], v, field)?;
        }
    }
    Ok(recomputed["complete"] == true)
}

fn audit(path: &Path) -> Result<Value> {
    inspect(path, false)
}

pub(crate) fn inspect(path: &Path, retain_frames: bool) -> Result<Value> {
    let mut buffer = Vec::new();
    replay::open(path, 32 * 1024 * 1024)?.read_to_end(&mut buffer)?;
    decode(&buffer, retain_frames)
}

pub(super) fn decode(buffer: &[u8], retain_frames: bool) -> Result<Value> {
    if buffer.len() > 32 * 1024 * 1024 {
        return Err("Oversized raw measurement".into());
    }
    let mut data: Value = serde_json::from_slice(buffer)?;
    let identity = &data["identity"];
    let image = &identity["image"];
    let renderer = image["variant"].as_str().ok_or("Missing renderer")?;
    let (verified, rva) = location(renderer, image["sha256"].as_str().ok_or("Missing image")?)?;
    check(image, &verified, "image")?;
    if identity["clock_rva"] != rva
        || number(identity, "created_filetime")? == 0
        || !(1..=u64::from(u32::MAX)).contains(&number(identity, "pid")?)
        || !identity["session"]
            .as_str()
            .is_some_and(|s| s.starts_with("gatekit-run-"))
        || !identity["workspace"]
            .as_str()
            .is_some_and(|s| Path::new(s).ends_with("GameView/Workspace"))
    {
        return Err("Missing launch identity".into());
    }
    let stats: Vec<Stats> = serde_json::from_value(data["counters"].clone())?;
    let adapters = data["adapters"].as_array().ok_or("Missing adapter list")?;
    if !(2..=242).contains(&stats.len())
        || data["gpu_intervals"].as_array().map(Vec::len) != Some(adapters.len())
        || !data["cpu_frame_ns"].is_null()
        || !data["gpu_frame_ns"].is_null()
        || data
            .get("preview_pause_acknowledged")
            .is_some_and(|v| !v.is_boolean() || data.get("frames").is_none())
    {
        return Err(
            "Invalid process or GPU counters, preview lease or unsupported frame attribution"
                .into(),
        );
    }
    for (i, s) in stats.iter().enumerate() {
        if s.begin_qpc_100ns <= 0
            || s.begin_qpc_100ns > s.end_qpc_100ns
            || s.end_qpc_100ns - s.begin_qpc_100ns > i64::from(u32::MAX)
            || i != 0
                && (stats[i - 1].end_qpc_100ns > s.begin_qpc_100ns
                    || stats[i - 1].process_cpu_100ns > s.process_cpu_100ns
                    || stats[i - 1].observer_cpu_100ns > s.observer_cpu_100ns)
            || s.adapters.len() != adapters.len()
        {
            return Err("Invalid process counter interval".into());
        }
        for (a, metadata) in s.adapters.iter().zip(adapters) {
            if metadata["engines"]
                .as_array()
                .is_none_or(|es| es.len() != a.engine_total_us.len() || es.len() > 256)
                || a.engine_total_us
                    .iter()
                    .flatten()
                    .any(|n| *n > u64::MAX / 242)
            {
                return Err("Invalid GPU engine count or time".into());
            }
        }
    }
    let first = &stats[0];
    let last = stats.last().unwrap();
    let start = number(&data, "first_qpc_100ns")?;
    let duration = number(&data, "duration_ms")?;
    let period = number(&data, "period_ms")?;
    if !(250..=60000).contains(&duration)
        || !(2..=100).contains(&period)
        || start < first.end_qpc_100ns as u64
        || start > last.end_qpc_100ns as u64
        || number(&data, "scheduled_end_qpc_100ns")? != start + duration * 10000
        || start + duration * 10000 > last.begin_qpc_100ns as u64
        || number(&data, "requested_polls")? != duration.div_ceil(period)
        || number(&data, "missed_polls")?.checked_add(number(&data["clock_pair_read_ns"], "n")?)
            != Some(duration.div_ceil(period))
    {
        return Err("Inconsistent measurement window".into());
    }
    verify_points(&data, start as i64, last.end_qpc_100ns)?;
    check(
        &data["process_cpu_100ns"],
        &json!(last.process_cpu_100ns - first.process_cpu_100ns),
        "target CPU",
    )?;
    check(
        &data["observer_cpu_100ns"],
        &json!(last.observer_cpu_100ns - first.observer_cpu_100ns),
        "observer CPU",
    )?;
    check(
        &data["peak_working_set_bytes"],
        &json!(stats.iter().map(|s| s.working_set_bytes).max()),
        "working set",
    )?;
    check(
        &data["peak_private_bytes"],
        &json!(stats.iter().map(|s| s.private_bytes).max()),
        "private bytes",
    )?;
    check(
        &data["counter_cost_ns"],
        &quantiles(
            stats
                .iter()
                .map(|s| (s.end_qpc_100ns - s.begin_qpc_100ns) as u64 * 100)
                .collect(),
        ),
        "counter overhead",
    )?;
    for i in 0..adapters.len() {
        let expected = gpu::summary(stats.iter().map(|s| &s.adapters[i]));
        check(&data["gpu_intervals"][i], &expected, "process GPU")?;
    }
    let frames = if let Some(report) = data.get("frames") {
        verify_frames(
            report,
            renderer == "vulkan",
            first.begin_qpc_100ns,
            last.end_qpc_100ns,
        )?
    } else {
        true
    };
    if data.get("capture").is_some() {
        return Err("Expected raw counters without merged capture results".into());
    }
    if data.get("configuration").is_some() || data.get("process_to_destination_ready_us").is_some()
    {
        return Err("A derived launch configuration cannot replace the raw receipt".into());
    }
    if data.get("launch").is_some() {
        data["configuration"] = launch::validate(&data)?;
        data["process_to_destination_ready_us"] = json!(
            (number(&data["launch"], "destination_ready_filetime")?
                - number(&data["launch"], "process_creation_filetime")?)
                / 10
        );
    }
    let valid = workload::covered(&data)?
        && frames
        && data["application_delta_ns"]["n"]
            .as_u64()
            .is_some_and(|v| v > 0);
    if data.get("copy_deadline").is_some() {
        return Err("Expected raw timings without a derived copy deadline".into());
    }
    if data.get("frames").is_some() {
        data["adjacent_copies"] = frames::adjacent(&data["frames"])?;
        data["copy_deadline"] = frames::copy_deadline(
            &data["frames"],
            data["identity"]["image"]["variant"] == "vulkan",
            None,
        )?;
    }
    check(&data["complete"], &json!(valid), "completeness")?;
    data["sha256"] = json!(format!("{:x}", Sha256::digest(buffer)));
    data["window_start"] = json!(first.begin_qpc_100ns);
    data["window_end"] = json!(last.end_qpc_100ns);
    // The developer lease is armed before the initial process snapshot.
    // A callback can also finish after the last snapshot. Show coverage
    // by clock domain instead of assuming all observations are coterminous.
    let finish = start + duration * 10000;
    let bounds = |v: Vec<u64>| -> Value {
        let Some((lo, hi)) = v.iter().min().zip(v.iter().max()) else {
            return Value::Null;
        };
        let clipped_start = (*lo).clamp(start, finish);
        let clipped_end = (*hi).clamp(start, finish);
        json!({"first_offset_100ns":clipped_start-start,"last_offset_100ns":clipped_end-start,
            "fraction":(clipped_end-clipped_start)as f64/(finish-start)as f64})
    };
    let clock = bounds(
        data["updates"]
            .as_array()
            .unwrap()
            .iter()
            .map(|s| s[0].as_u64().unwrap())
            .collect(),
    );
    let markers = bounds(
        data["frames"]["rows"]
            .as_array()
            .into_iter()
            .flatten()
            .filter(|row| row[0] == 1)
            .map(|row| row[4].as_u64().unwrap())
            .collect(),
    );
    let accepted = number(&data["clock_pair_read_ns"], "n")? - number(&data, "unstable_polls")?;
    let expected = duration.div_ceil(250);
    let span = (last.end_qpc_100ns - first.begin_qpc_100ns) as u128;
    data["window"] = json!({"updates":clock,"callbacks":markers,
        "process_elapsed_100ns":last.end_qpc_100ns-first.begin_qpc_100ns,
        "counter_span_fraction":(finish-start) as f64/span as f64,
        "counter_sample_fraction":((stats.len()-1) as u64).min(expected) as f64/expected as f64,
        "stable_poll_fraction":accepted as f64/duration.div_ceil(period) as f64,
        "last_counter_lag_100ns":last.end_qpc_100ns as u64-finish});
    if let Some(updates) = data["updates"].as_array()
        && let Some((first, last)) = updates.first().zip(updates.last())
    {
        let span = last[0].as_u64().unwrap() - first[0].as_u64().unwrap();
        data["window"]["update_span_100ns"] = json!(span);
    }
    // Normalize by the observed counter span. CPU time sums all threads,
    // so a process can occupy more than a single core.
    let rate = |elapsed: u128, units: u128| u64::try_from(elapsed * units / span).ok();
    data["mean_cpu_millicores"] = json!(rate(
        u128::from(last.process_cpu_100ns - first.process_cpu_100ns),
        1000
    ));
    data["engine_running_ppm"] = json!(
        data["gpu_intervals"]
            .as_array()
            .unwrap()
            .iter()
            .map(|a| {
                a["engines"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .map(|engine| {
                        if engine["usable"] != engine["intervals"] {
                            return None;
                        }
                        rate(
                            u128::from(engine["observed_running_us"].as_u64()?) * 10,
                            1_000_000,
                        )
                    })
                    .collect::<Vec<_>>()
            })
            .collect::<Vec<_>>()
    );
    let obj = data.as_object_mut().unwrap();
    obj.remove("updates");
    obj.remove("counters");
    if let Some(frames) = obj.get_mut("frames").and_then(Value::as_object_mut) {
        if !retain_frames {
            frames.remove("rows");
        }
        frames.remove("intervals");
    }
    Ok(data)
}

fn overlap(a: &Value, b: &Value, kind: &str) -> Option<f64> {
    let window = |run: &Value, key: &str| run["window"][kind][key].as_u64();
    let start = window(a, "first_offset_100ns")?.max(window(b, "first_offset_100ns")?);
    let end = window(a, "last_offset_100ns")?.min(window(b, "last_offset_100ns")?);
    Some(end.saturating_sub(start) as f64 / (a["duration_ms"].as_u64()? as f64 * 10000.))
}

pub(super) fn differences(values: Vec<Option<i64>>) -> Value {
    let mut available = Vec::new();
    let mut running = Vec::new();
    for value in &values {
        if let Some(v) = *value {
            let i = available.partition_point(|n| *n < v);
            available.insert(i, v);
        }
        running.push(
            (available.len() == running.len() + 1).then(|| available[(available.len() - 1) / 2]),
        );
    }
    json!({"trial_minus_control":values,"comparable":available.len(),
        "min":available.first(),"max":available.last(),"median":running.last(),
        "running_median":running})
}

pub(super) fn compare(control: &[Value], trial: &[Value]) -> Result<Value> {
    if control.len() < 5 || control.len() != trial.len() {
        return Err("Supply at least five matched pairs".into());
    }
    compare_prefix(control, trial)
}

pub(super) fn compare_prefix(control: &[Value], trial: &[Value]) -> Result<Value> {
    if control.is_empty() || control.len() != trial.len() {
        return Err("Expected matching observations".into());
    }
    let reference = &control[0];
    let control_first = number(reference, "window_start")? < number(&trial[0], "window_start")?;
    let mut after = 0;
    let mut windows = Vec::new();
    for (a, b) in control.iter().zip(trial) {
        for (run, arm) in [(a, reference), (b, &trial[0])] {
            for field in ["/identity/image", "/duration_ms", "/period_ms", "/adapters"] {
                if reference.pointer(field) != run.pointer(field) {
                    return Err(format!("Paired field varies: {field}").into());
                }
            }
            if run["complete"] != true
                || reference.get("frames").is_some() != run.get("frames").is_some()
                || reference.get("configuration").is_some() != run.get("configuration").is_some()
                || arm["configuration"] != run["configuration"]
                || arm["preview_pause_acknowledged"] != run["preview_pause_acknowledged"]
                || run.get("activity").is_some() != arm.get("activity").is_some()
                || run["activity"]["warmup"].is_null() != arm["activity"]["warmup"].is_null()
                || ["kind", "source_size", "size", "interval_ns", "duration_ns"]
                    .iter()
                    .any(|&key| run["activity"][key] != arm["activity"][key])
            {
                return Err(
                    "Inconsistent activation, instrumentation, preview state or incomplete pair"
                        .into(),
                );
            }
        }
        let (x, y) = if number(a, "window_start")? < number(b, "window_start")? {
            (a, b)
        } else {
            (b, a)
        };
        if std::ptr::eq(x, a) != control_first
            || after >= number(x, "window_start")?
            || number(x, "window_end")? >= number(y, "window_start")?
        {
            return Err("Pairs must alternate in non-overlapping QPC windows".into());
        }
        after = number(y, "window_end")?;
        windows.push(json!({"control_first":std::ptr::eq(x,a),
            "updates_overlap_fraction":overlap(a,b,"updates"),
            "callbacks_overlap_fraction":overlap(a,b,"callbacks"),
            "control_missing":[a["missed_updates"],a["frames"]["missing_callbacks"]],
            "trial_missing":[b["missed_updates"],b["frames"]["missing_callbacks"]],
            "control_gpu_fraction":a["frames"]["gpu_comparable_fraction"],
            "trial_gpu_fraction":b["frames"]["gpu_comparable_fraction"]}));
    }
    let mut result = json!({"windows":windows});
    let mut metrics = vec![
        "/process_cpu_100ns".to_owned(),
        "/observer_cpu_100ns".to_owned(),
        "/mean_cpu_millicores".to_owned(),
        "/activity/sample/observed_total_us".to_owned(),
        "/activity/warmup/observed_total_us".to_owned(),
        "/peak_private_bytes".to_owned(),
        "/peak_working_set_bytes".to_owned(),
    ];
    if reference.get("launch").is_some()
        && control
            .iter()
            .chain(trial)
            .map(|run| &run["identity"]["session"])
            .filter_map(Value::as_str)
            .collect::<BTreeSet<_>>()
            .len()
            == control.len() + trial.len()
    {
        metrics.push("/process_to_destination_ready_us".into());
    }
    for group in [
        "/application_elapsed_ns",
        "/frames/cpu_present_interval_ns/all",
        "/frames/gpu_queue_interval_ns/all",
        "/frames/before_present_ns/with_copy",
        "/frames/before_present_ns/without_copy",
        "/frames/present_path_ns/all",
        "/frames/copy_markers/interval_ns",
        "/adjacent_copies/gpu_outer_ns",
        "/adjacent_copies/cpu_outer_ns",
    ] {
        for key in ["p50", "p95", "p99", "max"] {
            metrics.push(format!("{group}/{key}"));
        }
    }
    if let Some(adapters) = reference["gpu_intervals"].as_array() {
        for (i, adapter) in adapters.iter().enumerate() {
            for mem in ["dedicated", "shared"] {
                if control.iter().chain(trial).all(|v| {
                    let memory = &v["gpu_intervals"][i][mem];
                    memory["samples"] == memory["available"] && memory["samples"] != 0
                }) {
                    for peak in ["peak_committed_bytes", "peak_reported_resident_bytes"] {
                        metrics.push(format!("/gpu_intervals/{i}/{mem}/{peak}"));
                    }
                }
            }
            for j in 0..adapter["engines"].as_array().map_or(0, Vec::len) {
                let prefix = format!("/gpu_intervals/{i}/engines/{j}");
                if control.iter().chain(trial).all(|v| {
                    let engine = &v["gpu_intervals"][i]["engines"][j];
                    engine["usable"] == engine["intervals"] && engine["intervals"] != 0
                }) {
                    metrics.push(format!("{prefix}/observed_running_us"));
                    metrics.push(format!("/engine_running_ppm/{i}/{j}"));
                }
            }
        }
    }
    if control
        .iter()
        .chain(trial)
        .any(|run| run.get("capture").is_some())
    {
        for metric in [
            "total_us",
            "frame_bytes",
            "gif_encode_publish_us",
            "gif_bytes",
            "fresh",
            "missed",
            "peak_queue",
            "encoded_frames",
        ] {
            metrics.push(format!("/capture/{metric}"));
        }
        for name in [
            "queued",
            "wait_present",
            "submit",
            "readback",
            "copy",
            "transport_queue",
            "transport",
            "conversion",
            "acquisition",
            "encoder_queue",
            "encode",
            "write",
        ] {
            for key in ["p50", "p95", "p99", "max"] {
                metrics.push(format!("/capture/timings_us/{name}/{key}"));
            }
        }
        for key in ["p50", "p95", "p99", "max"] {
            metrics.push(format!(
                "/capture/measurement/sampled_before_present_ns/{key}"
            ));
        }
    }
    for metric in metrics {
        let read = |v: &Value| v.pointer(&metric).and_then(Value::as_i64);
        let values: Vec<_> = control
            .iter()
            .zip(trial)
            .map(|(a, b)| read(b)?.checked_sub(read(a)?))
            .collect();
        if values.iter().any(Option::is_some) {
            let median = |runs: &[Value]| {
                let mut observed = runs.iter().map(read).collect::<Option<Vec<_>>>()?;
                observed.sort_unstable();
                Some(observed[(observed.len() - 1) / 2])
            };
            let mut diff = differences(values);
            diff["control_median"] = json!(median(control));
            diff["trial_median"] = json!(median(trial));
            result[metric] = diff;
        }
    }
    Ok(result)
}

pub(crate) fn run(options: Options) -> Result<Value> {
    let read = |files: &[PathBuf]| files.iter().map(|p| audit(p)).collect::<Result<Vec<_>>>();
    let control = read(&options.control)?;
    let trial = read(&options.trial)?;
    let paired = (!trial.is_empty())
        .then(|| compare(&control, &trial))
        .transpose()?;
    Ok(
        json!({"complete":control.iter().chain(&trial).all(|v|v["complete"]==true),
        "control":control,"trial":trial,"paired":paired}),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn relative_windows_and_missing_pairs_remain_visible() {
        let a = json!({"duration_ms":1000,"window":{"updates":{"first_offset_100ns":1000,"last_offset_100ns":9000000}}});
        let b = json!({"duration_ms":1000,"window":{"updates":{"first_offset_100ns":1000000,"last_offset_100ns":9900000}}});
        assert_eq!(overlap(&a, &b, "updates"), Some(0.8));
        assert_eq!(overlap(&a, &b, "callbacks"), None);
        let d = differences(vec![Some(8), Some(-7), Some(2), None, Some(9)]);
        assert_eq!(d["running_median"], json!([8, -7, 2, null, null]));
        assert!(d["median"].is_null());
        assert_eq!(d["comparable"], 4);
    }
    #[test]
    fn pairs_require_matched_windows_with_no_reused_samples() -> Result<()> {
        let sample = |t: u64| json!({"complete":true,"duration_ms":5000,"window_start":t,"window_end":t+1,"process_cpu_100ns":t});
        let mut a: Vec<_> = (1..=5).map(|n| sample(4 * n)).collect();
        let mut b: Vec<_> = (1..=5).map(|n| sample(4 * n + 2)).collect();
        assert_eq!(compare(&a, &b)?["/process_cpu_100ns"]["median"], 2);
        assert!(compare(&a[..4], &b[..4]).is_err());
        std::mem::swap(&mut a[1], &mut b[1]);
        assert!(compare(&a, &b).is_err());
        std::mem::swap(&mut a[1], &mut b[1]);
        a[4]["preview_pause_acknowledged"] = json!(true);
        assert!(compare(&a, &b).is_err());
        a[4]["preview_pause_acknowledged"] = Value::Null;
        b[2]["duration_ms"] = json!(4800);
        assert!(compare(&a, &b).is_err());
        b[2] = b[0].clone();
        assert!(compare(&a, &b).is_err());
        Ok(())
    }

    #[test]
    fn changed_queue_marker_or_quantile_fails_audit() -> Result<()> {
        let mut f = frames::summarize(
            Recording {
                owner: 2,
                overwritten: 0,
                contended: 0,
                rows: vec![
                    [1, 2, 1, 1, 1, 2, 3, 2],
                    [1, 2, 1, 2, 7, 8, 9, 2],
                    [1, 2, 1, 3, 13, 14, 15, 2],
                    [320, 2, 1, 1, 45, 1f64.to_bits(), 2, 1],
                    [320, 2, 1, 2, 55, 1f64.to_bits(), 3, 1],
                ],
            },
            false,
        );
        assert!(verify_frames(&f, false, 1, 15)?);
        f["gpu_queue_interval_ns"]["all"]["p95"] = json!(11);
        assert!(verify_frames(&f, false, 1, 15).is_err());
        f["gpu_queue_interval_ns"]["all"]["p95"] = json!(10);
        f["rows"][0][2] = json!(99);
        assert!(verify_frames(&f, false, 1, 15).is_err());
        Ok(())
    }
}
