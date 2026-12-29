//! Bounded, read-only observation of one pinned game process.
//! Observe the application clock separately from the OS counters.
use super::*;
use gatekit_game::{Target, capture::counter_time};
use gatekit_tadpole::memory::Process;
use serde::Serialize;
use std::{
    collections::BTreeSet,
    os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle},
    ptr::null,
    time::Instant,
};
use windows_sys::Win32::{
    Foundation::{FILETIME, HANDLE, WAIT_OBJECT_0, WAIT_TIMEOUT},
    System::{
        ProcessStatus::{K32GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS_EX},
        Threading::*,
    },
};

#[path = "performance/audit.rs"]
pub(super) mod audit;
#[path = "performance/frames.rs"]
mod frames;
pub(crate) use frames::copy_deadline;
#[path = "performance/gpu.rs"]
mod gpu;
#[path = "performance/launch.rs"]
mod launch;
#[path = "performance/study.rs"]
pub(super) mod study;
#[path = "performance/workload.rs"]
mod workload;

#[derive(clap::Args)]
pub(super) struct Options {
    /// Exact private GameView/Workspace, containing Sessions and Game/bin.
    workspace: PathBuf,
    session: String,
    pid: u32,
    /// Bounded sampling window after opening and checking the process.
    #[arg(long,default_value_t=5000,value_parser=clap::value_parser!(u32).range(250..=60000))]
    duration_ms: u32,
    /// Application clock sample period. OS counters use separate 250 ms intervals.
    #[arg(long,default_value_t=4,value_parser=clap::value_parser!(u32).range(2..=100))]
    period_ms: u32,
    /// Require a Player launched with --frame-timing or --develop. Submit GPU timestamps.
    #[arg(long)]
    frames: bool,
    /// Suspend periodic incident previews only for this acknowledged timing lease.
    #[arg(long, requires = "frames")]
    pause_preview: bool,
    /// Bind this window to a verified Manager activation and its ordered package graph.
    #[arg(long)]
    launch_evidence: bool,
    /// Publish the next verified process observation for a planned launch effect.
    #[arg(long, requires = "group", conflicts_with = "capture_workload")]
    study: Option<PathBuf>,
    /// Named effect group in the plan. The control launch comes first.
    #[arg(long, requires = "study")]
    group: Option<String>,
    #[command(flatten)]
    capture: workload::Options,
}

fn tadpole_error(e: Box<dyn std::error::Error + Send + Sync>) -> io::Error {
    io::Error::other(e)
}

const CLOCK_SIZE: usize = 20;

// Inspect only the selected clock in the portable stream. No index or writable
// catalog is required for an offline performance report.
fn clock_image(input: impl io::BufRead, renderer: &str) -> Result<(u32, Value)> {
    use sha2::{Digest, Sha256};
    let mut lines = input.lines();
    let header = lines
        .next()
        .transpose()?
        .ok_or("Empty Candlekeep catalog")?;
    if header != r#"{"format":"candlekeep-portable"}"# {
        return Err("Unsupported Candlekeep catalog".into());
    }
    let mut hash = Sha256::new();
    hash.update(header);
    hash.update(b"\n");
    let mut image: Option<Value> = None;
    let mut symbol: Option<u64> = None;
    let mut rva: Option<u32> = None;
    let mut observed = false;
    for (count, line) in lines.by_ref().enumerate() {
        let line = line?;
        let mut row: Value = serde_json::from_str(&line)?;
        let Some(table) = row["table"].as_str() else {
            if row["records"] != count
                || row["sha256"] != format!("{:x}", hash.finalize())
                || lines.next().is_some()
            {
                return Err("Corrupt Candlekeep catalog".into());
            }
            let image = image.ok_or("Missing measured image")?;
            let rva = rva.ok_or("Missing reviewed clock binding")?;
            if !observed
                || u64::from(rva) + CLOCK_SIZE as u64
                    > image["image_size"].as_u64().ok_or("Missing image size")?
            {
                return Err("Missing clock evidence or clock outside image".into());
            }
            return Ok((rva, image));
        };
        hash.update(line);
        hash.update(b"\n");
        match table {
            "image"
                if row["product"] == "bg3"
                    && row["build"] == gatekit_session::BUILD_TEXT
                    && row["variant"] == renderer =>
            {
                row.as_object_mut().unwrap().remove("table");
                if image.replace(row).is_some() {
                    return Err("Ambiguous clock image".into());
                }
            }
            "symbol" if row["kind"] == "global" && row["name"] == "Application.UpdateClock" => {
                if symbol
                    .replace(row["id"].as_u64().ok_or("Missing clock identity")?)
                    .is_some()
                {
                    return Err("Ambiguous clock symbol".into());
                }
            }
            "binding" | "binding_evidence"
                if symbol.is_some_and(|id| row["symbol"] == id)
                    && image.as_ref().is_some_and(|i| row["image"] == i["sha256"]) =>
            {
                let address = u32::try_from(row["rva"].as_u64().ok_or("Missing clock address")?)?;
                if table == "binding" {
                    if row["method"] != "reviewed" || rva.replace(address).is_some() {
                        return Err("Unreviewed or ambiguous clock binding".into());
                    }
                } else if rva == Some(address)
                    && row["text"].as_str().is_some_and(|s| !s.trim().is_empty())
                {
                    observed = true;
                }
            }
            _ => {}
        }
    }
    Err("Missing Candlekeep catalog summary".into())
}

pub(super) fn image(renderer: &str) -> Result<(u32, Value)> {
    type Cache = std::sync::OnceLock<std::result::Result<(u32, Value), String>>;
    static DX: Cache = Cache::new();
    static VK: Cache = Cache::new();
    let cache = match renderer {
        "dx11" => &DX,
        "vulkan" => &VK,
        _ => return Err("Unsupported renderer".into()),
    };
    let read = || -> Result<_> {
        let path = env::var_os("GATEKIT_CANDLEKEEP_DATA")
            .map(PathBuf::from)
            .unwrap_or_else(|| Path::new(ROOT).join("crates/candlekeep/data"))
            .join("catalog.jsonl");
        let file = fs::File::open(&path).map_err(|e| format!("{}: {e}", path.display()))?;
        clock_image(io::BufReader::new(file), renderer)
    };
    cache
        .get_or_init(|| read().map_err(|e| e.to_string()))
        .clone()
        .map_err(Into::into)
}

pub(super) fn location(renderer: &str, digest: &str) -> Result<(Value, u32)> {
    let (rva, image) = image(renderer)?;
    if image["sha256"] != digest {
        return Err("Image is outside the observed clock scope".into());
    }
    Ok((image, rva))
}

#[derive(Debug, serde::Deserialize, Serialize, PartialEq, Clone, Copy)]
struct Clock {
    seconds: f64,
    delta: f32,
    counter: u32,
}

fn clock(bytes: &[u8]) -> Option<Clock> {
    if bytes.len() != CLOCK_SIZE {
        return None;
    }
    let seconds = f64::from_le_bytes(bytes[..8].try_into().ok()?);
    let delta = f32::from_le_bytes(bytes[8..12].try_into().ok()?);
    let counter = u32::from_le_bytes(bytes[16..].try_into().ok()?);
    (seconds.is_finite() && seconds >= 0.0 && delta.is_finite() && delta > 0.0).then_some(Clock {
        seconds,
        delta,
        counter,
    })
}

fn owned(raw: HANDLE) -> io::Result<OwnedHandle> {
    if raw.is_null() {
        return Err(io::Error::last_os_error());
    }
    Ok(unsafe { OwnedHandle::from_raw_handle(raw) })
}
fn timer() -> io::Result<OwnedHandle> {
    owned(unsafe {
        CreateWaitableTimerExW(
            null(),
            null(),
            CREATE_WAITABLE_TIMER_HIGH_RESOLUTION,
            TIMER_ALL_ACCESS,
        )
    })
}
fn wait(timer: &OwnedHandle, process: HANDLE, until: i64) -> Result<()> {
    let due = counter_time()? - until;
    if due >= 0 {
        return Ok(());
    }
    let handles = [process, timer.as_raw_handle()];
    unsafe {
        if SetWaitableTimer(handles[1], &due, 0, None, null(), 0) == 0 {
            return Err(io::Error::last_os_error().into());
        }
        match WaitForMultipleObjects(2, handles.as_ptr(), 0, INFINITE) {
            WAIT_OBJECT_0 => Err("Renderer exited during measurement".into()),
            n if n == WAIT_OBJECT_0 + 1 => Ok(()),
            _ => Err(io::Error::last_os_error().into()),
        }
    }
}

fn cpu(process: HANDLE) -> io::Result<(u64, u64)> {
    let [mut created, mut exit, mut kernel, mut user] = [FILETIME::default(); 4];
    if unsafe { GetProcessTimes(process, &mut created, &mut exit, &mut kernel, &mut user) } == 0 {
        return Err(io::Error::last_os_error());
    }
    let ticks = |t: FILETIME| u64::from(t.dwHighDateTime) << 32 | u64::from(t.dwLowDateTime);
    Ok((ticks(created), ticks(kernel) + ticks(user)))
}

#[derive(Serialize, serde::Deserialize)]
struct Stats {
    begin_qpc_100ns: i64,
    end_qpc_100ns: i64,
    process_cpu_100ns: u64,
    observer_cpu_100ns: u64,
    working_set_bytes: usize,
    private_bytes: usize,
    adapters: Vec<gpu::Sample>,
}
fn counters(process: HANDLE, pid: u32, adapters: &[gpu::Adapter]) -> io::Result<Stats> {
    let begin_qpc_100ns = counter_time()?;
    let mut memory = PROCESS_MEMORY_COUNTERS_EX {
        cb: size_of::<PROCESS_MEMORY_COUNTERS_EX>() as u32,
        ..Default::default()
    };
    if unsafe { K32GetProcessMemoryInfo(process, (&raw mut memory).cast(), memory.cb) } == 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(Stats {
        begin_qpc_100ns,
        process_cpu_100ns: cpu(process)?.1,
        observer_cpu_100ns: cpu(unsafe { GetCurrentProcess() })?.1,
        working_set_bytes: memory.WorkingSetSize,
        private_bytes: memory.PrivateUsage,
        adapters: adapters.iter().map(|a| a.sample(pid)).collect(),
        end_qpc_100ns: counter_time()?,
    })
}

pub(super) fn quantiles(mut data: Vec<u64>) -> Value {
    data.sort_unstable();
    let n = data.len();
    if n == 0 {
        return Value::Null;
    }
    let q = |p: usize| data[(n * p).div_ceil(100) - 1];
    json!({"n":n,"p50":q(50),"p95":q(95),"p99":q(99),"max":q(100)})
}

#[derive(Default)]
struct Timeline {
    updates: Vec<(i64, Clock)>,
    rejections: u64,
    conflicts: BTreeSet<u32>,
}
impl Timeline {
    fn observe(&mut self, at: i64, first: &[u8], second: &[u8]) -> Result<()> {
        let Some(c) = clock(first).filter(|_| first == second) else {
            self.rejections += 1;
            return Ok(());
        };
        if let Some(&(_, prev)) = self.updates.last() {
            let step = c
                .counter
                .checked_sub(prev.counter)
                .ok_or("Clock counter reset")?;
            if step == 0 {
                if c != prev {
                    self.conflicts.insert(c.counter);
                }
                return Ok(());
            }
        }
        self.updates.push((at, c));
        Ok(())
    }

    fn summary(&self) -> Value {
        let elapsed = self
            .updates
            .first()
            .zip(self.updates.last())
            .map_or(0, |((_, a), (_, b))| (b.counter - a.counter) as usize);
        let observed = self.updates.len().saturating_sub(1);
        let mut deltas = Vec::new();
        let mut intervals = Vec::new();
        let mut errors = Vec::new();
        // A counter may change halfway through the game's update. Invalidate
        // both adjacent intervals if a later poll contradicts that sample.
        for pair in self.updates.windows(2) {
            let [(ta, a), (tb, b)] = [pair[0], pair[1]];
            if b.counter - a.counter != 1
                || ta >= tb
                || b.seconds <= a.seconds
                || self.conflicts.contains(&a.counter)
                || self.conflicts.contains(&b.counter)
            {
                continue;
            }
            let ns = ((b.seconds - a.seconds) * 1e9).round() as u64;
            let delta = (f64::from(b.delta) * 1e9).round() as u64;
            intervals.push(ns);
            deltas.push(delta);
            errors.push(ns.abs_diff(delta));
        }
        json!({
            "complete":!deltas.is_empty(),
            "unstable_polls":self.rejections,"conflicting_counters":self.conflicts,
            "observed_transitions":observed,"elapsed_updates":elapsed,"missed_updates":elapsed-observed,
            "comparable_fraction":(elapsed>0).then(||deltas.len() as f64 / elapsed as f64),
            "application_delta_ns":quantiles(deltas),"application_elapsed_ns":quantiles(intervals),
            "absolute_difference_ns":quantiles(errors),
        })
    }
}

fn measure(
    opts: &Options,
    reader: &Process,
    process: HANDLE,
    address: u64,
    target: Option<&Target>,
    signal: Option<std::sync::mpsc::SyncSender<()>>,
) -> Result<Value> {
    let timer = timer()?;
    let (adapters, unsupported) = match gpu::adapters() {
        Ok(v) => (v, None),
        Err(e) => (Vec::new(), Some(e.to_string())),
    };
    let period = i64::from(opts.period_ms) * 10000;
    let mut timeline = Timeline::default();
    let mut costs = Vec::new();
    let mut recorder = if opts.frames {
        Some(gatekit_game::capture::record_timing(
            &opts.workspace,
            target.ok_or("Missing timing target")?,
            opts.duration_ms,
            opts.pause_preview,
        )?)
    } else {
        None
    };
    let mut stats = vec![counters(process, opts.pid, &adapters)?];
    let start = counter_time()?;
    let end = start + i64::from(opts.duration_ms) * 10000;
    if let Some(sender) = signal {
        sender
            .try_send(())
            .map_err(|_| "Capture worker unavailable")?;
    }
    let mut next = start;
    let mut checkpoint = start + 2_500_000;
    while next < end {
        wait(&timer, process, next)?;
        let begin = counter_time()?;
        if begin >= end {
            break;
        }
        // Two snapshots guard against a torn read without extending a sample or retrying.
        let first = reader.read(address, CLOCK_SIZE).map_err(tadpole_error)?;
        let second = reader.read(address, CLOCK_SIZE).map_err(tadpole_error)?;
        let at = counter_time()?;
        costs.push((at - begin) as u64 * 100);
        timeline.observe(at, &first, &second)?;
        if at >= checkpoint {
            if let Some(recorder) = &mut recorder {
                recorder.poll()?;
            }
            stats.push(counters(process, opts.pid, &adapters)?);
            checkpoint += ((at - checkpoint) / 2_500_000 + 1) * 2_500_000;
        }
        let passed = (at - next).max(0) / period;
        next += (passed + 1) * period;
    }
    wait(&timer, process, end)?;
    stats.push(counters(process, opts.pid, &adapters)?);
    let first = &stats[0];
    let last = stats.last().unwrap();
    let mut result = timeline.summary();
    if let Some(recorder) = recorder {
        let report = frames::summarize(
            recorder.finish()?,
            target.is_some_and(|t| t.renderer() == "vulkan"),
        );
        if report["complete"] != true {
            result["complete"] = Value::Bool(false);
        }
        result["frames"] = report;
        result["preview_pause_acknowledged"] = json!(opts.pause_preview);
    }
    let expected = opts.duration_ms.div_ceil(opts.period_ms) as usize;
    let data = json!({
        "first_qpc_100ns":start,"scheduled_end_qpc_100ns":end,
        "period_ms":opts.period_ms,"duration_ms":opts.duration_ms,
        "requested_polls":expected,"missed_polls":expected-costs.len(),
        "clock_pair_read_ns":quantiles(costs),
        "updates":timeline.updates,
        "process_cpu_100ns":last.process_cpu_100ns-first.process_cpu_100ns,
        "observer_cpu_100ns":last.observer_cpu_100ns-first.observer_cpu_100ns,
        "peak_working_set_bytes":stats.iter().map(|s|s.working_set_bytes).max(),
        "peak_private_bytes":stats.iter().map(|s|s.private_bytes).max(),
        "adapter_error":unsupported,"adapters":adapters,
        "gpu_intervals":(0..adapters.len()).map(|i| gpu::summary(stats.iter().map(|s|&s.adapters[i]))).collect::<Vec<_>>(),
        "counter_cost_ns":quantiles(stats.iter().map(|s|(s.end_qpc_100ns-s.begin_qpc_100ns) as u64*100).collect()),
        "counters":stats,
        "gpu_frame_ns":null,"cpu_frame_ns":null,
    });
    let Value::Object(data) = data else {
        unreachable!()
    };
    result.as_object_mut().unwrap().extend(data);
    Ok(result)
}

pub(super) fn run(mut opts: Options) -> Result<Value> {
    let opening = Instant::now();
    let target = Target::open(opts.pid, &opts.workspace)?;
    // Store the same absolute Windows path as the capture service while
    // Target pins it. An offline comparison must never reopen this path.
    let workspace = opts.workspace.canonicalize()?;
    let created = target.verify_loader_session(&opts.session)?;
    let (image, rva) = location(target.renderer(), target.image_sha256())?;
    let job = opts
        .study
        .as_deref()
        .zip(opts.group.as_deref())
        .map(|(path, name)| study::collect::Job::prepare(path, name, &workspace))
        .transpose()?;
    if let Some(job) = &job {
        job.configure(&mut opts)?;
    }
    let process = owned(unsafe {
        OpenProcess(
            PROCESS_QUERY_INFORMATION | PROCESS_VM_READ | PROCESS_SYNCHRONIZE,
            0,
            opts.pid,
        )
    })?;
    let raw = process.as_raw_handle();
    let reader = Process::open(opts.pid, false).map_err(tadpole_error)?;
    if reader.creation_filetime != created || cpu(raw)?.0 != created {
        return Err("Renderer creation time changed".into());
    }
    let modules = reader.modules().map_err(tadpole_error)?;
    let mut primary = modules.iter().filter(|m| {
        m.name
            .eq_ignore_ascii_case(image["name"].as_str().unwrap_or_default())
    });
    let module = primary.next().ok_or("Missing verified game module")?;
    if primary.next().is_some()
        || image["image_size"] != module.size
        || modules[0].base != module.base
    {
        return Err("Ambiguous image or span".into());
    }
    let address = module
        .base
        .checked_add(u64::from(rva))
        .ok_or("Clock address overflow")?;
    let mut metadata = json!({"identity":{"image":image,"session":opts.session,"workspace":workspace,
        "pid":opts.pid,"created_filetime":created,"clock_rva":rva}});
    let mut archive = None;
    if opts.launch_evidence {
        let (proof, snapshot) = launch::collect(&workspace, &opts, &modules)?;
        metadata["launch"] = proof;
        archive = snapshot;
        let configuration = launch::validate(&metadata)?;
        if let Some(job) = &job {
            let mut supplied = json!({"identity":metadata["identity"],"launch":metadata["launch"],"configuration":configuration});
            if opts.frames {
                supplied["preview_pause_acknowledged"] = json!(opts.pause_preview);
            }
            job.verify(&supplied)?;
        }
    }
    metadata["identity"]["identity_check_ms"] = json!(opening.elapsed().as_millis());
    let mut report = workload::observe(&opts, |signal| {
        measure(&opts, &reader, raw, address, Some(&target), signal)
    })?;
    if unsafe { WaitForSingleObject(raw, 0) } != WAIT_TIMEOUT
        || target.verify_loader_session(&opts.session)? != created
    {
        return Err("Renderer no longer verified".into());
    }
    if let Some(snapshot) = archive {
        snapshot.confirm()?;
    }
    report
        .as_object_mut()
        .unwrap()
        .append(metadata.as_object_mut().unwrap());
    if let Some(job) = job {
        job.publish(report)
    } else {
        Ok(report)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn bytes(index: u32) -> [u8; CLOCK_SIZE] {
        let mut raw = [0u8; CLOCK_SIZE];
        raw[..8].copy_from_slice(&(f64::from(index) / 32.).to_le_bytes());
        raw[8..12].copy_from_slice(&(1f32 / 32.).to_le_bytes());
        raw[16..].copy_from_slice(&index.to_le_bytes());
        raw
    }

    #[test]
    fn only_measured_builds_and_matching_variants_are_eligible() -> Result<()> {
        for renderer in ["dx11", "vulkan"] {
            let (_, record) = image(renderer)?;
            let hash = record["sha256"].as_str().unwrap();
            let (_, rva) = location(renderer, hash)?;
            assert!(rva > 0);
            assert!(location(renderer, "unknown").is_err());
            assert!(
                location(
                    if renderer == "vulkan" {
                        "dx11"
                    } else {
                        "vulkan"
                    },
                    hash
                )
                .is_err()
            );
        }
        assert!(image("unknown").is_err());
        assert!(clock_image(io::Cursor::new("{}\n{}"), "dx11").is_err());
        Ok(())
    }

    #[test]
    fn clock_requires_a_complete_reviewed_and_intact_catalog() -> Result<()> {
        use sha2::{Digest, Sha256};
        let checked = |method: &str, evidence: bool, repeated: bool| {
            let mut records = vec![
                json!({"table":"image","product":"bg3","build":gatekit_session::BUILD_TEXT,"variant":"dx11","image_size":64,"sha256":"fixture"}),
                json!({"table":"symbol","id":7,"name":"Application.UpdateClock","kind":"global"}),
                json!({"table":"binding","symbol":7,"image":"fixture","rva":44,"method":method}),
            ];
            if repeated {
                records.push(records.last().unwrap().clone());
            }
            if evidence {
                records.push(json!({"table":"binding_evidence","symbol":7,"image":"fixture","rva":44,"text":"validated read"}));
            }
            let mut text = String::from("{\"format\":\"candlekeep-portable\"}\n");
            for record in &records {
                text.push_str(&record.to_string());
                text.push('\n');
            }
            let sha = format!("{:x}", Sha256::digest(text.as_bytes()));
            text.push_str(&json!({"revision":1,"records":records.len(),"sha256":sha}).to_string());
            text
        };
        let good = checked("reviewed", true, false);
        assert_eq!(clock_image(io::Cursor::new(&good), "dx11")?.0, 44);
        for bad in [
            checked("matched", true, false),
            checked("reviewed", false, false),
            checked("reviewed", true, true),
            good.replace("validated read", "other read"),
            good + "\n{}",
        ] {
            assert!(clock_image(io::Cursor::new(bad), "dx11").is_err());
        }
        Ok(())
    }

    #[test]
    fn only_consistent_adjacent_clocks_contribute() -> Result<()> {
        let mut t = Timeline::default();
        t.observe(1, &bytes(1), &bytes(2))?;
        for n in [1, 2, 4, 5, 6, 7] {
            t.observe(n.into(), &bytes(n), &bytes(n))?;
            if n == 5 {
                let mut conflict = bytes(n);
                conflict[8] ^= 1;
                t.observe(n.into(), &conflict, &conflict)?;
            }
        }
        let summary = t.summary();
        assert_eq!(summary["unstable_polls"], 1);
        assert_eq!(summary["missed_updates"], 1);
        assert_eq!(summary["conflicting_counters"], json!([5]));
        assert_eq!(summary["application_elapsed_ns"]["n"], 2);
        assert_eq!(summary["application_delta_ns"]["p99"], 31_250_000);
        assert_eq!(summary["absolute_difference_ns"]["max"], 0);
        assert!(t.observe(8, &bytes(1), &bytes(1)).is_err());
        assert!(clock(&[0; CLOCK_SIZE]).is_none());
        Ok(())
    }

    #[test]
    fn a_stationary_counter_does_not_supply_a_frame_rate() -> Result<()> {
        let opts = Options {
            workspace: PathBuf::new(),
            session: String::new(),
            pid: std::process::id(),
            duration_ms: 250,
            period_ms: 4,
            frames: false,
            pause_preview: false,
            launch_evidence: false,
            study: None,
            group: None,
            capture: workload::Options::default(),
        };
        let reader = Process::open(opts.pid, false).map_err(tadpole_error)?;
        let value = bytes(123);
        let process = owned(unsafe {
            OpenProcess(
                PROCESS_QUERY_INFORMATION | PROCESS_VM_READ | PROCESS_SYNCHRONIZE,
                0,
                opts.pid,
            )
        })?;
        let report = measure(
            &opts,
            &reader,
            process.as_raw_handle(),
            value.as_ptr() as u64,
            None,
            None,
        )?;
        std::hint::black_box(value);
        assert_eq!(report["complete"], false);
        assert!(report["application_delta_ns"].is_null());
        assert!(report["gpu_frame_ns"].is_null());
        assert_eq!(report["updates"][0][1]["counter"], 123);
        assert_eq!(
            report["clock_pair_read_ns"]["n"].as_u64().unwrap()
                + report["missed_polls"].as_u64().unwrap(),
            63
        );
        eprintln!(
            "Tadpole pair ns {}. Counter ns {}",
            report["clock_pair_read_ns"], report["counter_cost_ns"]
        );
        Ok(())
    }
}
