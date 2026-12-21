//! Read only bounded stream ranges from a game or controller minidump. Never
//! open module paths supplied by a dump or use their names as output paths.
use super::*;
use windows_sys::Win32::System::Diagnostics::Debug::{
    ExceptionStream, MINIDUMP_MISC1_PROCESS_ID, MINIDUMP_MISC1_PROCESS_TIMES, MiscInfoStream,
    ModuleListStream, ThreadListStream,
};

pub(super) const LIMIT: u64 = 64 << 20;

fn u32_at(bytes: &[u8], offset: usize) -> Option<u32> {
    Some(u32::from_le_bytes(
        bytes.get(offset..offset + 4)?.try_into().ok()?,
    ))
}
fn u64_at(bytes: &[u8], offset: usize) -> Option<u64> {
    Some(u64::from_le_bytes(
        bytes.get(offset..offset + 8)?.try_into().ok()?,
    ))
}
fn slice<'a>(bytes: &'a [u8], desc: &[u8], offset: usize) -> Option<&'a [u8]> {
    let length = u32_at(desc, offset)? as usize;
    let start = u32_at(desc, offset + 4)? as usize;
    bytes.get(start..start.checked_add(length)?)
}
fn stream(bytes: &[u8], kind: i32) -> Option<&[u8]> {
    if !bytes.starts_with(b"MDMP") {
        return None;
    }
    let count = u32_at(bytes, 8)? as usize;
    if count > 256 {
        return None;
    }
    let start = u32_at(bytes, 12)? as usize;
    let (entries, _) = bytes.get(start..start + 12 * count)?.as_chunks::<12>();
    let entry = entries
        .iter()
        .find(|e| u32_at(*e, 0) == Some(kind as u32))?;
    slice(bytes, entry, 4)
}

/// Match both the process ID and its creation second. File names and the
/// dump's wall clock alone cannot disambiguate another game in the same bin.
pub(super) fn belongs(bytes: &[u8], pid: u32, created: u64) -> bool {
    let Some(misc) = stream(bytes, MiscInfoStream) else {
        return false;
    };
    let fields = MINIDUMP_MISC1_PROCESS_ID | MINIDUMP_MISC1_PROCESS_TIMES;
    u32_at(misc, 4).is_some_and(|flags| flags & fields == fields)
        && u32_at(misc, 8) == Some(pid)
        && u32_at(misc, 12)
            .is_some_and(|start| created / 10_000_000 == 11_644_473_600 + u64::from(start))
}

fn modules(bytes: &[u8]) -> Option<Value> {
    let stream = stream(bytes, ModuleListStream)?;
    let count = u32_at(stream, 0)? as usize;
    if count > 4096 {
        return None;
    }
    let mut modules = Vec::new();
    // MINIDUMP_MODULE is 108 bytes, including VS_FIXEDFILEINFO.
    for m in stream.get(4..4 + count * 108)?.as_chunks::<108>().0 {
        let offset = u32_at(m, 20)? as usize;
        let len = u32_at(bytes, offset)? as usize;
        if len > 8192 || !len.is_multiple_of(2) {
            return None;
        }
        let wide: Vec<_> = bytes
            .get(offset + 4..offset + 4 + len)?
            .as_chunks::<2>()
            .0
            .iter()
            .copied()
            .map(u16::from_le_bytes)
            .collect();
        let path = String::from_utf16_lossy(&wide);
        let name = path.rsplit(['\\', '/']).next().unwrap_or_default();
        let ms = u32_at(m, 32)?;
        let ls = u32_at(m, 36)?;
        let version = format!("{}.{}.{}.{}", ms >> 16, ms & 0xffff, ls >> 16, ls & 0xffff);
        modules.push(
            json!({"name":name,"path":path,"base":u64_at(m,0)?,"size":u32_at(m,8)?,
            "version":version}),
        );
    }
    Some(Value::Array(modules))
}

fn locate(modules: &Value, pc: u64) -> Option<(&str, u64)> {
    modules.as_array()?.iter().find_map(|m| {
        let rva = pc.checked_sub(m["base"].as_u64()?)?;
        if rva >= m["size"].as_u64()? {
            return None;
        }
        Some((m["name"].as_str()?, rva))
    })
}

pub(super) fn fault(
    report: &mut Value,
    modules: &Value,
    code: u32,
    tid: u32,
    pc: u64,
    stack: &[u64],
) {
    report["exception"] = json!(format!("0x{code:08X}"));
    report["thread"] = json!(tid);
    report["address"] = json!(format!("0x{pc:X}"));
    if let Some((name, offset)) = locate(modules, pc) {
        report["module"] = json!(name);
        report["offset"] = json!(format!("0x{offset:X}"));
    }
    if !stack.is_empty() {
        report["stack"] = json!(
            stack
                .iter()
                .map(|pc| {
                    locate(modules, *pc)
                        .map(|(name, rva)| format!("{name}+0x{rva:X}"))
                        .unwrap_or_else(|| format!("0x{pc:X}"))
                })
                .collect::<Vec<_>>()
        );
        report["stack_source"] = json!("Windows x64 unwind from the exception context");
    }
}

pub(super) fn details(bytes: &[u8], report: &mut Value, loaded: &mut Value) {
    if let Some(mods) = modules(bytes)
        && mods.as_array().is_some_and(|m| !m.is_empty())
    {
        *loaded = mods;
    }
    if let Some(ex) = stream(bytes, ExceptionStream)
        && let (Some(tid), Some(code), Some(pc)) = (u32_at(ex, 0), u32_at(ex, 8), u64_at(ex, 24))
    {
        fault(report, loaded, code, tid, pc, &[]);
        if report["stack"].as_array().is_some_and(Vec::is_empty)
            && let Some(threads) = stream(bytes, ThreadListStream)
            && let Some(count) = u32_at(threads, 0)
            && let Some(entries) = threads.get(4..4 + 48 * count as usize)
            && let Some(thread) = entries
                .as_chunks::<48>()
                .0
                .iter()
                .find(|t| u32_at(*t, 0) == Some(tid))
            && let Some(stack) = slice(bytes, thread, 32)
        {
            // A minidump can omit PE unwind tables. Distinguish candidate
            // pointers on the stack from a call chain obtained by StackWalk64.
            let mut refs = vec![];
            for word in stack.as_chunks::<8>().0.iter().take(2048) {
                if let Some((name, offset)) = locate(loaded, u64::from_le_bytes(*word)) {
                    refs.push(format!("{name}+0x{offset:X}"));
                    if refs.len() == 32 {
                        break;
                    }
                }
            }
            report["stack_candidates"] = json!(refs);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    #[ignore = "Inspect a .game record and its original dump or a retained crash.dmp with report.json and GATEKIT_TEST_DUMP_SHA256"]
    fn recorded_renderer_dump() -> std::io::Result<()> {
        use super::super::{document, field};
        use sha2::{Digest, Sha256};
        use std::{env, path::PathBuf};
        let record = PathBuf::from(env::var_os("GATEKIT_TEST_RECORD").unwrap());
        let dump = PathBuf::from(env::var_os("GATEKIT_TEST_DUMP").unwrap());
        assert_eq!(record.extension().unwrap(), "game");
        let name = dump.file_name().unwrap().to_str().unwrap();
        let bytes = document(&dump, LIMIT)?;
        let record = std::fs::read_to_string(record)?;
        let mut evidence = super::super::Evidence::default();
        evidence.dumps.push(dump.clone());
        evidence.collect_dumps(&record);
        assert_eq!(evidence.dumps.len(), 1);
        let mut report = json!({"stack":[]});
        let mut loaded = Value::Null;
        details(&bytes, &mut report, &mut loaded);
        assert!(report["module"].is_string() && report["offset"].is_string());
        assert!(report["exception"].is_string() && report["thread"].is_number());
        if name == "crash.dmp" {
            // Compare the retained evidence directly, without following paths in the report.
            assert_eq!(
                format!("{:x}", Sha256::digest(&bytes)),
                env::var("GATEKIT_TEST_DUMP_SHA256").unwrap()
            );
            assert!(super::super::matches_dump(&bytes, &record));
            let saved: Value = serde_json::from_slice(&document(
                &dump.with_file_name("report.json"),
                super::super::MAX_REPORT,
            )?)?;
            assert_eq!(saved["kind"], "crash");
            assert_eq!(saved["dump"], name);
            for key in ["session", "renderer", "executable_sha256"] {
                assert_eq!(saved[key], field(&record, key).unwrap(), "{key}");
            }
            for (key, source) in [("pid", "game_pid"), ("game_build", "game_build")] {
                assert_eq!(
                    saved[key],
                    field(&record, source).unwrap().parse::<u64>().unwrap(),
                    "{key}"
                );
            }
            for key in ["module", "offset", "exception", "thread", "address"] {
                assert_eq!(saved[key], report[key], "{key}");
            }
        } else {
            assert!(super::super::is_game_dump(name));
        }
        eprintln!(
            "{} loaded images. {report}",
            loaded.as_array().unwrap().len()
        );
        Ok(())
    }
    #[test]
    fn rejects_truncated_and_foreign_dump() {
        let mut bytes = [0u8; 112];
        bytes[..4].copy_from_slice(b"MDMP");
        for (at, value) in [
            (8, 2u32),
            (12, 32),
            (32, 15),
            (36, 16),
            (40, 56),
            (44, 6),
            (48, 32),
            (52, 72),
            (56, 16),
            (60, 3),
            (64, 811),
            (68, 45),
            (72, 97),
            (80, 0xc000_0005),
            (96, 0x1808),
        ] {
            bytes[at..at + 4].copy_from_slice(&value.to_le_bytes());
        }
        let created = (11_644_473_600 + 45) * 10_000_000;
        assert!(belongs(&bytes, 811, created));
        assert!(!belongs(&bytes, 811, created - 1));
        assert!(!belongs(&bytes, 810, created));
        for i in 0..72 {
            assert!(!belongs(&bytes[..i], 811, created));
        }
        let mut report = json!({});
        let mut mods = json!([{"name":"fixture.dll","base":0x1800,"size":0x100}]);
        details(&bytes, &mut report, &mut mods);
        assert_eq!(report["offset"], "0x8");
        assert_eq!(report["thread"], 97);
        assert_eq!(report["exception"], "0xC0000005");
        bytes[40..44].copy_from_slice(&u32::MAX.to_le_bytes());
        assert!(!belongs(&bytes, 811, created));
    }
}
