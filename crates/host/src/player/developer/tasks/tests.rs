use super::*;
use std::{
    fs,
    path::PathBuf,
    process::Command as Rustc,
    sync::{LazyLock, atomic::Ordering::Release},
};

#[test]
fn strict_requests_and_late_or_foreign_generations() {
    for text in [
        r#"{"wait":"watch","args":["sample/shop/sold",1,{"bin":"1","b\u0069n":"2"},"items",20],"output":""}"#,
        r#"{"wait":"next","args":[],"output":""}"#,
        r#"{"wait":"next","wait":"done","output":""}"#,
        r#"{"wait":"next","output":"","world":"123"}"#,
        r#"{"wait":"event","args":["sample/shop/sold",1,"1"],"output":""}"#,
        r#"{"wait":"event","args":["sample/shop/sold",0.5,{}],"output":""}"#,
        r#"{"wait":"unknown","output":""}"#,
    ] {
        assert!(serde_json::from_str::<Step>(text).is_err(), "{text}");
    }
    let current = AtomicU64::new(7);
    let wake = Wake::new().unwrap();
    let mut tasks = Tasks::new("fixture", &current, &wake);
    let key = tasks.reserve(None).unwrap();
    assert!(tasks.command(Command::Cancel(key), 7).is_err());
    assert!(tasks.reserve(Some(key)).is_err());
    assert!(
        tasks
            .start(vec![0], None, 6)
            .unwrap_err()
            .contains("World changed")
    );
    assert!(
        tasks
            .start(vec![0], None, 7)
            .unwrap_err()
            .contains("preparation")
    );
    assert!(tasks.start(vec![0; MAX_WASM + 1], None, 7).is_err());
    assert!(tasks.live.is_empty());
}

#[test]
fn transform_task_identifies_its_point_and_rejects_changes_of_owner_or_kind() {
    let current = AtomicU64::new(7);
    let wake = Wake::new().unwrap();
    let mut tasks = Tasks::new("fixture", &current, &wake);
    let key = tasks.reserve(None).unwrap();
    let mut info = Record::new(key, 7, 0);
    info.status = Status::Pending;
    info.script = Some(Script::Transform("guild/bonus".into()));
    info.operation = Some("guild/points/adjust".into());
    tasks.live.push(Task {
        info,
        issued: key.generation,
        guest: None,
        stream: None,
    });
    let before = tasks.command(Command::List, 7).unwrap();
    let row = &before["tasks"][0];
    assert_eq!(row["transform"], "guild/bonus");
    assert_eq!(row["operation"], "guild/points/adjust");
    assert!(row.get("provider").is_none());
    for script in [
        Script::Provider("guild/bonus".into()),
        Script::Transform("guild/other".into()),
    ] {
        let error = tasks.publish(vec![0], Some(key), script, 7).unwrap_err();
        assert!(error.contains("same script kind and owner"));
    }
    assert!(
        tasks
            .start(vec![0], Some(key), 7)
            .unwrap_err()
            .contains(":transform")
    );
    assert_eq!(tasks.command(Command::List, 7).unwrap(), before);
    assert_eq!(tasks.live[0].issued, key.generation);
}

#[test]
fn worst_case_transcripts_fit_the_channel_and_report_loss() {
    let make = || {
        let mut record = Record::new(
            Key {
                id: u64::MAX,
                generation: u64::MAX,
            },
            u64::MAX,
            u64::MAX.into(),
        );
        record.game.position = Some(u64::MAX.to_string());
        record.polls = u64::MAX;
        record.last_us = u64::MAX.into();
        record.game.gaps = u64::MAX;
        record.game.event = "WorldEntered".into();
        record.append("🦀".repeat(512)).unwrap();
        record.append("\0".repeat(2048)).unwrap();
        assert!(record.dropped_bytes > 2048);
        assert!(record.append("a".repeat(2049)).is_err());
        record.fail("\0".repeat(128));
        record
    };
    let rows: Vec<_> = (0..TASK_READERS + HISTORY).map(|_| make()).collect();
    let reply = json!({"result":{"tasks":rows,"evicted":u64::MAX}});
    assert!(reply.to_string().len() < gatekit_session::inspector::LIMIT);
    let current = AtomicU64::new(7);
    let wake = Wake::new().unwrap();
    let mut tasks = Tasks::new("fixture", &current, &wake);
    for row in rows {
        tasks.archive(row);
    }
    let result = tasks.command(Command::List, 7).unwrap();
    assert_eq!(result["evicted"], TASK_READERS);
    assert_eq!(result["tasks"].as_array().unwrap().len(), HISTORY);
}

pub(super) static MODULE: LazyLock<Vec<u8>> = LazyLock::new(|| compile("plain"));

pub(super) fn compile(variant: &str) -> Vec<u8> {
    let path = std::env::current_exe()
        .unwrap()
        .with_file_name(format!("task-{variant}-{}.wasm", std::process::id()));
    assert!(!path.exists());
    let source =
        PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("src/player/developer/tasks/tests/guest.rs");
    let output = Rustc::new(std::env::var_os("RUSTC").unwrap_or_else(|| "rustc".into()))
        .args([
            "--target=wasm32-unknown-unknown",
            "--edition=2024",
            "--crate-type=cdylib",
            "-O",
            "-Cpanic=abort",
            "-Cstrip=symbols",
        ])
        .args(["--cfg", variant])
        .arg(source)
        .arg("-o")
        .arg(&path)
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let bytes = fs::read(&path).unwrap();
    fs::remove_file(path).unwrap();
    bytes
}

/// Start with an owned event reader in place of the game's catalog and SDL
/// snapshot. All subsequent publication, retirement and polls use Host code.
fn prepare(
    tasks: &mut Tasks<'_>,
    replace: Option<Key>,
    baseline: Result<(), String>,
) -> (Key, impl FnMut(u32) -> bool + use<>) {
    let key = tasks.reserve(replace).unwrap();
    let world = tasks.current.load(Acquire);
    let (stream, send) = Delivery::fixture(tasks.wake, baseline);
    let task = Task {
        info: Record::new(key, world, 0),
        issued: key.generation,
        guest: Some(wasm::Task::load(&MODULE).unwrap()),
        stream: Some(stream),
    };
    let ack = tasks.admit(task, replace).unwrap();
    assert_eq!(ack["status"], "Preparing");
    (key, send)
}

#[test]
#[ignore = "requires rustc with wasm32-unknown-unknown"]
fn replacement_is_atomic_and_rollback_preserves_queued_facts() {
    let current = AtomicU64::new(7);
    let wake = Wake::new().unwrap();
    let mut tasks = Tasks::new("fixture", &current, &wake);
    let (old, mut send) = prepare(&mut tasks, None, Ok(()));
    tasks.pump(|_| {});
    assert_eq!(tasks.live[0].info.status, Status::Pending);
    assert!(tasks.start(vec![0], Some(old), 7).is_err());
    let (bad, mut rejected) = prepare(&mut tasks, Some(old), Err("source rejected".into()));
    assert!(tasks.reserve(Some(old)).is_err());
    assert!(send(1));
    tasks.pump(|_| {});
    assert!(!rejected(1));
    assert_eq!(tasks.history.back().unwrap().key, bad);
    assert_eq!(tasks.history.back().unwrap().status, Status::Failed);
    assert_eq!(tasks.live[0].info.output, "1");
    let (cancelled, mut cancelled_send) = prepare(&mut tasks, Some(old), Ok(()));
    let finish = tasks
        .live
        .last_mut()
        .unwrap()
        .stream
        .as_mut()
        .unwrap()
        .hold();
    let waiting = tasks.snapshot().unwrap();
    assert!(send(1));
    tasks.pump(|_| panic!("pending snapshot must not admit a poll"));
    tasks.command(Command::Cancel(cancelled), 7).unwrap();
    assert!(cancelled_send(1));
    tasks.pump(|_| {});
    assert_eq!(tasks.live[0].info.output, "1\n2");
    let (new, mut successor) = prepare(&mut tasks, Some(old), Ok(()));
    finish();
    assert!(waiting.upgrade().is_none());
    assert!(!cancelled_send(1));
    assert!(new.generation > cancelled.generation);
    assert!(send(1));
    assert!(successor(1));
    tasks.pump(|_| {});
    assert!(!send(1));
    assert_eq!(tasks.history.back().unwrap().status, Status::Replaced);
    assert_eq!(tasks.history.back().unwrap().output, "1\n2");
    assert!(tasks.command(Command::Cancel(old), 7).is_err());
    assert!(tasks.reserve(Some(old)).is_err());
    tasks.pump(|_| {});
    tasks.pump(|_| panic!("duplicate delivery"));
    assert_eq!(tasks.live[0].info.output, "1");
    let (_, mut next) = prepare(&mut tasks, Some(new), Ok(()));
    tasks.command(Command::Cancel(new), 7).unwrap();
    assert!(!next(1));
    assert!(!successor(1));
    assert!(tasks.live.is_empty());
}

#[test]
#[ignore = "requires rustc with wasm32-unknown-unknown"]
fn trap_budget_gap_and_world_are_local_to_the_original_generation() {
    let current = AtomicU64::new(7);
    let wake = Wake::new().unwrap();
    let mut tasks = Tasks::new("fixture", &current, &wake);
    let (key, mut good) = prepare(&mut tasks, None, Ok(()));
    let (_, mut trap) = prepare(&mut tasks, None, Ok(()));
    let (_, mut fuel) = prepare(&mut tasks, None, Ok(()));
    let (_, mut slow) = prepare(&mut tasks, None, Ok(()));
    tasks.pump(|_| {});
    assert!(good(1));
    assert!(trap(2));
    assert!(fuel(3));
    for _ in 0..65 {
        slow(1);
    }
    tasks.pump(|_| {});
    assert_eq!(tasks.live.len(), 1);
    assert_eq!(tasks.live[0].info.key, key);
    assert_eq!(tasks.history.len(), 3);
    assert!(tasks.history.iter().any(|r| r.game.gaps == 1));
    assert!(
        tasks
            .history
            .iter()
            .any(|r| r.error.as_ref().is_some_and(|e| e.contains("fuel")))
    );
    assert!(
        tasks
            .history
            .iter()
            .any(|r| r.error.as_ref().is_some_and(|e| e.contains("unreachable")))
    );
    assert!(!trap(1));
    assert!(!fuel(1));
    assert!(good(1));
    current.store(8, Release);
    tasks.pump(|_| {});
    assert_eq!(tasks.live[0].info.game.event, "WorldLeft");
    assert!(!good(1));
    tasks.pump(|_| {});
    assert_eq!(tasks.live[0].info.game.event, "WorldEntered");
    assert_eq!(tasks.live[0].info.game.world, 8);
    assert_eq!(tasks.live[0].info.output, "1\nleft\nentered");
    tasks.pump(|_| panic!("same generation woke twice"));
    current.store(0, Release);
    tasks.pump(|_| panic!("world waiter woke on leave"));
    let command = Command::Start {
        wasm: MODULE.clone(),
        replace: Some(key),
    };
    let row = tasks.command(command, 0).unwrap();
    assert_eq!(row["status"], "Pending");
    current.store(9, Release);
    tasks.pump(|_| {});
    assert_eq!(tasks.live[0].info.output, "entered");
    let (_, mut waiting) = prepare(&mut tasks, None, Ok(()));
    tasks.pump(|_| {});
    drop(tasks);
    assert!(!waiting(1));
}

#[test]
#[ignore = "requires rustc with wasm32-unknown-unknown"]
fn leave_during_preparation_rejects_the_candidate_and_resumes_the_incumbent() {
    let current = AtomicU64::new(7);
    let wake = Wake::new().unwrap();
    let mut tasks = Tasks::new("fixture", &current, &wake);
    let (old, mut send) = prepare(&mut tasks, None, Ok(()));
    tasks.pump(|_| {});
    let (candidate, mut successor) = prepare(&mut tasks, Some(old), Ok(()));
    assert!(send(1));
    assert!(successor(1));
    current.store(0, Release);
    tasks.pump(|_| {});
    let failed = tasks.history.back().unwrap();
    assert_eq!(failed.key, candidate);
    assert_eq!(failed.status, Status::Failed);
    assert!(failed.error.as_ref().unwrap().contains("WorldLeft"));
    assert!(!send(1));
    assert!(!successor(1));
    assert_eq!(tasks.live.len(), 1);
    assert_eq!(tasks.live[0].info.key, old);
    assert_eq!(tasks.live[0].info.output, "left");
    tasks.pump(|_| panic!("replayed a stale notification"));
    current.store(8, Release);
    tasks.pump(|_| {});
    assert_eq!(tasks.live[0].info.output, "left\nentered");
    assert!(tasks.replacing.is_none());
}

#[test]
#[ignore = "requires rustc with wasm32-unknown-unknown"]
fn imports_memory_and_live_slot_limits_preserve_the_incumbent() {
    let current = AtomicU64::new(7);
    let wake = Wake::new().unwrap();
    let mut tasks = Tasks::new("fixture", &current, &wake);
    let (key, mut send) = prepare(&mut tasks, None, Ok(()));
    tasks.pump(|_| {});
    assert!(
        tasks
            .start(compile("wasi_fixture"), Some(key), 7)
            .unwrap_err()
            .contains("imports")
    );
    assert!(
        tasks
            .start(compile("memory_fixture"), Some(key), 7)
            .is_err()
    );
    for _ in 1..ACTIVE {
        tasks.start(MODULE.clone(), None, 7).unwrap();
    }
    assert!(tasks.start(MODULE.clone(), None, 7).is_err());
    assert!(send(1));
    tasks.pump(|_| {});
    assert_eq!(tasks.live[0].info.output, "1");
    let (_, mut next) = prepare(&mut tasks, Some(key), Ok(()));
    assert!(next(1));
    tasks.pump(|_| {});
    assert_eq!(tasks.live.len(), ACTIVE);
    assert!(!send(1));
}

/// Set GATEKIT_TASK_SAMPLE to an optional compiled Event script accepting
/// the controlled key and awaiting successive facts. The default Rust guest
/// uses the same journal, worker, store and bounded output path.
#[test]
#[ignore = "manual idle and notification cost, requires wasm32-unknown-unknown"]
fn notification_cost() {
    use std::hint::black_box;
    let current = AtomicU64::new(7);
    let wake = Wake::new().unwrap();
    let mut tasks = Tasks::new("fixture", &current, &wake);
    let (_, mut send) = prepare(&mut tasks, None, Ok(()));
    if let Some(file) = std::env::var_os("GATEKIT_TASK_SAMPLE") {
        let bytes = fs::read(file).unwrap();
        assert!(bytes.len() <= MAX_WASM);
        let start = Instant::now();
        let mut guest = wasm::Task::load(&bytes).unwrap();
        let load = start.elapsed();
        let row = json!({"event":"Start","world":"7","controlled":{"uuid":vec![1u8;16],"instance":"9007199254740993"}});
        let start = Instant::now();
        let first = guest.poll(row.to_string().as_bytes()).unwrap();
        let elapsed = start.elapsed();
        assert!(matches!(
            serde_json::from_slice::<Step>(&first).unwrap(),
            Step::Event { .. }
        ));
        tasks.live[0].guest = Some(guest);
        println!(
            "sample bytes={} load={load:?} start={elapsed:?}",
            bytes.len()
        );
    }
    tasks.pump(|_| {});
    assert_eq!(tasks.live[0].info.game.event, "Ready");
    let mut idle = Vec::with_capacity(10000);
    let mut resume = Vec::with_capacity(1000);
    let before = wasm::metrics();
    for _ in 0..10000 {
        let started = Instant::now();
        black_box(&mut tasks).pump(|_| panic!("empty poll"));
        assert!(tasks.snapshot().is_none());
        idle.push(started.elapsed().as_nanos());
    }
    assert_eq!(tasks.live[0].info.polls, 1);
    assert_eq!(wasm::metrics(), before);
    for i in 0..1050 {
        assert!(send(1));
        let started = Instant::now();
        tasks.pump(|s| {
            black_box(s);
        });
        let cost = started.elapsed().as_nanos();
        assert_eq!(tasks.live[0].info.polls, i + 2);
        if i >= 50 {
            resume.push(cost);
        }
    }
    for (name, mut values) in [("idle", idle), ("resume", resume)] {
        values.sort_unstable();
        let n = values.len();
        println!(
            "{name} n={n} ns p50={} p95={} p99={} max={}",
            values[n / 2 - 1],
            values[n * 95 / 100 - 1],
            values[n * 99 / 100 - 1],
            values[n - 1]
        );
    }
    let after = wasm::metrics();
    println!(
        "idle polls=0 resumes=1050 memory={} mean fuel={}",
        after.memory,
        (after.fuel - before.fuel) / 1050
    );
}
