//! Audit a single exported pre-call stop. Never chase a process pointer.
//! Captured memory ends at the end of each original Tadpole probe.
use super::*;

fn read(file: &str) -> io::Result<Value> {
    let mut text = String::new();
    File::open(file)?
        .take((1 << 20) + 1)
        .read_to_string(&mut text)?;
    require(text.len() <= 1 << 20, "Oversized breakpoint evidence")?;
    Ok(serde_json::from_str(text.trim_start_matches('\u{feff}'))?)
}
fn number(value: &Value) -> io::Result<u64> {
    value
        .as_u64()
        .filter(|x| *x > 0)
        .ok_or_else(|| io::Error::other("Missing stop identity"))
}
fn data(hit: &Value, reg: &str, min: usize) -> io::Result<Vec<u8>> {
    let mut rows = hit["memory"]
        .as_array()
        .ok_or_else(|| io::Error::other("No stop probes"))?
        .iter()
        .filter(|r| r["register"] == reg);
    let row = rows
        .next()
        .ok_or_else(|| io::Error::other(format!("No {reg} capture")))?;
    let pointer = number(&hit["registers"][reg])?;
    require(
        rows.next().is_none()
            && pointer.is_multiple_of(8)
            && row["address"] == pointer
            && row["error"].is_null(),
        "Ambiguous or mismatched register probe",
    )?;
    let bytes: Vec<u8> = serde_json::from_value(row["bytes"].clone())?;
    require(
        (min..=4096).contains(&bytes.len()),
        "Truncated or oversized register probe",
    )?;
    Ok(bytes)
}
fn u16_at(v: &[u8], off: usize) -> u16 {
    u16::from_le_bytes(v[off..off + 2].try_into().unwrap())
}
fn u32_at(v: &[u8], off: usize) -> u32 {
    u32::from_le_bytes(v[off..off + 4].try_into().unwrap())
}
fn u64_at(v: &[u8], off: usize) -> u64 {
    u64::from_le_bytes(v[off..off + 8].try_into().unwrap())
}

fn tuple(bytes: &[u8]) -> io::Result<Value> {
    require(
        bytes.len() >= 0x88 && u32_at(bytes, 0x84) == 8 && u32_at(bytes, 0x80) == 2,
        "Expected the guide's two inline variables and capacity eight",
    )?;
    let mut variables = Vec::new();
    for (index, element) in bytes[..32].as_chunks::<16>().0.iter().enumerate() {
        let tag = u16_at(element, 8);
        require(
            tag == 5 + index as u16 && element[10] as usize == index && element[11] & 8 != 0,
            "Invalid or changed tuple element",
        )?;
        variables.push(json!({"index":index,"tag":tag,"flags":element[11]}));
    }
    Ok(json!({"count":2,"capacity":8,"variables":variables}))
}

fn intermediate(bytes: &[u8], list: u64, image: u64, args: u64) -> io::Result<Value> {
    require(
        bytes.len() >= 24
            && u64_at(bytes, 0).checked_sub(image) == Some(0x77ee8)
            && u32_at(bytes, 16) == 3,
        "Changed converted list header",
    )?;
    let head = u64_at(bytes, 8);
    require(
        head != 0
            && head.is_multiple_of(8)
            && head.abs_diff(list) >= if head > list { 24 } else { 16 },
        "Invalid converted list sentinel",
    )?;
    let delta = |a: u64, b: u64| i64::try_from(i128::from(a) - i128::from(b)).ok();
    let mut result = json!({
        "vtable_rva":"77ee8", "count":3, "head_from_r14":delta(head,list),
        "sentinel_captured":false,
    });
    // The sentinel can be a separate allocation. Capture length alone
    // says nothing about its location or the location of the list nodes.
    if let Some(off) = head
        .checked_sub(list)
        .and_then(|n| usize::try_from(n).ok())
        .filter(|&off| off <= bytes.len() - 16)
    {
        let next = u64_at(bytes, off);
        let previous = u64_at(bytes, off + 8);
        require(
            next != previous
                && [next, previous]
                    .into_iter()
                    .all(|p| p != 0 && p.is_multiple_of(8) && p != head),
            "Invalid converted list links",
        )?;
        result["sentinel_captured"] = json!(true);
        result["next_from_rdx"] = json!(delta(next, args));
        result["previous_from_rdx"] = json!(delta(previous, args));
    }
    Ok(result)
}

fn descriptors(bytes: &[u8], base: u64) -> io::Result<Value> {
    let mut current = base;
    let mut nodes = vec![];
    let mut visited = Vec::new();
    while current != 0 {
        require(
            nodes.len() < 3
                && current.is_multiple_of(8)
                && visited
                    .iter()
                    .all(|&previous| current.abs_diff(previous) >= 24),
            "Aliased, repeated or extra descriptors",
        )?;
        let Some(at) = current
            .checked_sub(base)
            .and_then(|n| usize::try_from(n).ok())
            .filter(|&off| off <= bytes.len().saturating_sub(24) && bytes.len() >= 24)
        else {
            break;
        };
        let node = &bytes[at..at + 24];
        let tag = u16_at(node, 16);
        require(
            u64_at(node, 8) != 0
                && node[18] <= 1
                && if nodes.is_empty() {
                    tag == 11
                } else {
                    matches!(tag, 5 | 6)
                },
            "Unexpected descriptor shape",
        )?;
        visited.push(current);
        current = u64_at(node, 0);
        nodes.push(json!({"offset":at,"tag":tag,"byte18":node[18],"next_nonzero":current!=0}));
    }
    require(
        !nodes.is_empty() && (current != 0 || nodes.len() == 3),
        "Incomplete argument list",
    )?;
    Ok(json!({"captured":nodes,"links_complete":current==0,"string_contents_verified":false}))
}

pub(crate) fn audit(hit: &str, marker: &str, preflight: &str, thread: &str) -> io::Result<Value> {
    let hw = read(hit)?;
    let arm = read(marker)?;
    let session = read(preflight)?;
    let tid = thread.parse::<u32>().map_err(io::Error::other)?;
    let stamp = &session["armed"];
    let guide = &session["guide"][0];
    let scene = &session["dialogue"];
    let query = &scene["story"]["query"];
    let node = number(&query["node_id"])?;
    check_scene(scene)?;
    require(
        tid > 0
            && session["verified"] == "entry-ready"
            && session["entry"]["ready"] == true
            && guide["eligible"] == true
            && guide["world"] == 1
            && guide["mapping"] == scene["generation"]
            && (guide["mapping_thread"].is_null() || guide["mapping_thread"] == tid)
            && arm["pid"] == number(&stamp["pid"])?
            && arm["ready"] == true
            && stamp["osiris"] == stock("Osiris.dll")?
            && stamp["sha256"] == stock(stamp["image"].as_str().unwrap_or_default())?,
        "Unverified guide preflight or breakpoint marker",
    )?;
    let report = &hw["result"];
    require(
        hw["ok"] == true
            && report["detached"] == true
            && report["registers_restored"] == true
            && report["cleanup_errors"] == json!([])
            && report["stop_error"].is_null()
            && report["hits"].as_array().is_some_and(|v| v.len() == 1)
            && report["coverage_complete"].is_boolean(),
        "Missing hit or incomplete cleanup",
    )?;
    let hit = &report["hits"][0];
    let frame = &hit["stack"]["frames"][0];
    let regs = &hit["registers"];
    let rip = number(&regs["rip"])?;
    let base = rip
        .checked_sub(0x54975)
        .ok_or_else(|| io::Error::other("Invalid Osiris base"))?;
    require(
        base.is_multiple_of(4096)
            && arm["address"] == rip
            && hit["tid"] == tid
            && frame["module"] == "Osiris.dll"
            && frame["rva"] == 0x54975
            && frame["pc"] == rip
            && hit["code"]["address"] == rip
            && hit["code"]["instruction"]["bytes"] == "ff 90 b8 00 00 00"
            && report["thread_diagnostics"].as_array().is_some_and(|rows| {
                rows.iter()
                    .any(|r| r["tid"] == tid && r["armed"] == true && r["dr0"] == rip)
            }),
        "Unconfirmed Osiris call site or mapping thread",
    )?;
    let rcx = data(hit, "rcx", 32)?;
    let rdx = data(hit, "rdx", 24)?;
    let r12 = data(hit, "r12", 136)?;
    let r14 = data(hit, "r14", 24)?;
    let id = number(&regs["rsi"])? & 0xffff_ffff;
    let rax = number(&regs["rax"])?;
    require(
        regs["rcx"] == regs["r15"]
            && regs["rdx"] == regs["rbx"]
            && u64_at(&rcx, 0) == rax
            && rax.checked_sub(base) == Some(0x78470)
            && u32_at(&rcx, 8) as u64 == node
            && id > 0
            && id <= number(&scene["story"]["adapter"]["count"])?
            && regs["r13"] == (id - 1) * 8,
        "Inconsistent query node, adapter or parameters",
    )?;
    let tuple = tuple(&r12)?;
    let args = number(&regs["rdx"])?;
    let list = intermediate(&r14, number(&regs["r14"])?, base, args)?;
    let chain = descriptors(&rdx, args)?;
    Ok(
        json!({"session":stamp["session"],"mapping":scene["generation"],"thread":tid,
        "mapping_thread_in_preflight":!guide["mapping_thread"].is_null(),
        "adapter":id,"node":node,"tuple":tuple,"intermediate":list,"descriptors":chain,
        "coverage_complete":report["coverage_complete"],"stack_complete":hit["stack"]["complete"],
        "skipped":report["condition_skipped"],"observed":"pre-call","result_observed":false}),
    )
}

#[test]
fn converted_list_distinguishes_header_from_sentinel_coverage() {
    let mut bytes = [0u8; 160];
    bytes[..8].copy_from_slice(&0x1077ee8u64.to_le_bytes());
    bytes[8..16].copy_from_slice(&0x2020u64.to_le_bytes());
    bytes[16] = 3;
    let inspect = |bytes: &[u8]| intermediate(bytes, 0x2000, 0x1000000, 0x3000);
    let header = inspect(&bytes[..24]).unwrap();
    assert_eq!(header["sentinel_captured"], false);
    assert_eq!(header["head_from_r14"], 32);
    assert!(inspect(&bytes).is_err());
    bytes[32..40].copy_from_slice(&0x2fa0u64.to_le_bytes());
    bytes[40..48].copy_from_slice(&0x2fe0u64.to_le_bytes());
    let converted = inspect(&bytes).unwrap();
    assert_eq!(converted["sentinel_captured"], true);
    assert_eq!(converted["next_from_rdx"], -96);
    assert_eq!(converted["previous_from_rdx"], -32);
    bytes[0] ^= 1;
    assert!(inspect(&bytes).is_err());
}

#[test]
fn descriptor_walk_follows_only_observed_links() {
    let mut bytes = [0u8; 96];
    for (index, off) in [0, 32, 64].into_iter().enumerate() {
        bytes[off + 8] = 42;
        bytes[off + 16] = [11, 5, 6][index];
        if index < 2 {
            bytes[off..off + 8].copy_from_slice(&(0x1000 + off as u64 + 32).to_le_bytes());
        }
    }
    let head = descriptors(&bytes[..24], 0x1000).unwrap();
    assert_eq!(head["links_complete"], false);
    assert_eq!(head["captured"].as_array().unwrap().len(), 1);
    assert_eq!(descriptors(&bytes, 0x1000).unwrap()["links_complete"], true);
    for invalid in [0u64, 0x1000, 0x1008, 0x1021] {
        bytes[..8].copy_from_slice(&invalid.to_le_bytes());
        assert!(descriptors(&bytes, 0x1000).is_err());
    }
}

#[test]
fn tuple_capacity_and_validity_gate_inline_values() {
    let mut b = [0u8; 136];
    b[128] = 2;
    b[132] = 8;
    b[8..12].copy_from_slice(&[5, 0, 0, 9]);
    b[24..28].copy_from_slice(&[6, 0, 1, 9]);
    tuple(&b).unwrap();
    b[132] = 16;
    assert!(tuple(&b).is_err());
    b[132] = 8;
    b[27] = 1;
    assert!(tuple(&b).is_err());
}
