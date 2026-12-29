use serde_json::{Value, json};
#[path = "../src/test_support.rs"]
mod test_support;
use std::{
    io::Write,
    process::{Command, Stdio},
};
fn executable() -> &'static str {
    env!("CARGO_BIN_EXE_tadpole")
}

#[test]
#[ignore = "Requires the bundled external JDK and Ghidra and cargo build -p first"]
fn ghidra_targeted_reuse_and_analysis() -> gatekit_tadpole::Result<()> {
    use std::{
        fs,
        path::{Path, PathBuf},
    };
    let tools = std::env::var_os("GATEKIT_TADPOLE_TOOLS")
        .map(PathBuf::from)
        .ok_or("Set GATEKIT_TADPOLE_TOOLS to the extracted tools directory")?;
    let worker = std::env::var_os("GATEKIT_TEST_TADPOLE")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(executable()));
    let binary = Path::new(executable()).with_file_name("first.dll");
    let mut image = gatekit_binary::pe::PeFile::open(&binary)?;
    let export = image
        .exports()?
        .into_iter()
        .find(|e| e.names.iter().any(|name| name == "GateKitPluginInit"))
        .expect("SDK fixture entry point");
    let function = image.function_at(export.rva.into())?;
    let work =
        crate::test_support::scratch().join(format!("tadpole-ghidra Ω-{}", std::process::id()));
    fs::create_dir(&work)?;
    struct Cleanup(PathBuf);
    impl Drop for Cleanup {
        fn drop(&mut self) {
            test_support::remove_owned_temp(&self.0);
        }
    }
    let _cleanup = Cleanup(work.clone());
    let mut request = json!({
        "op":"decompile", "java":tools.join("jdk/bin/java.exe"), "installation":tools.join("ghidra"),
        "project_dir":work.join("project"),"project":"Fixture","binary":binary,
        "address":format!("{:X}",function.decompiler_address),
        "function_size":function.end_rva-function.begin_rva,
        "output":work.join("targeted.c")
    });
    let run = |request: &Value| -> gatekit_tadpole::Result<bool> {
        let output = Command::new(&worker).arg(request.to_string()).output()?;
        if !output.status.success() {
            eprintln!("{}", String::from_utf8_lossy(&output.stdout));
            let log = Path::new(request["output"].as_str().unwrap()).with_extension("ghidra.log");
            if let Ok(text) = fs::read_to_string(log) {
                eprintln!("{text}");
            }
        }
        Ok(output.status.success())
    };
    assert!(run(&request)?);
    // Check the ID Ghidra actually persisted. Its stock factory briefly
    // listens on a wildcard socket to pick a port for this value.
    let property = work.join("project/Fixture.rep/idata/00/00000000.prp");
    let file_id = || -> gatekit_tadpole::Result<String> {
        let xml = fs::read_to_string(&property)?;
        Ok(xml
            .lines()
            .find(|line| line.contains("NAME=\"FILE_ID\""))
            .and_then(|line| line.split_once("VALUE=\""))
            .and_then(|(_, value)| value.split_once('"'))
            .ok_or("missing Ghidra file ID")?
            .0
            .to_owned())
    };
    let id = file_id()?;
    assert_eq!(id.len(), 32);
    assert!(id.bytes().all(|b| b.is_ascii_hexdigit()));
    assert_eq!(id.as_bytes()[12], b'4');
    let text = fs::read_to_string(work.join("targeted.c"))?;
    assert!(text.contains("GateKitPluginInit") && text.contains("return"));
    assert!(!run(&request)?);
    assert_eq!(text, fs::read_to_string(work.join("targeted.c"))?);
    request["address"] = json!("GateKitPluginInit");
    request["function_size"] = Value::Null;
    request["reuse"] = json!(true);
    request["output"] = json!(work.join("reuse.c"));
    assert!(run(&request)?);
    assert_eq!(text, fs::read_to_string(work.join("reuse.c"))?);
    // The synthetic catalog is local to this test. Reopen the very same
    // project twice, then verify a catalog-free request has its original C.
    let catalog = work.join("names.sqlite");
    let mut writer = gatekit_candlekeep::Store::open(&catalog)?;
    let registered = writer.register_image(&binary, "Tadpole", "fixture", "x64")?;
    let entry = writer.symbolize(
        &gatekit_candlekeep::Location {
            image_sha256: registered.sha256,
            rva: function.begin_rva,
        },
        "function",
        Some("Fixture::Init"),
        "test",
    )?;
    let entry = writer.note(&entry.id, "Observed. Safe */\nsecond line.", "test")?;
    let named = |file: Option<&str>, id: &str| -> gatekit_tadpole::Result<()> {
        let output = file.map(|name| work.join(name));
        let mut command = Command::new(&worker);
        command
            .arg("--candlekeep")
            .arg(&catalog)
            .arg("decompile-file")
            .arg(&binary)
            .arg("GateKitPluginInit");
        if let Some(path) = &output {
            command.arg(path).arg("--inline");
        }
        let result = command
            .arg("--reuse")
            .arg("--project")
            .arg("Fixture")
            .arg("--project-dir")
            .arg(work.join("project"))
            .arg("--java")
            .arg(tools.join("jdk/bin/java.exe"))
            .arg("--ghidra")
            .arg(tools.join("ghidra"))
            .output()?;
        assert!(
            result.status.success(),
            "{} {}",
            String::from_utf8_lossy(&result.stdout),
            String::from_utf8_lossy(&result.stderr)
        );
        let reply = serde_json::from_slice::<Value>(&result.stdout)?;
        let report = &reply["result"]["candlekeep"];
        assert_eq!(report["entry_rva"], function.begin_rva);
        assert_eq!(report["markup_warning"], Value::Null, "{report}");
        assert_eq!(report["symbols"][0]["identifier"], id, "{report}");
        let rendered = reply["result"]["code"]
            .as_str()
            .ok_or("Missing C listing")?;
        if let Some(path) = output {
            assert_eq!(reply["result"]["output"], json!(path));
            assert_eq!(rendered, fs::read_to_string(path)?);
        } else {
            assert!(reply["result"].get("output").is_none());
        }
        assert!(rendered.contains(id) && rendered.contains("Observed. Safe * /"));
        assert_eq!(
            &rendered[report["header_bytes"].as_u64().unwrap() as usize..],
            text.replacen("GateKitPluginInit", id, 1)
        );
        Ok(())
    };
    named(Some("named.c"), "ck_Fixture_Init")?;
    let snapshot = work.join("listing.json");
    let inspect = |refresh: bool| {
        let mut cmd = Command::new(&worker);
        cmd.arg("--candlekeep")
            .arg(&catalog)
            .arg("inspect-file")
            .arg(&binary)
            .arg(format!("0x{:x}", function.begin_rva));
        if refresh {
            cmd.arg("--from-listing");
        } else {
            cmd.arg("--project-dir")
                .arg(&work)
                .arg("--java")
                .arg(tools.join("jdk/bin/java.exe"))
                .arg("--ghidra")
                .arg(tools.join("ghidra"))
                .arg("--save-listing");
        }
        cmd.arg(&snapshot).output()
    };
    let initial = inspect(false)?;
    assert!(initial.status.success(), "{initial:?}");
    let original = fs::read(&snapshot)?;
    assert!(!inspect(false)?.status.success());
    assert_eq!(fs::read(&snapshot)?, original);
    writer.rename(&entry.id, "Updated", "test", entry.revision)?;
    let refreshed = inspect(true)?;
    assert!(refreshed.status.success(), "{refreshed:?}");
    let result = serde_json::from_slice::<Value>(&refreshed.stdout)?;
    assert!(
        result["result"]["code"]
            .as_str()
            .unwrap()
            .contains("ck_Updated")
    );
    assert!(
        result["result"]["warnings"]
            .to_string()
            .contains("Saved Ghidra")
    );
    assert_eq!(result["result"]["reused_project"], false);
    named(None, "ck_Updated")?;
    drop(writer);
    request.as_object_mut().unwrap().remove("output");
    let plain = Command::new(&worker).arg(request.to_string()).output()?;
    assert!(plain.status.success());
    let reply = serde_json::from_slice::<Value>(&plain.stdout)?;
    assert_eq!(reply["result"], json!({"code":text}));
    // Full analysis may change global symbol names. Follow the PE entry
    // already verified above, independently of the name lookup on reuse.
    request["address"] = json!(format!("{:X}", function.decompiler_address));
    request["reanalyze"] = json!(true);
    request["output"] = json!(work.join("full.c"));
    assert!(run(&request)?);
    assert!(fs::read_to_string(work.join("full.c"))?.contains("GateKitPluginInit"));
    assert_eq!(file_id()?, id);
    let cache = work.join("project/tadpole-ghidra-runtime");
    assert!(cache.join("temp").is_dir());
    for item in fs::read_dir(cache.join("temp"))? {
        let name = item?.file_name();
        let name = name.to_string_lossy();
        assert!(!name.starts_with("diagnostics-") && !name.starts_with("listing-"));
    }
    assert!(!cache.join("scripts").exists());
    fs::write(cache.join("Fixture-first.dll.sha256"), "wrong")?;
    request["output"] = json!(work.join("wrong.c"));
    assert!(!run(&request)?);
    assert!(!work.join("wrong.c").exists());
    Ok(())
}
fn request(args: &[&str]) -> Value {
    let output = Command::new(executable()).args(args).output().unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let value: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(value["ok"], true);
    value["result"].clone()
}
#[test]
fn explicit_leaf_bounds_and_refresh() -> gatekit_tadpole::Result<()> {
    use std::fs;
    let root = test_support::scratch().join(format!("tadpole-leaf-{}", std::process::id()));
    fs::create_dir(&root)?;
    let image = root.join("fixture.bin");
    // A four-byte leaf followed immediately by an unwind-covered function.
    let mut bytes = [0u8; 0x210];
    bytes[..2].copy_from_slice(b"MZ");
    bytes[0x3c] = 0x40;
    bytes[0x40..0x48].copy_from_slice(b"PE\0\0\x64\x86\x01\0");
    bytes[0x54] = 144;
    let opt = &mut bytes[0x58..][..144];
    opt[..2].copy_from_slice(&0x20bu16.to_le_bytes());
    opt[56..60].copy_from_slice(&0x2000u32.to_le_bytes());
    opt[60..64].copy_from_slice(&0x200u32.to_le_bytes());
    opt[108] = 4;
    opt[136..140].copy_from_slice(&0x180u32.to_le_bytes());
    opt[140] = 12;
    let section = &mut bytes[0xe8..][..40];
    section[8] = 16;
    section[12..16].copy_from_slice(&0x1000u32.to_le_bytes());
    section[16] = 16;
    section[20..24].copy_from_slice(&0x200u32.to_le_bytes());
    section[39] = 0x20;
    bytes[0x180..0x184].copy_from_slice(&0x1004u32.to_le_bytes());
    bytes[0x184..0x188].copy_from_slice(&0x1007u32.to_le_bytes());
    bytes[0x200..0x207].copy_from_slice(&[0x8b, 0x41, 4, 0xc3, 0x31, 0xc0, 0xc3]);
    let mut pe = gatekit_tadpole::file::PeFile::from_reader(std::io::Cursor::new(&bytes))?;
    assert_eq!(pe.function_at(0x1005)?.begin_rva, 0x1004);
    assert!(pe.function_overlapping(0x1007..0x1010)?.is_none());
    pe.info.directories[3].size = 11;
    assert!(pe.function_overlapping(0x1000..0x1004).is_err());
    pe.info.directories[3].size = 0;
    assert!(pe.function_overlapping(0x1000..0x1004)?.is_none());
    fs::write(&image, bytes)?;
    let leaf = request(&[
        "inspect-file",
        image.to_str().unwrap(),
        "0x1000",
        "--no-code",
        "--function-size",
        "4",
    ]);
    assert_eq!(leaf["hex"], "8b 41 04 c3");
    assert!(leaf["bounds"].as_str().unwrap().contains("caller-supplied"));
    let mut session = gatekit_tadpole::protocol::Session::default();
    let mut query = json!({"op":"inspect_file","path":image,"rva":0x1000,"code":false});
    assert!(session.execute(query.clone()).is_err());
    for size in [json!(4), json!("4"), json!("0x4")] {
        query["function_size"] = size;
        assert_eq!(
            session.execute(query.clone())?["assembly"],
            leaf["assembly"]
        );
    }
    for (rva, size) in [
        (0x1000, 0),
        (0x1000, 2),
        (0x1000, 5),
        (0x1000, 65537),
        (0x1004, 3),
        (0x1005, 1),
        (0x100f, 2),
        (0x180, 1),
        (u64::MAX, 1),
    ] {
        let mut bad = query.clone();
        bad["rva"] = json!(rva);
        bad["function_size"] = json!(size);
        assert!(session.execute(bad).is_err(), "{rva:#x} + {size}");
    }
    let db = root.join("fixture.sqlite");
    drop(gatekit_candlekeep::Store::open(&db)?);
    session.execute(json!({"op":"candlekeep_open","path":db}))?;
    let saved = root.join("leaf.json");
    fs::write(
        &saved,
        serde_json::to_vec(&json!({
            "image_sha256":leaf["sha256"],"size":4,"code":"int Read(void);",
            "markup":{"entry":0x1000,"references":[]}
        }))?,
    )?;
    query["code"] = json!(true);
    query["from_listing"] = json!(saved);
    assert_eq!(session.execute(query.clone())?["code"], "int Read(void);");
    query["function_size"] = json!(3);
    assert!(session.execute(query).is_err());
    drop(session);
    test_support::remove_owned_temp(&root);
    Ok(())
}

#[test]
fn machine_views_need_only_a_pe_and_rva() {
    let mut pe = gatekit_tadpole::file::PeFile::open(std::path::Path::new(executable())).unwrap();
    let functions = pe
        .functions(0, pe.info.image_size.into(), 16, false)
        .unwrap();
    let rva = functions.functions[0].begin_rva.to_string();
    for (name, heading) in [
        ("rust", "Rust-style memory effects"),
        ("asm", "Instructions by RVA"),
        ("fields", "Explicit memory operations"),
    ] {
        let output = Command::new(executable())
            .args(["inspect-file", executable(), &rva, "--view", name])
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        let text = String::from_utf8(output.stdout).unwrap();
        assert!(text.contains(heading));
        let projected = request(&[
            "request",
            &json!({"op":"inspect_file","path":executable(),"rva":rva,"view":name}).to_string(),
        ]);
        assert_eq!(projected["text"], text);
        assert!(projected.get("assembly").is_none());
    }
}

#[test]
fn human_cli_and_jsonl_errors_have_stable_contract() {
    let help = Command::new(executable()).arg("--help").output().unwrap();
    assert!(help.status.success());
    let help = String::from_utf8(help.stdout).unwrap();
    assert!(help.contains("scan-refine") && help.contains("request-file"));
    assert_eq!(request(&["encode", "i32", "-1"])["hex"], "ff ff ff ff");
    assert_eq!(
        request(&["signature", "e8 01 00 00 00 c3"])["pattern"],
        "e8 ?? ?? ?? ?? c3"
    );
    assert_eq!(
        request(&["signature", "e8 01 00 00 00 c3", "--exact-relative"])["masked_bytes"],
        0
    );
    let decoded = request(&[
        "disasm-bytes",
        "0x1000",
        "e8 10 00 00 00",
        "--syntax",
        "gas",
    ]);
    assert_eq!(decoded[0]["target"], 0x1015);
    let mut child = Command::new(executable())
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    child.stdin.as_mut().unwrap().write_all(b"bad json\n{\"id\":2,\"op\":\"help\"}\n{\"id\":3,\"op\":\"encode\",\"type\":\"u16\",\"value\":\"513\"}\n").unwrap();
    let output = child.wait_with_output().unwrap();
    assert_eq!(output.status.code(), Some(1));
    let replies: Vec<Value> = String::from_utf8(output.stdout)
        .unwrap()
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect();
    assert_eq!(replies.len(), 3);
    assert_eq!(replies[0]["ok"], false);
    assert_eq!(replies[1]["id"], 2);
    assert!(
        replies[1]["result"]["operations"]
            .as_array()
            .unwrap()
            .contains(&json!("watch_start"))
    );
    assert_eq!(replies[2]["result"]["hex"], "01 02");
}
#[test]
fn cli_persists_research_and_streams_capture() {
    let root = crate::test_support::scratch().join(format!(
        "tadpole-cli-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    std::fs::create_dir(&root).unwrap();
    std::fs::write(root.join("source.bin"), b"abcd").unwrap();
    let manifest = root.join("integrity.json");
    let generated = request(&[
        "evidence-manifest",
        root.to_str().unwrap(),
        manifest.to_str().unwrap(),
        "source.bin",
        "--max-bytes",
        "4",
    ]);
    assert_eq!(generated["total_bytes"], 4);
    assert_eq!(
        request(&[
            "evidence-verify",
            root.to_str().unwrap(),
            manifest.to_str().unwrap(),
            "--max-bytes",
            "4"
        ])["valid"],
        true
    );
    let first = root.join("first.json");
    let second = root.join("second.json");
    let capture = root.join("capture");
    let named=json!({"op":"name","module":"game.exe","rva":"0x10","name":"Candidate","verified":false,"evidence":["test"]}).to_string();
    request(&["--save", first.to_str().unwrap(), "request", &named]);
    let symbols = request(&[
        "--load",
        first.to_str().unwrap(),
        "--save",
        second.to_str().unwrap(),
        "request",
        "{\"op\":\"symbols\"}",
    ]);
    assert_eq!(symbols["symbols"][0]["name"], "Candidate");
    assert!(second.is_file());
    let mut fixture = Command::new(executable())
        .arg("--fixture")
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .spawn()
        .unwrap();
    let result = request(&[
        "--pid",
        &fixture.id().to_string(),
        "capture-all",
        capture.to_str().unwrap(),
        "--max-bytes",
        "4096",
    ]);
    assert!(result["captured_bytes"].as_u64().unwrap() <= 4096);
    assert!(capture.join("manifest.json").is_file());
    let bounded = request(&[
        "--pid",
        &fixture.id().to_string(),
        "scan-all",
        "??",
        "--all-readable",
        "--max-hits",
        "100",
        "--max-bytes",
        "17",
    ]);
    assert_eq!(bounded["attempted_bytes"], 17);
    assert_eq!(bounded["scanned_bytes"], 17);
    assert_eq!(bounded["addresses"].as_array().unwrap().len(), 17);
    assert_eq!(bounded["stop_reason"], "byte_limit");
    assert_eq!(bounded["truncated"], true);
    fixture
        .stdin
        .as_mut()
        .unwrap()
        .write_all(b"quit\n")
        .unwrap();
    assert!(fixture.wait().unwrap().success());
    test_support::remove_owned_temp(&root);
}
#[test]
#[ignore = "requires explicit TADPOLE_NASM absolute executable; assembles and executes an owned allocation"]
fn external_nasm_labels_origin_and_native_execution() {
    let nasm = std::env::var_os("TADPOLE_NASM").expect("TADPOLE_NASM required");
    let root = crate::test_support::scratch().join(format!(
        "tadpole-nasm-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    let assembled = gatekit_tadpole::assembler::assemble(&gatekit_tadpole::assembler::Request {
        executable: nasm.into(),
        directory: root.clone(),
        address: 0x140000000,
        source: "mov eax,42\nadd eax,7\njmp done\ndb 0xcc\ndone: ret\n".into(),
        timeout_ms: 30000,
        max_output: 4096,
    })
    .unwrap();
    assert_eq!(assembled.instructions[2].target, Some(0x14000000b));
    unsafe {
        use windows_sys::Win32::System::{
            Diagnostics::Debug::FlushInstructionCache, Memory::*, Threading::GetCurrentProcess,
        };
        let pointer = VirtualAlloc(
            std::ptr::null(),
            4096,
            MEM_COMMIT | MEM_RESERVE,
            PAGE_READWRITE,
        );
        assert!(!pointer.is_null());
        struct Allocation(*mut std::ffi::c_void);
        impl Drop for Allocation {
            fn drop(&mut self) {
                unsafe {
                    VirtualFree(self.0, 0, MEM_RELEASE);
                }
            }
        }
        let _allocation = Allocation(pointer);
        std::ptr::copy_nonoverlapping(
            assembled.bytes.as_ptr(),
            pointer as *mut u8,
            assembled.bytes.len(),
        );
        let mut old = 0;
        assert_ne!(
            VirtualProtect(pointer, 4096, PAGE_EXECUTE_READ, &mut old),
            0
        );
        assert_ne!(
            FlushInstructionCache(GetCurrentProcess(), pointer, assembled.bytes.len()),
            0
        );
        let function: unsafe extern "system" fn() -> u32 = std::mem::transmute(pointer);
        assert_eq!(function(), 49);
    }
    test_support::remove_owned_temp(&root);
}

#[test]
fn oversized_jsonl_request_is_bounded_and_following_request_survives() {
    use std::io::{Seek, SeekFrom};
    let root = crate::test_support::scratch().join(format!(
        "tadpole-jsonl-bounds-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    std::fs::create_dir(&root).unwrap();
    let path = root.join("requests.jsonl");
    let mut file = std::fs::File::create(&path).unwrap();
    let size = 64 * 1024 * 1024 + 1;
    file.set_len(size).unwrap();
    file.seek(SeekFrom::Start(size)).unwrap();
    file.write_all(b"\n{\"id\":2,\"op\":\"encode\",\"type\":\"u8\",\"value\":\"7\"}\n")
        .unwrap();
    drop(file);
    let output = Command::new(executable())
        .args(["run", path.to_str().unwrap()])
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(1));
    let rows: Vec<Value> = String::from_utf8(output.stdout)
        .unwrap()
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect();
    assert_eq!(rows.len(), 2);
    assert!(rows[0]["error"].as_str().unwrap().contains("64MiB"));
    assert_eq!(rows[1]["id"], 2);
    assert_eq!(rows[1]["result"]["hex"], "07");
    test_support::remove_owned_temp(&root);
}
