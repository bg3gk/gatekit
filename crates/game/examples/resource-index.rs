//! Read-only measurements. Supply Data (or -), a kind (or -) and ordered
//! inputs. Each input is one PAK, GKM or extracted Data directory.
use gatekit_game::resources::{
    catalog::{Catalog, Query},
    stats::Input,
};
use serde_json::{Value, json};
use std::{env, io, path::PathBuf, time::Instant};
use windows_sys::Win32::System::{
    ProcessStatus::{K32GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS_EX},
    Threading::{GetCurrentProcess, GetProcessIoCounters, IO_COUNTERS},
};

fn counters() -> io::Result<Value> {
    let mut memory = PROCESS_MEMORY_COUNTERS_EX {
        cb: size_of::<PROCESS_MEMORY_COUNTERS_EX>() as u32,
        ..Default::default()
    };
    let mut io = IO_COUNTERS::default();
    // SAFETY: both outputs are stack-owned and sized for the current process.
    unsafe {
        let process = GetCurrentProcess();
        if K32GetProcessMemoryInfo(process, (&raw mut memory).cast(), memory.cb) == 0
            || GetProcessIoCounters(process, &mut io) == 0
        {
            return Err(io::Error::last_os_error());
        }
    }
    Ok(
        json!({"private":memory.PrivateUsage,"peakWorkingSet":memory.PeakWorkingSetSize,"workingSet":memory.WorkingSetSize,"read":io.ReadTransferCount}),
    )
}

fn main() -> io::Result<()> {
    let mut args = env::args_os().skip(1);
    let data = PathBuf::from(args.next().expect("Data or -"));
    let kind = args.next().expect("kind, * or -").into_string().unwrap();
    let mut inputs = Vec::new();
    let mut indexes = Vec::new();
    for path in args.map(PathBuf::from) {
        let path = path.canonicalize()?;
        let provider = if path
            .extension()
            .is_some_and(|ext| ext.eq_ignore_ascii_case("gkm"))
        {
            let pkg = gatekit_session::packages::verify(&path)?;
            indexes.push(gatekit_session::packages::index(&pkg)?);
            pkg.manifest.id
        } else {
            format!("sample/input-{}", inputs.len())
        };
        inputs.push(Input {
            provider,
            path,
            variant: String::new(),
        });
    }
    let before = counters()?;
    let begin = Instant::now();
    let cat = Catalog::open(
        (data.as_os_str() != "-").then_some(data.as_path()),
        &inputs,
        indexes,
    )?;
    let open = begin.elapsed();
    let retained = counters()?;
    let first = Instant::now();
    let query = Query {
        kind: (!matches!(kind.as_str(), "-" | "*")).then_some(kind.clone()),
        records: kind != "-",
        conflicts: true,
        limit: 8,
        ..Default::default()
    };
    let mut report = cat.query(&query)?;
    let elapsed = first.elapsed();
    let after = counters()?;
    let start = Instant::now();
    let mut hits = 0;
    for m in cat.members().step_by(97) {
        hits += cat.lookup(m.path()).count();
    }
    let lookup = start.elapsed();
    report["measurements"] = json!({"open_us":open.as_micros(),"scan_us":elapsed.as_micros(),"lookup_us":lookup.as_micros(),"sample_hits":hits,"before":before,"retained":retained,"after":after});
    println!("{report}");
    Ok(())
}
