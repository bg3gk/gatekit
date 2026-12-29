//! Opt-in process-isolated benchmark. Set GATEKIT_SCALE to a new absolute
//! directory on a local volume. Run cargo test -p gatekit-host --release
//! --lib property::scale::installed_packages -- --ignored --nocapture.
//! Requires the pinned compiler with wasm32-unknown-unknown installed.
mod packages;
mod workload;
use super::{Error, SOURCE, Snapshot, UiVisibility, visibility};
use crate::player::{self, Context, inapi::ui::keyboard, storage::Role};
use serde_json::{Value, json};
use std::{
    env, fs, io,
    path::{Path, PathBuf},
    process::Command,
    sync::{Arc, atomic::Ordering::Acquire},
    time::Instant,
};
use windows_sys::Win32::System::{
    ProcessStatus::{GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS_EX},
    Threading::GetCurrentProcess,
};

fn ns(t: Instant) -> u64 {
    t.elapsed().as_nanos() as u64
}

fn stats(mut values: Vec<u64>) -> Value {
    values.sort_unstable();
    let n = values.len();
    let rank = |p: usize| (n != 0).then(|| values[(n * p).div_ceil(100) - 1]);
    json!({"n":n, "p50":rank(50), "p95":rank(95), "p99":rank(99), "max":values.last()})
}

fn memory() -> Value {
    let mut sample = PROCESS_MEMORY_COUNTERS_EX {
        cb: size_of::<PROCESS_MEMORY_COUNTERS_EX>() as u32,
        ..Default::default()
    };
    // SAFETY: the current pseudo-handle is valid and the buffer has cb bytes.
    assert_ne!(
        unsafe { GetProcessMemoryInfo(GetCurrentProcess(), (&raw mut sample).cast(), sample.cb) },
        0
    );
    json!({"private":sample.PrivateUsage, "working_set":sample.WorkingSetSize})
}

fn measure(case: &Path, mode: &str, count: usize) -> io::Result<()> {
    let before = memory();
    let started = Instant::now();
    let contexts = packages::load(case)?;
    let live = player::storage::Session::new(contexts.clone(), gatekit_sdk::CAN_WORLD);
    assert!(player::LIVE.set(live).is_ok());
    let activation_ns = ns(started);
    let live = player::LIVE.get().unwrap();
    let loaded = contexts.len();
    let active = || contexts.iter().filter(|c| c.active.load(Acquire)).count();
    let enabled = active();
    assert_eq!((loaded, enabled), (count, count));
    let resident = memory();
    let idle = stats(
        (0..1024)
            .map(|_| {
                let t = Instant::now();
                std::hint::black_box(SOURCE.requested());
                std::hint::black_box(keyboard::SOURCE.requested());
                ns(t)
            })
            .collect(),
    );
    let work = match mode {
        "data" => Value::Null,
        "native" => workload::native(&contexts)?,
        "wasm" | "fault" => workload::wasm(&contexts, mode == "fault")?,
        _ => unreachable!(),
    };
    let used = memory();
    let t = Instant::now();
    live.shutdown();
    let shutdown_ns = ns(t);
    let after = memory();
    assert_eq!(active(), 0);
    let result = json!({
        "mode":mode, "installed":count, "loaded":loaded, "active":enabled, "after_shutdown":active(),
        "activation_ns":activation_ns, "shutdown_ns":shutdown_ns, "idle_ns":idle, "work":work,
        "bytes":{"before":before, "loaded":resident, "used":used, "after_shutdown":after},
    });
    fs::write(
        case.join("result.json"),
        serde_json::to_vec_pretty(&result)?,
    )
}

#[test]
#[ignore = "requires an empty output location and the wasm32-unknown-unknown target"]
fn installed_packages() -> io::Result<()> {
    let base = PathBuf::from(env::var_os("GATEKIT_SCALE").expect("Set GATEKIT_SCALE"));
    assert!(base.is_absolute());
    if let Ok(name) = env::var("GATEKIT_SCALE_CASE") {
        let (mode, n) = name.split_once('-').unwrap();
        return measure(&base.join(&name), mode, n.parse().unwrap());
    }
    fs::create_dir(&base)?;
    packages::build(&base)?;
    let mut rows = Vec::new();
    for count in [1, 10, 50, 100] {
        for mode in ["native", "wasm", "data", "fault"] {
            if mode == "fault" && count != 10 {
                continue;
            }
            let name = format!("{mode}-{count}");
            let case = base.join(&name);
            packages::install(&base, &case, mode, count)?;
            let status = Command::new(env::current_exe()?)
                .args([
                    "property::scale::installed_packages",
                    "--ignored",
                    "--nocapture",
                ])
                .env("GATEKIT_SCALE_CASE", &name)
                .status()?;
            assert!(status.success(), "{name}");
            let row: Value = serde_json::from_reader(fs::File::open(case.join("result.json"))?)?;
            println!(
                "{name} loaded {}, activation {} ns",
                row["loaded"], row["activation_ns"]
            );
            rows.push(row);
            fs::write(base.join("results.json"), serde_json::to_vec_pretty(&rows)?)?;
        }
    }
    Ok(())
}
