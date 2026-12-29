static DEBUGGER_TEST_SERIAL: std::sync::Mutex<()> = std::sync::Mutex::new(());
#[path = "../src/test_support.rs"]
mod test_support;
use gatekit_tadpole::{analysis::*, memory::Process, protocol::Session};
use serde_json::json;
struct Fixture {
    child: std::process::Child,
    hello: serde_json::Value,
    reader: std::io::BufReader<std::process::ChildStdout>,
}
impl Fixture {
    fn new() -> Self {
        Self::with_flag("--fixture")
    }

    fn with_flag(flag: &str) -> Self {
        use std::io::BufRead;
        let mut child = std::process::Command::new(env!("CARGO_BIN_EXE_tadpole"))
            .arg(flag)
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::piped())
            .spawn()
            .unwrap();
        let mut reader = std::io::BufReader::new(child.stdout.take().unwrap());
        let mut line = String::new();
        reader.read_line(&mut line).unwrap();
        let hello = serde_json::from_str(&line).unwrap();
        Self {
            child,
            hello,
            reader,
        }
    }
    fn send(&mut self, text: &str) {
        use std::io::Write;
        let stdin = self.child.stdin.as_mut().unwrap();
        stdin.write_all(text.as_bytes()).unwrap();
        stdin.flush().unwrap();
    }

    // The cold fixture advertises addresses before spawning the command thread.
    // Confirm that thread is running before selecting threads or starting a watch.
    fn worker_id(&mut self) -> u32 {
        self.send("worker-id\n");
        let tid = self.read_line().parse().unwrap();
        assert_ne!(tid, 0);
        tid
    }

    fn run_patched_function(&mut self) -> u32 {
        self.send("run\n");
        self.read_line().parse().unwrap()
    }

    fn read_line(&mut self) -> String {
        use std::io::BufRead;
        let mut line = String::new();
        self.reader.read_line(&mut line).unwrap();
        line.trim().to_owned()
    }
}
impl Drop for Fixture {
    fn drop(&mut self) {
        use std::io::Write;
        if let Some(stdin) = self.child.stdin.as_mut() {
            let _ = stdin.write_all(b"quit\n");
            let _ = stdin.flush();
        }
        for _ in 0..50 {
            if self.child.try_wait().is_ok_and(|status| status.is_some()) {
                return;
            }
            std::thread::sleep(std::time::Duration::from_millis(2));
        }
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}
fn wait_job(session: &mut Session, id: u64, field: &str) -> serde_json::Value {
    let until = std::time::Instant::now() + std::time::Duration::from_secs(8);
    loop {
        let status = session
            .execute(json!({"op":"job_status","job_id":id}))
            .unwrap();
        if status[field] == true {
            return status;
        }
        assert!(
            !(field == "ready" && status["done"] == true),
            "job completed before readiness: {:?}",
            session.execute(json!({"op":"job_result","job_id":id}))
        );
        assert!(std::time::Instant::now() < until, "job timed out: {status}");
        std::thread::sleep(std::time::Duration::from_millis(5));
    }
}
#[test]
fn conditional_data_trigger_steps_and_function_return_boundary() {
    let _serial = DEBUGGER_TEST_SERIAL
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    let mut fixture = Fixture::new();
    let worker = fixture.worker_id();
    let mut session = Session::default();
    session
        .execute(json!({"op":"attach","pid":fixture.child.id()}))
        .unwrap();
    let address = fixture.hello["action_address"].as_u64().unwrap();
    let condition = json!({"kind":"scalar","source":{"kind":"watched"},"type":"u64","relation":"equal","value":"14"});
    let id=session.execute(json!({"op":"watch_start","address":address,"size":8,"duration_ms":3000,"max_hits":1,"when":condition})).unwrap()["job_id"].as_u64().unwrap();
    wait_job(&mut session, id, "ready");
    fixture.send("action\naction\n");
    wait_job(&mut session, id, "done");
    let result = session
        .execute(json!({"op":"job_result","job_id":id}))
        .unwrap();
    assert_eq!(result["condition_skipped"], 1);
    assert_eq!(result["hits"].as_array().unwrap().len(), 1);
    assert_eq!(result["hits"][0]["tid"], worker);
    assert_eq!(result["hits"][0]["watched"]["bytes"][0], 14);
    assert_eq!(result["stop_error"], serde_json::Value::Null);
    assert_eq!(result["detached"], true);
    // Explanation still works after detach, using captured code and registers only.
    session.execute(json!({"op":"detach"})).unwrap();
    let explained = session
        .execute(json!({"op":"explain_hit","hit":result["hits"][0],"watched":address,"size":8}))
        .unwrap();
    assert!(!explained["candidates"].as_array().unwrap().is_empty());
    session
        .execute(json!({"op":"attach","pid":fixture.child.id()}))
        .unwrap();
    let id=session.execute(json!({"op":"watch_trace_start","address":address,"size":8,"duration_ms":3000,"max_steps":12,"when":{"kind":"scalar","source":{"kind":"watched"},"type":"u64","relation":"equal","value":"28"}})).unwrap()["job_id"].as_u64().unwrap();
    wait_job(&mut session, id, "ready");
    fixture.send("action\naction\n");
    wait_job(&mut session, id, "done");
    let trace = session
        .execute(json!({"op":"job_result","job_id":id}))
        .unwrap();
    let hits = trace["hits"].as_array().unwrap();
    assert_eq!(hits.len(), 12);
    assert_eq!(hits[0]["kind"], "data_trigger");
    assert_eq!(hits[0]["watched"]["bytes"][0], 28);
    assert_eq!(
        hits[0]["next_code"]["instruction"]["address"],
        hits[0]["rip"]
    );
    assert!(hits.iter().skip(1).all(|hit| hit["kind"] == "single_step"
        && hit["tid"] == hits[0]["tid"]
        && hit["code"]["instruction"]["valid"] == true));
    assert_eq!(trace["condition_skipped"], 1);
    assert_eq!(trace["detached"], true);
    let id=session.execute(json!({"op":"trace_start","address":fixture.hello["action_code"],"duration_ms":3000,"max_steps":1000,"until_return":true})).unwrap()["job_id"].as_u64().unwrap();
    wait_job(&mut session, id, "ready");
    fixture.send("action\n");
    wait_job(&mut session, id, "done");
    let trace = session
        .execute(json!({"op":"job_result","job_id":id}))
        .unwrap();
    assert_eq!(trace["stop_reason"], "return_reached");
    assert_eq!(trace["invocation_return"]["observed"], true);
    assert_eq!(
        trace["hits"].as_array().unwrap().last().unwrap()["rip"],
        trace["invocation_return"]["address"]
    );
    assert_eq!(trace["detached"], true);
    assert_eq!(trace["stop_error"], serde_json::Value::Null);
    let id=session.execute(json!({"op":"breakpoint_start","address":fixture.hello["action_code"],"duration_ms":3000,"max_hits":1,"when":{"kind":"memory","source":{"kind":"absolute","address":0},"pattern":"00"}})).unwrap()["job_id"].as_u64().unwrap();
    wait_job(&mut session, id, "ready");
    fixture.send("action\n");
    let status = wait_job(&mut session, id, "done");
    assert_eq!(status["failed"], true);
    let partial = session
        .execute(json!({"op":"job_result","job_id":id}))
        .unwrap();
    assert_eq!(partial["stop_reason"], "error");
    assert!(
        partial["stop_error"]
            .as_str()
            .unwrap()
            .contains("condition")
    );
    assert_eq!(partial["detached"], true);
    assert_eq!(partial["registers_restored"], true);
    assert!(fixture.child.try_wait().unwrap().is_none());
}
#[test]
fn asynchronous_watch_allows_reads_cancels_and_preserves_artifact() {
    let _serial = DEBUGGER_TEST_SERIAL
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    use std::io::Write;
    let root = crate::test_support::scratch().join(format!(
        "tadpole-job-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    std::fs::create_dir(&root).unwrap();
    let output = root.join("watch.json");
    let mut fixture = Fixture::new();
    let worker = fixture.worker_id();
    let child = &mut fixture.child;
    let hello = &fixture.hello;
    let mut session = Session::default();
    session
        .execute(json!({"op":"attach","pid":child.id()}))
        .unwrap();
    let job=session.execute(json!({"op":"watch_start","address":hello["action_address"],"size":8,"duration_ms":30000,"max_hits":100,"output":output})).unwrap()["job_id"].as_u64().unwrap();
    let until = std::time::Instant::now() + std::time::Duration::from_secs(5);
    while session
        .execute(json!({"op":"job_status","job_id":job}))
        .unwrap()["ready"]
        != true
    {
        assert!(std::time::Instant::now() < until);
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    assert_eq!(
        session
            .execute(json!({"op":"read","address":hello["action_address"],"size":8}))
            .unwrap()["bytes"],
        json!(vec![0; 8])
    );
    child
        .stdin
        .as_mut()
        .unwrap()
        .write_all(b"action\n")
        .unwrap();
    while session
        .execute(json!({"op":"read","address":hello["action_address"],"size":8}))
        .unwrap()["bytes"][0]
        != 7
    {
        assert!(std::time::Instant::now() < until);
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    while session
        .execute(json!({"op":"job_status","job_id":job}))
        .unwrap()["hits"]
        .as_u64()
        .unwrap()
        == 0
    {
        if std::time::Instant::now() >= until {
            let cancelled = session.execute(json!({"op":"job_cancel","job_id":job,"wait":true}));
            let result = session.execute(json!({"op":"job_result","job_id":job}));
            child.stdin.as_mut().unwrap().write_all(b"quit\n").ok();
            let exit = child.wait();
            panic!(
                "async watch missed a completed action; cancel={cancelled:?}; result={result:?}; fixture={exit:?}; artifact={}",
                output.display()
            );
        }
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    let cancelled = session
        .execute(json!({"op":"job_cancel","job_id":job,"wait":true}))
        .unwrap();
    assert_eq!(cancelled["done"], true);
    session.execute(json!({"op":"detach"})).unwrap();
    let result = session
        .execute(json!({"op":"job_result","job_id":job}))
        .unwrap();
    assert_eq!(result["stop_reason"], "cancelled");
    assert_eq!(result["detached"], true);
    assert_eq!(result["registers_restored"], true);
    assert_eq!(result["hits"].as_array().unwrap().len(), 1);
    assert_eq!(result["hits"][0]["tid"], worker);
    let artifact: serde_json::Value =
        serde_json::from_slice(&std::fs::read(&output).unwrap()).unwrap();
    assert_eq!(artifact["result"], result);
    assert_eq!(artifact["pid"], child.id());
    session
        .execute(json!({"op":"job_forget","job_id":job}))
        .unwrap();
    assert_eq!(session.execute(json!({"op":"jobs"})).unwrap(), json!([]));
    child.stdin.as_mut().unwrap().write_all(b"quit\n").unwrap();
    assert!(child.wait().unwrap().success());
    test_support::remove_owned_temp(&root);
}
#[test]
fn persistent_signed_scan_and_recursive_layout_workflow() {
    let root = crate::test_support::scratch().join(format!(
        "tadpole-native-layout-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    std::fs::create_dir(&root).unwrap();
    let initial = root.join("initial");
    let refined = root.join("refined");
    let mut values = Box::new([-10i32, 10, 20]);
    let address = values.as_mut_ptr() as u64;
    let mut session = Session::default();
    session
        .execute(json!({"op":"attach","pid":std::process::id()}))
        .unwrap();
    let scan=session.execute(json!({"op":"scan_begin","address":address,"size":12,"type":"i32","alignment":4,"directory":initial})).unwrap();
    assert_eq!(scan["candidates"], 3);
    values[0] = -9;
    let scan = session
        .execute(
            json!({"op":"scan_refine","source":initial,"directory":refined,"mode":"increased"}),
        )
        .unwrap();
    assert_eq!(scan["candidates"], 1);
    let results = session
        .execute(json!({"op":"scan_results","source":refined}))
        .unwrap();
    assert_eq!(results["values"][0]["address"], address);
    assert_eq!(results["values"][0]["value"], "-9");
    #[repr(C)]
    struct Node {
        value: i32,
        _pad: u32,
        next: u64,
    }
    let mut node = Box::new(Node {
        value: -9,
        _pad: 0,
        next: 0,
    });
    let at = (&mut *node as *mut Node) as u64;
    node.next = at;
    let catalogue = json!({"Node":{"name":"Node","size":16,"fields":[{"name":"value","offset":0,"value":{"kind":"scalar","type":"i32"}},{"name":"next","offset":8,"value":{"kind":"pointer","layout":"Node"}}]}});
    session
        .execute(json!({"op":"layout_define","layouts":catalogue}))
        .unwrap();
    let view = session
        .execute(json!({"op":"layout_read","name":"Node","address":at,"max_depth":1}))
        .unwrap();
    assert_eq!(view["fields"][0]["value"], "-9");
    assert_eq!(view["fields"][1]["children"][0]["value"], "-9");
    assert_eq!(view["truncated"], true);
    let saved = root.join("session.json");
    session.execute(json!({"op":"save","path":saved})).unwrap();
    let mut loaded = Session::default();
    loaded.execute(json!({"op":"load","path":saved})).unwrap();
    assert_eq!(
        loaded.execute(json!({"op":"layouts"})).unwrap(),
        catalogue_with_defaults(catalogue)
    );
    // Both paths are children of the unique directory created by this test.
    test_support::remove_owned_temp(&root);
}
fn catalogue_with_defaults(value: serde_json::Value) -> serde_json::Value {
    serde_json::to_value(
        serde_json::from_value::<gatekit_tadpole::layouts::Catalogue>(value).unwrap(),
    )
    .unwrap()
}
#[test]
fn trace_deadline_waits_for_selected_thread_trap_and_detaches_cleanly() {
    let _serial = DEBUGGER_TEST_SERIAL
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    use std::io::{BufRead, BufReader, Write};
    use std::process::{Command, Stdio};
    let mut child = Command::new(env!("CARGO_BIN_EXE_tadpole"))
        .arg("--fixture")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let mut reader = BufReader::new(child.stdout.take().unwrap());
    let mut line = String::new();
    reader.read_line(&mut line).unwrap();
    let hello: serde_json::Value = serde_json::from_str(&line).unwrap();
    let mut input = child.stdin.take().unwrap();
    let started = std::time::Instant::now();
    let result = gatekit_tadpole::debugger::capture_with_ready(
        child.id(),
        gatekit_tadpole::debugger::DebugOptions {
            address: hello["block_code"].as_u64().unwrap(),
            size: 1,
            read_write: false,
            duration_ms: 200,
            max_hits: 100000,
            trace: true,
            execute: false,
            memory_probes: vec![],
            stack_frames: 0,
        },
        || {
            input.write_all(b"block\n")?;
            input.flush()?;
            Ok(())
        },
    )
    .unwrap();
    assert!(
        started.elapsed() < std::time::Duration::from_secs(8),
        "deadline exceeded: {:?}",
        started.elapsed()
    );
    assert!(!result.hits.is_empty());
    assert_eq!(result.stop_reason, "deadline");
    assert!(
        result.detached && result.registers_restored,
        "cleanup: {:?}",
        result.cleanup_errors
    );
    assert!(result.cleanup_errors.is_empty());
    assert!(result.interruption_thread.is_none());
    assert!(child.try_wait().unwrap().is_none());
    let process = Process::open(child.id(), false).unwrap();
    let until = std::time::Instant::now() + std::time::Duration::from_secs(6);
    loop {
        let completed = u64::from_le_bytes(
            process
                .read(hello["block_done_address"].as_u64().unwrap(), 8)
                .unwrap()
                .try_into()
                .unwrap(),
        );
        if completed > 0 {
            break;
        }
        assert!(
            std::time::Instant::now() < until,
            "blocked fixture failed to resume after native detach"
        );
        std::thread::sleep(std::time::Duration::from_millis(20));
    }
    assert!(
        child.try_wait().unwrap().is_none(),
        "pending TF killed target after its kernel wait returned"
    );
    input.write_all(b"quit\n").unwrap();
    assert!(child.wait().unwrap().success());
}
#[test]
fn native_memory_roundtrip_and_precondition() {
    let mut cell = Box::new(0x12345678u64);
    let address = (&mut *cell as *mut u64) as u64;
    let p = Process::open(std::process::id(), true).unwrap();
    assert_eq!(p.read(address, 8).unwrap(), cell.to_le_bytes());
    assert!(p.write(address, &[0; 8], &[1; 8]).is_err());
    p.write(address, &cell.to_le_bytes(), &99u64.to_le_bytes())
        .unwrap();
    assert_eq!(*cell, 99);
    assert!(
        p.regions()
            .unwrap()
            .iter()
            .any(|r| r.base <= address && address < r.base + r.size && r.writable)
    );
    assert!(!p.modules().unwrap().is_empty());
    assert!(p.read(0, 8).is_err());
}
#[test]
fn workflow() {
    let mut value = Box::new([1u32, 2, 3, 4]);
    let address = value.as_mut_ptr() as u64;
    let mut s = Session::default();
    s.execute(json!({"op":"attach","pid":std::process::id(),"write":true}))
        .unwrap();
    s.execute(json!({"op":"snapshot","label":"before","address":address,"size":16}))
        .unwrap();
    value[1] = 7;
    s.execute(json!({"op":"snapshot","label":"after","address":address,"size":16}))
        .unwrap();
    let diff = s
        .execute(
            json!({"op":"filter","before":"before","after":"after","width":4,"mode":"increased"}),
        )
        .unwrap();
    assert_eq!(diff[0]["address"], address + 4);
    let scan = s
        .execute(json!({"op":"scan","address":address,"size":16,"pattern":"07 00 00 00"}))
        .unwrap();
    assert_eq!(scan["addresses"][0], address + 4);
    let p = Process::open(std::process::id(), false).unwrap();
    let a = Snapshot {
        creation_filetime: p.creation_filetime,
        pid: p.pid,
        address,
        label: "a".into(),
        bytes: p.read(address, 16).unwrap(),
    };
    assert!(gatekit_tadpole::analysis::diff(&a, &a).unwrap().is_empty());
}
#[test]
fn hardware_watch_fixture() {
    let _serial = DEBUGGER_TEST_SERIAL
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    use std::{
        io::{BufRead, BufReader, Write},
        process::{Command, Stdio},
    };
    let mut child = Command::new(env!("CARGO_BIN_EXE_tadpole"))
        .arg("--fixture")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let mut reader = BufReader::new(child.stdout.take().unwrap());
    let mut line = String::new();
    reader.read_line(&mut line).unwrap();
    let v: serde_json::Value = serde_json::from_str(&line).unwrap();
    let mut handles_before = 0;
    unsafe {
        windows_sys::Win32::System::Threading::GetProcessHandleCount(
            windows_sys::Win32::System::Threading::GetCurrentProcess(),
            &mut handles_before,
        );
    }
    let tids = gatekit_tadpole::memory::threads(child.id()).unwrap();
    assert!(!tids.is_empty());
    let regs = gatekit_tadpole::debugger::registers(tids[0], None).unwrap();
    assert_ne!(regs["rip"], 0);
    let result = gatekit_tadpole::debugger::watch(
        child.id(),
        v["address"].as_u64().unwrap(),
        8,
        false,
        500,
        10,
    );
    let watch = result.as_ref().unwrap();
    assert!(
        watch.detached && watch.registers_restored && watch.cleanup_errors.is_empty(),
        "watch cleanup {:?}",
        watch.cleanup_errors
    );
    for iteration in 0..20 {
        let deadline_trace =
            gatekit_tadpole::debugger::trace(child.id(), v["code"].as_u64().unwrap(), 20, 100000)
                .unwrap_or_else(|e| panic!("trace {iteration}: {e}; exit {:?}", child.try_wait()));
        if !(deadline_trace.detached
            && deadline_trace.registers_restored
            && deadline_trace.cleanup_errors.is_empty())
        {
            child.stdin.as_mut().unwrap().write_all(b"quit\n").ok();
            let status = child.wait();
            panic!(
                "trace {iteration} cleanup, fixture status={status:?}: {}",
                serde_json::to_string(&deadline_trace).unwrap()
            );
        }
        assert_ne!(deadline_trace.stop_reason, "process_exit");
    }
    let trace = gatekit_tadpole::debugger::trace(child.id(), v["code"].as_u64().unwrap(), 1000, 20);
    child.stdin.as_mut().unwrap().write_all(b"quit\n").ok();
    let status = child.wait().unwrap();
    assert!(status.success(), "child status {status:?}; trace {trace:?}");
    let mut handles_after = 0;
    unsafe {
        windows_sys::Win32::System::Threading::GetProcessHandleCount(
            windows_sys::Win32::System::Threading::GetCurrentProcess(),
            &mut handles_after,
        );
    }
    assert!(
        handles_after <= handles_before + 4,
        "debugger handle leak: {handles_before} -> {handles_after}"
    );
    let trace = trace.unwrap();
    assert_eq!(trace.hits.len(), 20);
    assert_eq!(trace.stop_reason, "hit_limit");
    let result = result.unwrap();
    assert!(!result.hits.is_empty(), "no real hardware hits");
    assert!(result.hits.iter().all(|h| h.rip != 0));
}

#[test]
fn patch_changes_and_restores_owned_function_during_verified_global_stop() {
    use windows_sys::Win32::System::Memory::*;
    let _serial = DEBUGGER_TEST_SERIAL
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    let mut fixture = Fixture::with_flag("--fixture-patch");
    let original = [0xb8u8, 41, 0, 0, 0, 0xc3]; // mov eax, 41; ret
    let address = fixture.hello["code"].as_u64().unwrap();
    assert_eq!(fixture.run_patched_function(), 41);
    let read_only = Process::open(fixture.child.id(), false).unwrap();
    let mut refused = gatekit_tadpole::replacement::Replacement::prepare(
        &read_only,
        address,
        &original,
        &[0xb8, 77, 0, 0, 0, 0xc3],
    )
    .unwrap();
    let failed = refused.apply(&read_only).unwrap();
    assert!(!failed.verified);
    assert!(matches!(
        failed.state,
        gatekit_tadpole::replacement::State::Uncertain
    ));
    assert!(failed.error.is_some());
    assert!(failed.stop.unwrap().detached);
    assert_eq!(failed.bytes.as_deref(), Some("b8 29 00 00 00 c3"));
    assert_eq!(failed.protection, Some(PAGE_EXECUTE_READ));
    assert_eq!(fixture.run_patched_function(), 41);
    let mut session = gatekit_tadpole::protocol::Session::default();
    session
        .execute(json!({"op":"attach","pid":fixture.child.id(),"write":true}))
        .unwrap();
    assert!(
        session
            .execute(json!({
                "op":"patch_prepare","address":address,"expected":"b8 29","bytes":"b8 4d"
            }))
            .is_err()
    );
    let interior = session
        .execute(json!({
            "op":"patch_prepare","address":address+1,"expected":"29 00","bytes":"90 90"
        }))
        .err()
        .unwrap()
        .to_string();
    assert!(interior.contains("allocation entry"), "{interior}");
    let plan = session
        .execute(json!({
            "op":"patch_prepare","address":address,
            "expected":"b8 29 00 00 00 c3","bytes":"b8 4d 00 00 00 c3"
        }))
        .unwrap();
    assert_eq!(plan["plan"]["anchor_kind"], "private_allocation_entry");
    let id = plan["patch_id"].as_u64().unwrap();
    let applied = session
        .execute(json!({"op":"patch_apply","patch_id":id}))
        .unwrap();
    assert_eq!(applied["receipt"]["verified"], true, "{applied}");
    assert_eq!(applied["receipt"]["stop"]["detached"], true);
    assert!(
        applied["receipt"]["stop"]["checked_threads"]
            .as_u64()
            .unwrap()
            >= 1
    );
    assert_eq!(applied["receipt"]["state"], "applied");
    assert_eq!(applied["receipt"]["protection"], PAGE_EXECUTE_READ);
    assert_eq!(fixture.run_patched_function(), 77);
    assert!(
        session
            .execute(json!({"op":"patch_forget","patch_id":id}))
            .is_err()
    );
    let reverted = session
        .execute(json!({"op":"patch_revert","patch_id":id}))
        .unwrap();
    assert_eq!(reverted["receipt"]["verified"], true);
    assert_eq!(reverted["receipt"]["state"], "reverted");
    assert_eq!(reverted["receipt"]["protection"], PAGE_EXECUTE_READ);
    assert_eq!(fixture.run_patched_function(), 41);
    let busy = fixture.hello["busy"].as_u64().unwrap();
    let busy_plan = session
        .execute(json!({
            "op":"patch_prepare","address":busy,"expected":"eb fe","bytes":"90 c3"
        }))
        .unwrap();
    fixture.send("busy\n");
    assert_eq!(fixture.read_line(), "ready");
    std::thread::sleep(std::time::Duration::from_millis(30));
    let stopped = session
        .execute(json!({"op":"patch_apply","patch_id":busy_plan["patch_id"]}))
        .unwrap_err()
        .to_string();
    assert!(stopped.contains("is inside the patch range"), "{stopped}");
    assert_eq!(read_only.read(busy, 2).unwrap(), [0xeb, 0xfe]);
    assert_eq!(fixture.run_patched_function(), 41);
}

#[test]
fn four_hardware_watch_slots_report_separate_values_in_one_session() {
    let _serial = DEBUGGER_TEST_SERIAL
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    let mut fixture = Fixture::with_flag("--fixture-warm");
    let addresses: [u64; 4] =
        serde_json::from_value(fixture.hello["watch_addresses"].clone()).unwrap();
    let additional: Vec<_> = addresses[1..]
        .iter()
        .map(|address| json!({"address":address,"size":8}))
        .collect();
    let mut session = Session::default();
    session
        .execute(json!({"op":"attach","pid":fixture.child.id()}))
        .unwrap();
    let start = session
        .execute(json!({
            "op":"watch_start","address":addresses[0],"size":8,
            "also":additional,"duration_ms":3000,"max_hits":4
        }))
        .unwrap();
    let id = start["job_id"].as_u64().unwrap();
    wait_job(&mut session, id, "ready");
    fixture.send("multi-watch\n");
    let status = wait_job(&mut session, id, "done");
    let result = session
        .execute(json!({"op":"job_result","job_id":id}))
        .unwrap();
    assert_eq!(status["failed"], false, "{result}");
    assert_eq!(result["hits"].as_array().unwrap().len(), 4, "{result}");
    for (slot, (hit, address)) in result["hits"]
        .as_array()
        .unwrap()
        .iter()
        .zip(addresses)
        .enumerate()
    {
        assert_eq!(
            hit["watch_slots"],
            json!([{
                "slot":slot,
                "value":{"address":address,"bytes":[7,0,0,0,0,0,0,0],
                    "hex":"07 00 00 00 00 00 00 00","error":null}
            }])
        );
    }
    assert_eq!(result["detached"], true);
    assert_eq!(result["registers_restored"], true);
    fixture.send("multi-watch\n");
    let process = Process::open(fixture.child.id(), false).unwrap();
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(2);
    while process.read(addresses[3], 8).unwrap()[0] != 14 {
        assert!(std::time::Instant::now() < deadline);
        std::thread::sleep(std::time::Duration::from_millis(5));
    }
}
#[test]
fn candlekeep_lookup_and_disassembly_see_commits_in_an_existing_session() {
    let fixture = Fixture::new();
    let address = fixture.hello["action_code"].as_u64().unwrap();
    let root = crate::test_support::scratch().join(format!(
        "tadpole-candlekeep-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    std::fs::create_dir(&root).unwrap();
    let path = root.join("symbols.sqlite");
    let mut writer = gatekit_candlekeep::Store::open(&path).unwrap();
    let mut reader = gatekit_tadpole::protocol::Session::default();
    reader
        .execute(json!({"op":"attach","pid":fixture.child.id()}))
        .unwrap();
    reader
        .execute(json!({"op":"candlekeep_open","path":path}))
        .unwrap();
    let artifact = root.join("trace.json");
    std::fs::write(&artifact, b"trace evidence").unwrap();
    let observed = reader
        .execute(json!({"op":"candlekeep_observe","address":address,"artifact":artifact}))
        .unwrap();
    assert_eq!(observed["artifact"]["bytes"], 14);
    assert_eq!(
        observed["artifact"]["sha256"],
        file_sha256(&artifact).unwrap()
    );
    let location: gatekit_candlekeep::Location =
        serde_json::from_value(observed["location"].clone()).unwrap();
    let image = writer
        .register_image(
            std::path::Path::new(observed["module"]["path"].as_str().unwrap()),
            "Tadpole",
            "fixture",
            "native",
        )
        .unwrap();
    assert_eq!(image.sha256, location.image_sha256);
    let request = json!({"op":"candlekeep_at","address":address});
    assert_eq!(
        reader.execute(request.clone()).unwrap()["symbols"],
        json!([])
    );
    writer
        .symbolize(&location, "function", Some("FixtureAction"), "test")
        .unwrap();
    let result = reader.execute(request).unwrap();
    assert_eq!(result["symbols"][0]["name"], "FixtureAction");
    let instructions = reader
        .execute(json!({"op":"disasm","address":address,"size":12}))
        .unwrap();
    assert_eq!(
        instructions[0]["candlekeep_labels"][0]["name"],
        "FixtureAction"
    );
    drop(writer);
    drop(reader);
    test_support::remove_owned_temp(&root);
}

#[test]
fn managed_freeze_stops_on_drop() {
    use std::sync::atomic::{AtomicU64, Ordering};
    let cell = Box::new(AtomicU64::new(1));
    let address = (&*cell as *const AtomicU64) as u64;
    let mut freeze = gatekit_tadpole::freeze::Freeze::start(
        std::process::id(),
        address,
        99u64.to_le_bytes().to_vec(),
        1,
        None,
    )
    .unwrap();
    for _ in 0..100 {
        if freeze.status().writes > 0 {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(1));
    }
    assert!(freeze.status().writes > 0);
    freeze.stop();
    assert_eq!(cell.load(Ordering::SeqCst), 99);
    cell.store(7, Ordering::SeqCst);
    std::thread::sleep(std::time::Duration::from_millis(5));
    assert_eq!(cell.load(Ordering::SeqCst), 7);
    assert!(freeze.status().stopped);
}

#[cfg(feature = "dbi")]
#[test]
fn dbi_trace_fixture() {
    let _serial = DEBUGGER_TEST_SERIAL
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    use std::{
        io::{BufRead, BufReader, Write},
        process::{Command, Stdio},
    };
    let mut child = Command::new(env!("CARGO_BIN_EXE_tadpole"))
        .arg("--fixture")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let mut reader = BufReader::new(child.stdout.take().unwrap());
    let mut line = String::new();
    reader.read_line(&mut line).unwrap();
    let mut results = vec![];
    for mode in ["block", "call", "exec"] {
        let output = crate::test_support::scratch().join(format!(
            "tadpole-dbi-{mode}-{}-{}.jsonl",
            child.id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let request = gatekit_tadpole::dbi::DbiRequest {
            tids: gatekit_tadpole::memory::threads(child.id()).unwrap(),
            mode: mode.into(),
            duration_ms: 500,
            max_events: 10000,
            output: output.clone(),
            module: Some("tadpole.exe".into()),
            follow_new: true,
            functions: vec![],
            hot_limit: 200000,
            native_capacity: 16384,
            native_buffer_bytes: 64 * 1024 * 1024,
        };
        results.push((output, gatekit_tadpole::dbi::trace(child.id(), &request)));
    }
    child.stdin.as_mut().unwrap().write_all(b"quit\n").ok();
    let status = child.wait().unwrap();
    assert!(status.success(), "fixture died during DBI: {status:?}");
    for (output, result) in results {
        let result = result.unwrap();
        assert!(
            result.final_status["delivered"].as_u64().unwrap() > 0,
            "no events: {}",
            result.final_status
        );
        assert_eq!(
            result.final_status["native"]["accounted"], true,
            "{}",
            result.final_status
        );
        assert_eq!(result.final_status["native"]["unexpected"], "0");
        assert_eq!(result.final_status["native"]["reentrant"], "0");
        assert_eq!(result.host_queue_dropped_messages, 0);
        assert!(!result.complete);
        assert!(
            result.script_unloaded,
            "script cleanup failed: {:?}",
            result.cleanup_errors
        );
        assert!(
            result.session_detached,
            "session cleanup failed: {:?}",
            result.cleanup_errors
        );
        let summary = gatekit_tadpole::traces::summarize(&output).unwrap();
        assert!(summary.finished);
        assert!(summary.events > 0);
        assert!(summary.creation_filetime.is_some());
        assert_eq!(summary.host_dropped_messages, Some(0));
    }
}

#[test]
fn owner_relative_location_follows_pointer_and_checks_identity() {
    use gatekit_tadpole::location::*;
    let first = Box::new([1u64, 42]);
    let second = Box::new([2u64, 99]);
    let mut pointer = Box::new(first.as_ptr() as u64);
    let root = (&mut *pointer as *mut u64) as u64;
    let location = Location {
        name: "health".into(),
        root: Root::Absolute { address: root },
        steps: vec![Step::Deref { offset: 8 }],
        size: 8,
        identity: None,
    };
    let p = Process::open(std::process::id(), false).unwrap();
    assert_eq!(location.read(&p).unwrap().bytes, 42u64.to_le_bytes());
    *pointer = second.as_ptr() as u64;
    assert_eq!(location.read(&p).unwrap().bytes, 99u64.to_le_bytes());
    let guarded = Location {
        identity: Some(Identity {
            offset: 0,
            expected: "00 00 00 00 00 00 00 00".into(),
        }),
        ..location
    };
    assert!(guarded.read(&p).is_err());
}

#[test]
fn action_to_instruction_watch_with_readiness() {
    action_watch_fixture(false);
}
#[test]
fn action_to_instruction_watch_on_initialized_worker() {
    action_watch_fixture(true);
}
fn action_watch_fixture(warm: bool) {
    let _serial = DEBUGGER_TEST_SERIAL
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    use std::io::Write;
    let mut fixture = Fixture::with_flag(if warm { "--fixture-warm" } else { "--fixture" });
    let worker = (!warm).then(|| fixture.worker_id());
    let child = &mut fixture.child;
    let v = &fixture.hello;
    let mut input = child.stdin.take().unwrap();
    let (tx, rx) = std::sync::mpsc::channel();
    let writer = std::thread::spawn(move || {
        rx.recv_timeout(std::time::Duration::from_secs(5)).unwrap();
        input.write_all(b"action\n").unwrap();
        input
    });
    let observed = gatekit_tadpole::debugger::capture_with_ready(
        child.id(),
        gatekit_tadpole::debugger::DebugOptions {
            address: v["action_address"].as_u64().unwrap(),
            size: 8,
            read_write: false,
            duration_ms: 500,
            max_hits: 1,
            trace: false,
            stack_frames: 16,
            execute: false,
            memory_probes: vec![
                gatekit_tadpole::debugger::MemoryProbe {
                    register: "rip".into(),
                    offset: -15,
                    size: 15,
                },
                gatekit_tadpole::debugger::MemoryProbe {
                    register: "rsp".into(),
                    offset: 0,
                    size: 64,
                },
            ],
        },
        move || {
            tx.send(())
                .map_err(|e| gatekit_tadpole::error(e.to_string()))?;
            Ok(())
        },
    );
    let mut input = writer.join().unwrap();
    let p = Process::open(child.id(), false).unwrap();
    let observed = observed.unwrap();
    if observed.hits.len() != 1 {
        let value = p.read(v["action_address"].as_u64().unwrap(), 8).unwrap();
        input.write_all(b"quit\n").unwrap();
        child.wait().unwrap();
        panic!(
            "watch lost action; final value={value:?}; {}",
            serde_json::to_string(&observed).unwrap()
        );
    }
    let hit = &observed.hits[0];
    if let Some(tid) = worker {
        assert_eq!(hit.tid, tid);
    }
    assert_eq!(hit.floating.xmm.len(), 16);
    assert_eq!(hit.floating.x87_raw.len(), 8);
    assert!(
        hit.floating
            .xmm
            .values()
            .all(|v| gatekit_tadpole::analysis::unhex(v).unwrap().len() == 16)
    );
    assert_eq!(hit.memory.len(), 2);
    assert!(
        hit.memory.iter().all(|probe| probe.bytes.is_some()),
        "probe failures: {:?}",
        hit.memory
    );
    let stack = hit
        .stack
        .as_ref()
        .unwrap_or_else(|| panic!("stack error: {:?}", hit.stack_error));
    assert!(stack.frames.len() >= 2, "stack too short: {stack:?}");
    assert_eq!(stack.frames[0].pc, hit.rip);
    let explanation = gatekit_tadpole::explain::explain(
        &p,
        hit.rip,
        v["action_address"].as_u64().unwrap(),
        8,
        &hit.registers,
    )
    .unwrap();
    assert!(
        explanation
            .candidates
            .iter()
            .any(|c| c.memory.iter().any(|m| m.overlaps_watch == Some(true)))
    );
    let value = p.read(v["action_address"].as_u64().unwrap(), 8).unwrap();
    input.write_all(b"quit\n").unwrap();
    assert!(child.wait().unwrap().success());

    assert_eq!(observed.hits.len(), 1);
    assert_eq!(value, 7u64.to_le_bytes());
    assert_ne!(observed.hits[0].rip, 0);
}

#[cfg(feature = "dbi")]
#[test]
fn native_coverage_action_control_and_sleeping_worker_cleanup() {
    let _serial = DEBUGGER_TEST_SERIAL
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    use std::{
        io::Write,
        time::{Duration, Instant},
    };
    let mut fixture = Fixture::new();
    let worker = fixture.worker_id();
    let child = &mut fixture.child;
    let handshake = &fixture.hello;
    let directory = crate::test_support::scratch().join(format!(
        "tadpole-action-proof-{}-{}",
        child.id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    std::fs::create_dir(&directory).unwrap();
    let control = directory.join("control.jsonl");
    let action = directory.join("action.jsonl");
    let mut request = gatekit_tadpole::dbi::DbiRequest {
        tids: gatekit_tadpole::memory::threads(child.id()).unwrap(),
        mode: "coverage".into(),
        duration_ms: 1000,
        max_events: 100000,
        output: control.clone(),
        module: Some("tadpole.exe".into()),
        follow_new: false,
        hot_limit: 200000,
        native_capacity: 16384,
        native_buffer_bytes: 64 * 1024 * 1024,
        functions: vec![
            handshake["action_code"].as_u64().unwrap(),
            handshake["code"].as_u64().unwrap(),
        ],
    };
    assert!(request.tids.contains(&worker));
    let baseline = gatekit_tadpole::dbi::trace(child.id(), &request);
    request.output = action.clone();
    let mut input = child.stdin.take().unwrap();
    let ready_path = action.clone();
    let writer = std::thread::spawn(move || {
        let start = Instant::now();
        while start.elapsed() < Duration::from_secs(8) {
            if std::fs::read_to_string(&ready_path)
                .unwrap_or_default()
                .contains("\"kind\":\"started\"")
            {
                for _ in 0..5 {
                    input.write_all(b"action\n").unwrap();
                    std::thread::sleep(Duration::from_millis(10));
                }
                return (input, true);
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        (input, false)
    });
    let result = gatekit_tadpole::dbi::trace(child.id(), &request);
    let (mut input, sent) = writer.join().unwrap();
    let p = Process::open(child.id(), false).unwrap();
    let value = p.read(handshake["action_address"].as_u64().unwrap(), 8);
    input.write_all(b"quit\n").unwrap();
    assert!(child.wait().unwrap().success());
    assert!(sent, "instrumentation readiness was not observed");
    assert_eq!(value.unwrap(), 35u64.to_le_bytes());
    let baseline = baseline.unwrap();
    let result = result.unwrap();
    assert!(
        baseline.script_unloaded && baseline.session_detached,
        "control cleanup: {:?}",
        baseline.cleanup_errors
    );
    assert!(
        result.script_unloaded && result.session_detached,
        "sleeping-worker cleanup: {:?}",
        result.cleanup_errors
    );
    let diff = gatekit_tadpole::traces::differential(&control, &action, 100000).unwrap();
    let key = format!(
        "coverage:0x{:x}",
        handshake["action_code"].as_u64().unwrap()
    );
    assert_eq!(diff.control.counts.get(&key).copied().unwrap_or(0), 0);
    assert_eq!(diff.action.counts.get(&key).copied().unwrap_or(0), 5);
    assert!(diff.candidates.iter().any(|r| r.key == key && r.delta == 5));
}

#[inline(never)]
fn pe_specimen(value: u64) -> u64 {
    std::hint::black_box(value.rotate_left(7)).wrapping_add(3)
}
#[test]
fn disk_pe_mapping_imports_and_function_bounds() {
    let p = Process::open(std::process::id(), false).unwrap();
    let address = pe_specimen as *const () as u64;
    let module = p
        .modules()
        .unwrap()
        .into_iter()
        .find(|m| address >= m.base && address - m.base < m.size as u64)
        .unwrap();
    let mut file = gatekit_tadpole::file::PeFile::open(&std::env::current_exe().unwrap()).unwrap();
    assert_eq!(file.read_rva(0, 2).unwrap(), b"MZ");
    assert_eq!(file.info.image_size, module.size);
    let bounds = file.function_at(address - module.base).unwrap();
    assert!(bounds.begin_rva as u64 <= address - module.base);
    assert!(address - module.base < (bounds.end_rva as u64));
    assert_eq!(
        bounds.decompiler_address,
        file.info.image_base + bounds.begin_rva as u64
    );
    assert!(!file.imports().unwrap().is_empty());
    let functions = file
        .functions(0, file.info.image_size as u64, 100, false)
        .unwrap();
    assert!(!functions.functions.is_empty());
    assert!(file.read_rva(file.info.image_size as u64, 1).is_err());
}

#[test]
fn execution_points_share_one_window_and_limit() {
    let _serial = DEBUGGER_TEST_SERIAL
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    let mut fixture = Fixture::with_flag("--fixture-warm");
    let mut session = Session::default();
    session
        .execute(json!({"op":"attach","pid":fixture.child.id()}))
        .unwrap();
    let action = &fixture.hello["action_code"];
    let load = &fixture.hello["load_code"];
    for also in [
        json!([{"address": action}]),
        json!([{"address": load,"read_write":true}]),
        json!([{"address": load,"size":2}]),
        json!([{"address":1},{"address":2},{"address":3},{"address":4}]),
    ] {
        assert!(
            session
                .execute(json!({
                    "op":"breakpoint","address":action,"also":also,"duration_ms":50,"max_hits":1
                }))
                .is_err()
        );
    }
    assert!(session.execute(json!({
        "op":"trace","address":action,"also":[{"address":load}],"duration_ms":50,"max_steps":1
    })).is_err());
    let id = session.execute(json!({
        "op":"breakpoint_start","address":action,
        "also":[{"address":fixture.hello["short_code"]},{"address":fixture.hello["block_code"]},{"address":load}],
        "duration_ms":3000,"max_hits":3
    })).unwrap()["job_id"].as_u64().unwrap();
    let expected = [action.clone(), load.clone(), action.clone()];
    wait_job(&mut session, id, "ready");
    fixture.send("action\nread\naction\n");
    let status = wait_job(&mut session, id, "done");
    let result = session
        .execute(json!({"op":"job_result","job_id":id}))
        .unwrap();
    assert_eq!(status["failed"], false, "{result}");
    assert_eq!(result["stop_reason"], "hit_limit");
    assert_eq!(result["detached"], true);
    assert_eq!(result["registers_restored"], true);
    assert_eq!(result["cleanup_errors"], json!([]));
    for (index, (address, slot)) in expected.iter().zip([0, 3, 0]).enumerate() {
        let hit = &result["hits"][index];
        assert_eq!(hit["kind"], "execution_breakpoint");
        assert_eq!(hit["rip"], *address);
        assert_eq!(hit["watch_slots"][0]["slot"], slot);
        assert_eq!(hit["watch_slots"][0]["value"]["address"], *address);
        assert_eq!(hit["code"]["instruction"]["address"], *address);
    }
}

#[test]
fn execution_breakpoints_resume_distinct_invocations() {
    execution_breakpoint_fixture("--fixture");
}

#[test]
fn execution_breakpoints_resume_distinct_invocations_on_initialized_worker() {
    execution_breakpoint_fixture("--fixture-warm");
}

fn execution_breakpoint_fixture(flag: &str) {
    let _serial = DEBUGGER_TEST_SERIAL
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    use std::{
        io::Write,
        time::{Duration, Instant},
    };
    let mut fixture = Fixture::with_flag(flag);
    let ready_worker = (flag == "--fixture").then(|| fixture.worker_id());
    let child = &mut fixture.child;
    let h = &fixture.hello;
    let mut input = child.stdin.take().unwrap();
    let (tx, rx) = std::sync::mpsc::channel();
    let writer = std::thread::spawn(move || {
        rx.recv_timeout(Duration::from_secs(5)).unwrap();
        input.write_all(b"action\naction\n").unwrap();
        input
    });
    let observed = gatekit_tadpole::debugger::capture_with_ready(
        child.id(),
        gatekit_tadpole::debugger::DebugOptions {
            address: h["action_code"].as_u64().unwrap(),
            size: 1,
            read_write: false,
            duration_ms: 1000,
            max_hits: 2,
            trace: false,
            execute: true,
            stack_frames: 0,
            memory_probes: vec![gatekit_tadpole::debugger::MemoryProbe {
                register: "rcx".into(),
                offset: 0,
                size: 8,
            }],
        },
        move || {
            tx.send(())
                .map_err(|e| gatekit_tadpole::error(e.to_string()))?;
            Ok(())
        },
    );
    let mut input = writer.join().unwrap();
    let p = Process::open(child.id(), false).unwrap();
    let mut value = vec![];
    let start = Instant::now();
    while start.elapsed() < Duration::from_secs(1) {
        value = p.read(h["action_address"].as_u64().unwrap(), 8).unwrap();
        if value == 14u64.to_le_bytes() {
            break;
        }
        std::thread::sleep(Duration::from_millis(1));
    }
    let worker = u32::from_le_bytes(
        p.read(h["action_tid_address"].as_u64().unwrap(), 4)
            .unwrap()
            .try_into()
            .unwrap(),
    );
    input.write_all(b"quit\n").unwrap();
    assert!(child.wait().unwrap().success());
    let observed = observed.unwrap();
    assert_eq!(
        observed.hits.len(),
        2,
        "mode={flag} action_worker_tid={worker} action_cell={} capture={}",
        hex(&value),
        serde_json::to_string(&observed).unwrap()
    );
    assert_eq!(observed.hits[0].rip, h["action_code"].as_u64().unwrap());
    if let Some(tid) = ready_worker {
        assert_eq!(worker, tid);
    }
    assert_eq!(
        observed.hits[0].memory[0].bytes.as_deref(),
        Some(0u64.to_le_bytes().as_slice())
    );
    assert_eq!(
        observed.hits[1].memory[0].bytes.as_deref(),
        Some(7u64.to_le_bytes().as_slice())
    );
    assert_eq!(value, 14u64.to_le_bytes());
}

#[test]
fn thread_context_reads_vectors_and_rejects_foreign_pid_without_suspending_it() {
    let (id_tx, id_rx) = std::sync::mpsc::channel();
    let (stop_tx, stop_rx) = std::sync::mpsc::channel();
    let thread = std::thread::spawn(move || {
        id_tx
            .send(unsafe { windows_sys::Win32::System::Threading::GetCurrentThreadId() })
            .unwrap();
        stop_rx.recv().unwrap();
    });
    let tid = id_rx.recv().unwrap();
    let result =
        gatekit_tadpole::debugger::registers_for_process(std::process::id(), tid, None).unwrap();
    assert_ne!(result.integer["rip"], 0);
    assert_eq!(result.floating.xmm.len(), 16);
    assert!(gatekit_tadpole::debugger::registers_for_process(0, tid, None).is_err());
    stop_tx.send(()).unwrap();
    thread.join().unwrap();
}

#[test]
fn selected_trace_thread_exit_is_a_safe_stop_without_waiting_for_a_future_trap() {
    let _serial = DEBUGGER_TEST_SERIAL
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    use std::{
        io::{BufRead, BufReader, Write},
        process::{Command, Stdio},
    };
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
    let hello: serde_json::Value = serde_json::from_str(&line).unwrap();
    let mut input = child.stdin.take().unwrap();
    let result = gatekit_tadpole::debugger::capture_with_ready(
        child.id(),
        gatekit_tadpole::debugger::DebugOptions {
            address: hello["short_code"].as_u64().unwrap(),
            size: 1,
            read_write: false,
            duration_ms: 10000,
            max_hits: 100000,
            trace: true,
            execute: false,
            memory_probes: vec![],
            stack_frames: 0,
        },
        || {
            input.write_all(b"short\n")?;
            input.flush()?;
            Ok(())
        },
    )
    .unwrap();
    input.write_all(b"quit\n").unwrap();
    assert!(child.wait().unwrap().success());
    assert_eq!(
        result.stop_reason,
        "selected_thread_exit",
        "{}",
        serde_json::to_string(&result).unwrap()
    );
    assert!(!result.hits.is_empty());
    assert!(
        result.detached && result.registers_restored && result.cleanup_errors.is_empty(),
        "{}",
        serde_json::to_string(&result).unwrap()
    );
}

#[test]
fn initialized_worker_read_watch_captures_load_without_modifying_the_cell() {
    let _serial = DEBUGGER_TEST_SERIAL
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    use std::{
        io::{BufRead, BufReader, Write},
        process::{Command, Stdio},
    };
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
    let hello: serde_json::Value = serde_json::from_str(&line).unwrap();
    let address = hello["action_address"].as_u64().unwrap();
    let mut input = child.stdin.take().unwrap();
    let result = gatekit_tadpole::debugger::capture_with_ready(
        child.id(),
        gatekit_tadpole::debugger::DebugOptions {
            address,
            size: 8,
            read_write: true,
            duration_ms: 1000,
            max_hits: 1,
            trace: false,
            execute: false,
            memory_probes: vec![],
            stack_frames: 0,
        },
        || {
            input.write_all(b"read\n")?;
            input.flush()?;
            Ok(())
        },
    )
    .unwrap();
    let process = Process::open(child.id(), false).unwrap();
    let after = process.read(address, 8).unwrap();
    input.write_all(b"quit\n").unwrap();
    assert!(child.wait().unwrap().success());
    if std::env::var_os("TADPOLE_REPORT_CLEANUP").is_some() {
        println!(
            "cleanup={}",
            json!({
                "detached":result.detached,
                "registers_restored":result.registers_restored,
                "errors":result.cleanup_errors,
                "thread_exits":result.cleanup_thread_exits,
                "hit_count":result.hits.len()
            })
        );
    }
    assert_eq!(after, 0u64.to_le_bytes());
    assert_eq!(
        result.hits.len(),
        1,
        "{}",
        serde_json::to_string(&result).unwrap()
    );
    let hit = &result.hits[0];
    assert_eq!(
        hit.watched.as_ref().unwrap().bytes.as_deref(),
        Some(&0u64.to_le_bytes()[..])
    );
    let code = hit.code.bytes.as_ref().unwrap();
    let explanation = gatekit_tadpole::explain::candidates_access(
        code,
        hit.code.address.unwrap(),
        address,
        8,
        &hit.registers,
        gatekit_tadpole::explain::Access::Read,
    )
    .unwrap();
    assert!(!explanation.candidates.is_empty());
    assert!(
        result.detached && result.registers_restored && result.cleanup_errors.is_empty(),
        "{}",
        serde_json::to_string(&result).unwrap()
    );
}

#[cfg(feature = "dbi")]
#[test]
fn coverage_deduplicates_and_throttles_only_accepted_entries() {
    use gatekit_tadpole::dbi::{DbiRequest, trace};
    let _serial = DEBUGGER_TEST_SERIAL
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    let fixture = Fixture::with_flag("--fixture-warm");
    let tick = fixture.hello["code"].as_u64().unwrap();
    let pid = fixture.child.id();
    let output = test_support::scratch().join(format!(
        "tadpole-hot-{pid}-{}.jsonl",
        Process::open(pid, false).unwrap().creation_filetime
    ));
    let request: DbiRequest = serde_json::from_value(json!({
        "mode":"coverage","module":"tadpole.exe","functions":[tick,tick,u64::MAX,u64::MAX-1],
        "hot_limit":1,"duration_ms":750,"output":output
    }))
    .unwrap();
    let result = trace(pid, &request).unwrap();
    assert_eq!(result.final_status["functions"], 1);
    assert_eq!(
        result.final_status["failures"],
        json!([
            "outside module: 0xffffffffffffffff",
            "outside module: 0xfffffffffffffffe"
        ])
    );
    let rows = std::fs::read_to_string(&output).unwrap();
    let counts = rows
        .lines()
        .map(|s| serde_json::from_str::<serde_json::Value>(s).unwrap())
        .find(|r| r["payload"]["kind"] == "native_counts")
        .unwrap();
    let row = &counts["payload"]["counts"][0];
    assert_eq!(row["address"], format!("0x{tick:x}"));
    assert_eq!(row["hot_disabled"], true);
    assert_eq!(row["count"], result.final_status["delivered"]);
    assert!(result.script_unloaded && result.session_detached);
    assert!(trace(pid, &request).is_err());
    assert_eq!(std::fs::read_to_string(&output).unwrap(), rows);
    std::fs::remove_file(output).unwrap();
}
