//! Bound completion by the time the copy queries were successfully read.
//! The queue timestamp interval alone cannot place the copy on the CPU clock.
use super::*;

fn boundary<'a>(index: &'a Indexed, current: &Row) -> Option<(&'a Row, u64)> {
    let next = index.cpu.get(&(current[2], current[3].checked_add(1)?))?;
    let end = index.cpu.get(&(current[2], current[3].checked_add(2)?))?;
    (good(next)
        && good(end)
        && current[6] <= next[4]
        && current[4] < next[4]
        && next[6] <= end[4]
        && next[4] < end[4])
        .then_some((next, end[4]))
}

/// Called after the timing auditor has checked every row and its lease.
/// A receipt selects only its own (generation, frame) and supplies the
/// source QPC. A full recording also contains copies for incident previews.
pub(crate) fn copy_deadline(
    frames: &Value,
    vulkan: bool,
    selected: Option<&BTreeMap<Point, u64>>,
) -> Result<Value> {
    let rows: Vec<Row> = serde_json::from_value(frames["rows"].clone())?;
    let index = index(
        &rows,
        frames["owner"].as_u64().ok_or("Missing timing owner")?,
    );
    let mut submitted = 0usize;
    let mut confirmed = 0usize;
    let mut unknown = BTreeMap::new();
    let mut bounds = Vec::new();
    let mut examples = BTreeMap::new();
    for (&key, c) in &index.cpu {
        if c[7] != 3 || !good(c) || selected.is_some_and(|s| !s.contains_key(&key)) {
            continue;
        }
        submitted += 1;
        let begin = selected.map_or(c[4], |s| s[&key]);
        if !(c[4]..=c[5]).contains(&begin) {
            return Err("Copy sample outside the marked callback".into());
        }
        let deadline = boundary(&index, c);
        let pair = index.copies.get(&key);
        let reason = match (deadline, pair) {
            (None, _) => "missing_or_overlapping_callbacks",
            (_, None) => "missing_copy_pair",
            (Some((next, end)), Some(p)) => {
                let ready = p[7];
                // Vulkan dispatches the readback worker after forwarding.
                // DX11 polls the staging event inside a later callback.
                if ready < c[5]
                    || (!vulkan && ready < end && !(next[4]..=next[5]).contains(&ready))
                    || tick_interval(p[0] - 512, p[6], p[4], p[5], begin, ready).is_none()
                {
                    "invalid_copy_clock"
                } else {
                    bounds.push(ready - begin);
                    // Equal readings have no order at 100 ns resolution.
                    if ready < end {
                        confirmed += 1;
                        continue;
                    }
                    "observed_at_or_after_boundary"
                }
            }
        };
        *unknown.entry(reason).or_insert(0usize) += 1;
        examples.entry(reason).or_insert_with(|| {
            json!({
                "generation":key.0,"frame":key.1,"begin_qpc_100ns":begin,
                "boundary_qpc_100ns":deadline.map(|(_, end)|end),"observed_qpc_100ns":pair.map(|p|p[7])
            })
        });
    }
    if selected.is_some_and(|s| s.len() != submitted) {
        return Err("Missing or ambiguous sampled copy submission".into());
    }
    Ok(json!({
        "target_frames":2,"submitted":submitted,"confirmed":confirmed,
        "unknown":submitted-confirmed,"unknown_reasons":unknown,"first_unknown":examples,
        "observed_upper_bound_100ns":quantiles(bounds),
        "all_confirmed":(submitted>0 && frames["complete"]==true && confirmed==submitted).then_some(true)
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fixture() -> Value {
        // Publication order may differ from GPU completion order.
        json!({"owner":9,"complete":true,"rows":[
            [1,9,2,7,100,114,118,3],
            [1,9,2,8,180,188,190,2],
            [1,9,2,9,230,241,247,2],
            [576,9,2,7,300,380,1.0f64.to_bits(),207]
        ]})
    }
    #[test]
    fn observations_bound_completion_but_late_reads_do_not_establish_misses() -> Result<()> {
        let mut f = fixture();
        let selected = BTreeMap::from([((2, 7), 108)]);
        let proof = copy_deadline(&f, true, Some(&selected))?;
        assert_eq!(proof["observed_upper_bound_100ns"]["max"], 99);
        assert_eq!(proof["confirmed"], 1);
        assert_eq!(proof["all_confirmed"], true);
        for ready in [230, 235, 500] {
            f["rows"][3][7] = json!(ready);
            let r = copy_deadline(&f, true, None)?;
            assert_eq!(r["confirmed"], 0);
            assert_eq!(r["unknown"], 1);
            assert!(r["all_confirmed"].is_null());
            let evidence = &r["first_unknown"]["observed_at_or_after_boundary"];
            assert_eq!(evidence["boundary_qpc_100ns"], 230);
            assert_eq!(evidence["observed_qpc_100ns"], ready);
        }
        f["rows"][3][7] = json!(105);
        let r = copy_deadline(&f, true, Some(&selected))?;
        assert_eq!(r["unknown_reasons"]["invalid_copy_clock"], 1);
        Ok(())
    }

    #[test]
    fn only_the_vulkan_worker_can_observe_a_pair_between_callbacks() -> Result<()> {
        let mut f = fixture();
        for time in [120, 179, 189, 207] {
            f["rows"][3][7] = json!(time);
            assert_eq!(copy_deadline(&f, true, None)?["confirmed"], 1);
            assert_eq!(
                copy_deadline(&f, false, None)?["unknown_reasons"]["invalid_copy_clock"],
                1
            );
        }
        f["rows"][3][7] = json!(181);
        assert_eq!(copy_deadline(&f, false, None)?["confirmed"], 1);
        Ok(())
    }

    #[test]
    fn gaps_wraps_and_changed_generations_cannot_supply_a_deadline() -> Result<()> {
        for (row, column, value) in [
            (1, 2, 3),
            (2, 3, 10),
            (1, 7, 0),
            (2, 4, 189),
            (3, 2, 1),
            (3, 0, 520),
        ] {
            let mut f = fixture();
            f["rows"][row][column] = json!(value);
            let r = copy_deadline(&f, true, None)?;
            assert_eq!(r["unknown"], 1);
            assert_eq!(r["confirmed"], 0);
        }
        let mut f = fixture();
        let row = f["rows"][1].clone();
        f["rows"].as_array_mut().unwrap().push(row);
        assert_eq!(copy_deadline(&f, true, None)?["unknown"], 1);
        for key in [(3, 7), (2, 8), (2, 1)] {
            assert!(copy_deadline(&fixture(), true, Some(&BTreeMap::from([(key, 108)]))).is_err());
        }
        Ok(())
    }
}
