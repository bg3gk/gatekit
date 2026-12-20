//! Summarize only consecutive, non-overlapping marker boundaries.
//! Present attempts and completed queue timestamps are distinct streams.
use super::*;
use gatekit_game::capture::transport::timing::Recording;
use std::collections::BTreeMap;

type Row = [u64; 8];
type Point = (u64, u64);

#[path = "frames/deadline.rs"]
mod deadline;
pub(crate) use deadline::copy_deadline;

#[derive(Default)]
struct Durations {
    all: Vec<u64>,
    copy: Vec<u64>,
    other: Vec<u64>,
}
impl Durations {
    fn add(&mut self, t: u64, copied: bool) {
        self.all.push(t);
        if copied {
            self.copy.push(t);
        } else {
            self.other.push(t);
        }
    }
    fn summary(self) -> Value {
        json!({"all":quantiles(self.all),"with_copy":quantiles(self.copy),"without_copy":quantiles(self.other)})
    }
}

fn good(row: &Row) -> bool {
    row[7] & 2 != 0 && row[4] != 0 && row[4] <= row[5] && row[5] <= row[6]
}

fn queue(a: &Row, b: &Row, begin: u64, ready: u64) -> Option<u64> {
    if a[0] != b[0]
        || a[1] != b[1]
        || a[2] != b[2]
        || a[3].checked_add(1) != Some(b[3])
        || a[5] != b[5]
        || a[7] != b[7]
        || a[7] == 0
        || a[6] <= a[3]
        || b[6] <= b[3]
        || b[6] < a[6]
    {
        return None;
    }
    tick_interval(a[0].checked_sub(256)?, a[5], a[4], b[4], begin, ready)
}

fn tick_interval(
    bits: u64,
    period: u64,
    first: u64,
    last: u64,
    begin: u64,
    ready: u64,
) -> Option<u64> {
    if !(1..=64).contains(&bits) {
        return None;
    }
    let period = f64::from_bits(period);
    if !period.is_finite() || period <= 0. {
        return None;
    }
    let mask = u64::MAX >> (64 - bits);
    let ticks = last.wrapping_sub(first) & mask;
    let wall = ready.checked_sub(begin)? as f64 * 100.0;
    let cycle = (mask as f64 + 1.) * period;
    let ns = ticks as f64 * period;
    // The first marker cannot execute before submission and the second
    // must have finished by its observation. Reject ambiguous wraps.
    (ticks != 0 && wall < cycle && ns <= wall + 100. + period && ns <= u64::MAX as f64)
        .then(|| ns.round() as u64)
}

struct Indexed {
    cpu: BTreeMap<Point, Row>,
    gpu: BTreeMap<Point, Row>,
    copies: BTreeMap<Point, Row>,
    invalid: usize,
    duplicates: BTreeSet<Point>,
}

fn index(rows: &[Row], owner: u64) -> Indexed {
    let mut cpu = BTreeMap::<Point, Row>::new();
    let mut gpu = BTreeMap::<Point, Row>::new();
    let mut copies = BTreeMap::<Point, Row>::new();
    let mut invalid = 0usize;
    let mut duplicates = BTreeSet::new();
    for row in rows {
        if row[1] != owner || row[2] == 0 || row[3] == 0 {
            invalid += 1;
            continue;
        }
        let map = match row[0] {
            1 => &mut cpu,
            257..=320 => &mut gpu,
            513..=576 => &mut copies,
            _ => {
                invalid += 1;
                continue;
            }
        };
        let key = (row[2], row[3]);
        if map.insert(key, *row).is_some() {
            duplicates.insert(key);
        }
    }
    for key in &duplicates {
        cpu.remove(key);
        gpu.remove(key);
        copies.remove(key);
    }
    Indexed {
        cpu,
        gpu,
        copies,
        invalid,
        duplicates,
    }
}

pub(super) fn summarize(recording: Recording, vulkan: bool) -> Value {
    let Indexed {
        cpu,
        gpu,
        copies,
        invalid,
        duplicates,
    } = index(&recording.rows, recording.owner);
    let mut elapsed = Durations::default();
    let mut inside = Durations::default();
    let mut hook = Durations::default();
    let mut age = Vec::new();
    let mut spans = Durations::default();
    let mut gaps = 0u64;
    let mut failures = 0usize;
    let mut last = None;
    let mut generations = BTreeSet::new();
    let mut records = Vec::new();
    let mut measured = Vec::new();
    let mut submitted = 0;
    for (&(generation, frame), c) in &cpu {
        generations.insert(generation);
        if let Some((prior, previous)) = last
            && prior == generation
        {
            gaps += frame - previous - 1;
        }
        last = Some((generation, frame));
        if !good(c) {
            failures += 1;
            continue;
        }
        let copied = c[7] & 1 != 0;
        if copied {
            submitted += 1;
            if let Some(pair) = copies.get(&(generation, frame))
                && let Some(length) =
                    tick_interval(pair[0] - 512, pair[6], pair[4], pair[5], c[4], pair[7])
            {
                measured.push(length);
            }
        }
        hook.add((c[5] - c[4]) * 100, copied);
        inside.add((c[6] - c[5]) * 100, copied);
        let point = gpu.get(&(generation, frame));
        let ready = point.and_then(|p| {
            cpu.get(&(generation, p[6]))
                .filter(|v| p[6] > frame && good(v))
        });
        if let Some(r) = ready {
            age.push(r[3] - frame);
        }
        let prev = (generation, frame - 1);
        let Some(old) = cpu
            .get(&prev)
            .filter(|a| good(a) && a[6] <= c[4] && a[4] < c[4])
        else {
            continue;
        };
        // Both CPU begin markers precede the copy. The Vulkan timestamp
        // precedes capture too. The DX11 marker follows that submission.
        let old_copy = old[7] & 1 != 0;
        let delta = (c[4] - old[4]) * 100;
        elapsed.add(delta, old_copy);
        let span = match (gpu.get(&prev), point, ready) {
            (Some(a), Some(b), Some(ready)) => queue(a, b, old[4], ready[6]),
            _ => None,
        };
        if let Some(ns) = span {
            spans.add(ns, if vulkan { old_copy } else { copied });
        }
        records.push((generation, frame, delta, span));
    }
    let total = cpu.len().saturating_sub(generations.len()) as u64 + gaps;
    let fraction = |n: usize| (total > 0).then(|| n as f64 / total as f64);
    let mut report = json!({
        "complete": !elapsed.all.is_empty()&&!spans.all.is_empty() && recording.overwritten==0 &&
            recording.contended==0 && duplicates.is_empty()&&invalid==0&&failures==0&&gaps==0,
        "owner":recording.owner,"overwritten":recording.overwritten,"contended":recording.contended,
        "invalid":invalid,"duplicates":duplicates,"generation_ids":generations,
        "observed":cpu.len(),"failed_or_invalid":failures,"missing_callbacks":gaps,
        "candidate_intervals":total,
        "cpu_comparable_fraction":fraction(elapsed.all.len()),"gpu_comparable_fraction":fraction(spans.all.len()),
        "ready_points":age.len(),"observed_after_frames":quantiles(age),
        "before_present_ns":hook.summary(),"present_path_ns":inside.summary(),
        "cpu_present_interval_ns":elapsed.summary(),"gpu_queue_interval_ns":spans.summary(),
        "intervals":records,"rows":recording.rows,
    });
    if !copies.is_empty() {
        report["copy_markers"] = json!({"submitted":submitted,"observed":copies.len(),
            "measured":measured.len(),"interval_ns":quantiles(measured)});
    }
    report
}

/// Compare both sides of a timestamp, not only the interval containing
/// a copy. A shifted boundary can lengthen one side and shorten the next.
pub(super) fn adjacent(report: &Value) -> Result<Value> {
    let mut flags = BTreeMap::new();
    for row in report["rows"].as_array().ok_or("Missing marker rows")? {
        if row[0] == 1 {
            flags.insert(
                (row[2].as_u64().unwrap(), row[3].as_u64().unwrap()),
                row[7] == 3,
            );
        }
    }
    type Interval = (u64, u64, u64, Option<u64>);
    let intervals: Vec<Interval> = serde_json::from_value(report["intervals"].clone())?;
    let (mut left, mut right, mut cpu, mut gpu, mut diff) =
        (vec![], vec![], vec![], vec![], vec![]);
    for pair in intervals.windows(2) {
        let [(g, f, a, Some(x)), (h, n, b, Some(y))] = pair else {
            continue;
        };
        if g != h
            || f.checked_add(1) != Some(*n)
            || flags.get(&(*g, *f)) != Some(&true)
            || flags.get(&(*g, f - 1)) != Some(&false)
            || flags.get(&(*g, *n)) != Some(&false)
        {
            continue;
        }
        let ci = a.checked_add(*b).ok_or("CPU window overflow")?;
        let gi = x.checked_add(*y).ok_or("GPU window overflow")?;
        left.push(*x);
        right.push(*y);
        cpu.push(ci);
        gpu.push(gi);
        diff.push(ci.abs_diff(gi));
    }
    Ok(
        json!({"successful_copies":flags.values().filter(|c|**c).count(),"isolated_pairs":left.len(),
        "gpu_to_marker_ns":quantiles(left),"gpu_after_marker_ns":quantiles(right),
        "gpu_outer_ns":quantiles(gpu),"cpu_outer_ns":quantiles(cpu),
        "absolute_difference_ns":quantiles(diff)}),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn bracket_and_outer_pair_distinguish_a_moved_boundary() -> Result<()> {
        let mut rows = vec![[576, 7, 2, 2, 100, 120, 1f64.to_bits(), 990]];
        for frame in 1..=4 {
            let begin = frame * 100;
            rows.push([
                1,
                7,
                2,
                frame,
                begin,
                begin + 1,
                begin + 2,
                if frame == 2 { 3 } else { 2 },
            ]);
            if frame < 4 {
                rows.push([
                    320,
                    7,
                    2,
                    frame,
                    begin * 100 + if frame == 2 { 3000 } else { 0 },
                    1f64.to_bits(),
                    frame + 1,
                    1,
                ]);
            }
        }
        let report = |rows| {
            summarize(
                Recording {
                    owner: 7,
                    overwritten: 0,
                    contended: 0,
                    rows,
                },
                false,
            )
        };
        let clean = report(rows.clone());
        assert_eq!(clean["copy_markers"]["interval_ns"]["p50"], 20);
        let pairs = adjacent(&clean)?;
        assert_eq!(pairs["gpu_to_marker_ns"]["p50"], 13000);
        assert_eq!(pairs["gpu_after_marker_ns"]["p50"], 7000);
        assert_eq!(pairs["gpu_outer_ns"]["p50"], 20000);
        assert_eq!(pairs["absolute_difference_ns"]["p50"], 0);
        rows[1][7] = 3;
        rows[0][7] = 99;
        let interrupted = report(rows);
        assert_eq!(interrupted["copy_markers"]["measured"], 0);
        assert_eq!(adjacent(&interrupted)?["isolated_pairs"], 0);
        Ok(())
    }
    #[test]
    fn wrap_needs_one_lease_queue_clock_and_generation() {
        let a = [264, 2, 3, 4, 250, 100.0f64.to_bits(), 5, 1];
        let mut b = a;
        b[3] = 5;
        b[4] = 8;
        b[6] = 6;
        assert_eq!(queue(&a, &b, 1, 40), Some(1400));
        assert_eq!(queue(&a, &b, 1, 290), None);
        assert_eq!(queue(&a, &b, 1, 3), None);
        for i in [0, 1, 2, 3, 5, 7] {
            let mut x = b;
            x[i] += 1;
            assert_eq!(queue(&a, &x, 1, 40), None);
        }
    }
    #[test]
    fn missing_callback_generation_and_late_gpu_do_not_bridge_intervals() {
        let cpu = |g, n| {
            let t = n * 500;
            [1, 7, g, n, t, t + 1, t + 2, if n == 1 { 3 } else { 2 }]
        };
        let gpu = |g, n, ready| [320, 7, g, n, n * 500, 1.0f64.to_bits(), ready, 10];
        let r = Recording {
            owner: 7,
            overwritten: 0,
            contended: 0,
            rows: vec![
                cpu(1, 1),
                cpu(1, 2),
                cpu(1, 3),
                cpu(1, 5),
                cpu(2, 6),
                gpu(1, 2, 3),
                gpu(1, 1, 2),
                gpu(1, 3, 6),
                gpu(2, 6, 7),
            ],
        };
        let report = summarize(r, true);
        assert_eq!(report["complete"], false);
        assert_eq!(report["candidate_intervals"], 4);
        assert_eq!(report["gpu_comparable_fraction"], 0.25);
        assert_eq!(report["cpu_comparable_fraction"], 0.5);
        assert_eq!(report["gpu_queue_interval_ns"]["with_copy"]["p99"], 500);
        assert_eq!(report["cpu_present_interval_ns"]["without_copy"]["n"], 1);
    }
}
