//! Normalize average process rates by the observed application update rate.
//! No CPU thread, GPU queue or engine counter is assigned to a specific frame.
use super::*;

fn estimate(run: &Value, engine: Option<(usize, usize)>) -> Result<Option<i64>> {
    let window = &run["window"];
    let count = number(run, "elapsed_updates")?;
    if count == 0
        || run["application_elapsed_ns"]["n"] != count
        || window["counter_sample_fraction"].as_f64() != Some(1.)
    {
        return Ok(None);
    }
    let ns = match engine {
        None => u128::from(number(run, "process_cpu_100ns")?) * 100,
        Some((i, j)) => {
            let gpu = &run["gpu_intervals"][i]["engines"][j];
            if gpu["usable"] != gpu["intervals"] || gpu["intervals"] == 0 {
                return Ok(None);
            }
            u128::from(number(gpu, "observed_running_us")?) * 1000
        }
    };
    let process = number(window, "process_elapsed_100ns")?;
    let observed = number(window, "update_span_100ns")?;
    if observed == 0 || observed > process {
        return Err("Application update span outside process counters".into());
    }
    // Use full counter precision, before rounding to millicores or ppm.
    let numerator = ns
        .checked_mul(u128::from(observed))
        .ok_or("Overflow in normalized process cost")?;
    let denominator = u128::from(process) * u128::from(count);
    Ok(Some(i64::try_from(numerator / denominator)?))
}

pub(super) fn compare(control: &[Value], trial: &[Value]) -> Result<Value> {
    let mut output = json!({});
    let mut series = vec![("process_cpu".to_owned(), None)];
    for (i, a) in control[0]["gpu_intervals"]
        .as_array()
        .into_iter()
        .flatten()
        .enumerate()
    {
        for j in 0..a["engines"].as_array().map_or(0, Vec::len) {
            series.push((format!("adapter_{i}_engine_{j}"), Some((i, j))));
        }
    }
    for (key, engine) in series {
        let read = |runs: &[Value]| {
            runs.iter()
                .map(|r| estimate(r, engine))
                .collect::<Result<Vec<_>>>()
        };
        let (a, b) = (read(control)?, read(trial)?);
        let values = a
            .iter()
            .zip(&b)
            .map(|(&x, &y)| y?.checked_sub(x?))
            .collect();
        let mut metric = audit::differences(values);
        metric["control"] = json!(a);
        metric["trial"] = json!(b);
        output[key] = metric;
    }
    Ok(output)
}
