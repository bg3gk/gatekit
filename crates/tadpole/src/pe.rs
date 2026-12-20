//! x64 PE unwind-table function boundaries from live image metadata, without guessed prologues.
use crate::{Result, error, memory::Process};
use serde::Serialize;
#[derive(Serialize)]
pub struct FunctionRange {
    pub module: String,
    pub image_base: u64,
    pub rva: u64,
    pub begin: u64,
    pub end: u64,
    pub unwind_rva: u32,
    pub decompiler_address: u64,
    pub provenance: &'static str,
}
fn word(b: &[u8], i: usize) -> Result<u32> {
    let s = b
        .get(i..i + 4)
        .ok_or_else(|| error("truncated PE metadata"))?;
    Ok(u32::from_le_bytes(s.try_into().unwrap()))
}
pub fn function_at(process: &Process, address: u64) -> Result<FunctionRange> {
    let module = process
        .modules()?
        .into_iter()
        .find(|m| address >= m.base && address - m.base < (m.size as u64))
        .ok_or_else(|| error("address outside loaded modules"))?;
    let dos = process.read(module.base, 64)?;
    if &dos[..2] != b"MZ" {
        return Err(error("invalid DOS signature"));
    }
    let nt = word(&dos, 0x3c)? as u64;
    if nt + 24 + 160 > module.size as u64 {
        return Err(error("PE header outside module"));
    }
    let header = process.read(module.base + nt, 24 + 160)?;
    if &header[..4] != b"PE\0\0" || header[24..26] != [0x0b, 0x02] {
        return Err(error("expected PE32+ image"));
    }
    let optional = &header[24..];
    // The Windows loader may rewrite live ImageBase; the decompiler imports the disk image.
    let preferred = disk_image_base(std::path::Path::new(&module.path))?;
    if word(optional, 108)? < 4 {
        return Err(error("exception directory not declared"));
    }
    let table = word(optional, 112 + 3 * 8)? as u64;
    let size = word(optional, 112 + 3 * 8 + 4)? as u64;
    if size == 0 {
        return Err(error("image has no exception directory"));
    }
    if size > 64 * 1024 * 1024
        || table
            .checked_add(size)
            .is_none_or(|end| end > module.size as u64)
    {
        return Err(error("invalid exception directory bounds"));
    }
    let entries = process.read(module.base + table, size as usize)?;
    let rva = address - module.base;
    for entry in entries.as_chunks::<12>().0 {
        let begin = word(entry, 0)? as u64;
        let end = word(entry, 4)? as u64;
        if begin <= rva && rva < end && end <= module.size as u64 {
            return Ok(FunctionRange {
                module: module.name,
                image_base: module.base,
                rva,
                begin: module.base + begin,
                end: module.base + end,
                unwind_rva: word(entry, 8)?,
                decompiler_address: preferred
                    .checked_add(begin)
                    .ok_or_else(|| error("image address overflow"))?,
                provenance: "PE exception directory runtime-function entry; may describe a funclet; leaf/dynamic functions may be absent",
            });
        }
    }
    Err(error(
        "no runtime-function entry; leaf or dynamically registered code may be absent",
    ))
}

fn disk_image_base(path: &std::path::Path) -> Result<u64> {
    use std::io::{Read, Seek, SeekFrom};
    let mut file = std::fs::File::open(path)?;
    let mut dos = [0; 64];
    file.read_exact(&mut dos)?;
    if &dos[..2] != b"MZ" {
        return Err(error("disk DOS signature mismatch"));
    }
    let offset = word(&dos, 0x3c)? as u64;
    file.seek(SeekFrom::Start(offset))?;
    let mut header = [0; 56];
    file.read_exact(&mut header)?;
    if &header[..4] != b"PE\0\0" || header[24..26] != [0x0b, 0x02] {
        return Err(error("disk PE32+ signature mismatch"));
    }
    Ok(u64::from_le_bytes(header[48..56].try_into().unwrap()))
}
