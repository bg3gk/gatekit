//! Reconstruct capture opportunities separately from displayed frames.
use super::*;
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;

const MS: u64 = 1_000_000;
const HOUR: u64 = 3600 * 1000 * MS;

pub(crate) fn inspect(path: &Path, duration_ms: Option<u64>, pixels: bool) -> Result<Value> {
    let (series, bytes) = read_series(path)?;
    let mut report = audit(&series, duration_ms)?;
    report["manifest_sha256"] = json!(format!("{:x}", Sha256::digest(&bytes)));
    if pixels {
        let dir = path.parent().ok_or("Missing PNG directory")?;
        report["pixels"] = content(&series, dir)?;
    }
    Ok(report)
}

pub(super) fn content(series: &Series, dir: &Path) -> Result<Value> {
    let first = &series.frames[0];
    let size = (first.width, first.height);
    let mut hashes = BTreeMap::new();
    let mut repeated = Vec::new();
    let mut bytes = 0;
    let mut digest = Sha256::new();
    for (i, sample) in series.frames.iter().enumerate() {
        let (image, len) = open_source(dir, i, sample, size)?;
        bytes += len;
        if bytes > series.frame_bytes {
            return Err("PNG bytes exceed the manifest".into());
        }
        let hash = Sha256::digest(image.as_raw());
        digest.update(hash);
        if let Some(&prior) = hashes.get(&hash) {
            repeated.push([prior, i + 1]);
        } else {
            hashes.insert(hash, i + 1);
        }
    }
    if bytes != series.frame_bytes {
        return Err("PNG length total differs from manifest".into());
    }
    Ok(json!({
        "unique_rgb":hashes.len(), "repeated_pairs":repeated, "bytes":bytes,
        "rgb_hashes_sha256":format!("{:x}",digest.finalize())
    }))
}

fn number(value: &Value, key: &str) -> Result<u64> {
    value[key]
        .as_u64()
        .ok_or_else(|| format!("Missing or invalid {key}").into())
}

fn distribution(mut v: Vec<u64>) -> Value {
    if v.is_empty() {
        return Value::Null;
    }
    v.sort_unstable();
    let percentile = |p: usize| v[(p * v.len()).div_ceil(100) - 1];
    json!({"p50":percentile(50),"p95":percentile(95),"p99":percentile(99),"max":v.last()})
}

// elapsed_ms is floor((sample - start) / 1 ms). A common start must
// satisfy every sample. Keep the whole intersection, including the
// sub-millisecond uncertainty, instead of treating the first frame as t=0.
pub(super) fn origin(series: &Series) -> Result<(u64, u64)> {
    let (mut lo, mut hi) = (0, u64::MAX);
    for frame in &series.frames {
        let offset = frame
            .elapsed_ms
            .checked_mul(10_000)
            .ok_or("Invalid clock")?;
        let bound = frame
            .color
            .source_qpc_100ns
            .checked_sub(offset)
            .ok_or("Invalid elapsed time")?;
        hi = hi.min(bound);
        lo = lo.max(bound.saturating_sub(9999));
    }
    if lo > hi {
        return Err("No common QPC origin for the elapsed millisecond timestamps".into());
    }
    Ok((lo, hi))
}

// An eligible time can be later than the requested deadline. Without
// scheduler stamps the latest monotonic assignment is an estimate only.
fn deadlines(series: &Series, interval: u64, slots: u64, lo: u64) -> Result<Vec<u64>> {
    let mut next = slots;
    let mut result = vec![0; series.count];
    for (i, frame) in series.frames.iter().enumerate().rev() {
        let meta = &frame.color.meta;
        let eligible = number(meta, "eligible_qpc_100ns")?;
        let elapsed = eligible
            .checked_sub(lo)
            .and_then(|t| t.checked_mul(100))
            .ok_or("Eligibility predates series")?;
        let index = if series.interval_ns.is_some() {
            let timing = &meta["schedule"];
            let requested = number(timing, "scheduled_ns")?;
            if requested % interval != 0
                || requested > elapsed
                || number(timing, "epoch_ns")? != 0
                || number(timing, "dispatch_ns")? < requested
            {
                return Err(format!("Invalid scheduled deadline at sample {}", i + 1).into());
            }
            requested / interval
        } else {
            (elapsed / interval).min(next.saturating_sub(1))
        };
        if index >= next {
            return Err(format!("No valid slot for sample {}", i + 1).into());
        }
        next = index;
        result[i] = index;
    }
    Ok(result)
}

pub(super) fn audit(series: &Series, duration_ms: Option<u64>) -> Result<Value> {
    let window = duration_ms
        .map(|d| d.checked_mul(MS).ok_or("Window overflow"))
        .transpose()?;
    let duration = match (series.duration_ns, window) {
        (Some(ns), Some(other)) if ns != other => return Err("Wrong duration".into()),
        (Some(ns), _) => ns,
        (None, Some(ns)) if series.interval_ns.is_none() => ns,
        _ => {
            return Err(
                "Expected a timed series. Supply its original --duration-ms if absent".into(),
            );
        }
    };
    let interval = series
        .interval_ns
        .unwrap_or(series.interval_ms.saturating_mul(MS));
    if !(MS..=HOUR).contains(&duration)
        || !(MS..=HOUR).contains(&interval)
        || interval / MS != series.interval_ms
    {
        return Err("Invalid series interval or duration".into());
    }
    let slots = duration.div_ceil(interval);
    if slots > 1000
        || series.count as u64 > slots
        || slots - series.count as u64 != series.missed_intervals
        || series.peak_queue > 2
        || series.frame_bytes > 512 * 1024 * 1024
    {
        return Err("Count, misses or limits inconsistent with the requested window".into());
    }
    let first = &series.frames[0];
    let base = &first.color;
    if series.session.is_empty()
        || series.pid == 0
        || base.profile.is_empty()
        || base.image_sha256.len() != 64
        || !base.image_sha256.bytes().all(|b| b.is_ascii_hexdigit())
        || base.process_creation_filetime == 0
        || base.surface_generation == 0
        || !(1..=8192).contains(&first.width)
        || !(1..=8192).contains(&first.height)
        || first.width * first.height > 4096 * 2160
        || !matches!(
            (series.renderer.as_str(), base.meta["source"].as_str()),
            ("dx11", Some("DXGI swapchain")) | ("vulkan", Some("Vulkan swapchain"))
        )
    {
        return Err("Expected a renderer series with a pinned identity".into());
    }
    let (lo, hi) = origin(series)?;
    let targets = deadlines(series, interval, slots, lo)?;
    let mut seen = HashSet::new();
    let mut repeated = Vec::new();
    let mut presented = vec![0u32; slots as usize];
    let mut outside = Vec::new();
    let mut by_plane = [[0u32; 2]; 2];
    let mut reasons = BTreeMap::new();
    let mut frame_steps = BTreeMap::new();
    let mut serial_steps = BTreeMap::new();
    let mut timings = BTreeMap::<_, Vec<_>>::new();
    let mut positions = Vec::new();
    let mut previous: Option<&Sample> = None;
    for (i, (f, &slot)) in series.frames.iter().zip(&targets).enumerate() {
        let c = &f.color;
        let m = &c.meta;
        let qpc = c.source_qpc_100ns;
        let serial = number(m, "serial")?;
        let eligible = number(m, "eligible_qpc_100ns")?;
        let prefetched = m["prefetched"].as_bool().ok_or("Missing prefetch status")?;
        let reason = m["reservation_reason"].as_str().unwrap_or("unreported");
        *reasons.entry(reason).or_insert(0usize) += 1;
        let plane = number(m, "transport_slot")?;
        if c.session != series.session
            || c.profile != base.profile
            || c.image_sha256 != base.image_sha256
            || c.process_creation_filetime != base.process_creation_filetime
            || c.surface_generation != base.surface_generation
            || (f.width, f.height) != (first.width, first.height)
            || [
                "source",
                "source_size",
                "client_window",
                "format",
                "space",
                "input",
                "output",
                "curve",
                "layers",
            ]
            .iter()
            .any(|&name| m[name].is_null() || m[name] != base.meta[name])
            || [
                "player_session",
                "profile_id",
                "display",
                "reference",
                "scrgb_white",
                "sdr_white_nits",
                "auto_hdr",
                "alpha",
                "orientation",
            ]
            .iter()
            .any(|&name| m.get(name) != base.meta.get(name))
            || m["stage"] != "present"
            || c.frame == 0
            || serial == 0
            || plane > 1
            || eligible == 0
            || eligible > qpc
            || number(m, "sample_qpc_100ns")? != qpc
            || number(m, "wait_present_us")? != (qpc - eligible) / 10
            || (prefetched && previous.is_none_or(|p| p.color.meta["next_reserved"] != true))
        {
            return Err(
                format!("Invalid renderer identity, request or sample at {}", i + 1).into(),
            );
        }
        if !seen.insert(c.frame) {
            repeated.push(i + 1);
        }
        by_plane[plane as usize][usize::from(prefetched)] += 1;
        let time = if series.interval_ns.is_some() {
            let ns = number(&m["schedule"], "sampled_ns")?;
            if ns / MS != f.elapsed_ms {
                return Err(format!("Sample clock disagrees with elapsed_ms at {}", i + 1).into());
            }
            ns
        } else {
            f.elapsed_ms.checked_mul(MS).ok_or("Time overflow")?
        };
        if time < duration {
            presented[(time / interval) as usize] += 1;
        } else {
            outside.push(i + 1);
        }
        if let Some(prev) = previous {
            let old = &prev.color;
            let earlier = number(&old.meta, "serial")?;
            if qpc <= old.source_qpc_100ns
                || f.elapsed_ms < prev.elapsed_ms
                || serial <= earlier
                || c.frame < old.frame
            {
                return Err(format!("Nonmonotonic sample at {}", i + 1).into());
            }
            *frame_steps.entry(c.frame - old.frame).or_insert(0usize) += 1;
            *serial_steps.entry(serial - earlier).or_insert(0usize) += 1;
            timings
                .entry("source_gap")
                .or_default()
                .push((qpc - old.source_qpc_100ns) / 10);
        }
        for key in [
            "queued_us",
            "wait_present_us",
            "submit_us",
            "readback_us",
            "copy_us",
            "transport_queue_us",
            "transport_us",
            "conversion_us",
            "acquisition_us",
            "encoder_queue_us",
            "encode_us",
            "write_us",
        ] {
            timings
                .entry(key.trim_end_matches("_us"))
                .or_default()
                .push(number(m, key)?);
        }
        positions.push(json!({
            "sample":i+1,"slot":slot,"target_ns":slot*interval,"elapsed_ms":f.elapsed_ms,
            "serial":serial,"frame":c.frame,"plane":plane,"prefetched":prefetched,"reservation_reason":reason,
            "wait_present_us":m["wait_present_us"],"dispatch_ns":m["schedule"]["dispatch_ns"],
            "sampled_ns":m["schedule"]["sampled_ns"],"source_qpc_100ns":qpc,"eligible_qpc_100ns":eligible
        }));
        previous = Some(f);
    }
    let missing: Vec<_> = (0..slots).filter(|n| !targets.contains(n)).collect();
    let timing: BTreeMap<_, _> = timings
        .into_iter()
        .map(|(k, v)| (k, distribution(v)))
        .collect();
    let last = series.frames.last().unwrap();
    let span = last.elapsed_ms - first.elapsed_ms;
    if series.playback_ms != (duration / MS).max(span + 1) {
        return Err("Playback duration does not preserve the sample span".into());
    }
    Ok(json!({
        "complete": repeated.is_empty(),"session":series.session,"pid":series.pid,"renderer":series.renderer,
        "generation":base.surface_generation,"process_creation_filetime":base.process_creation_filetime,
        "image_sha256":base.image_sha256,"source_size":base.meta["source_size"],"size":[first.width,first.height],
        "source":base.meta["source"],"format":base.meta["format"],"space":base.meta["space"],
        "origin_qpc_100ns":[lo,hi],"duration_ns":duration,"interval_ns":interval,"playback_ms":series.playback_ms,
        "requested":slots,"sampled":series.count,"fresh":seen.len(),"duplicate_id_samples":repeated,
        "missed":series.missed_intervals,"peak_queue":series.peak_queue,"encoded_frames":series.encoded_frames,
        "schedule":if series.interval_ns.is_some() {"recorded"} else {"estimated from eligibility"},
        "missing_slots":missing,"presentations_per_slot":presented,"outside_window_samples":outside,
        "plane_histogram":by_plane.map(|[direct,prefetched]|json!({"direct":direct,"prefetched":prefetched})),
        "frame_steps":frame_steps,"serial_steps":serial_steps,"reservation_reasons":reasons,
        "timings_us":timing,"positions":positions
    }))
}

#[cfg(test)]
pub(super) mod tests {
    use super::*;

    pub(in crate::replay) fn fixture() -> Result<Series> {
        // Both presentations are late. The first request was itself posted
        // after the second deadline and the final sample falls outside.
        let sample = |i: u64, slot: u64, eligible: u64, elapsed: u64| {
            let stamp = 1_000_000 + elapsed * 10_000;
            json!({"file":format!("{i:06}.png"),"elapsed_ms":elapsed,"width":2,"height":1,
                "color":{"source":"Vulkan swapchain","client_window":42,"stage":"present",
                "source_size":[2,1],"layers":"game","input":"sRGB","output":"sRGB","curve":"pass-through",
                "format":44,"space":0,"session":"series","profile":"test","image_sha256":"ab".repeat(32),
                "process_creation_filetime":100,"frame":i,"serial":100+i,"surface_generation":3,
                "source_qpc_100ns":stamp,"sample_qpc_100ns":stamp,
                "eligible_qpc_100ns":1_000_000+eligible*10_000,"wait_present_us":(elapsed-eligible)*1000,
                "transport_slot":i-1,"prefetched":i==2,"next_reserved":i==1,
                "schedule":{"scheduled_ns":slot*100*MS,"dispatch_ns":eligible*MS,"epoch_ns":0,"sampled_ns":elapsed*MS},
                "queued_us":0,"submit_us":1,"readback_us":9,"copy_us":2,"transport_queue_us":0,
                "transport_us":3,"conversion_us":4,"acquisition_us":6,"encoder_queue_us":0,
                "encode_us":7,"write_us":4}})
        };
        Ok(serde_json::from_value(
            json!({"session":"series","complete":true,"pid":42,"renderer":"vulkan",
            "encoded_frames":0,"count":2,"playback_ms":300,"interval_ms":100,"duration_ns":300*MS,
            "interval_ns":100*MS,"peak_queue":1,"missed_intervals":1,"frame_bytes":100,
            "frames":[sample(1,0,100,101),sample(2,2,200,303)]}),
        )?)
    }

    #[test]
    fn recorded_deadlines_and_observed_presentations_are_independent() -> Result<()> {
        let mut series = fixture()?;
        let result = audit(&series, None)?;
        assert_eq!(result["schedule"], "recorded");
        assert_eq!(result["missing_slots"], json!([1]));
        assert_eq!(result["presentations_per_slot"], json!([0, 1, 0]));
        assert_eq!(result["outside_window_samples"], json!([2]));
        assert_eq!(result["plane_histogram"][1]["prefetched"], 1);
        assert_eq!(result["timings_us"]["source_gap"]["max"], 202000);
        assert!(audit(&series, Some(301)).is_err());
        series.interval_ns = None;
        series.duration_ns = None;
        for frame in &mut series.frames {
            frame.color.meta.as_object_mut().unwrap().remove("schedule");
        }
        assert!(audit(&series, None).is_err());
        let estimate = audit(&series, Some(300))?;
        assert_eq!(estimate["schedule"], "estimated from eligibility");
        assert_eq!(estimate["missing_slots"], json!([0]));
        Ok(())
    }

    #[test]
    fn repeated_ids_bad_clocks_and_foreign_generations_fail_validation() -> Result<()> {
        let mut series = fixture()?;
        series.frames[1].color.frame = 1;
        let report = audit(&series, None)?;
        assert_eq!(report["complete"], false);
        assert_eq!(report["duplicate_id_samples"], json!([2]));
        series.frames[1].color.frame = 2;
        series.frames[1].elapsed_ms += 1;
        assert!(audit(&series, None).is_err());
        series.frames[1].elapsed_ms -= 1;
        series.frames[1].color.surface_generation += 1;
        assert!(audit(&series, None).is_err());
        series.frames[1].color.surface_generation -= 1;
        series.frames[1].color.meta["wait_present_us"] = json!(1);
        assert!(audit(&series, None).is_err());
        Ok(())
    }
}
