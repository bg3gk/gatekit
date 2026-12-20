pub use gatekit_binary::pe::*;

use crate::{Result, error};
use iced_x86::{Decoder, DecoderOptions, OpKind};
use serde_json::{Value, json};
use std::{collections::BTreeSet, path::Path};

/// Restart at every unwind entry. Padding and embedded data between functions
/// must not shift the instruction boundaries used for the following function.
pub fn references(path: &Path, targets: &BTreeSet<u64>) -> Result<Value> {
    let mut file = PeFile::open(path)?;
    let end = u64::from(file.info.image_size);
    if targets.iter().any(|&r| r >= end) {
        return Err(error("target outside image"));
    }
    let list = file.functions(0, end, 1_000_000, true)?;
    let mut hits = vec![];
    let mut budget = 512usize << 20;
    for f in list.functions {
        let size = (f.end_rva - f.begin_rva) as usize;
        budget = budget
            .checked_sub(size)
            .ok_or_else(|| error("excessive code size"))?;
        let bytes = file.read_rva(f.begin_rva.into(), size)?;
        let mut decoder = Decoder::with_ip(64, &bytes, f.begin_rva.into(), DecoderOptions::NONE);
        while decoder.can_decode() {
            let i = decoder.decode();
            let (kind, dst) = if i.is_ip_rel_memory_operand() {
                ("memory", i.ip_rel_memory_address())
            } else if i.op0_kind() == OpKind::NearBranch64 {
                ("branch", i.near_branch_target())
            } else {
                continue;
            };
            if targets.contains(&dst) {
                if hits.len() == 4096 {
                    return Ok(json!({"hits":hits,"truncated":true}));
                }
                hits.push(json!({"function":f.begin_rva,"rva":i.ip(),"target":dst,"kind":kind}));
            }
        }
    }
    Ok(json!({"hits":hits,"truncated":list.truncated}))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn offline_references_resolve_the_import_slot_and_reject_bad_rvas() -> Result<()> {
        let exe = std::env::current_exe()?;
        let mut file = PeFile::open(&exe)?;
        let iat: BTreeSet<_> = file
            .imports()?
            .into_iter()
            .map(|i| i.iat_rva)
            .take(128)
            .collect();
        let report = references(&exe, &iat)?;
        let hit = &report["hits"][0];
        assert_eq!(hit["kind"], "memory");
        let ip = hit["rva"].as_u64().unwrap();
        let instructions = crate::analysis::disassemble(&file.read_rva(ip, 15)?, ip);
        assert_eq!(instructions[0].memory_reference, hit["target"].as_u64());
        assert!(references(&exe, &BTreeSet::from([file.info.image_size as u64])).is_err());
        Ok(())
    }
}
