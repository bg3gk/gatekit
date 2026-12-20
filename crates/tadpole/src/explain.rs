//! Data-breakpoint explanation with explicit decode ambiguity and post-context limitations.
use crate::{Result, analysis::hex, error, memory::Process};
use iced_x86::{
    Decoder, DecoderOptions, Formatter, InstructionInfoFactory, IntelFormatter, OpAccess, Register,
};
use serde::Serialize;
use std::collections::BTreeMap;
#[derive(Serialize)]
pub struct MemoryEffect {
    pub effective_address: Option<u64>,
    pub size: usize,
    pub access: String,
    pub overlaps_watch: Option<bool>,
}
#[derive(Serialize)]
pub struct Candidate {
    pub address: u64,
    pub bytes: String,
    pub assembly: String,
    pub memory: Vec<MemoryEffect>,
    pub matches_linear_unwind_decode: bool,
}
#[derive(Serialize)]
pub struct Explanation {
    pub candidates: Vec<Candidate>,
    pub unique: bool,
    pub semantics: &'static str,
}
fn writes(access: OpAccess) -> bool {
    matches!(
        access,
        OpAccess::Write | OpAccess::CondWrite | OpAccess::ReadWrite | OpAccess::ReadCondWrite
    )
}
#[derive(Clone, Copy)]
pub enum Access {
    Write,
    Read,
    Any,
}
impl Access {
    pub fn parse(value: &str) -> Result<Self> {
        match value {
            "write" => Ok(Self::Write),
            "read" => Ok(Self::Read),
            "any" => Ok(Self::Any),
            _ => Err(error("explanation access must be write/read/any")),
        }
    }
    fn accepts(self, access: OpAccess) -> bool {
        let reads = matches!(
            access,
            OpAccess::Read | OpAccess::CondRead | OpAccess::ReadWrite | OpAccess::ReadCondWrite
        );
        match self {
            Self::Write => writes(access),
            Self::Read => reads,
            Self::Any => reads || writes(access),
        }
    }
}
pub fn candidates(
    bytes: &[u8],
    base: u64,
    watched: u64,
    watch_size: u64,
    registers: &BTreeMap<String, u64>,
) -> Result<Explanation> {
    candidates_access(bytes, base, watched, watch_size, registers, Access::Write)
}
pub fn candidates_access(
    bytes: &[u8],
    base: u64,
    watched: u64,
    watch_size: u64,
    registers: &BTreeMap<String, u64>,
    access: Access,
) -> Result<Explanation> {
    if bytes.is_empty() || bytes.len() > 15 || watch_size == 0 || watch_size > 8 {
        return Err(error(
            "explanation needs 1..15 code bytes and watch_size 1..8",
        ));
    }
    base.checked_add(bytes.len() as u64)
        .ok_or_else(|| error("code address overflow"))?;
    let end = watched
        .checked_add(watch_size)
        .ok_or_else(|| error("watch overflow"))?;
    let mut result = vec![];
    for offset in 0..bytes.len() {
        let mut decoder = Decoder::with_ip(
            64,
            &bytes[offset..],
            base + offset as u64,
            DecoderOptions::NONE,
        );
        let i = decoder.decode();
        if i.is_invalid() || i.len() != bytes.len() - offset {
            continue;
        }
        let mut factory = InstructionInfoFactory::new();
        let info = factory.info(&i);
        let mut effects = vec![];
        for m in info
            .used_memory()
            .iter()
            .filter(|m| access.accepts(m.access()))
        {
            let address = m.virtual_address(0, |register, _, element_size| {
                if element_size != 0 {
                    return None;
                }
                match register {
                    Register::DS | Register::ES | Register::SS | Register::CS => Some(0),
                    Register::FS | Register::GS => registers
                        .get(&format!("{:?}_base", register).to_lowercase())
                        .copied(),
                    _ => {
                        if info.used_registers().iter().any(|r| {
                            r.register().full_register() == register.full_register()
                                && writes(r.access())
                        }) {
                            return None;
                        }
                        let name = format!("{:?}", register.full_register()).to_lowercase();
                        registers.get(&name).copied().map(|v| {
                            if register.size() == 4 {
                                v as u32 as u64
                            } else {
                                v
                            }
                        })
                    }
                }
            });
            let size = m.memory_size().size();
            let overlap = address.and_then(|a| {
                a.checked_add(size as u64)
                    .map(|limit| a < end && limit > watched)
            });
            effects.push(MemoryEffect {
                effective_address: address,
                size,
                access: format!("{:?}", m.access()),
                overlaps_watch: overlap,
            });
        }
        if effects.is_empty() || effects.iter().all(|m| m.overlaps_watch == Some(false)) {
            continue;
        }
        let mut formatter = IntelFormatter::new();
        let mut assembly = String::new();
        formatter.format(&i, &mut assembly);
        result.push(Candidate {
            address: i.ip(),
            bytes: hex(&bytes[offset..]),
            assembly,
            memory: effects,
            matches_linear_unwind_decode: false,
        });
    }
    Ok(Explanation {
        unique: result.len() == 1,
        candidates: result,
        semantics: "backward decode candidates ending at fall-through RIP; register writes make post-context address reconstruction unknown; CALL/RET and interrupted string instructions may require execution tracing; uniqueness is not semantic proof",
    })
}
pub fn explain(
    p: &Process,
    rip_after: u64,
    watched: u64,
    watch_size: u64,
    registers: &BTreeMap<String, u64>,
) -> Result<Explanation> {
    explain_access(p, rip_after, watched, watch_size, registers, Access::Write)
}
pub fn explain_access(
    p: &Process,
    rip_after: u64,
    watched: u64,
    watch_size: u64,
    registers: &BTreeMap<String, u64>,
    access: Access,
) -> Result<Explanation> {
    let mut code = None;
    for size in (1..=15).rev() {
        let Some(base) = rip_after.checked_sub(size) else {
            continue;
        };
        if let Ok(bytes) = p.read(base, size as usize) {
            code = Some((base, bytes));
            break;
        }
    }
    let (base, bytes) = code.ok_or_else(|| error("instruction bytes unavailable before RIP"))?;
    let mut result = candidates_access(&bytes, base, watched, watch_size, registers, access)?;
    if let Ok(function) = crate::pe::function_at(p, rip_after.saturating_sub(1)) {
        let len = rip_after.saturating_sub(function.begin);
        if len > 0
            && len <= 1024 * 1024
            && let Ok(code) = p.read(function.begin, len as usize)
        {
            let mut d = Decoder::with_ip(64, &code, function.begin, DecoderOptions::NONE);
            while d.can_decode() {
                let i = d.decode();
                if !i.is_invalid() && i.next_ip() == rip_after {
                    for candidate in &mut result.candidates {
                        candidate.matches_linear_unwind_decode = candidate.address == i.ip();
                    }
                }
            }
        }
    }
    Ok(result)
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn read_watch_explanation_preserves_post_register_address_uncertainty() {
        let registers = BTreeMap::from([("rdi".into(), 0xff4), ("rax".into(), 42)]);
        assert!(
            candidates(&[0x8b, 0x47, 0x0c], 0x2000, 0x1000, 4, &registers)
                .unwrap()
                .candidates
                .is_empty()
        );
        let result = candidates_access(
            &[0x8b, 0x47, 0x0c],
            0x2000,
            0x1000,
            4,
            &registers,
            Access::Read,
        )
        .unwrap();
        assert!(result.unique);
        assert_eq!(
            result.candidates[0].memory[0].effective_address,
            Some(0x1000)
        );
        assert_eq!(result.candidates[0].memory[0].access, "Read");
        let result =
            candidates_access(&[0x8b, 0x00], 0x2000, 0x1000, 4, &registers, Access::Any).unwrap();
        assert_eq!(
            result.candidates[0].memory[0].effective_address, None,
            "load overwrites its own address register; post RAX is not a pre-access pointer"
        );
    }
    #[test]
    fn store_candidate_effective_address_and_prefix_ambiguity() {
        let registers = BTreeMap::from([("rcx".into(), 0x2000), ("rax".into(), 7)]);
        let r = candidates(
            &[0xf0, 0x48, 0x0f, 0xc1, 0x01],
            0x1000,
            0x2000,
            8,
            &registers,
        )
        .unwrap();
        assert!(
            r.candidates
                .iter()
                .any(|c| c.address == 0x1000 && c.memory[0].effective_address == Some(0x2000))
        );
        assert!(!r.unique);
        assert!(
            candidates(&[0xc3], 0x1000, 0x2000, 8, &registers)
                .unwrap()
                .candidates
                .is_empty()
        );
    }
}
