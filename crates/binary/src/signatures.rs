//! Instruction-aware masked signatures. A match is a candidate, never semantic identity.
use crate::{Result, error};
use iced_x86::{Decoder, DecoderOptions, OpKind};
use serde::Serialize;
use sha2::{Digest, Sha256};

/// Digest of one unwind-described body plus references for independent corroboration.
pub struct Fingerprint {
    pub digest: [u8; 32],
    pub shape: [u8; 32],
    pub instruction_count: u32,
    pub direct_callees: Vec<(u32, u64)>,
    pub rip_references: Vec<(u32, u64)>,
}

/// Ignore only cross-function relative branches and RIP-relative data addresses.
/// Internal branches retain their displacement, as do scalar operands.
pub fn fingerprint(bytes: &[u8], address: u64) -> Result<Fingerprint> {
    let end = address
        .checked_add(bytes.len() as u64)
        .ok_or_else(|| error("function address overflow"))?;
    let mut decoder = Decoder::with_ip(64, bytes, address, DecoderOptions::NONE);
    let mut body = bytes.to_vec();
    let mut direct_callees = Vec::new();
    let mut rip_references = Vec::new();
    let mut instruction_count = 0;
    let mut shape = Sha256::new();
    while decoder.can_decode() {
        let offset = decoder.position();
        let instruction = decoder.decode();
        if instruction.is_invalid() {
            return Err(error(
                "function contains invalid or truncated AMD64 instruction",
            ));
        }
        instruction_count += 1;
        shape.update((instruction.code() as u16).to_le_bytes());
        for operand in 0..instruction.op_count() {
            shape.update([instruction.op_kind(operand) as u8]);
            if instruction.op_kind(operand) == OpKind::Register {
                shape.update((instruction.op_register(operand) as u16).to_le_bytes());
            }
        }
        if instruction.memory_displ_size() > 0 {
            shape.update((instruction.memory_base() as u16).to_le_bytes());
            shape.update((instruction.memory_index() as u16).to_le_bytes());
        }
        let constants = decoder.get_constant_offsets(&instruction);
        if instruction.is_ip_rel_memory_operand() {
            let target = instruction.ip_rel_memory_address();
            if !(address..end).contains(&target) {
                let displacement = offset + constants.displacement_offset();
                body[displacement..displacement + constants.displacement_size()].fill(0);
                rip_references.push((instruction_count, target));
            }
        }
        if (0..instruction.op_count()).any(|i| near_branch(instruction.op_kind(i))) {
            let target = instruction.near_branch_target();
            if !(address..end).contains(&target) {
                let immediate = offset + constants.immediate_offset();
                body[immediate..immediate + constants.immediate_size()].fill(0);
                if instruction.mnemonic() == iced_x86::Mnemonic::Call {
                    direct_callees.push((instruction_count, target));
                }
            }
        }
    }
    Ok(Fingerprint {
        digest: Sha256::digest(&body).into(),
        shape: shape.finalize().into(),
        instruction_count,
        direct_callees,
        rip_references,
    })
}

fn near_branch(kind: OpKind) -> bool {
    matches!(
        kind,
        OpKind::NearBranch16 | OpKind::NearBranch32 | OpKind::NearBranch64
    )
}
#[derive(Serialize)]
pub struct Signature {
    pub pattern: String,
    pub instruction_offsets: Vec<usize>,
    pub concrete_bytes: usize,
    pub masked_bytes: usize,
    pub note: &'static str,
}
pub fn generate(
    bytes: &[u8],
    address: u64,
    relative: bool,
    displacements: bool,
    immediates: bool,
) -> Result<Signature> {
    if bytes.is_empty() || bytes.len() > 4096 || address.checked_add(bytes.len() as u64).is_none() {
        return Err(error(
            "signature requires 1..4096 bytes and valid address span",
        ));
    }
    let mut decoder = Decoder::with_ip(64, bytes, address, DecoderOptions::NONE);
    let mut mask = vec![true; bytes.len()];
    let mut offsets = vec![];
    while decoder.can_decode() {
        let position = decoder.position();
        let instruction = decoder.decode();
        if instruction.is_invalid() {
            return Err(error(
                "signature contains invalid or truncated AMD64 instruction",
            ));
        }
        offsets.push(position);
        let constants = decoder.get_constant_offsets(&instruction);
        if displacements || (relative && instruction.is_ip_rel_memory_operand()) {
            mask[position + constants.displacement_offset()
                ..position + constants.displacement_offset() + constants.displacement_size()]
                .fill(false);
        }
        let branch = (0..instruction.op_count()).any(|i| near_branch(instruction.op_kind(i)));
        if immediates || (relative && branch) {
            mask[position + constants.immediate_offset()
                ..position + constants.immediate_offset() + constants.immediate_size()]
                .fill(false);
            mask[position + constants.immediate_offset2()
                ..position + constants.immediate_offset2() + constants.immediate_size2()]
                .fill(false);
        }
    }
    let concrete = mask.iter().filter(|v| **v).count();
    let pattern = bytes
        .iter()
        .zip(mask)
        .map(|(byte, exact)| {
            if exact {
                format!("{byte:02x}")
            } else {
                "??".into()
            }
        })
        .collect::<Vec<_>>()
        .join(" ");
    Ok(Signature {
        pattern,
        instruction_offsets: offsets,
        concrete_bytes: concrete,
        masked_bytes: bytes.len() - concrete,
        note: "instruction-aligned masked candidate signature; cross-build matches need independent instruction/semantic validation; absolute relocated addresses are not automatically recognized",
    })
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn signature_survives_relative_relocation_but_preserves_scalar_semantics() {
        let a = [
            0x48, 0x8b, 5, 0x10, 0, 0, 0, 0xe8, 1, 0, 0, 0, 0xb8, 0x2a, 0, 0, 0, 0xc3,
        ];
        let b = [
            0x48, 0x8b, 5, 0x20, 1, 0, 0, 0xe8, 0x11, 0x22, 0x33, 0x44, 0xb8, 0x2a, 0, 0, 0, 0xc3,
        ];
        let signature = generate(&a, 0x140000000, true, false, false).unwrap();
        assert_eq!(
            signature.pattern,
            generate(&b, 0x140000000, true, false, false)
                .unwrap()
                .pattern
        );
        let mut wrong = b;
        wrong[13] = 43;
        assert_ne!(
            signature.pattern,
            generate(&wrong, 0x140000000, true, false, false)
                .unwrap()
                .pattern
        );
        assert_eq!(signature.instruction_offsets, vec![0, 7, 12, 17]);
        assert_eq!(signature.masked_bytes, 8);
        assert!(generate(&[0x48, 0x8b], 0, true, false, false).is_err());
    }

    #[test]
    fn body_fingerprint_keeps_internal_targets_and_scalar_operands() {
        let bytes = [0x75, 0x02, 0x90, 0x90, 0xe8, 20, 0, 0, 0, 0xb0, 4, 0xc3];
        let mut moved = bytes;
        moved[5] = 21;
        let a = fingerprint(&bytes, 10).unwrap();
        assert_eq!(a.digest, fingerprint(&moved, 50).unwrap().digest);
        assert_eq!(a.direct_callees, [(4, 39)]);
        moved[1] = 1;
        assert_ne!(a.digest, fingerprint(&moved, 50).unwrap().digest);
        moved[1] = 2;
        moved[10] = 9;
        assert_ne!(a.digest, fingerprint(&moved, 50).unwrap().digest);
        assert_eq!(a.shape, fingerprint(&moved, 50).unwrap().shape);
    }
}
