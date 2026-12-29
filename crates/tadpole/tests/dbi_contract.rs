//! Offline DBI contracts shared by the CLI and DLL, including builds without a live backend.
use gatekit_tadpole::protocol::Session;
use serde_json::{Value, json};
use std::{fs::File, io::Write, path::PathBuf};

struct Trace(PathBuf);

impl Trace {
    fn new(name: &str, rows: &[Value]) -> Self {
        let path = PathBuf::from(env!("CARGO_TARGET_TMPDIR"))
            .join(format!("dbi-{name}-{}.jsonl", std::process::id()));
        let mut file = File::create_new(&path).unwrap();
        let trace = Self(path);
        for row in rows {
            writeln!(file, "{row}").unwrap();
        }
        trace
    }
}

impl Drop for Trace {
    fn drop(&mut self) {
        std::fs::remove_file(&self.0).unwrap();
    }
}

#[test]
fn coverage_keeps_adjacent_addresses_counts_and_process_lifetimes_distinct() {
    let address = 1u64 << 53;
    let capture = |name, lifetime: u64, hits: u64| {
        Trace::new(
            name,
            &[
                json!({"kind":"metadata","pid":7,"creation_filetime":lifetime,
                "request":{"mode":"coverage","functions":[address,address+1],"tids":[],
                    "duration_ms":1000,"follow_new":false,"hot_limit":200000}}),
                json!({"type":"send","payload":{"kind":"native_counts","counts":[
                    {"address":"0x20000000000000","count":"0","hot_disabled":false},
                    {"address":"0x20000000000001","count":hits.to_string(),"hot_disabled":true}
                ]}}),
                json!({"type":"send","payload":{"kind":"done","delivered":hits.to_string()}}),
                json!({"kind":"host_summary","script_unloaded":true,"session_detached":true,
                "queue_dropped_messages":0,"cleanup_errors":[],"complete":false}),
            ],
        )
    };
    let control = capture("control", address, address);
    let action = capture("action", address, address + 1);
    let reused = capture("reused", address + 1, address + 1);
    let mut session = Session::default();
    let compare = |trace: &Trace| {
        json!({"op":"diff_traces","control":control.0,
        "action":trace.0,"limit":1,"lossless":true})
    };
    let result = session.execute(compare(&action)).unwrap();
    assert_eq!(
        result["action"]["declared_functions"],
        json!(["9007199254740992", "9007199254740993"])
    );
    assert_eq!(result["action"]["counts"]["coverage:0x20000000000000"], 0);
    assert_eq!(
        result["action"]["hot_disabled"][0]["address"],
        "0x20000000000001"
    );
    assert!(
        result["evidence_limits"]
            .as_array()
            .unwrap()
            .contains(&json!("action reports event loss or hook failures"))
    );
    assert_eq!(result["candidates"][0]["key"], "coverage:0x20000000000001");
    assert_eq!(result["candidates"][0]["action"], "9007199254740993");
    assert_eq!(result["candidates"][0]["delta"], 1);
    assert!(
        session
            .execute(compare(&reused))
            .unwrap_err()
            .to_string()
            .contains("lifetime")
    );
}

#[test]
fn accounted_native_events_do_not_imply_delivery_or_cleanup() {
    let trace = Trace::new(
        "bounded",
        &[
            json!({"kind":"metadata","pid":4,"creation_filetime":8,
            "request":{"mode":"call","tids":[u32::MAX],"follow_new":false,
                "duration_ms":1,"max_events":2}}),
            json!({"type":"send","payload":{"kind":"events","tid":u32::MAX,"generation":0,
            "records":1,"sequences":["1"],"events":[["call","0xfffffffffffffffe","0xffffffffffffffff",-1]]}}),
            json!({"type":"send","payload":{"kind":"done","reason":"event_limit",
            "native":{"accounted":true,"drained":"2","limit_reached":true}}}),
            json!({"kind":"host_summary","queue_dropped_messages":1,"script_unloaded":false,
            "session_detached":true,"cleanup_errors":["unload failed"],"complete":false}),
        ],
    );
    let mut session = Session::default();
    let result = session
        .execute(json!({"op":"trace_summary","path":trace.0}))
        .unwrap();
    assert_eq!(result["observed_threads"], json!([u32::MAX]));
    assert_eq!(
        result["edges"]["call:0xfffffffffffffffe->0xffffffffffffffff"],
        1
    );
    assert_eq!(result["scope"]["max_events"], 2);
    assert_eq!(result["events"], 1);
    assert_eq!(result["transport_records_missing"], 1);
    assert_eq!(result["host_dropped_messages"], 1);
    assert_eq!(result["finished"], true);
    assert_eq!(result["complete"], false);
    assert_eq!(result["script_unloaded"], false);
    assert_eq!(result["session_detached"], true);
    assert_eq!(result["cleanup_errors"], json!(["unload failed"]));
}

#[test]
fn reject_impossible_accounting_and_overflow_without_wrapping() {
    for (name, rows, error) in [
        (
            "drained",
            vec![
                json!({"type":"send","payload":{"kind":"events","tid":1,"events":[["exec","0x1"]]}}),
                json!({"type":"send","payload":{"kind":"done","native":{"drained":"0"}}}),
            ],
            "drained",
        ),
        (
            "overflow",
            vec![
                json!({"type":"send","payload":{"kind":"native_counts","counts":[
                    {"address":"0x1","count":"1"},
                    {"address":"0x2","count":u64::MAX.to_string()}
                ]}}),
            ],
            "overflow",
        ),
    ] {
        let trace = Trace::new(name, &rows);
        let err = Session::default()
            .execute(json!({"op":"trace_summary","path":trace.0}))
            .unwrap_err();
        assert!(err.to_string().contains(error), "{err}");
    }
}

#[cfg(feature = "dbi")]
#[test]
fn invalid_capture_limits_fail_before_target_access() {
    use gatekit_tadpole::dbi::{DbiRequest, trace};

    let base =
        json!({"mode":"coverage","duration_ms":1,"functions":[u64::MAX],"output":"unused.jsonl"});
    let request: DbiRequest = serde_json::from_value(base.clone()).unwrap();
    assert_eq!(request.functions, [u64::MAX]);
    assert_eq!(request.max_events, 100_000);
    assert_eq!(request.native_capacity, 16_384);
    assert_eq!(request.native_buffer_bytes, 64 * 1024 * 1024);
    for (field, invalid) in [
        ("native_capacity", json!(128)),
        ("native_capacity", json!(257)),
        ("native_capacity", json!(131072)),
        ("native_buffer_bytes", json!(1024 * 1024 - 1)),
        ("native_buffer_bytes", json!(256 * 1024 * 1024 + 1)),
        ("max_events", json!(0)),
        ("max_events", json!(5_000_001)),
        ("duration_ms", json!(60_001)),
        ("hot_limit", json!(1_000_000_001)),
        ("functions", json!([])),
        ("functions", json!(vec![1; 16_385])),
    ] {
        let mut input = base.clone();
        input[field] = invalid;
        let request: DbiRequest = serde_json::from_value(input).unwrap();
        // PID zero cannot identify a target. An OS error here would mean validation was skipped.
        let err = trace(0, &request).err().unwrap();
        let expected = if field == "functions" {
            "function"
        } else {
            field
        };
        assert!(err.to_string().contains(expected), "{field}: {err}");
    }
}
