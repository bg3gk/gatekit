//! Local postmortems for the selected profile's game sessions.
use crate::{
    capture::save,
    fail,
    profile_shot::{pin, pin_profile},
};
use serde_json::{Value, json};
use std::{
    fs::{self, File},
    io::{self, Read, Seek, SeekFrom},
    os::windows::io::{FromRawHandle, OwnedHandle},
    path::{Path, PathBuf},
    process::ExitStatus,
};
use windows_sys::Win32::{
    Foundation::{ERROR_NO_MORE_FILES, INVALID_HANDLE_VALUE},
    System::Diagnostics::ToolHelp::*,
};
mod dump;
mod runtime;
pub(crate) use runtime::Notice;

pub(crate) const ATTACHMENTS: [(&str, &str); 4] = [
    ("image", "last-frame.jpg"),
    ("log", "game.log"),
    ("modules", "modules.json"),
    ("dump", "crash.dmp"),
];
pub(crate) const SCHEMA: &str = "gatekit.incident/1";
pub(crate) const MAX_REPORT: u64 = 4 << 20;

pub(crate) fn is_game_dump(name: &str) -> bool {
    let Some(stamp) = name
        .strip_prefix("CrashDump - ")
        .and_then(|s| s.strip_suffix(".dmp"))
    else {
        return false;
    };
    stamp.len() == 22
        && stamp.bytes().zip(b"00-00-0000 00h 00m 00s").all(|(a, &b)| {
            if b == b'0' {
                a.is_ascii_digit()
            } else {
                a == b
            }
        })
}

pub(crate) fn session_id(id: &str) -> Option<&str> {
    let session = id.strip_suffix("-timeout").unwrap_or(id);
    let (start, pid) = session.strip_prefix("gatekit-run-")?.split_once('-')?;
    let start = start.parse::<u128>().ok()?;
    let pid = pid.parse::<u32>().ok()?;
    (session == format!("gatekit-run-{start}-{pid}")).then_some(session)
}

fn field<'a>(record: &'a str, key: &str) -> Option<&'a str> {
    record
        .lines()
        .filter_map(|line| line.split_once('='))
        .find(|p| p.0 == key)
        .map(|p| p.1)
}

fn document(path: &Path, limit: u64) -> io::Result<Vec<u8>> {
    let file = pin(path, false)?;
    crate::validate_private_handle(&file, path)?;
    if file.metadata()?.len() > limit {
        return Err(fail("Diagnostic document exceeds its size limit"));
    }
    let mut out = Vec::new();
    file.take(limit).read_to_end(&mut out)?;
    Ok(out)
}

fn matches_dump(data: &[u8], record: &str) -> bool {
    field(record, "game_pid")
        .and_then(|v| v.parse().ok())
        .zip(field(record, "process_creation_filetime").and_then(|v| v.parse().ok()))
        .is_some_and(|(pid, created)| dump::belongs(data, pid, created))
}

pub(crate) fn owned_dump(path: &Path, record: &str) -> bool {
    document(path, dump::LIMIT).is_ok_and(|bytes| matches_dump(&bytes, record))
}

pub(crate) fn staging_tag(id: &str) -> String {
    format!("{SCHEMA}\n{id}\n")
}

fn load(folder: &Path, id: &str, details: bool) -> io::Result<Value> {
    let session = session_id(id).ok_or_else(|| fail("Invalid incident ID"))?;
    let _dir = pin(folder, true)?;
    let mut report: Value =
        serde_json::from_slice(&document(&folder.join("report.json"), MAX_REPORT)?)?;
    if report["schema"] != SCHEMA || report["id"] != id || report["session"] != session {
        return Err(fail("The incident report does not match this session"));
    }
    // Paths in reports are not authority to read files. Rebuild references
    // here so a moved profile can never reach back into the old one.
    report["folder"] = json!(folder);
    for (key, file) in [
        ("image", "last-frame.jpg"),
        ("dump", "crash.dmp"),
        ("log", "game.log"),
    ] {
        let path = folder.join(file);
        report[key] = if report[key] == file && path.try_exists()? {
            crate::validate_writable_file(&path)?;
            if key == "image" && !verified_preview(&path, &report) {
                report["reason"] = json!("Preview identity, length, dimensions or digest mismatch");
                Value::Null
            } else {
                json!(path)
            }
        } else {
            Value::Null
        };
    }
    if details {
        report["text"] = json!(
            String::from_utf8(document(&folder.join("report.txt"), MAX_REPORT)?)
                .map_err(io::Error::other)?
        );
        if report["modules"] == "modules.json" {
            report["modules"] =
                serde_json::from_slice(&document(&folder.join("modules.json"), MAX_REPORT)?)?;
        }
    } else {
        report.as_object_mut().unwrap().retain(|key, _| {
            matches!(
                key.as_str(),
                "id" | "session"
                    | "kind"
                    | "summary"
                    | "renderer"
                    | "pid"
                    | "reported_unix_ms"
                    | "age_ms"
                    | "image"
                    | "folder"
            )
        });
    }
    Ok(report)
}

fn verified_preview(path: &Path, report: &Value) -> bool {
    use sha2::{Digest, Sha256};
    let Ok(data) = document(path, 2 << 20) else {
        return false;
    };
    if report["capture"]["session"] != report["session"]
        || report["image_bytes"] != data.len()
        || report["image_sha256"] != format!("{:x}", Sha256::digest(&data))
    {
        return false;
    }
    let reader = image::ImageReader::with_format(io::Cursor::new(data), image::ImageFormat::Jpeg);
    reader.into_dimensions().is_ok_and(|(w, h)| {
        report["width"] == w && report["height"] == h && u64::from(w) * u64::from(h) * 3 <= 2 << 20
    })
}

pub fn read(view: &Path, id: &str) -> io::Result<Value> {
    if session_id(id).is_none() {
        return Err(fail("Invalid incident ID"));
    }
    let (root, _held) = pin_profile(&view.join("Incidents"))?;
    load(&root.join(id), id, true)
}

pub fn list(view: &Path) -> io::Result<Value> {
    let (view, _held) = pin_profile(view)?;
    let dir = view.join("Incidents");
    if !dir.try_exists()? {
        return Ok(json!({"incidents":[]}));
    }
    let _dir = pin(&dir, true)?;
    let mut rows = vec![];
    for entry in fs::read_dir(&dir)? {
        let item = entry?;
        let name = item.file_name();
        let Some(id) = name.to_str().filter(|s| session_id(s).is_some()) else {
            continue;
        };
        if !item.file_type()?.is_dir() {
            continue;
        }
        match load(&item.path(), id, false) {
            Ok(report) => rows.push(report),
            Err(e) if e.kind() == io::ErrorKind::NotFound || e.raw_os_error() == Some(32) => {}
            Err(e) => eprintln!("Cannot read incident {id}: {e}"),
        }
    }
    rows.sort_by_key(|r| std::cmp::Reverse(r["reported_unix_ms"].as_u64()));
    Ok(json!({"incidents":rows}))
}

#[derive(Default)]
pub(crate) struct Evidence {
    pub name: String,
    pub settings: Value,
    pub arguments: Vec<String>,
    pub mods: Value,
    pub phase: String,
    pub preview: crate::capture::Preview,
    pub dumps: Vec<PathBuf>,
    pub dump_error: Option<String>,
    modules: Value,
    fault: Option<runtime::Fault>,
    exit_qpc: Option<u64>,
    timeout_qpc: Option<u64>,
}

impl Evidence {
    /// Process exit is observed by the launcher. It is only an upper
    /// bound on when a fault occurred if the filter could not run.
    pub(crate) fn observed_exit(&mut self) {
        self.exit_qpc = Some(crate::capture::transport::timing::stamp());
    }

    pub(crate) fn observed_timeout(&mut self) {
        self.timeout_qpc = Some(crate::capture::transport::timing::stamp());
    }

    pub(crate) fn collect_dumps(&mut self, record: &str) {
        self.dumps.retain(|path| owned_dump(path, record));
    }
    pub(crate) fn snapshot(&mut self, pid: u32) {
        if let Ok(modules) = loaded_modules(pid) {
            self.modules = modules;
        }
    }

    pub(crate) fn outcome(&self, exit: ExitStatus) -> &'static str {
        if !self.dumps.is_empty() || self.fault.is_some() {
            return "crash";
        }
        match exit.code() {
            Some(0) => "graceful",
            Some(-1 | -1073741510) => "forced",
            Some(code) if code as u32 & 0xc0000000 == 0xc0000000 => "crash",
            _ => "abnormal_exit",
        }
    }

    pub(crate) fn timeout(&self, root: &Path, id: &str) -> io::Result<()> {
        let path = root.join("Sessions").join(id).with_extension("game");
        let record = String::from_utf8(document(&path, 16384)?).map_err(io::Error::other)?;
        self.publish(root, id, &record, "timeout")
    }

    pub(crate) fn publish(
        &self,
        root: &Path,
        session: &str,
        record: &str,
        kind: &str,
    ) -> io::Result<()> {
        if session_id(session) != Some(session) || field(record, "session") != Some(session) {
            return Err(fail("Invalid incident session"));
        }
        let id = if kind == "timeout" {
            format!("{session}-timeout")
        } else {
            session.to_owned()
        };
        let folder = root.join("Incidents").join(&id);
        fs::create_dir(&folder)?;
        let _dir = pin(&folder, true)?;
        let pending = folder.join("report.pending");
        save(&pending, staging_tag(&id).as_bytes())?;
        let get = |key| field(record, key);
        let pid = get("game_pid").and_then(|s| s.parse::<u32>().ok());
        let code = get("exit_code").and_then(|s| s.parse::<i32>().ok());
        let (reference, incident) = match (kind, &self.fault) {
            ("timeout", _) => ("timeout_observed", self.timeout_qpc),
            (_, Some(fault)) => ("exception_filter", Some(fault.filter_qpc)),
            _ => ("exit_observed", self.exit_qpc),
        };
        let mut report = json!({
            "schema":SCHEMA,"session":session,"id":id,"kind":kind,"profile":self.name,
            "age_reference":reference,
            "pid":pid,"renderer":get("renderer"),"game_build":get("game_build").and_then(|v|v.parse::<u32>().ok()),
            "executable_sha256":get("executable_sha256"),"arguments":self.arguments,"settings":self.settings,
            "mods":self.mods,"phase":self.phase,"exit_code":code,"stack":[],
            "exception":null,"module":null,"offset":null,"thread":null,
            "modules":null,"dump":null,"log":null,"image":null,
        });
        if let Err(e) = self.preview.save(&folder, &mut report, incident) {
            report["reason"] = json!(e.to_string());
        }
        let mut modules = self.modules.clone();
        if let Some(fault) = &self.fault {
            dump::fault(
                &mut report,
                &modules,
                fault.code,
                fault.tid,
                fault.pc,
                &fault.stack,
            );
        }
        if let Some(path) = self.dumps.first()
            && let Ok(data) = document(path, dump::LIMIT)
            && matches_dump(&data, record)
        {
            dump::details(&data, &mut report, &mut modules);
            match save(&folder.join("crash.dmp"), &data) {
                Ok(()) => report["dump"] = json!("crash.dmp"),
                Err(e) => {
                    report["dump_reason"] = json!(format!("Cannot save the matching dump. {e}"))
                }
            }
        }
        if report["dump"].is_null() && report["dump_reason"].is_null() {
            report["dump_reason"] = json!(self.dump_error.as_deref().unwrap_or(match kind {
                "timeout" => "Launch timed out without a reported exception.",
                "forced" =>
                    "The operating system terminated the process before a dump could be captured.",
                _ => "The process exited without a matching, readable minidump.",
            }));
        }
        if report["stack"].as_array().is_none_or(Vec::is_empty) {
            report["stack_reason"] = json!(if self.fault.is_some() {
                "Windows could not unwind the faulting thread."
            } else if report["exception"].is_string() {
                "The dump provides an exception address. The live thread was unavailable for unwinding."
            } else {
                "No faulting thread context was available."
            });
        }
        if modules.is_array()
            && save(
                &folder.join("modules.json"),
                &serde_json::to_vec_pretty(&modules)?,
            )
            .is_ok()
        {
            report["modules"] = json!("modules.json");
        }
        let mut logs = Vec::new();
        for (key, file) in record.lines().filter_map(|s| s.split_once('=')) {
            let Some(kind @ ("network" | "gold")) = key.strip_suffix("_log") else {
                continue;
            };
            if crate::profiles::engine_log(kind, file) {
                let _ = log_tail(&root.join("Game/bin").join(file), file, &mut logs);
            }
        }
        if !logs.is_empty() && save(&folder.join("game.log"), &logs).is_ok() {
            report["log"] = json!("game.log");
        }
        let summary = match kind {
            "timeout" => "Launch timed out. The game may still be running.".to_string(),
            "forced" => "The game was forcibly stopped.".to_string(),
            "crash" => {
                let code = report["exception"]
                    .as_str()
                    .map(str::to_owned)
                    .unwrap_or_else(|| format!("0x{:08X}", code.unwrap_or_default() as u32));
                let at = report["module"]
                    .as_str()
                    .zip(report["offset"].as_str())
                    .map(|(m, o)| format!(" in {m}+{o}"))
                    .unwrap_or_default();
                format!("Game crash {code}{at}")
            }
            _ => format!(
                "The game exited unexpectedly (code {}).",
                code.unwrap_or_default()
            ),
        };
        report["summary"] = json!(summary);
        let text = describe(&report);
        save(&folder.join("report.txt"), text.as_bytes())?;
        save(
            &folder.join("report.json"),
            &serde_json::to_vec_pretty(&report)?,
        )?;
        if let Some(file) = crate::profiles::closed_artifact(&pending) {
            crate::profiles::remove_artifact(file)?;
        }
        if report["dump"].is_string() {
            for path in &self.dumps {
                if let Some(file) = crate::profiles::closed_artifact(path) {
                    let mut data = Vec::new();
                    if (&file).take(dump::LIMIT + 1).read_to_end(&mut data).is_ok()
                        && data.len() as u64 <= dump::LIMIT
                        && matches_dump(&data, record)
                    {
                        crate::profiles::remove_artifact(file)?;
                    }
                }
            }
        }
        Ok(())
    }
}

fn log_tail(path: &Path, name: &str, logs: &mut Vec<u8>) -> io::Result<()> {
    if logs.len() >= 1 << 20 {
        return Ok(());
    }
    crate::validate_writable_file(path)?;
    let mut file = File::open(path)?;
    let offset = file.metadata()?.len().saturating_sub(256 << 10);
    file.seek(SeekFrom::Start(offset))?;
    logs.extend_from_slice(format!("\n--- {name} ---\n").as_bytes());
    file.take(256 << 10).read_to_end(logs)?;
    Ok(())
}

fn describe(report: &Value) -> String {
    use std::fmt::Write;
    let mut text = report["summary"].as_str().unwrap_or_default().to_owned();
    text.push_str("\n\n");
    for (label, key) in [
        ("Profile", "profile"),
        ("Session", "session"),
        ("Process", "pid"),
        ("Game build", "game_build"),
        ("Renderer", "renderer"),
        ("Last client state", "phase"),
        ("Exit code", "exit_code"),
        ("Exception", "exception"),
        ("Faulting thread", "thread"),
        ("Address", "address"),
        ("Module", "module"),
        ("Offset", "offset"),
        ("Last frame", "image"),
        ("Frame age reference", "age_reference"),
        ("Frame age in ms", "age_ms"),
        ("Sample clock", "sample_clock"),
        ("Delay to reporting in ms", "report_delay_ms"),
        ("Capture issue", "reason"),
        ("Last capture error", "last_error"),
        ("Game log", "log"),
        ("Libraries", "modules"),
        ("Minidump", "dump"),
        ("Missing minidump", "dump_reason"),
        ("Missing call stack", "stack_reason"),
        ("Arguments", "arguments"),
        ("Mods", "mods"),
    ] {
        let value = &report[key];
        if !value.is_null() && value != "" && value != &json!([]) {
            let _ = writeln!(
                text,
                "{label}: {}",
                value
                    .as_str()
                    .map(str::to_owned)
                    .unwrap_or_else(|| value.to_string())
            );
        }
    }
    if let Some(items) = report["stack"].as_array().filter(|v| !v.is_empty()) {
        text.push_str("\nStack\n");
        for item in items {
            let _ = writeln!(text, "  {}", item.as_str().unwrap_or("?"));
        }
    } else if let Some(refs) = report["stack_candidates"]
        .as_array()
        .filter(|r| !r.is_empty())
    {
        text.push_str("\nPossible code pointers on the faulting thread stack (unverified)\n");
        for value in refs {
            let _ = writeln!(text, "  {}", value.as_str().unwrap_or("?"));
        }
    }
    text
}

pub fn loaded_modules(pid: u32) -> io::Result<Value> {
    if pid == 0 {
        return Err(crate::fail("Missing game process ID"));
    }
    let handle = unsafe { CreateToolhelp32Snapshot(TH32CS_SNAPMODULE, pid) };
    if handle == INVALID_HANDLE_VALUE {
        return Err(io::Error::last_os_error());
    }
    let _held = unsafe { OwnedHandle::from_raw_handle(handle) };
    let mut entry = MODULEENTRY32W {
        dwSize: size_of::<MODULEENTRY32W>() as u32,
        ..Default::default()
    };
    let string = |s: &[u16]| {
        String::from_utf16_lossy(&s[..s.iter().position(|n| *n == 0).unwrap_or(s.len())])
    };
    let mut result = Vec::new();
    let mut more = unsafe { Module32FirstW(handle, &mut entry) };
    while more != 0 {
        result.push(
            json!({"name":string(&entry.szModule), "path":string(&entry.szExePath),
            "base":entry.modBaseAddr as usize, "size":entry.modBaseSize}),
        );
        more = unsafe { Module32NextW(handle, &mut entry) };
    }
    let e = io::Error::last_os_error();
    if e.raw_os_error() != Some(ERROR_NO_MORE_FILES as i32) {
        return Err(e);
    }
    Ok(Value::Array(result))
}
