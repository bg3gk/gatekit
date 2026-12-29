//! Read one image at a time. The PE and Ghidra use the preferred address.
//! No instruction address or guessed field in this report authorizes a live read.
use crate::{Result, analysis, error, file, protocol::Session};
use iced_x86::{Decoder, DecoderOptions, InstructionInfoFactory, OpKind, Register};
use serde_json::{Value, json};
#[cfg(windows)]
use std::os::windows::fs::OpenOptionsExt;
use std::{
    collections::{BTreeMap, BTreeSet},
    fmt::Write,
    fs::File,
    path::Path,
    time::Instant,
};

fn elapsed(start: Instant) -> u64 {
    start.elapsed().as_micros() as u64
}

// Keep byte offsets independent of the element sizes inferred by Ghidra.
// Report explicit memory operands only. Do not infer types from a load width.
fn accesses(bytes: &[u8], base: u64, rva: u64) -> Vec<Value> {
    let mut decoder = Decoder::with_ip(64, bytes, base + rva, DecoderOptions::NONE);
    let mut factory = InstructionInfoFactory::new();
    let mut rows = Vec::new();
    while decoder.can_decode() {
        let i = decoder.decode();
        if i.is_invalid() {
            continue;
        }
        let Some(n) = (0..i.op_count()).find(|&n| i.op_kind(n) == OpKind::Memory) else {
            continue;
        };
        let access = factory.info(&i).op_access(n);
        if matches!(
            access,
            iced_x86::OpAccess::NoMemAccess | iced_x86::OpAccess::None
        ) {
            continue;
        }
        let mut expression = String::new();
        if i.is_ip_rel_memory_operand() {
            expression = format!("VA {:#x}", i.ip_rel_memory_address());
        } else {
            if i.memory_base() != Register::None {
                let _ = write!(expression, "{:?}", i.memory_base());
            }
            if i.memory_index() != Register::None {
                if !expression.is_empty() {
                    expression.push('+');
                }
                let _ = write!(
                    expression,
                    "{:?}*{}",
                    i.memory_index(),
                    i.memory_index_scale()
                );
            }
            let displacement = i.memory_displacement64() as i64;
            if expression.is_empty() {
                expression = format!("{:#x}", i.memory_displacement64());
            } else if displacement != 0 {
                let sign = if displacement < 0 { '-' } else { '+' };
                let _ = write!(expression, "{sign}{:#x}", displacement.unsigned_abs());
            }
        }
        if matches!(i.memory_segment(), Register::FS | Register::GS) {
            expression = format!("{:?}:{expression}", i.memory_segment());
        }
        let size = i.memory_size().size();
        rows.push(json!({
            "rva":i.ip() - base, "address":expression, "access":format!("{access:?}"),
            "bytes":(size > 0).then_some(size), "operation":format!("{:?}",i.mnemonic())
        }));
    }
    rows
}

const EXPLICIT_BOUNDS: &str = "caller-supplied byte range without a PE runtime-function record";

fn function_bounds(
    pe: &mut file::PeFile,
    rva: u64,
    supplied: &Value,
) -> Result<(usize, &'static str)> {
    let (size, bounds) = if supplied.is_null() {
        let function = pe.function_at(rva)?;
        if u64::from(function.begin_rva) != rva {
            return Err(error(format!(
                "Use the function start RVA {:#x}",
                function.begin_rva
            )));
        }
        (u64::from(function.end_rva) - rva, function.provenance)
    } else {
        let size = crate::numbers::u64_value(supplied)
            .map_err(|e| error(format!("Invalid function_size: {e}")))?;
        if !(1..=65536).contains(&size) {
            return Err(error("Expected function_size in bytes from 1 to 65536"));
        }
        let end = rva
            .checked_add(size)
            .ok_or_else(|| error("Function RVA overflow"))?;
        if let Some(function) = pe.function_overlapping(rva..end)? {
            return Err(error(format!(
                "Explicit range overlaps a PE function at {:#x}..{:#x}. Omit function_size and use its start RVA.",
                function.begin_rva, function.end_rva
            )));
        }
        (size, EXPLICIT_BOUNDS)
    };
    if !(1..=65536).contains(&size)
        || !pe.info.sections.iter().any(|s| {
            s.characteristics & 0x20000000 != 0
                && u64::from(s.rva) <= rva
                && u64::from(s.raw_size) >= rva + size - u64::from(s.rva)
        })
    {
        return Err(error(
            "Expected 1–65536 file-backed executable bytes in one PE section",
        ));
    }
    Ok((size as usize, bounds))
}

pub(crate) fn inspect(
    session: &mut Session,
    path: &Path,
    rva: u64,
    options: &Value,
    xrefs: bool,
    code: bool,
) -> Result<Value> {
    let started = Instant::now();
    let listing_path = |name: &str| -> Result<Option<&Path>> {
        if options[name].is_null() {
            return Ok(None);
        }
        options[name]
            .as_str()
            .filter(|s| !s.is_empty())
            .map(Path::new)
            .map(Some)
            .ok_or_else(|| error(format!("Expected a file path for {name}")))
    };
    let save = listing_path("save_listing")?;
    let from = listing_path("from_listing")?;
    if (save.is_some() || from.is_some()) && (!code || session.catalog().is_none()) {
        return Err(error(
            "Saved listings require code and an open Candlekeep catalog",
        ));
    }
    if from.is_some()
        && [
            "save_listing",
            "project_dir",
            "java",
            "installation",
            "timeout_ms",
            "heap_mb",
        ]
        .iter()
        .any(|&name| !options[name].is_null())
    {
        return Err(error(
            "from_listing cannot be combined with Ghidra settings or save_listing",
        ));
    }
    if let Some(path) = save
        && path.try_exists()?
    {
        return Err(error("Listing output already exists"));
    }
    let mut open = File::options();
    open.read(true);
    #[cfg(windows)]
    open.share_mode(1);
    let _pin = open.open(path)?;
    let mut pe = file::PeFile::open(path)?;
    let (size, bounds) = function_bounds(&mut pe, rva, &options["function_size"])?;
    let base = pe.info.image_base;
    // PeFile validates image_base + image_size and both RVA bounds.
    let address = base + rva;
    let bytes = pe.read_rva(rva, size)?;
    let sha = analysis::file_sha256(path)?;
    let decoded = analysis::disassemble(&bytes, address);
    let mut warnings = vec!["Offline PE range. Verify inferred types and indirect calls against instructions and live observations.".to_owned()];
    if !options["function_size"].is_null() {
        warnings.push(format!("Explicit size of {size} bytes without a PE runtime-function record. Verify both boundaries independently."));
    }
    if decoded.iter().any(|i| !i.valid) {
        if !options["function_size"].is_null() {
            return Err(error(
                "Explicit range contains an invalid or incomplete instruction",
            ));
        }
        warnings.push(
            "Linear decoding found invalid bytes. Check for embedded data or split functions."
                .into(),
        );
    }
    let mut assembly = String::new();
    for i in &decoded {
        writeln!(assembly, "{:08x}  {}", i.address - base, i.text)?;
    }
    let fields = accesses(&bytes, base, rva);
    let calls: Vec<_> = decoded
        .iter()
        .filter(|i| i.valid && matches!(i.flow.as_str(), "Call" | "IndirectCall"))
        .map(|i| json!({"rva":i.address-base,"instruction":i.text,"target_va":i.target}))
        .collect();
    let read_us = elapsed(started);
    let xref_start = Instant::now();
    let references = if xrefs {
        let refs = file::references(path, &BTreeSet::from([rva]))?;
        if refs["truncated"] == true {
            warnings.push("Truncated cross references.".into());
        }
        refs
    } else {
        Value::Null
    };
    let xref_us = elapsed(xref_start);
    let decompile_start = Instant::now();
    let mut reuse = false;
    let mut result = Value::Null;
    if let Some(path) = from {
        let saved: crate::decompiler::Listing =
            serde_json::from_reader(std::io::BufReader::new(File::open(path)?))?;
        result = saved.refresh(&sha, rva, size as u64, session.catalog().unwrap())?;
        warnings
            .push("Saved Ghidra pseudocode. Only the catalog annotations were refreshed.".into());
    } else if code {
        let root = options["project_dir"]
            .as_str()
            .filter(|s| !s.is_empty())
            .ok_or_else(|| {
                error("Choose project_dir for the Ghidra working files, or code:false")
            })?;
        let project = Path::new(root).join(&sha);
        reuse = project.join("GateKit.gpr").try_exists()?;
        let mut request = json!({"op":"decompile","project":"GateKit","project_dir":project,
            "binary":path, "address":format!("{address:x}"),
            "function_size":size, "inline":true,"reuse":reuse});
        for name in ["java", "installation", "timeout_ms", "heap_mb"] {
            if !options[name].is_null() {
                request[name] = options[name].clone();
            }
        }
        match session.decompile(request, save.map(|path| (path, rva))) {
            Ok(value) if value["code"].is_string() => {
                result = value;
            }
            Ok(_) => warnings.push("Decompilation returned no text.".into()),
            Err(e) if save.is_some() => return Err(e),
            Err(e) => warnings.push(format!("Decompilation unavailable. {e}")),
        }
    }
    for issue in [
        &result["candlekeep_error"],
        &result["candlekeep"]["markup_warning"],
    ]
    .into_iter()
    .filter_map(Value::as_str)
    {
        warnings.push(format!("Candlekeep annotation incomplete. {issue}"));
    }
    let code_available = result["code"].is_string();
    let decompile_us = elapsed(decompile_start);
    if analysis::file_sha256(path)? != sha {
        return Err(error("Image changed during analysis"));
    }
    Ok(json!({
        "sha256":sha,"rva":rva,"size":size,"image_base":base,"source":"disk",
        "bounds":bounds,"code":result["code"].take(),
        "hex":analysis::hex(&bytes),"calls":calls,"assembly":assembly,"accesses":fields,"xrefs":references,
        "candlekeep":result["candlekeep"].take(),"warnings":warnings,
        "timing_us":{"image_and_decode":read_us,"xrefs":xref_us,
        "decompile":decompile_us,"total":elapsed(started)},"reused_project":reuse && code_available,
        "live_check":"Use breakpoint before an instruction or watch on a verified field. Confirm process lifetime, coverage, detachment and register restoration."
    }))
}

/// Whether a view can include decompiler output. Machine-only requests
/// can avoid opening a project and starting the external worker.
pub fn supports_code(view: &str) -> Result<bool> {
    match view {
        "json" | "report" | "code" => Ok(true),
        "asm" | "fields" | "rust" => Ok(false),
        _ => Err(error("Expected json, report, code, asm, fields or rust")),
    }
}

/// Render a bounded PE result without launching the worker again.
pub fn render(value: &Value, view: &str) -> Result<String> {
    if !matches!(view, "report" | "code" | "asm" | "fields" | "rust") {
        return Err(error("Expected report, code, asm, fields or rust"));
    }
    let mut out = String::new();
    let rva = value["rva"]
        .as_u64()
        .ok_or_else(|| error("Missing function RVA"))?;
    writeln!(
        out,
        "PE {:#x}  {} bytes  SHA-256 {}",
        rva,
        value["size"],
        value["sha256"].as_str().unwrap_or("?")
    )?;
    for warning in value["warnings"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
    {
        writeln!(out, "{warning}")?;
    }
    if matches!(view, "report" | "code") {
        if let Some(revision) = value["candlekeep"]["catalog_revision"].as_i64() {
            writeln!(out, "Candlekeep catalog revision {revision}")?;
        }
        if view == "report" {
            let mut skipped = BTreeMap::new();
            for symbol in value["candlekeep"]["symbols"]
                .as_array()
                .into_iter()
                .flatten()
            {
                if let Some(status) = symbol["status"].as_str().filter(|s| *s != "named") {
                    *skipped.entry(status).or_insert(0) += 1;
                }
            }
            if !skipped.is_empty() {
                let counts = skipped
                    .into_iter()
                    .map(|(status, count)| format!("{status} ({count})"))
                    .collect::<Vec<_>>();
                writeln!(out, "Skipped Candlekeep names — {}", counts.join(", "))?;
            }
        }
        if let Some(code) = value["code"].as_str() {
            let start = value["candlekeep"]["header_bytes"]
                .as_u64()
                .unwrap_or_default() as usize;
            let (notes, body) = code
                .split_at_checked(start)
                .ok_or_else(|| error("Invalid annotation boundary"))?;
            writeln!(out, "\nGhidra pseudocode\n{}", body.trim())?;
            if !notes.is_empty() {
                writeln!(out, "\nCandlekeep evidence\n{}", notes.trim())?;
            }
        } else if view == "code" {
            return Err(error(out));
        }
    }
    if view == "rust" {
        writeln!(
            out,
            "\nRust-style memory effects only. Unsigned types show raw bit widths. Values and control flow omitted."
        )?;
        for row in value["accesses"].as_array().into_iter().flatten() {
            let ty = match row["bytes"].as_u64() {
                Some(n @ (1 | 2 | 4 | 8 | 16)) => format!("u{}", 8 * n),
                Some(n) => format!("[u8; {n}]"),
                None => "_".into(),
            };
            let op = match row["access"].as_str() {
                Some("Read") => "read",
                Some("Write") => "write",
                Some("ReadWrite") => "read_write",
                Some("CondRead") => "maybe_read",
                Some("CondWrite") => "maybe_write",
                Some("ReadCondWrite") => "read_maybe_write",
                _ => "unknown",
            };
            writeln!(
                out,
                "{:08x}  {op}::<{ty}>({})  // {}",
                row["rva"].as_u64().unwrap_or_default(),
                row["address"].as_str().unwrap_or("?"),
                row["operation"].as_str().unwrap_or("?")
            )?;
        }
    }
    if matches!(view, "report" | "fields") {
        writeln!(
            out,
            "\nExplicit memory operations by RVA. Widths describe bits only."
        )?;
        for row in value["accesses"].as_array().into_iter().flatten() {
            let width = row["bytes"]
                .as_u64()
                .map_or("?".to_owned(), |n| format!("{} bits", 8 * n));
            writeln!(
                out,
                "{:08x}  {:<10} {:>8}  [{}]  {}",
                row["rva"].as_u64().unwrap_or_default(),
                row["access"].as_str().unwrap_or("?"),
                width,
                row["address"].as_str().unwrap_or("?"),
                row["operation"].as_str().unwrap_or("?")
            )?;
        }
    }
    if view == "report"
        && let Some(hits) = value["xrefs"]["hits"].as_array()
    {
        writeln!(out, "\nStatic references in unwind ranges ({})", hits.len())?;
        for hit in hits {
            writeln!(
                out,
                "{:#x} in {:#x}  {}",
                hit["rva"].as_u64().unwrap_or_default(),
                hit["function"].as_u64().unwrap_or_default(),
                hit["kind"].as_str().unwrap_or("?")
            )?;
        }
    }
    if matches!(view, "report" | "asm") {
        writeln!(
            out,
            "\nInstructions by RVA\n{}",
            value["assembly"].as_str().unwrap_or_default()
        )?;
    }
    if view == "report" {
        writeln!(
            out,
            "Candidate observation points by RVA. Confirm the loaded image and instruction first."
        )?;
        writeln!(out, "{rva:08x}  Range start")?;
        for call in value["calls"].as_array().into_iter().flatten() {
            writeln!(
                out,
                "{:08x}  {}",
                call["rva"].as_u64().unwrap_or_default(),
                call["instruction"].as_str().unwrap_or("?")
            )?;
        }
        writeln!(out, "{}", value["live_check"].as_str().unwrap_or_default())?;
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn report_counts_skipped_names_only_for_matched_locations() -> Result<()> {
        let mut result = json!({
            "rva": 10, "size": 20, "code": "void f() {}",
            "candlekeep": {
                "symbols": [{"status":"named"}],
                "unresolved": [{"rva":30,"role":"global"}]
            }
        });
        let summary = "Skipped Candlekeep names";
        assert!(!render(&result, "report")?.contains(summary));
        result["candlekeep"]["symbols"] = json!([
            {"status":"kind mismatch"}, {"status":"named"},
            {"status":"ambiguous"}, {"status":"kind mismatch"}
        ]);
        let report = render(&result, "report")?;
        assert!(report.contains("Skipped Candlekeep names — ambiguous (1), kind mismatch (2)"));
        assert!(!render(&result, "code")?.contains(summary));
        Ok(())
    }

    #[test]
    fn byte_offsets_are_independent_of_inferred_types() {
        let bytes = [
            0x66, 0x89, 0x91, 0x4c, 1, 0, 0, 0x48, 0x8d, 0x41, 0x78, 0x8b, 0x47, 0x0c, 0x48, 0x8b,
            0x45, 0xe8,
        ];
        let rows = accesses(&bytes, 0x140000000, 0x1100);
        assert_eq!(rows.len(), 3);
        assert_eq!(rows[0]["address"], "RCX+0x14c");
        assert_eq!(rows[0]["access"], "Write");
        assert_eq!(rows[0]["bytes"], 2);
        assert_eq!(rows[1]["bytes"], 4);
        assert_eq!(rows[1]["rva"], 0x110b);
        let view = render(
            &json!({"rva":0x1100, "size":bytes.len(),"accesses":rows}),
            "rust",
        )
        .unwrap();
        assert!(view.contains("write::<u16>(RCX+0x14c)"));
        assert!(view.contains("read::<u32>(RDI+0xc)"));
        assert_eq!(rows[2]["address"], "RBP-0x18");
    }

    #[test]
    fn offline_inspection_does_not_need_ghidra_or_a_live_session() -> Result<()> {
        let path = std::env::current_exe()?;
        let mut pe = file::PeFile::open(&path)?;
        let list = pe.functions(0, pe.info.image_size.into(), 10, false)?;
        let f = list
            .functions
            .iter()
            .find(|f| f.end_rva - f.begin_rva > 1)
            .unwrap();
        let mut session = Session::default();
        let mut request = json!({"op":"inspect_file","path":path,"rva":f.begin_rva,"code":false});
        let result = session.execute(request.clone())?;
        assert_eq!(result["source"], "disk");
        assert!(result["code"].is_null());
        assert!(result["calls"].is_array());
        assert_eq!(
            analysis::unhex(result["hex"].as_str().unwrap())?.len(),
            (f.end_rva - f.begin_rva) as usize
        );
        assert!(render(&result, "invalid").is_err());
        assert!(result["xrefs"].is_null());
        assert!(!result["assembly"].as_str().unwrap().is_empty());
        assert!(render(&result, "code").is_err());
        assert!(render(&result, "report")?.contains("Instructions by RVA"));
        for view in ["fields", "asm", "rust"] {
            let mut quick = json!({"op":"inspect_file","path":path,"rva":f.begin_rva,"view":view});
            let projected = session.execute(quick.clone())?;
            assert_eq!(projected["text"], render(&result, view)?);
            assert!(projected.get("assembly").is_none());
            assert_eq!(projected["sha256"], result["sha256"]);
            quick["code"] = json!(true);
            assert!(session.execute(quick).is_err());
        }
        request["view"] = json!("code");
        assert!(session.execute(request.clone()).is_err());
        request["view"] = json!("json");
        for key in ["save_listing", "from_listing"] {
            let mut invalid = request.clone();
            invalid[key] = json!("listing.json");
            assert!(session.execute(invalid.clone()).is_err());
            invalid["code"] = json!(true);
            assert!(session.execute(invalid).is_err());
        }
        request["rva"] = json!(f.begin_rva + 1);
        assert!(session.execute(request).is_err());
        Ok(())
    }
}
