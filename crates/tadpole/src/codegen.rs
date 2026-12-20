//! Checked x64 encoding/relocation primitives. Produces artifacts; never patches a process itself.
use crate::{Result, error};
use iced_x86::{BlockEncoder, BlockEncoderOptions, Decoder, DecoderOptions, InstructionBlock};
use serde::Serialize;
#[derive(Serialize)]
pub struct Relocated {
    pub bytes: Vec<u8>,
    pub hex: String,
    pub instruction_offsets: Vec<Option<u32>>,
    pub relocations: Vec<(u64, String)>,
    pub note: &'static str,
}
pub fn relocate(bytes: &[u8], original: u64, destination: u64) -> Result<Relocated> {
    if bytes.is_empty() || bytes.len() > 1024 * 1024 {
        return Err(error("relocation requires 1..1MiB bytes"));
    }
    original
        .checked_add(bytes.len() as u64)
        .ok_or_else(|| error("source address overflow"))?;
    let mut d = Decoder::with_ip(64, bytes, original, DecoderOptions::NONE);
    let mut instructions = vec![];
    while d.can_decode() {
        let i = d.decode();
        if i.is_invalid() {
            return Err(error("invalid/incomplete instruction in relocation input"));
        }
        instructions.push(i);
    }
    let result = BlockEncoder::encode(
        64,
        InstructionBlock::new(&instructions, destination),
        BlockEncoderOptions::RETURN_NEW_INSTRUCTION_OFFSETS
            | BlockEncoderOptions::RETURN_RELOC_INFOS,
    )?;
    destination
        .checked_add(result.code_buffer.len() as u64)
        .ok_or_else(|| error("destination address overflow"))?;
    Ok(Relocated {
        hex: crate::analysis::hex(&result.code_buffer),
        bytes: result.code_buffer,
        instruction_offsets: result
            .new_instruction_offsets
            .into_iter()
            .map(|n| if n == u32::MAX { None } else { Some(n) })
            .collect(),
        relocations: result
            .reloc_infos
            .into_iter()
            .map(|r| (r.address, format!("{:?}", r.kind)))
            .collect(),
        note: "linear decode relocation with branch/RIP fixups; may include pointer data; indirect transfers, overlapping code and entry/extent assumptions remain caller responsibilities",
    })
}
#[derive(Serialize)]
pub struct Branch {
    pub bytes: Vec<u8>,
    pub hex: String,
    pub encoding: &'static str,
    pub literal_offset: Option<usize>,
    pub size: usize,
}
pub fn branch(from: u64, to: u64, call: bool) -> Result<Branch> {
    let next = from
        .checked_add(5)
        .ok_or_else(|| error("branch address overflow"))?;
    let delta = to as i128 - next as i128;
    let (bytes, encoding, literal_offset) = if let Ok(relative) = i32::try_from(delta) {
        let mut bytes = vec![if call { 0xe8 } else { 0xe9 }];
        bytes.extend_from_slice(&relative.to_le_bytes());
        (bytes, "rel32", None)
    } else if call {
        let mut bytes = vec![0xff, 0x15, 2, 0, 0, 0, 0xeb, 8];
        bytes.extend_from_slice(&to.to_le_bytes());
        (bytes, "absolute_indirect_call_with_return_skip", Some(8))
    } else {
        let mut bytes = vec![0xff, 0x25, 0, 0, 0, 0];
        bytes.extend_from_slice(&to.to_le_bytes());
        (bytes, "absolute_indirect_jump", Some(6))
    };
    from.checked_add(bytes.len() as u64)
        .ok_or_else(|| error("branch extent overflow"))?;
    Ok(Branch {
        size: bytes.len(),
        hex: crate::analysis::hex(&bytes),
        bytes,
        encoding,
        literal_offset,
    })
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn relocation_keeps_external_target() {
        let r = relocate(&[0xe8, 0x10, 0, 0, 0], 0x1000, 0x2000).unwrap();
        let decoded = crate::analysis::disassemble(&r.bytes, 0x2000);
        assert_eq!(decoded[0].target, Some(0x1015));
        assert!(relocate(&[0x0f], 0x1000, 0x2000).is_err());
    }
    #[test]
    fn far_call_returns_past_literal() {
        let b = branch(0x1000, 0x7ff000000000, true).unwrap();
        assert_eq!(b.size, 16);
        assert_eq!(b.literal_offset, Some(8));
        let decoded = crate::analysis::disassemble(&b.bytes[..8], 0x1000);
        assert_eq!(decoded[0].memory_reference, Some(0x1008));
        assert_eq!(decoded[1].target, Some(0x1010));
        assert_eq!(
            u64::from_le_bytes(b.bytes[8..].try_into().unwrap()),
            0x7ff000000000
        );
    }
}
