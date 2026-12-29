#![cfg(feature = "dbi")]

use gatekit_tadpole::{
    dbi::{DbiRequest, trace},
    memory::Process,
};
use serde_json::{Value, json};
use std::{
    fs,
    io::{BufRead, BufReader, Write},
    path::Path,
    process::{Command, Stdio},
    thread,
    time::{Duration, Instant},
};

#[test]
fn follow_new_tracks_the_short_fixture_thread_through_exit() {
    let mut child = Command::new(env!("CARGO_BIN_EXE_tadpole"))
        .arg("--fixture-warm")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let mut line = String::new();
    BufReader::new(child.stdout.take().unwrap())
        .read_line(&mut line)
        .unwrap();
    let hello: Value = serde_json::from_str(&line).unwrap();
    let pid = child.id();
    let process = Process::open(pid, false).unwrap();
    let done = || {
        process
            .read(hello["block_done_address"].as_u64().unwrap(), 8)
            .unwrap()
    };
    let short = format!("0x{:x}", hello["short_code"].as_u64().unwrap());
    let output = Path::new(env!("CARGO_TARGET_TMPDIR")).join(format!(
        "dbi-short-{pid}-{}.jsonl",
        process.creation_filetime
    ));
    // A missing initial TID isolates newly observed threads, including the
    // fixture worker created on demand. Never trace the blocked stdin reader.
    let request: DbiRequest = serde_json::from_value(json!({
        "mode":"exec","module":"tadpole.exe","tids":[u32::MAX],
        "follow_new":true,"duration_ms":2500,"output":output
    }))
    .unwrap();
    assert_eq!(done(), 0u64.to_le_bytes());
    let stdin = child.stdin.as_mut().unwrap();
    let (started, result) = thread::scope(|scope| {
        let worker = scope.spawn(|| trace(pid, &request));
        let deadline = Instant::now() + Duration::from_secs(15);
        // Only a committed JSONL record establishes readiness. The timeout
        // bounds a failure and never triggers the fixture action.
        let started = loop {
            if worker.is_finished() || Instant::now() >= deadline {
                break None;
            }
            if let Ok(bytes) = fs::read(&output)
                && let Some(row) = bytes
                    .split_inclusive(|&b| b == b'\n')
                    .filter(|line| line.ends_with(b"\n"))
                    .filter_map(|line| serde_json::from_slice::<Value>(line).ok())
                    .find(|row| row["payload"]["kind"] == "started")
            {
                stdin.write_all(b"short\n").unwrap();
                break Some(row["payload"].clone());
            }
            thread::sleep(Duration::from_millis(2));
        };
        (started, worker.join().unwrap())
    });
    let observed = done();
    stdin.write_all(b"quit\n").unwrap();
    assert!(child.wait().unwrap().success());
    let result = result.unwrap();
    let started = started.expect("no Stalker start notification");
    assert_eq!(started["followed"], json!([]));
    assert_eq!(
        started["failures"],
        json!(["requested thread missing: 4294967295"])
    );
    assert_eq!(observed, 1u64.to_le_bytes());

    let rows: Vec<_> = fs::read_to_string(&output)
        .unwrap()
        .lines()
        .map(|s| serde_json::from_str::<Value>(s).unwrap()["payload"].clone())
        .collect();
    let expected = json!(["exec", short]);
    let batch = rows
        .iter()
        .find(|p| p["kind"] == "events" && p["events"].as_array().unwrap().contains(&expected))
        .expect("short fixture function missing from execution trace");
    let tid = batch["tid"].as_u64().unwrap();
    let generation = batch["generation"].as_u64().unwrap() as usize;
    let same = |p: &Value| p["tid"] == tid && p["generation"] == generation;
    let lifecycle: Vec<_> = rows
        .iter()
        .filter(|p| same(p) && p["kind"] != "events")
        .map(|p| p["kind"].as_str().unwrap())
        .collect();
    assert_eq!(lifecycle, ["thread_followed", "thread_removed"]);
    let stats = &result.final_status["native"];
    let entry = &stats["threads"][generation];
    assert!(same(entry));
    assert_eq!(entry["accepted"], true);
    assert_eq!(entry["exited"], true);
    assert_eq!(entry["published"], entry["consumed"]);
    assert_eq!(entry["overflow"], "0");
    assert_eq!(entry["limit_discarded"], "0");
    assert_eq!(stats["accounted"], true);
    assert_eq!(result.host_queue_dropped_messages, 0);
    assert!(
        result.script_unloaded && result.session_detached,
        "{:?}",
        result.cleanup_errors
    );
    fs::remove_file(output).unwrap();
}
