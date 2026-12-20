//! Observe the game's portrait input and texture submissions without saving
//! game data, executable bytes, absolute pointers or unrelated process state.
use gatekit_binary::pe::PeFile;
use gatekit_tadpole::{
    Result,
    debugger::{DebugOptions, Hit, MemoryProbe, capture_with_ready},
    memory::Process,
};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{
    io::{self, Write},
    path::Path,
};

fn probe(register: &str, offset: i64, size: usize) -> MemoryProbe {
    MemoryProbe {
        register: register.into(),
        offset,
        size,
    }
}

fn digest(bytes: &[u8]) -> String {
    format!("{:x}", Sha256::digest(bytes))
}

fn event(hit: &Hit, mode: &str) -> Value {
    let mut result =
        json!({"sequence":hit.sequence,"thread":hit.tid,"elapsed_ns":hit.since_arm_ns});
    let bytes = hit
        .memory
        .iter()
        .filter(|m| m.register != "rsp")
        .map_while(|m| m.bytes.as_deref())
        .flatten()
        .copied()
        .collect::<Vec<_>>();
    let limit = match mode {
        "version" => {
            if let Some(record) = bytes.first_chunk::<20>() {
                let words = record.as_chunks::<4>().0;
                result["session_id"] = json!(format!(
                    "{:#x}",
                    u64::from_le_bytes(*record.first_chunk().unwrap())
                ));
                result["definition"] = json!(u32::from_le_bytes(words[2]));
                result["requested"] = json!(u32::from_le_bytes(words[3]));
                result["previous"] = json!(u32::from_le_bytes(words[4]));
            }
            return result;
        }
        "icon" | "portrait" => {
            let n = hit.r8 as usize;
            result["length"] = json!(n);
            if mode == "icon" {
                result["entity"] = json!(format!("{:#x}", hit.rdx))
            }
            let webp = bytes.starts_with(b"RIFF")
                && bytes.get(8..12) == Some(b"WEBP")
                && bytes.get(4..8).is_some_and(|size| {
                    u32::from_le_bytes(size.try_into().unwrap()) as usize + 8 == n
                });
            result["webp"] = json!(webp);
            if !webp {
                return result;
            }
            n.min(bytes.len())
        }
        "texture" => {
            if bytes.len() == 24 {
                let values = bytes.as_chunks::<4>().0;
                result["width"] = json!(u32::from_le_bytes(values[2]));
                result["height"] = json!(u32::from_le_bytes(values[3]));
                result["name_id"] = json!(u32::from_le_bytes(values[4]));
            }
            return result;
        }
        "register" | "update" => {
            result["width"] = json!(hit.r9 as u32);
            if let Some(height) = hit
                .memory
                .iter()
                .find(|m| m.register == "rsp")
                .and_then(|m| m.bytes.as_deref())
                .and_then(|v| v.try_into().ok())
            {
                result["height"] = json!(u32::from_le_bytes(height));
            }
            bytes.len()
        }
        _ => return result,
    };
    if limit > 0 {
        result["hashed"] = json!(limit);
        result["sha256"] = json!(digest(&bytes[..limit]));
    }
    result
}

fn identified(pid: u32) -> Result<(Process, gatekit_tadpole::memory::Module, String, usize)> {
    let process = Process::open(pid, false)?;
    let module = process
        .modules()?
        .into_iter()
        .next()
        .ok_or("No main module")?;
    let image = PeFile::open(Path::new(&module.path))?.sha256()?;
    let renderer = match image.as_str() {
        "96c77045bd06acf4821a0e3c7a44938b51adba19b41d696289693878177c2791" => 0,
        "0df32923e017924500ffb0cf7434075fb0dbc9bec8d17c24e08147674e5990d8" => 1,
        _ => return Err("Expected an identified build 27290467 BG3 process".into()),
    };
    Ok((process, module, image, renderer))
}

// Look for the exact RIFF/WEBP/VP8 key-frame signature at 300x300.
// Candidate presence includes stale buffers. Never infer the visible image
// or an owner from a memory hit alone.
fn scan(root: &Path, pid: u32) -> Result<Value> {
    let (process, module, image, _) = identified(pid)?;
    if !Path::new(&module.path)
        .canonicalize()?
        .starts_with(root.join("AC"))
    {
        return Err("Process does not belong to the selected profile".into());
    }
    let scan = gatekit_tadpole::scanner::scan_with_limits(
        &process,
        "52 49 46 46 ?? ?? ?? ?? 57 45 42 50 56 50 38 20 ?? ?? ?? ?? ?? ?? ?? 9D 01 2A 2C 01 2C 01",
        true,
        512,
        Some(8 << 30),
        Some(8000),
    )?;
    let mut found = std::collections::BTreeMap::new();
    for address in scan.addresses {
        let Ok(header) = process.read(address, 30) else {
            continue;
        };
        let len = u32::from_le_bytes(header[4..8].try_into()?) as usize + 8;
        if !(30..=65536).contains(&len)
            || &header[..4] != b"RIFF"
            || &header[8..16] != b"WEBPVP8 "
            || header[23..] != [0x9d, 0x01, 0x2a, 0x2c, 0x01, 0x2c, 0x01]
        {
            continue;
        }
        if let Ok(bytes) = process.read(address, len)
            && bytes.starts_with(&header)
        {
            *found.entry(digest(&bytes)).or_insert(0u32) += 1;
        }
    }
    Ok(
        json!({"image":image,"pid":pid,"created":process.creation_filetime,"scanned":scan.scanned_bytes,
        "elapsed_ms":scan.elapsed_ms,"unreadable":scan.unreadable.len(),"stop":scan.stop_reason,
        "candidates":found,"atomic":false}),
    )
}

fn snapshot(profile: &str, pid: Option<&String>) -> Result<Value> {
    let root = Path::new(profile).canonicalize()?;
    let mut value = gatekit_game::content::portrait_snapshot(&root)?;
    if let Some(pid) = pid {
        value["memory"] = scan(&root, pid.parse()?)?;
    }
    Ok(value)
}

fn compare(before: &Value, after: &Value) -> Result<Value> {
    if !before["campaign"].is_string() || before["campaign"] != after["campaign"] {
        return Err("A comparison requires two saves from one campaign".into());
    }
    let mut changed = Vec::new();
    let a = before["members"]
        .as_object()
        .ok_or("Missing initial members")?;
    let b = after["members"]
        .as_object()
        .ok_or("Missing final members")?;
    for guid in a
        .keys()
        .chain(b.keys())
        .collect::<std::collections::BTreeSet<_>>()
    {
        let previous = &before["members"][guid];
        let next = &after["members"][guid];
        let fields = [
            "origin", "index", "icon", "level", "race", "length", "sha256", "summoner",
        ]
        .into_iter()
        .filter(|&key| previous[key] != next[key])
        .collect::<Vec<_>>();
        if previous.is_null() || next.is_null() || !fields.is_empty() {
            changed.push(json!({"guid":guid,"before":previous,"after":next,"fields":fields}));
        }
    }
    let mut result = json!({"campaign":before["campaign"],"before":before["date"],"after":after["date"],"changes":changed});
    let (a, b) = (&before["memory"], &after["memory"]);
    if a.is_object() && b.is_object() {
        if a["pid"] != b["pid"] || a["created"] != b["created"] || a["image"] != b["image"] {
            return Err("RAM observations belong to different processes".into());
        }
        let introduced = |a: &Value, b: &Value| {
            b["candidates"]
                .as_object()
                .into_iter()
                .flat_map(|obj| obj.keys())
                .filter(|k| a["candidates"][*k].is_null())
                .cloned()
                .collect::<Vec<_>>()
        };
        result["memory"] = json!({"only_before":introduced(b,a),"only_after":introduced(a,b),
            "stop_before":a["stop"],"stop_after":b["stop"],"atomic":false});
    }
    Ok(result)
}

fn main() -> Result<()> {
    let args = std::env::args().skip(1).collect::<Vec<_>>();
    match args.as_slice() {
        [cmd, profile, ..] if cmd == "snapshot" && args.len() <= 3 => {
            println!("{}", snapshot(profile, args.get(2))?);
            return Ok(());
        }
        [cmd, a, b] if cmd == "diff" => {
            let read = |path: &str| -> Result<Value> {
                if std::fs::metadata(path)?.len() > 1 << 20 {
                    return Err("Oversized observation".into());
                }
                Ok(serde_json::from_slice(&std::fs::read(path)?)?)
            };
            println!("{}", compare(&read(a)?, &read(b)?)?);
            return Ok(());
        }
        _ => {}
    }
    let [pid,mode,ms]:[String;3]=args.try_into().map_err(|_|concat!(
        "usage: portrait_trace snapshot <profile root> [PID] | snapshot <copy.lsv> | ",
        "diff <before.json> <after.json> | <PID> <version|icon|portrait|texture|register|update> <duration_ms>"))?;
    let pid = pid.parse()?;
    let duration_ms = ms.parse()?;
    if !(1..=60_000).contains(&duration_ms) {
        return Err("Use a duration from 1 to 60000 ms".into());
    }
    let (process, module, image, renderer) = identified(pid)?;
    let webp = |register| {
        (0..4)
            .map(|i| probe(register, i * 4096, 4096))
            .collect::<Vec<_>>()
    };
    let (rvas, memory_probes) = match mode.as_str() {
        "version" => ([0x2034d1a, 0x2035e5a], vec![probe("rbx", 0, 20)]),
        "icon" => ([0x19780c3, 0x19794f3], webp("rcx")),
        "portrait" => ([0x197875b, 0x1979b8b], webp("rdx")),
        "texture" => ([0x13d2957, 0x13d39a7], vec![probe("rax", 0, 24)]),
        "register" => (
            [0x13d29f7, 0x13d3a47],
            vec![probe("r8", 0, 4096), probe("rsp", 0x20, 4)],
        ),
        "update" => (
            [0x13d2983, 0x13d39d3],
            vec![probe("r8", 0, 4096), probe("rsp", 0x20, 4)],
        ),
        _ => return Err("Unknown observation".into()),
    };
    let rva = rvas[renderer];
    let options = DebugOptions {
        address: module.base + rva,
        size: 1,
        read_write: false,
        duration_ms,
        max_hits: 24,
        trace: false,
        execute: true,
        stack_frames: 0,
        memory_probes,
    };
    let result = capture_with_ready(pid, options, || {
        println!(
            "{}",
            json!({"ready":true,"pid":pid,"created":process.creation_filetime,"image":image,"mode":mode,"rva":format!("{rva:#x}")})
        );
        io::stdout().flush()?;
        Ok(())
    })?;
    println!(
        "{}",
        json!({"hits":result.hits.iter().map(|h|event(h,&mode)).collect::<Vec<_>>(),
        "elapsed_ms":result.elapsed_ms,"stop":result.stop_reason,"error":result.stop_error,
        "detached":result.detached,"registers_restored":result.registers_restored,
        "cleanup_errors":result.cleanup_errors,"coverage_lost_threads":result.coverage_lost_threads,
        "coverage_complete":result.coverage_complete,"interruption_thread_exited":result.interruption_thread_exited})
    );
    if !result.detached
        || !result.registers_restored
        || !result.cleanup_errors.is_empty()
        || result.stop_error.is_some()
    {
        return Err("Partial observation, check cleanup and coverage".into());
    }
    Ok(())
}

#[test]
fn owners_can_move_but_only_effective_changes_are_reported() -> Result<()> {
    let mut before =
        json!({"campaign":"test","members":{"g":{"owner":123,"icon":"Drow","sha256":"same"}}});
    let mut after = before.clone();
    after["members"]["g"]["owner"] = json!(5);
    assert_eq!(compare(&before, &after)?["changes"], json!([]));
    after["members"]["g"]["icon"] = json!("CustomIconSet");
    assert_eq!(
        compare(&before, &after)?["changes"][0]["fields"],
        json!(["icon"])
    );
    after["members"]["new"] = json!({"owner":123,"icon":"Wolf"});
    assert_eq!(
        compare(&before, &after)?["changes"]
            .as_array()
            .unwrap()
            .len(),
        2
    );
    before["campaign"] = json!("different");
    assert!(compare(&before, &after).is_err());
    Ok(())
}

#[test]
fn candidate_comparison_is_bound_to_one_process_lifetime() -> Result<()> {
    let before = json!({"campaign":"test","members":{},"memory":{"pid":1,"created":123,"image":"dx","candidates":{"a":3,"b":1}}});
    let mut after = before.clone();
    after["memory"]["candidates"] = json!({"a":1,"c":2});
    let changes = compare(&before, &after)?;
    assert_eq!(changes["memory"]["only_before"], json!(["b"]));
    assert_eq!(changes["memory"]["only_after"], json!(["c"]));
    after["memory"]["created"] = json!(456);
    assert!(compare(&before, &after).is_err());
    Ok(())
}
