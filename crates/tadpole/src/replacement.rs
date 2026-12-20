//! A bounded replacement of complete AMD64 instructions during a verified debug stop.
use crate::{
    Result,
    analysis::hex,
    error,
    memory::{Module, Process, Region},
};
use iced_x86::{Decoder, DecoderOptions};
use serde::Serialize;

const MAX_BYTES: usize = 4096;

/// A prepared change bound to one process lifetime and current executable mapping.
#[derive(Serialize)]
pub struct Replacement {
    pid: u32,
    creation_filetime: u64,
    address: u64,
    #[serde(serialize_with = "serialize_hex")]
    original: Vec<u8>,
    #[serde(serialize_with = "serialize_hex")]
    replacement: Vec<u8>,
    mapping: Region,
    anchor: u64,
    anchor_kind: &'static str,
    #[serde(serialize_with = "serialize_hex")]
    prefix: Vec<u8>,
    #[serde(skip_serializing_if = "Option::is_none")]
    image: Option<Image>,
    state: State,
}

#[derive(Serialize)]
struct Image {
    module: Module,
    sha256: String,
    rva: u32,
}

#[derive(Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum State {
    Prepared,
    Applied,
    Reverted,
    Uncertain,
}

#[derive(Serialize)]
pub struct Receipt {
    pub state: State,
    pub verified: bool,
    pub bytes: Option<String>,
    pub protection: Option<u32>,
    pub error: Option<String>,
    pub stop: Option<crate::debugger::StopProof>,
}

impl Replacement {
    pub fn prepare(
        process: &Process,
        address: u64,
        expected: &[u8],
        replacement: &[u8],
    ) -> Result<Self> {
        if expected.is_empty() || expected.len() > MAX_BYTES || expected.len() != replacement.len()
        {
            return Err(error(
                "replacement requires equal-length buffers of 1..4096 bytes",
            ));
        }
        let mapping = executable_region(process, address, expected.len())?;
        if process.read(address, expected.len())? != expected {
            return Err(error("replacement preparation precondition mismatch"));
        }
        validate_instructions(expected, address)?;
        validate_instructions(replacement, address)?;
        let image = image_at(process, address, expected.len())?;
        let (anchor, anchor_kind) = if image.is_some() {
            let function = crate::pe::function_at(process, address)?;
            if address + expected.len() as u64 > function.end
                || address - function.begin > MAX_BYTES as u64
            {
                return Err(error(
                    "patch range exceeds its PE function or is too far from its entry",
                ));
            }
            (function.begin, "pe_runtime_function_entry")
        } else {
            let base = process.private_allocation_base(address)?;
            if address != base {
                return Err(error(
                    "private executable patch must start at the allocation entry",
                ));
            }
            (base, "private_allocation_entry")
        };
        let prefix = if anchor < address {
            let prefix = process.read(anchor, (address - anchor) as usize)?;
            validate_instructions(&prefix, anchor)?;
            prefix
        } else {
            Vec::new()
        };
        Ok(Self {
            pid: process.pid,
            creation_filetime: process.creation_filetime,
            address,
            original: expected.to_vec(),
            replacement: replacement.to_vec(),
            mapping,
            anchor,
            anchor_kind,
            prefix,
            image,
            state: State::Prepared,
        })
    }

    pub fn address(&self) -> u64 {
        self.address
    }

    pub fn byte_len(&self) -> usize {
        self.original.len()
    }

    pub fn state(&self) -> State {
        self.state
    }

    pub fn belongs_to(&self, process: &Process) -> bool {
        process.pid == self.pid && process.creation_filetime == self.creation_filetime
    }

    /// Apply while the target is globally stopped and its thread IPs are outside the patch range.
    pub fn apply(&mut self, process: &Process) -> Result<Receipt> {
        if !matches!(self.state, State::Prepared | State::Reverted) {
            return Err(error("replacement is not ready to apply"));
        }
        self.change(process, State::Applied)
    }

    /// Revert at a new verified global stop.
    pub fn revert(&mut self, process: &Process) -> Result<Receipt> {
        if !matches!(self.state, State::Applied | State::Uncertain) {
            return Err(error("replacement is not applied"));
        }
        self.change(process, State::Reverted)
    }

    fn change(&mut self, process: &Process, next: State) -> Result<Receipt> {
        if !self.belongs_to(process) {
            return Err(error(
                "replacement was prepared for another process lifetime",
            ));
        }
        if !same_image(
            self.image.as_ref(),
            image_at(process, self.address, self.byte_len())?.as_ref(),
        ) {
            return Err(error("replacement site mapping or image identity changed"));
        }
        let (mut receipt, stop) = crate::debugger::with_patch_stop(
            process,
            self.address,
            self.address + self.byte_len() as u64,
            || self.change_stopped(process, next),
        )?;
        self.record_stop(&mut receipt, stop);
        Ok(receipt)
    }

    fn change_stopped(&mut self, process: &Process, next: State) -> Result<Receipt> {
        let mapping = executable_region(process, self.address, self.byte_len())?;
        if mapping.base != self.mapping.base
            || mapping.size != self.mapping.size
            || mapping.protect != self.mapping.protect
            || (self.image.is_none()
                && process.private_allocation_base(self.address)? != self.anchor)
            || !same_module(
                self.image.as_ref().map(|image| &image.module),
                module_at(process, self.address, self.byte_len())?.as_ref(),
            )
        {
            return Err(error("replacement site mapping changed before write"));
        }
        if !self.prefix.is_empty() && process.read(self.anchor, self.prefix.len())? != self.prefix {
            return Err(error(
                "patch instruction boundary anchor bytes changed before write",
            ));
        }
        let (before, after) = if next == State::Applied {
            (&self.original, &self.replacement)
        } else {
            (&self.replacement, &self.original)
        };
        if process.read(self.address, before.len())? != *before {
            return Err(error("replacement precondition mismatch; nothing written"));
        }

        let result = process.patch(self.address, before, after);
        let bytes = process.read(self.address, after.len()).ok();
        let protection = executable_region(process, self.address, after.len())
            .map(|region| region.protect)
            .ok();
        Ok(self.record_write(next, result, bytes.as_deref(), protection))
    }

    fn record_write(
        &mut self,
        next: State,
        result: Result<()>,
        bytes: Option<&[u8]>,
        protection: Option<u32>,
    ) -> Receipt {
        let expected = if next == State::Applied {
            &self.replacement
        } else {
            &self.original
        };
        let verified =
            bytes == Some(expected.as_slice()) && protection == Some(self.mapping.protect);
        let failure = result.err().map(|message| message.to_string()).or_else(|| {
            (!verified).then(|| "replacement postcondition could not be verified".to_owned())
        });
        self.state = if failure.is_none() {
            next
        } else {
            State::Uncertain
        };
        Receipt {
            state: self.state,
            verified: failure.is_none(),
            bytes: bytes.map(hex),
            protection,
            error: failure,
            stop: None,
        }
    }

    fn record_stop(&mut self, receipt: &mut Receipt, stop: crate::debugger::StopProof) {
        if !stop.detached || !stop.cleanup_errors.is_empty() {
            self.state = State::Uncertain;
            receipt.state = self.state;
            receipt.verified = false;
        }
        receipt.stop = Some(stop);
    }
}

fn serialize_hex<S: serde::Serializer>(
    bytes: &[u8],
    serializer: S,
) -> std::result::Result<S::Ok, S::Error> {
    serializer.serialize_str(&hex(bytes))
}

fn validate_instructions(bytes: &[u8], address: u64) -> Result<()> {
    let mut decoder = Decoder::with_ip(64, bytes, address, DecoderOptions::NONE);
    while decoder.can_decode() {
        if decoder.decode().is_invalid() {
            return Err(error(
                "replacement contains an invalid or partial x64 instruction",
            ));
        }
    }
    Ok(())
}

fn executable_region(process: &Process, address: u64, length: usize) -> Result<Region> {
    let end = address
        .checked_add(length as u64)
        .ok_or_else(|| error("replacement range overflow"))?;
    process
        .regions()?
        .into_iter()
        .find(|region| {
            region.executable
                && region.readable
                && address >= region.base
                && end - region.base <= region.size
        })
        .ok_or_else(|| error("replacement must fit one readable executable region"))
}

fn image_at(process: &Process, address: u64, length: usize) -> Result<Option<Image>> {
    let Some(module) = module_at(process, address, length)? else {
        return Ok(None);
    };
    let sha256 = crate::analysis::file_sha256(std::path::Path::new(&module.path))?;
    let rva = (address - module.base).try_into()?;
    Ok(Some(Image {
        module,
        sha256,
        rva,
    }))
}

fn module_at(process: &Process, address: u64, length: usize) -> Result<Option<Module>> {
    let Some(module) = process
        .modules()?
        .into_iter()
        .find(|module| address >= module.base && address - module.base < u64::from(module.size))
    else {
        return Ok(None);
    };
    if address - module.base + length as u64 > u64::from(module.size) {
        return Err(error("replacement extends past the loaded image"));
    }
    Ok(Some(module))
}

fn same_image(left: Option<&Image>, right: Option<&Image>) -> bool {
    match (left, right) {
        (None, None) => true,
        (Some(left), Some(right)) => {
            same_module(Some(&left.module), Some(&right.module)) && left.sha256 == right.sha256
        }
        _ => false,
    }
}

fn same_module(left: Option<&Module>, right: Option<&Module>) -> bool {
    match (left, right) {
        (None, None) => true,
        (Some(left), Some(right)) => {
            left.base == right.base
                && left.size == right.size
                && left.path.eq_ignore_ascii_case(&right.path)
        }
        _ => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn post_write_and_detach_errors_preserve_uncertain_outcomes() {
        let mut plan = Replacement {
            pid: 0,
            creation_filetime: 0,
            address: 0x1000,
            original: vec![0x90],
            replacement: vec![0xc3],
            mapping: Region {
                base: 0x1000,
                size: 4096,
                protect: 0x20,
                readable: true,
                writable: false,
                executable: true,
            },
            anchor: 0x1000,
            anchor_kind: "private_allocation_entry",
            prefix: vec![],
            image: None,
            state: State::Prepared,
        };
        let failure = plan.record_write(
            State::Applied,
            Err(error("instruction-cache flush failed after write")),
            Some(&[0xc3]),
            Some(0x20),
        );
        assert!(matches!(failure.state, State::Uncertain));
        assert!(!failure.verified);
        assert_eq!(failure.bytes.as_deref(), Some("c3"));
        assert!(failure.error.unwrap().contains("after write"));

        let mut receipt = plan.record_write(State::Reverted, Ok(()), Some(&[0x90]), Some(0x20));
        assert!(receipt.verified);
        plan.record_stop(
            &mut receipt,
            crate::debugger::StopProof {
                checked_threads: 2,
                detached: false,
                cleanup_errors: vec!["debugger detach failed".into()],
            },
        );
        assert!(matches!(receipt.state, State::Uncertain));
        assert_eq!(receipt.bytes.as_deref(), Some("90"));
        assert!(!receipt.verified);
        assert!(!receipt.stop.unwrap().detached);
    }
}
