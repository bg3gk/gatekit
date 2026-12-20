//! Align observations using the captured counter, never file times or
//! delivery order. Bracketing an observation cannot establish visibility.
use super::*;
use gatekit_game::inspector::Identity;
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;

#[cfg(feature = "frame-research")]
#[path = "edge.rs"]
pub(crate) mod edge;

#[derive(clap::Args)]
pub(crate) struct Options {
    /// Timed renderer series with scheduler records.
    manifest: PathBuf,
    /// Saved gatekit-dev replies containing one or more results snapshots.
    results: PathBuf,
    /// Select one exact event name, for example Drawn or mark.
    #[arg(long)]
    event: Option<String>,
    /// Decode all numbered lossless files and check their dimensions and sizes.
    #[arg(long)]
    pixels: bool,
    /// Match sampled presentations to a simultaneous performance --frames report.
    #[cfg(feature = "frame-research")]
    #[arg(long)]
    timing: Option<PathBuf>,
    /// Decode the PNGs and require the first recorded callback after every selected event.
    #[cfg(feature = "frame-research")]
    #[arg(long, requires = "timing")]
    require_first: bool,
}

fn number(v: &Value, key: &str) -> Result<u64> {
    v[key]
        .as_u64()
        .ok_or_else(|| format!("Missing unsigned {key}").into())
}

trait Binding {
    fn confirm(&self, id: &Identity) -> Result<()>;
}

impl Binding for Series {
    fn confirm(&self, id: &Identity) -> Result<()> {
        let s = self;
        if id.pid != s.pid
            || id.renderer != s.renderer
            || id.build != gatekit_game::player::BUILD
            || id.session.len() != 32
            || !id.session.bytes().all(|b| b.is_ascii_hexdigit())
            || id.profile.is_empty()
            || !s.session.starts_with("gatekit-run-")
        {
            return Err("Different profile, renderer, process or build".into());
        }
        for sample in &s.frames {
            let c = &sample.color;
            if c.process_creation_filetime != id.created
                || !c.image_sha256.eq_ignore_ascii_case(&id.image)
                || c.meta["player_session"] != id.session
                || c.meta["profile_id"] != id.profile
                || c.source_qpc_100ns > i64::MAX as u64
            {
                return Err(
                    "Missing or mismatched Player, profile, process lifetime or image on a sample"
                        .into(),
                );
            }
        }
        Ok(())
    }
}

#[derive(Default)]
struct Events {
    id: Option<Identity>,
    by_sequence: BTreeMap<u64, Value>,
    snapshots: usize,
    repeated: usize,
    errors: usize,
    dropped: u64,
    latest: u64,
}
impl Events {
    fn read(path: &Path, source: &impl Binding) -> Result<(Self, String)> {
        let mut bytes = Vec::new();
        open(path, 16 << 20)?.read_to_end(&mut bytes)?;
        let mut events = Self::default();
        for line in bytes
            .split(|&b| b == b'\n')
            .filter(|r| !r.iter().all(u8::is_ascii_whitespace))
        {
            if line.len() > 65536 {
                return Err("Developer reply exceeds the inspector limit".into());
            }
            events.line(source, serde_json::from_slice(line)?)?;
        }
        Ok((events, format!("{:x}", Sha256::digest(&bytes))))
    }
    fn identify(&mut self, s: &impl Binding, input: &Value) -> Result<()> {
        let binding_id: Identity = serde_json::from_value(input.clone())?;
        if self.id.as_ref().is_some_and(|id| *id != binding_id) {
            return Err("Mixed developer sessions".into());
        }
        if self.id.is_none() {
            s.confirm(&binding_id)?;
            self.id = Some(binding_id);
        }
        Ok(())
    }
    fn line(&mut self, s: &impl Binding, reply: Value) -> Result<()> {
        if reply.get("offline").is_some() {
            return Err("Offline replay has no live capture clock".into());
        }
        if reply.get("error").is_some() {
            self.errors += 1;
        }
        let data = reply.get("result").unwrap_or(&reply);
        if let Some(connected) = data.get("connected") {
            self.identify(s, connected)?;
        }
        let Some(records) = data.get("events") else {
            return Ok(());
        };
        self.identify(s, &data["identity"])?;
        let records = records.as_array().ok_or("Missing results array")?;
        let dropped = number(data, "dropped")?;
        let latest = number(data, "sequence")?;
        if records.len() > 16 || dropped < self.dropped || latest < self.latest {
            return Err("Invalid developer results order or count".into());
        }
        self.latest = latest;
        self.dropped = dropped;
        self.snapshots += 1;
        let mut previous = 0;
        for event in records {
            let sequence = number(event, "sequence")?;
            let token = event["token"].as_str().ok_or("Missing observation token")?;
            if !token.is_empty()
                && !token.split_once(':').is_some_and(|(session, serial)| {
                    data["identity"]["session"] == session
                        && serial.parse::<u64>().is_ok_and(|v| v > 0 && v < sequence)
                })
            {
                return Err("Observation belongs to a different session or future object".into());
            }
            if sequence <= previous
                || sequence > latest
                || !event["world"].is_u64()
                || !event["equipmentWorld"].is_u64()
                || number(event, "thread")? == 0
                || event["event"]
                    .as_str()
                    .is_none_or(|v| v.is_empty() || v.len() > 128)
                || !(1..=i64::MAX as u64).contains(&number(event, "qpc_100ns")?)
            {
                return Err("Invalid observation counter, sequence or thread".into());
            }
            previous = sequence;
            if let Some(prior) = self.by_sequence.get(&sequence) {
                if prior != event {
                    return Err("Contradictory copies of a developer observation".into());
                }
                self.repeated += 1;
            } else {
                if self.by_sequence.len() >= 4096 {
                    return Err("More than 4096 observations".into());
                }
                self.by_sequence.insert(sequence, event.clone());
            }
        }
        Ok(())
    }
}

struct Callback {
    entry: u64,
    forward: u64,
    returned: u64,
    frame: u64,
    sample: Option<usize>,
}

#[derive(Default)]
pub(super) struct Callbacks {
    calls: Vec<Callback>,
    overlap: usize,
    sha: Option<String>,
}

#[cfg(any(test, feature = "frame-research"))]
fn same_workspace(left: &str, right: &str) -> bool {
    // Capture serializes a pinned path. The lab may have opened the same
    // drive path without the extended prefix. Do not resolve files offline.
    fn disk_path(value: &str) -> &Path {
        let path = Path::new(value.strip_prefix(r"\\?\").unwrap_or(value));
        if matches!(path.components().next(),Some(std::path::Component::Prefix(p)) if matches!(p.kind(),std::path::Prefix::Disk(_)))
            && path.is_absolute()
        {
            path
        } else {
            Path::new(value)
        }
    }
    disk_path(left) == disk_path(right)
}

#[cfg(any(test, feature = "frame-research"))]
pub(super) fn match_launch(
    report: &Value,
    pid: u32,
    session: &str,
    renderer: &str,
    base: &Source,
) -> Result<()> {
    let id = &report["identity"];
    if id["pid"] != pid
        || id["created_filetime"] != base.process_creation_filetime
        || id["session"] != session
        || id["image"]["variant"] != renderer
        || id["image"]["sha256"] != base.image_sha256
        || !id["workspace"]
            .as_str()
            .is_some_and(|v| same_workspace(v, &base.profile))
    {
        return Err("Different capture workspace, renderer, launch or image".into());
    }
    Ok(())
}

impl Callbacks {
    #[cfg(any(test, feature = "frame-research"))]
    fn verified(report: &Value, s: &Series) -> Result<Self> {
        match_launch(report, s.pid, &s.session, &s.renderer, &s.frames[0].color)?;
        Self::matching(
            report,
            &s.frames.iter().map(|f| &f.color).collect::<Vec<_>>(),
        )
    }

    #[cfg(any(test, feature = "frame-research"))]
    fn matching(report: &Value, samples: &[&Source]) -> Result<Self> {
        let base = samples[0];
        if report["frames"]["complete"] != true {
            return Err("Expected complete marker coverage from this launch and workspace".into());
        }
        let mut callbacks = Self {
            sha: report["sha256"].as_str().map(str::to_owned),
            ..Default::default()
        };
        let rows: Vec<[u64; 8]> = serde_json::from_value(report["frames"]["rows"].clone())?;
        let mut prior = None;
        let mut ended = false;
        for row in rows {
            if row[0] != 1 {
                continue;
            }
            if row[2] != base.surface_generation {
                ended |= prior.is_some();
                continue;
            }
            let frame = row[3];
            if ended
                || row[7] & 2 == 0
                || prior
                    .is_some_and(|(f, t): (u64, u64)| f.checked_add(1) != Some(frame) || row[4] < t)
            {
                return Err("Nonconsecutive presentation callbacks".into());
            }
            let sample = samples.binary_search_by_key(&frame, |p| p.frame).ok();
            if let Some(i) = sample {
                let qpc = samples[i].source_qpc_100ns;
                if row[7] & 1 == 0 || !(row[4]..=row[5]).contains(&qpc) {
                    return Err("Sample time outside the marked capture callback".into());
                }
                callbacks.overlap += 1;
            }
            callbacks.calls.push(Callback {
                entry: row[4],
                forward: row[5],
                returned: row[6],
                frame,
                sample: sample.map(|i| i + 1),
            });
            prior = Some((frame, row[6]));
        }
        if callbacks.overlap == 0 {
            return Err("No sampled frame in this marker window".into());
        }
        Ok(callbacks)
    }
    #[cfg(feature = "frame-research")]
    pub(super) fn sampled_costs(report: &Value, samples: &[&Source]) -> Result<Value> {
        let callbacks = Self::matching(report, samples)?;
        if callbacks.overlap != samples.len() {
            return Err("Timing window does not contain every sampled presentation".into());
        }
        let costs = callbacks
            .calls
            .iter()
            .filter(|c| c.sample.is_some())
            .map(|c| (c.forward - c.entry) * 100)
            .collect();
        Ok(crate::performance::quantiles(costs))
    }
    fn next(&self, t: u64) -> Value {
        let Some(first) = self.calls.first() else {
            return Value::Null;
        };
        if t < first.forward || t > self.calls.last().unwrap().forward {
            return json!({"position":"outside"});
        }
        let index = self.calls.partition_point(|row| row.forward < t);
        let Callback {
            forward: time,
            frame,
            sample,
            ..
        } = self.calls[index];
        json!({"position":if time==t{"same_counter"}else{"later"},
            "frame":frame,"sample":sample,"forward_qpc_100ns":time,"delta_100ns":time-t})
    }

    // Require adjacent successful callbacks on both sides of an event.
    // A callback can span the event even when forwarding occurs later.
    fn first(&self, t: u64, event: &Value, boundaries: &BTreeMap<u64, Vec<&Value>>) -> Value {
        let i = self.calls.partition_point(|row| row.entry < t);
        let left = i.checked_sub(1).map(|index| &self.calls[index]);
        let right = self.calls.get(i);
        if right.is_some_and(|r| r.entry == t)
            || left.is_some_and(|r| r.forward == t || r.returned == t)
        {
            return json!({"status":"same_counter"});
        }
        if let Some(row) = left
            && row.returned > t
        {
            return json!({"status":"inside_callback","frame":row.frame});
        }
        let (Some(prev), Some(candidate)) = (left, right) else {
            return json!({"status":"outside_window"});
        };
        let token = event["token"].as_str().unwrap_or_default();
        let mut status = if candidate.sample.is_some() {
            "matched"
        } else {
            "missing_sample"
        };
        if matches!(event["event"].as_str(), Some("Drawn" | "Sheathed"))
            && (token.is_empty() || event["equipmentWorld"].as_u64().is_none_or(|g| g == 0))
        {
            status = "missing_instance";
        }
        for change in boundaries
            .range(t..=candidate.entry)
            .flat_map(|(_, batch)| batch)
        {
            if change["sequence"] == event["sequence"] {
                continue;
            }
            match change["event"].as_str() {
                Some("world" | "equipmentWorld")
                    if change["world"] != event["world"]
                        || change["equipmentWorld"] != event["equipmentWorld"] =>
                {
                    status = "world_changed";
                    break;
                }
                Some("replaced" | "retired") if !token.is_empty() && change["token"] == token => {
                    status = "instance_retired";
                    break;
                }
                _ => {}
            }
        }
        json!({"status":status,"frame":candidate.frame,"sample":candidate.sample,
            "previous_return_qpc_100ns":prev.returned,"entry_qpc_100ns":candidate.entry,
            "delta_100ns":candidate.entry-t})
    }
}

fn align(
    s: &Series,
    schedule: &Value,
    events: &Events,
    filter: Option<&str>,
    callbacks: &Callbacks,
) -> Result<Value> {
    if schedule["complete"] != true || schedule["schedule"] != "recorded" {
        return Err("Correlation needs distinct frame IDs and recorded deadlines".into());
    }
    let mut selected = Vec::new();
    let (mut bracketed, mut ties, mut reorders) = (0, 0, 0);
    let mut boundaries = BTreeMap::<u64, Vec<&Value>>::new();
    let mut matched = 0usize;
    for row in events.by_sequence.values() {
        if matches!(
            row["event"].as_str(),
            Some("world" | "equipmentWorld" | "replaced" | "retired")
        ) {
            boundaries
                .entry(number(row, "qpc_100ns")?)
                .or_default()
                .push(row);
        }
    }
    let mut previous = 0;
    for (&seq, row) in &events.by_sequence {
        let time = number(row, "qpc_100ns")?;
        reorders += usize::from(time < previous);
        previous = time;
        if filter.is_some_and(|event| row["event"] != event) {
            continue;
        }
        let i = s
            .frames
            .partition_point(|sample| sample.color.source_qpc_100ns < time);
        let tie = s
            .frames
            .get(i)
            .is_some_and(|sample| sample.color.source_qpc_100ns == time);
        let sample = |n: usize| -> Option<Value> {
            let observed = &s.frames.get(n)?.color;
            let position = &schedule["positions"][n];
            Some(
                json!({"sample":n+1,"frame":observed.frame,"slot":position["slot"],
                "source_qpc_100ns":observed.source_qpc_100ns,
                "delta_100ns":observed.source_qpc_100ns as i64-time as i64}),
            )
        };
        let left = i.checked_sub(1).and_then(sample);
        let right = sample(i + usize::from(tie));
        let kind = if tie {
            ties += 1;
            "same_counter"
        } else if left.is_none() {
            "before_first"
        } else if right.is_none() {
            "after_last"
        } else {
            bracketed += 1;
            "bracketed"
        };
        let mut entry = json!({"sequence":seq,"event":row["event"],"token":row["token"],
            "qpc_100ns":time,"thread":row["thread"],"world":row["world"],"equipment_world":row["equipmentWorld"],
            "position":kind,"before":left,"coincident":if tie {sample(i)}else{None},"after":right});
        if row["event"] == "mark" {
            entry["label"] = row["details"]["label"].clone();
        }
        for key in ["tick", "frame"] {
            if let Some(id) = row.get(key) {
                entry[format!("event_{key}")] = id.clone();
            }
        }
        if kind == "bracketed" {
            entry["unsampled_frame_ids"] =
                json!(s.frames[i].color.frame - s.frames[i - 1].color.frame - 1);
            entry["missed_slots"] = json!(
                number(&schedule["positions"][i], "slot")?
                    - number(&schedule["positions"][i - 1], "slot")?
                    - 1
            );
        }
        if !callbacks.calls.is_empty() {
            entry["callback_at_or_after"] = callbacks.next(time);
            entry["first_eligible"] = callbacks.first(time, row, &boundaries);
            matched += usize::from(entry["first_eligible"]["status"] == "matched");
        }
        selected.push(entry);
    }
    if selected.is_empty() {
        return Err("No matching events in live results snapshots".into());
    }
    Ok(
        json!({"scope":"counter order only","identity":events.id,"launch_session":s.session,
        "surface_generation":s.frames[0].color.surface_generation,"samples":s.count,
        "missed_slots":schedule["missing_slots"],"observed_events":events.by_sequence.len(),
        "selected":selected.len(),"bracketed":bracketed,"same_counter":ties,"measurements":selected,
        "snapshots":events.snapshots,"repeated_observations":events.repeated,"command_errors":events.errors,
        "qpc_reorders":reorders,"dropped":events.dropped,"latest_sequence":events.latest,
        "timing_sha256":callbacks.sha,"matching_markers":callbacks.overlap,
        "first_eligible_matches":(!callbacks.calls.is_empty()).then_some(matched)}),
    )
}

pub(crate) fn run(opts: Options) -> Result<Value> {
    let (series, manifest) = read_series(&opts.manifest)?;
    let checked = cadence::audit(&series, None)?;
    let (events, developer_sha) = Events::read(&opts.results, &series)?;
    #[cfg(feature = "frame-research")]
    let calls = if let Some(path) = opts.timing {
        Callbacks::verified(&crate::performance::audit::inspect(&path, true)?, &series)?
    } else {
        Callbacks::default()
    };
    #[cfg(not(feature = "frame-research"))]
    let calls = Callbacks::default();
    let mut report = align(&series, &checked, &events, opts.event.as_deref(), &calls)?;
    report["manifest_sha256"] = json!(format!("{:x}", Sha256::digest(&manifest)));
    report["developer_sha256"] = json!(developer_sha);
    #[cfg(feature = "frame-research")]
    let require_first = opts.require_first;
    #[cfg(not(feature = "frame-research"))]
    let require_first = false;
    if opts.pixels || require_first {
        report["pixels"] = cadence::content(
            &series,
            opts.manifest.parent().ok_or("Missing PNG directory")?,
        )?;
    }
    if require_first {
        report["complete"] = json!(report["first_eligible_matches"] == report["selected"]);
    }
    Ok(report)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn source() -> Result<(Series, Value)> {
        let mut s = cadence::tests::fixture()?;
        s.session = "gatekit-run-33-111".into();
        let id = json!({"pid":42,"created":100,"session":"12".repeat(16),"profile":"ab-cd",
            "renderer":"vulkan","image":"ab".repeat(32),"build":gatekit_game::player::BUILD});
        for sample in &mut s.frames {
            sample.color.session = s.session.clone();
            sample.color.meta["player_session"] = id["session"].clone();
            sample.color.meta["profile_id"] = id["profile"].clone();
        }
        s.frames[1].color.frame = 3;
        Ok((s, id))
    }
    fn series_row(id: &Value, times: &[u64]) -> Value {
        let events: Vec<_> = times
            .iter()
            .enumerate()
            .map(|(i, q)| {
                json!({"qpc_100ns":q,"thread":30,"token":"","world":1,"equipmentWorld":3,
            "sequence":i+1,"event":"mark","details":{"label":format!("item {i}")}})
            })
            .collect();
        json!({"result":{"identity":id,"events":events,"sequence":events.len(),"dropped":2}})
    }

    #[test]
    fn live_replies_and_numbered_pngs_use_the_same_recorded_series() -> Result<()> {
        let root = env::current_exe()?.parent().unwrap().canonicalize()?;
        let path = root.join(format!("correlate-{}", std::process::id()));
        fs::create_dir(&path)?;
        let dir = Scratch(path);
        let (mut s, id) = source()?;
        let manifest = dir.0.join("manifest.json");
        let results = dir.0.join("observations.jsonl");
        s.frame_bytes = 0;
        for (index, sample) in s.frames.iter().enumerate() {
            let file = dir.0.join(&sample.file);
            let image = RgbImage::from_pixel(
                sample.width,
                sample.height,
                image::Rgb([0, index as u8, 100]),
            );
            image.save(&file)?;
            s.frame_bytes += fs::metadata(file)?.len();
        }
        fs::write(&manifest, serde_json::to_vec(&s)?)?;
        let event = series_row(&id, &[s.frames[0].color.source_qpc_100ns + 1]);
        let session = json!({"result":{"connected":id}});
        fs::write(&results, format!("{session}\r\n{event}\r\n{event}\r\n"))?;
        let options = |pixels| Options {
            manifest: manifest.clone(),
            results: results.clone(),
            pixels,
            event: Some("mark".into()),
            #[cfg(feature = "frame-research")]
            timing: None,
            #[cfg(feature = "frame-research")]
            require_first: false,
        };
        let report = run(options(true))?;
        assert_eq!(report["pixels"]["unique_rgb"], 2);
        assert_eq!(report["measurements"][0]["label"], "item 0");
        assert_eq!(report["bracketed"], 1);
        assert_eq!(report["repeated_observations"], 1);
        fs::remove_file(dir.0.join("000002.png"))?;
        assert!(run(options(true)).is_err());
        assert!(run(options(false))?.get("pixels").is_none());
        Ok(())
    }
    #[test]
    fn ties_drops_and_early_or_late_events_are_not_matches() -> Result<()> {
        let (s, id) = source()?;
        let schedule = cadence::audit(&s, None)?;
        let a = s.frames[0].color.source_qpc_100ns;
        let b = s.frames[1].color.source_qpc_100ns;
        let mut events = Events::default();
        events.line(&s, json!({"result":{"connected":id}}))?;
        let log = series_row(&id, &[a - 1, a, a + 1, b + 1, b]);
        events.line(&s, log.clone())?;
        events.line(&s, log)?;
        let report = align(&s, &schedule, &events, Some("mark"), &Callbacks::default())?;
        assert_eq!(report["bracketed"], 1);
        assert_eq!(report["repeated_observations"], 5);
        assert_eq!(report["qpc_reorders"], 1);
        assert_eq!(report["dropped"], 2);
        let rows = &report["measurements"];
        assert_eq!(rows[0]["position"], "before_first");
        assert_eq!(rows[1]["position"], "same_counter");
        assert_eq!(rows[2]["unsampled_frame_ids"], 1);
        assert_eq!(rows[2]["missed_slots"], 1);
        assert_eq!(rows[2]["before"]["delta_100ns"], -1);
        assert_eq!(rows[3]["position"], "after_last");
        assert_eq!(rows[4]["coincident"]["sample"], 2);
        assert!(align(&s, &schedule, &events, Some("Drawn"), &Callbacks::default()).is_err());
        Ok(())
    }
    #[test]
    fn selected_profile_lifetime_and_observations_must_match() -> Result<()> {
        let (mut s, id) = source()?;
        for (field, foreign) in [
            ("pid", json!(44)),
            ("created", json!(44)),
            ("profile", json!("ef-ab")),
            ("renderer", json!("dx11")),
            ("image", json!("ff".repeat(32))),
            ("session", json!("de".repeat(16))),
            ("build", json!(77)),
        ] {
            let mut altered = id.clone();
            altered[field] = foreign;
            assert!(
                Events::default()
                    .line(&s, series_row(&altered, &[12]))
                    .is_err(),
                "{field}"
            );
        }
        let mut events = Events::default();
        assert!(events.line(&s, json!({"offline":true})).is_err());
        assert!(events.line(&s, series_row(&id, &[0])).is_err());
        let mut foreign = series_row(&id, &[5, 6]);
        foreign["result"]["events"][1]["token"] = json!(format!("{}:1", "fe".repeat(16)));
        assert!(Events::default().line(&s, foreign).is_err());
        events.line(&s, series_row(&id, &[5]))?;
        assert!(events.line(&s, series_row(&id, &[6])).is_err());
        s.frames[1].color.meta["profile_id"] = json!("wrong");
        assert!(Events::default().line(&s, series_row(&id, &[7])).is_err());
        Ok(())
    }
    #[test]
    fn pinned_drive_spelling_is_equivalent_without_matching_other_profiles() {
        let path = r"\\?\E:\lab\ProfileA\GameView\Workspace";
        assert!(same_workspace(path, "E:/lab/ProfileA/GameView/Workspace"));
        assert!(!same_workspace(path, "E:/lab/ProfileB/GameView/Workspace"));
        assert!(!same_workspace(
            path,
            "E:/lab/ProfileB/../ProfileA/GameView/Workspace"
        ));
    }
    #[test]
    fn markers_distinguish_a_later_uncaptured_callback_from_a_later_image() -> Result<()> {
        let (s, _) = source()?;
        let a = s.frames[0].color.source_qpc_100ns;
        let b = s.frames[1].color.source_qpc_100ns;
        let mut raw = json!({"identity":{"pid":42,"created_filetime":100,"session":s.session,"workspace":"test",
            "image":{"variant":"vulkan","sha256":"ab".repeat(32)}},
            "frames":{"complete":true,"rows":[[1,2,3,1,a-1,a+1,a+2,3],[1,2,3,2,a+4,a+5,a+6,2],
                [1,2,3,3,b-1,b+1,b+2,3]]}});
        let calls = Callbacks::verified(&raw, &s)?;
        assert_eq!(calls.overlap, 2);
        assert_eq!(calls.next(a + 2)["frame"], 2);
        assert!(calls.next(a + 2)["sample"].is_null());
        assert_eq!(calls.next(a + 5)["position"], "same_counter");
        assert_eq!(calls.next(a + 7)["sample"], 2);
        assert_eq!(calls.next(b + 2)["position"], "outside");
        let event =
            json!({"sequence":42,"event":"Drawn","token":"item","world":1,"equipmentWorld":3});
        let mut boundaries = BTreeMap::new();
        for (time, status) in [
            (a - 2, "outside_window"),
            (a - 1, "same_counter"),
            (a, "inside_callback"),
            (a + 1, "same_counter"),
            (a + 2, "same_counter"),
            (a + 3, "missing_sample"),
            (a + 7, "matched"),
            (b + 3, "outside_window"),
        ] {
            assert_eq!(calls.first(time, &event, &boundaries)["status"], status);
        }
        let changed = json!({"sequence":43,"event":"retired","token":"item"});
        boundaries.insert(a + 8, vec![&changed]);
        assert_eq!(
            calls.first(a + 7, &event, &boundaries)["status"],
            "instance_retired"
        );
        let world = json!({"sequence":44,"event":"world","world":2,"equipmentWorld":3});
        boundaries.insert(a + 8, vec![&world]);
        assert_eq!(
            calls.first(a + 7, &event, &boundaries)["status"],
            "world_changed"
        );
        raw["frames"]["rows"][1][2] = json!(4);
        assert!(Callbacks::verified(&raw, &s).is_err());
        raw["frames"]["rows"][1][2] = json!(3);
        raw["frames"]["rows"][2][4] = json!(b + 1);
        assert!(Callbacks::verified(&raw, &s).is_err());
        Ok(())
    }
}
