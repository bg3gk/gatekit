//! Keep operator declarations separate from observations. A new observation
//! window can measure a toggle. It cannot stand in for a fresh game process.
use super::*;
use audit::number;
use serde::Deserialize;
use sha2::{Digest, Sha256};
use std::{collections::BTreeMap, io::Read, path::Component};

#[path = "study/collect.rs"]
pub(super) mod collect;
#[path = "study/estimates.rs"]
mod estimates;
#[cfg(test)]
#[path = "study/tests.rs"]
mod tests;

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Plan {
    environment: String,
    coverage_floor: f64,
    group: Vec<Group>,
}
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Group {
    name: String,
    route: String,
    renderer: String,
    source_size: [u32; 2],
    mode: Mode,
    unit: Unit,
    effect: Option<String>,
    save_sha256: Option<String>,
    #[serde(default = "minimum")]
    pairs: usize,
    control: Arm,
    trial: Arm,
}

fn minimum() -> usize {
    5
}

#[derive(Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
enum Mode {
    Passive,
    Markers,
}

#[derive(Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
enum Unit {
    Process,
    Window,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Arm {
    configuration: String,
    reports: String,
    capture: Option<String>,
    preview_paused: Option<bool>,
}

fn expand(base: &Path, pattern: &str, index: usize) -> Result<PathBuf> {
    if pattern.matches("{n}").count() != 1 || pattern.contains(':') || pattern.contains('\0') {
        return Err("Expected a relative JSON path containing one {n}".into());
    }
    let file = pattern.replace("{n}", &index.to_string());
    let path = Path::new(&file);
    if path.extension().is_none_or(|e| e != "json")
        || path
            .components()
            .any(|c| !matches!(c, Component::Normal(_)))
    {
        return Err(format!("Invalid relative JSON input {file}").into());
    }
    let mut file = base.to_owned();
    let mut parts = path.components().peekable();
    while let Some(part) = parts.next() {
        gatekit_game::project::component(part.as_os_str().to_str().ok_or("Invalid report name")?)?;
        file.push(part);
        if parts.peek().is_some() {
            gatekit_game::checked(&file)?;
        }
    }
    Ok(file)
}

#[derive(Default)]
struct Evidence {
    windows: BTreeMap<u64, u64>,
    sessions: BTreeMap<String, (u64, u64, String)>,
    processes: BTreeMap<(u64, u64), String>,
}

impl Evidence {
    fn record(&mut self, run: &Value) -> Result<()> {
        let (begin, end) = (number(run, "window_start")?, number(run, "window_end")?);
        if self
            .windows
            .range(..=end)
            .next_back()
            .is_some_and(|(_, last)| *last >= begin)
        {
            return Err("Overlapping or reused counter windows in this study".into());
        }
        self.windows.insert(begin, end);
        let id = &run["identity"];
        let (pid, created) = (number(id, "pid")?, number(id, "created_filetime")?);
        let label = id["session"].as_str().ok_or("Missing session")?.to_owned();
        let workspace = id["workspace"]
            .as_str()
            .ok_or("Missing workspace")?
            .to_owned();
        let launch = (pid, created, workspace);
        if self
            .sessions
            .insert(label.clone(), launch.clone())
            .is_some_and(|seen| seen != launch)
            || self
                .processes
                .insert((pid, created), label.clone())
                .is_some_and(|seen| seen != label)
        {
            return Err("Contradictory workspace, session or process lifetime".into());
        }
        Ok(())
    }
}

impl Group {
    fn validate(&self) -> Result<()> {
        if !(minimum()..=50).contains(&self.pairs)
            || self.name.trim().is_empty()
            || self.route.trim().is_empty()
            || self.source_size.contains(&0)
            || !matches!(self.renderer.as_str(), "dx11" | "vulkan")
            || self.control.configuration.trim() == self.trial.configuration.trim()
        {
            return Err("Expected a named route, size, renderer and 5..50 pairs of different configurations".into());
        }
        if let Some(name) = &self.effect
            && (self.unit != Unit::Process
                || name == "host" && self.mode != Mode::Passive
                || self.control.capture.is_some()
                || self.trial.capture.is_some()
                || self.control.preview_paused != self.trial.preview_paused
                || (name != "host" && !gatekit_sdk::valid_package_id(name)))
        {
            return Err(
                "A launch effect requires process pairs, an unchanged preview mode, no capture and either host (passive) or a package ID".into(),
            );
        }
        if self
            .save_sha256
            .as_ref()
            .is_some_and(|sha| !launch::digest(sha))
        {
            return Err("Expected a lowercase save archive SHA-256".into());
        }
        for arm in [&self.control, &self.trial] {
            if arm.configuration.trim().is_empty()
                || (self.mode == Mode::Markers) != arm.preview_paused.is_some()
            {
                return Err(
                    "Name each configuration. Specify preview_paused for marker runs only".into(),
                );
            }
        }
        Ok(())
    }

    fn verify_save(&self, data: &Value) -> Result<()> {
        let direct = data["launch"]["startup"]["save"].is_string();
        if let Some(expected) = &self.save_sha256 {
            if !direct || data["launch"]["save_sha256"] != *expected {
                return Err("The launch does not match the selected LSV digest".into());
            }
        } else if direct && self.effect.is_some() {
            return Err("Set save_sha256 to the LSV digest for direct loads".into());
        }
        Ok(())
    }

    fn verify(&self, arm: &Arm, data: &Value) -> Result<()> {
        self.verify_save(data)?;
        if data["identity"]["image"]["variant"] != self.renderer
            || data.get("frames").is_some() != (self.mode == Mode::Markers)
            || data["preview_pause_acknowledged"] != json!(arm.preview_paused)
            || self.mode == Mode::Markers
                && data["frames"]["generation_ids"]
                    .as_array()
                    .is_none_or(|ids| ids.len() != 1)
            || data["complete"] != true
        {
            return Err("Expected complete measurements matching the declared renderer, mode and preview state in one generation".into());
        }
        if data.get("activity").is_some() && arm.capture.is_none() {
            return Err(
                "Provide the capture paths for the workload recorded by performance".into(),
            );
        }
        Ok(())
    }

    fn read(
        &self,
        base: &Path,
        arm: &Arm,
        pixels: bool,
        plan_sha256: &str,
        evidence: &mut Evidence,
    ) -> Result<Vec<Value>> {
        let mut reports = Vec::new();
        for index in 1..=self.pairs {
            let path = expand(base, &arm.reports, index)?;
            let mut data = audit::inspect(&path, arm.capture.is_some())
                .map_err(|e| format!("{}: {e}", path.display()))?;
            self.verify(arm, &data)
                .map_err(|e| format!("{}: {e}", path.display()))?;
            if let Some(position) = data.get("study") {
                let order = (index - 1) * 2 + usize::from(std::ptr::eq(arm, &self.trial));
                if *position != collect::position(plan_sha256, self, order) {
                    return Err("Study plan or position changed after collection".into());
                }
            }
            evidence.record(&data)?;
            if let Some(pattern) = &arm.capture {
                let path = expand(base, pattern, index)?;
                let capture = replay::overhead::inspect(&path, None, pixels, false, Some(&data))
                    .map_err(|e| format!("{}: {e}", path.display()))?;
                if capture["source_size"] != json!(self.source_size) || capture["complete"] != true
                {
                    return Err(format!(
                        "{}: changed resolution or invalid samples",
                        path.display()
                    )
                    .into());
                }
                data["capture"] = capture;
                if let Some(f) = data.get_mut("frames").and_then(Value::as_object_mut) {
                    f.remove("rows");
                }
            }
            reports.push(data);
        }
        Ok(reports)
    }

    fn coverage(&self, run: &Value, pair: usize, arm: &str, floor: f64, gaps: &mut Vec<Value>) {
        for field in [
            "/window/counter_span_fraction",
            "/window/counter_sample_fraction",
            "/window/stable_poll_fraction",
            "/comparable_fraction",
            "/frames/cpu_comparable_fraction",
            "/frames/gpu_comparable_fraction",
        ] {
            if field.starts_with("/frames/") && self.mode == Mode::Passive {
                continue;
            }
            let fraction = run.pointer(field).and_then(Value::as_f64);
            if fraction.is_none_or(|v| v < floor) {
                gaps.push(json!({"pair":pair,"arm":arm,"metric":field,"fraction":fraction}));
            }
        }
    }

    fn overlap(&self, window: &Value, pair: usize, floor: f64, gaps: &mut Vec<Value>) {
        for key in ["updates_overlap_fraction", "callbacks_overlap_fraction"] {
            if key == "callbacks_overlap_fraction" && self.mode == Mode::Passive {
                continue;
            }
            let fraction = window[key].as_f64();
            if fraction.is_none_or(|v| v < floor) {
                gaps.push(json!({"pair":pair,"metric":key,"fraction":fraction}));
            }
        }
    }

    fn evaluate(&self, control: &[Value], trial: &[Value], floor: f64) -> Result<Value> {
        let paired = audit::compare(control, trial)?;
        let effect = self
            .effect
            .as_deref()
            .map(|name| launch::effect(name, control, trial))
            .transpose()?;
        let mut lives = BTreeSet::new();
        let mut gaps = Vec::new();
        let mut source = None;
        for (i, (a, b)) in control.iter().zip(trial).enumerate() {
            if self.unit == Unit::Window && a["identity"]["session"] != b["identity"]["session"] {
                return Err("A window pair must share a launch".into());
            }
            for (arm, run) in [("control", a), ("trial", b)] {
                let id = &run["identity"];
                if !lives.insert((number(id, "pid")?, number(id, "created_filetime")?))
                    && self.unit == Unit::Process
                {
                    return Err("A process pair cannot reuse any launch".into());
                }
                if let Some(c) = run.get("capture") {
                    let workload = json!([
                        c["renderer"],
                        c["kind"],
                        c["source_size"],
                        c["size"],
                        c["interval_ns"],
                        c["duration_ns"],
                        c["encoding"],
                        c["format"],
                        c["space"],
                        c["color"]
                    ]);
                    if source
                        .replace(workload.clone())
                        .is_some_and(|prior| prior != workload)
                    {
                        return Err("Changed capture workload, format or color transform".into());
                    }
                }
                self.coverage(run, i + 1, arm, floor, &mut gaps);
            }
            self.overlap(&paired["windows"][i], i + 1, floor, &mut gaps);
        }
        let eligible = gaps.is_empty();
        let estimates = eligible
            .then(|| estimates::compare(control, trial))
            .transpose()?;
        Ok(
            json!({"declared":self,"complete":eligible,"coverage_gaps":gaps,
            "launch_change":effect,"estimated_mean_per_update_ns":estimates,
            "distinct_processes":lives.len(),"independent_launch_pairs":if self.unit==Unit::Process && eligible{control.len()}else{0},
            "windows":paired["windows"],"differences":eligible.then(||{
                let mut metrics=paired.clone();
                metrics.as_object_mut().unwrap().remove("windows");
                metrics
            }),"control":summarize(control,eligible)?,"trial":summarize(trial,eligible)?}),
        )
    }
}

fn summarize(runs: &[Value], eligible: bool) -> Result<Value> {
    let mut summary = json!({"reports":runs});
    if !eligible || runs[0].get("capture").is_none() {
        return Ok(summary);
    }
    let captures = runs.iter().map(|r| &r["capture"]).collect::<Vec<_>>();
    let mut totals = json!({"runs":captures.len(),"workload":captures[0]["budget"]["workload"]});
    if captures[0]["measurement"]["kind"] == "markers" {
        let mut submitted = 0;
        let mut confirmed = 0;
        for capture in &captures {
            let deadline = &capture["measurement"]["copy_deadline"];
            submitted += number(deadline, "submitted")?;
            confirmed += number(deadline, "confirmed")?;
        }
        totals["copy_deadline"] = json!({
            "target_frames":2,"submitted":submitted,"confirmed":confirmed,
            "unknown":submitted-confirmed,
            "all_confirmed":(submitted>0 && confirmed==submitted).then_some(true)
        });
    }
    if captures[0]["kind"] == "shot" {
        let values = captures
            .iter()
            .map(|c| number(c, "total_us"))
            .collect::<Result<Vec<_>>>()?;
        totals["publication_us"] = quantiles(values);
        if totals["workload"] == "png-1080p" {
            totals["publication_target_met"] =
                json!(number(&totals["publication_us"], "p95")? <= 500_000);
        }
    } else {
        for key in ["requested", "sampled", "fresh", "missed", "encoded_frames"] {
            let mut sum = 0u64;
            for c in &captures {
                sum = sum
                    .checked_add(number(c, key)?)
                    .ok_or("Capture totals overflow")?;
            }
            totals[key] = json!(sum);
        }
        if !totals["workload"].is_null() {
            totals["every_fresh_target_met"] = json!(
                captures
                    .iter()
                    .all(|c| c["budget"]["fresh_target_met"] == true)
            );
        }
    }
    summary["captures"] = totals;
    Ok(summary)
}

fn read_plan(input: &mut fs::File) -> Result<(Plan, String)> {
    let mut text = String::new();
    input.read_to_string(&mut text)?;
    let plan: Plan = toml::from_str(&text)?;
    if !(1..=32).contains(&plan.group.len())
        || plan.environment.trim().is_empty()
        || !(plan.coverage_floor > 0.0 && plan.coverage_floor <= 1.0)
    {
        return Err("Expected environment, coverage_floor in (0,1] and 1..32 groups".into());
    }
    let mut names = BTreeSet::new();
    for group in &plan.group {
        group.validate()?;
        if !names.insert(&group.name) {
            return Err("Duplicate study group name".into());
        }
    }
    Ok((plan, format!("{:x}", Sha256::digest(text))))
}

pub(crate) fn run(path: &Path, pixels: bool) -> Result<Value> {
    let (plan, sha256) = read_plan(&mut replay::open(path, 128 * 1024)?)?;
    let root = path.canonicalize()?;
    let base = root.parent().ok_or("Missing plan directory")?;
    let mut groups = BTreeMap::new();
    let mut evidence = Evidence::default();
    for group in &plan.group {
        let control = group.read(base, &group.control, pixels, &sha256, &mut evidence)?;
        let trial = group.read(base, &group.trial, pixels, &sha256, &mut evidence)?;
        let result = group
            .evaluate(&control, &trial, plan.coverage_floor)
            .map_err(|e| format!("Group {}: {e}", group.name))?;
        groups.insert(&group.name, result);
    }
    Ok(
        json!({"environment":plan.environment,"coverage_floor":plan.coverage_floor,"plan_sha256":sha256,
        "complete":groups.values().all(|g|g["complete"]==true),"groups":groups,
        "distinct_processes":evidence.processes.len(),"measured_windows":evidence.windows.len()}),
    )
}
