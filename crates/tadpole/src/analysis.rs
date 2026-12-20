use crate::{Result, error};
use iced_x86::{
    Decoder, DecoderOptions, Formatter, InstructionInfoFactory, IntelFormatter, OpKind,
};
use serde::{Deserialize, Serialize};
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Snapshot {
    #[serde(default)]
    pub creation_filetime: u64,
    pub pid: u32,
    pub address: u64,
    pub label: String,
    pub bytes: Vec<u8>,
}
#[derive(Debug, Serialize)]
pub struct Change {
    pub address: u64,
    pub before: Vec<u8>,
    pub after: Vec<u8>,
}
pub fn diff(a: &Snapshot, b: &Snapshot) -> Result<Vec<Change>> {
    if a.creation_filetime != b.creation_filetime
        || a.pid != b.pid
        || a.address != b.address
        || a.bytes.len() != b.bytes.len()
    {
        return Err(error("snapshot identity/range mismatch"));
    }
    if a.address.checked_add(a.bytes.len() as u64).is_none() {
        return Err(error("snapshot address span overflow"));
    }
    let mut out = vec![];
    let mut i = 0;
    while i < a.bytes.len() {
        if a.bytes[i] == b.bytes[i] {
            i += 1;
            continue;
        }
        let start = i;
        while i < a.bytes.len() && a.bytes[i] != b.bytes[i] {
            i += 1
        }
        out.push(Change {
            address: a.address + start as u64,
            before: a.bytes[start..i].to_vec(),
            after: b.bytes[start..i].to_vec(),
        });
    }
    Ok(out)
}
pub fn pattern(s: &str) -> Result<Vec<(u8, u8)>> {
    let out: Result<Vec<_>> = s
        .split_whitespace()
        .map(|t| {
            if t.len() != 2 {
                return Err(error("pattern tokens must be two hex digits or ??, A?, ?B"));
            }
            let mut value = 0;
            let mut mask = 0;
            for c in t.chars() {
                value <<= 4;
                mask <<= 4;
                if c != '?' {
                    value |= c.to_digit(16).ok_or_else(|| error("invalid hex"))? as u8;
                    mask |= 15
                }
            }
            Ok((value, mask))
        })
        .collect();
    let out = out?;
    if out.is_empty() {
        return Err(error("empty pattern"));
    }
    Ok(out)
}
pub fn matches(data: &[u8], p: &[(u8, u8)], alignment: usize) -> Result<Vec<usize>> {
    matches_at(data, p, alignment, 0)
}
/// Match with alignment relative to an absolute virtual base rather than slice offset zero.
pub fn matches_at(data: &[u8], p: &[(u8, u8)], alignment: usize, base: u64) -> Result<Vec<usize>> {
    if base.checked_add(data.len() as u64).is_none() {
        return Err(error("pattern address span overflow"));
    }
    if p.iter().any(|(value, mask)| value & !mask != 0) {
        return Err(error("pattern value contains bits outside its mask"));
    }
    if alignment == 0 || p.is_empty() {
        return Err(error("nonempty pattern and positive alignment required"));
    }
    if data.len() < p.len() {
        return Ok(vec![]);
    }
    let first_aligned =
        ((alignment as u64 - base % (alignment as u64)) % (alignment as u64)) as usize;
    let valid = |i: usize| {
        (base + i as u64).is_multiple_of(alignment as u64)
            && p.iter()
                .enumerate()
                .all(|(j, (v, m))| data[i + j] & m == *v)
    };
    if p.iter().all(|(_, mask)| *mask == 0) {
        return Ok((first_aligned..=data.len() - p.len())
            .step_by(alignment)
            .collect());
    }
    // Prefer a concrete run over a common single-byte prefix (e.g. AMD64 REX 0x48).
    // Finder calls advance by one byte so overlapping anchor occurrences remain visible.
    let mut longest = (0usize, 0usize);
    let mut run_start = 0;
    let mut run_len = 0;
    for (i, (_, mask)) in p.iter().enumerate() {
        if *mask == 255 {
            if run_len == 0 {
                run_start = i;
            }
            run_len += 1;
            if run_len > longest.1 {
                longest = (run_start, run_len);
            }
        } else {
            run_len = 0;
        }
    }
    if longest.1 >= 2 {
        let needle: Vec<u8> = p[longest.0..longest.0 + longest.1]
            .iter()
            .map(|(value, _)| *value)
            .collect();
        let finder = memchr::memmem::Finder::new(&needle);
        let mut start = 0;
        let mut matches = vec![];
        while let Some(found) = finder.find(&data[start..]) {
            let hit = start + found;
            if let Some(candidate) = hit.checked_sub(longest.0)
                && candidate <= data.len() - p.len()
                && valid(candidate)
            {
                matches.push(candidate);
            }
            start = hit + 1;
        }
        return Ok(matches);
    }
    if let Some((anchor, (byte, _))) = p.iter().enumerate().find(|(_, (_, mask))| *mask == 255) {
        return Ok(memchr::memchr_iter(*byte, data)
            .filter_map(|hit| hit.checked_sub(anchor))
            .filter(|i| *i <= data.len() - p.len() && valid(*i))
            .collect());
    }
    Ok((first_aligned..=data.len() - p.len())
        .step_by(alignment)
        .filter(|i| valid(*i))
        .collect())
}
pub fn hex(data: &[u8]) -> String {
    data.iter()
        .map(|b| format!("{b:02x}"))
        .collect::<Vec<_>>()
        .join(" ")
}
pub fn unhex(s: &str) -> Result<Vec<u8>> {
    pattern(s)?
        .into_iter()
        .map(|(v, m)| {
            if m == 255 {
                Ok(v)
            } else {
                Err(error("wildcards not valid as bytes"))
            }
        })
        .collect()
}
#[derive(Debug, Serialize)]
pub struct Instruction {
    pub address: u64,
    pub size: usize,
    pub bytes: String,
    pub text: String,
    pub flow: String,
    pub target: Option<u64>,
    pub memory_reference: Option<u64>,
    pub registers: Vec<String>,
    pub memory: Vec<String>,
    pub valid: bool,
    pub flags: FlagsEffect,
}
#[derive(Debug, Serialize)]
pub struct FlagsEffect {
    pub read: Vec<&'static str>,
    pub written: Vec<&'static str>,
    pub cleared: Vec<&'static str>,
    pub set: Vec<&'static str>,
    pub undefined: Vec<&'static str>,
}
fn flags(bits: u32) -> Vec<&'static str> {
    use iced_x86::RflagsBits as F;
    [
        (F::OF, "OF"),
        (F::SF, "SF"),
        (F::ZF, "ZF"),
        (F::AF, "AF"),
        (F::CF, "CF"),
        (F::PF, "PF"),
        (F::DF, "DF"),
        (F::IF, "IF"),
        (F::AC, "AC"),
        (F::UIF, "UIF"),
        (F::C0, "x87.C0"),
        (F::C1, "x87.C1"),
        (F::C2, "x87.C2"),
        (F::C3, "x87.C3"),
    ]
    .into_iter()
    .filter_map(|(mask, name)| (bits & mask != 0).then_some(name))
    .collect()
}
pub fn instruction(data: &[u8], address: u64) -> Option<Instruction> {
    decode_limit(data, address, Box::new(IntelFormatter::new()), 1)
        .into_iter()
        .next()
}
pub fn disassemble(data: &[u8], address: u64) -> Vec<Instruction> {
    decode(data, address, Box::new(IntelFormatter::new()))
}
pub fn disassemble_syntax(data: &[u8], address: u64, syntax: &str) -> Result<Vec<Instruction>> {
    let formatter: Box<dyn Formatter> = match syntax {
        "intel" => Box::new(IntelFormatter::new()),
        "masm" => Box::new(iced_x86::MasmFormatter::new()),
        "nasm" => Box::new(iced_x86::NasmFormatter::new()),
        "gas" | "att" => Box::new(iced_x86::GasFormatter::new()),
        _ => return Err(error("syntax: intel/masm/nasm/gas/att")),
    };
    Ok(decode(data, address, formatter))
}
fn decode(data: &[u8], address: u64, formatter: Box<dyn Formatter>) -> Vec<Instruction> {
    decode_limit(data, address, formatter, usize::MAX)
}
fn decode_limit(
    data: &[u8],
    address: u64,
    mut formatter: Box<dyn Formatter>,
    limit: usize,
) -> Vec<Instruction> {
    let mut d = Decoder::with_ip(64, data, address, DecoderOptions::NONE);

    let mut factory = InstructionInfoFactory::new();
    let mut out = vec![];
    while d.can_decode() && out.len() < limit {
        let i = d.decode();
        let mut text = String::new();
        formatter.format(&i, &mut text);
        // Decoder position is a byte offset even when the logical AMD64 IP wraps u64.
        let start = d.position() - i.len();
        let target = if (0..i.op_count()).any(|n| {
            matches!(
                i.op_kind(n),
                OpKind::NearBranch16 | OpKind::NearBranch32 | OpKind::NearBranch64
            )
        }) {
            Some(i.near_branch_target())
        } else {
            None
        };
        out.push(Instruction {
            address: i.ip(),
            size: i.len(),
            bytes: hex(&data[start..start + i.len()]),
            text,
            flow: format!("{:?}", i.flow_control()),
            target,
            memory_reference: if i.is_ip_rel_memory_operand() {
                Some(i.ip_rel_memory_address())
            } else {
                None
            },
            valid: !i.is_invalid(),
            flags: FlagsEffect {
                read: flags(i.rflags_read()),
                written: flags(i.rflags_written()),
                cleared: flags(i.rflags_cleared()),
                set: flags(i.rflags_set()),
                undefined: flags(i.rflags_undefined()),
            },
            memory: factory
                .info(&i)
                .used_memory()
                .iter()
                .map(|m| {
                    format!(
                        "{:?}:[{:?}+{:?}*{}+0x{:x}] {:?} {:?}",
                        m.segment(),
                        m.base(),
                        m.index(),
                        m.scale(),
                        m.displacement(),
                        m.memory_size(),
                        m.access()
                    )
                })
                .collect(),
            registers: factory
                .info(&i)
                .used_registers()
                .iter()
                .map(|r| format!("{:?}:{:?}", r.register(), r.access()))
                .collect(),
        });
    }
    out
}
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Symbol {
    #[serde(default)]
    pub image_sha256: Option<String>,
    pub module: String,
    pub rva: u64,
    pub name: String,
    pub evidence: Vec<String>,
    pub verified: bool,
}
#[derive(Default, Serialize, Deserialize)]
pub struct Knowledge {
    #[serde(default)]
    pub revisions: Vec<Symbol>,
    pub symbols: Vec<Symbol>,
}
impl Knowledge {
    fn validate_symbol(s: &Symbol) -> Result<()> {
        if s.image_sha256
            .as_ref()
            .is_some_and(|h| h.len() != 64 || !h.bytes().all(|c| c.is_ascii_hexdigit()))
        {
            return Err(error("image_sha256 must contain 64 hex digits"));
        }
        if s.verified && (s.image_sha256.is_none() || s.evidence.is_empty()) {
            return Err(error(
                "verified naming requires image SHA-256 and evidence; interpretation remains author asserted",
            ));
        }
        if s.name.trim().is_empty() {
            return Err(error("empty name"));
        }
        if s.module.trim().is_empty() {
            return Err(error("empty module name"));
        }
        Ok(())
    }
    pub fn validate(&self) -> Result<()> {
        let mut identities = std::collections::BTreeSet::new();
        for symbol in &self.symbols {
            Self::validate_symbol(symbol)?;
            if !identities.insert((
                symbol.module.to_lowercase(),
                symbol.rva,
                symbol.image_sha256.as_ref().map(|h| h.to_lowercase()),
            )) {
                return Err(error("duplicate symbol identity in knowledge"));
            }
        }
        for symbol in &self.revisions {
            Self::validate_symbol(symbol)?;
        }
        Ok(())
    }
    pub fn name(&mut self, s: Symbol) -> Result<()> {
        Self::validate_symbol(&s)?;
        if let Some(old) = self.symbols.iter_mut().find(|x| {
            x.module.eq_ignore_ascii_case(&s.module)
                && x.rva == s.rva
                && x.image_sha256.as_ref().map(|h| h.to_lowercase())
                    == s.image_sha256.as_ref().map(|h| h.to_lowercase())
        }) {
            self.revisions.push(old.clone());
            *old = s
        } else {
            self.symbols.push(s)
        }
        Ok(())
    }
}
pub fn file_sha256(path: &std::path::Path) -> Result<String> {
    use sha2::{Digest, Sha256};
    use std::io::Read;
    let mut options = std::fs::OpenOptions::new();
    options.read(true);
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        options.share_mode(1);
    }
    let mut file = options.open(path)?;
    let mut hash = Sha256::new();
    let mut buffer = vec![0; 1024 * 1024];
    loop {
        let n = file.read(&mut buffer)?;
        if n == 0 {
            break;
        }
        hash.update(&buffer[..n]);
    }
    Ok(format!("{:x}", hash.finalize()))
}

#[derive(Serialize)]
pub struct Edge {
    pub from: u64,
    pub to: Option<u64>,
    pub kind: String,
}
/// Instruction graph of a caller-supplied linear decode. Indirect edges remain unresolved.
pub fn flow_graph(bytes: &[u8], address: u64) -> Vec<Edge> {
    use iced_x86::FlowControl;
    let mut d = Decoder::with_ip(64, bytes, address, DecoderOptions::NONE);
    let mut edges = vec![];
    while d.can_decode() {
        let i = d.decode();
        let ip = i.ip();
        let next = i.next_ip();
        match i.flow_control() {
            FlowControl::Next => edges.push(Edge {
                from: ip,
                to: Some(next),
                kind: "fallthrough".into(),
            }),
            FlowControl::ConditionalBranch => {
                edges.push(Edge {
                    from: ip,
                    to: Some(next),
                    kind: "fallthrough".into(),
                });
                edges.push(Edge {
                    from: ip,
                    to: Some(i.near_branch_target()),
                    kind: "branch".into(),
                });
            }
            FlowControl::UnconditionalBranch => edges.push(Edge {
                from: ip,
                to: Some(i.near_branch_target()),
                kind: "branch".into(),
            }),
            FlowControl::Call => {
                edges.push(Edge {
                    from: ip,
                    to: Some(i.near_branch_target()),
                    kind: "call".into(),
                });
                edges.push(Edge {
                    from: ip,
                    to: Some(next),
                    kind: "return_continuation".into(),
                });
            }
            kind => edges.push(Edge {
                from: ip,
                to: None,
                kind: format!("{kind:?}"),
            }),
        }
    }
    edges
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn offline_disassembly_uses_input_offsets_when_logical_ip_wraps() {
        let rows = disassemble_syntax(&[0x90, 0x90], u64::MAX, "intel").unwrap();
        assert_eq!(rows.len(), 2);
        assert_eq!(rows[0].address, u64::MAX);
        assert_eq!(rows[1].address, 0);
        assert_eq!(rows[0].bytes, "90");
        assert_eq!(rows[1].bytes, "90");
    }
    #[test]
    fn masked() {
        let p = pattern("4? ?? ?f").unwrap();
        assert_eq!(
            matches(&[0x48, 1, 0xaf, 0x40, 2, 0xbf], &p, 1).unwrap(),
            vec![0, 3]
        );
        assert!(pattern("").is_err());
        assert_eq!(
            matches_at(&[0x41; 6], &pattern("41 41").unwrap(), 4, 0x1001).unwrap(),
            vec![3]
        );
        assert_eq!(
            matches_at(&[0; 6], &pattern("??").unwrap(), 4, 0x1001).unwrap(),
            vec![3]
        );
        assert_eq!(
            matches_at(&[0x41; 6], &pattern("4?").unwrap(), 4, 0x1001).unwrap(),
            vec![3]
        );
        assert_eq!(
            matches(&[0x41; 6], &pattern("41 41 41").unwrap(), 1).unwrap(),
            vec![0, 1, 2, 3]
        );
        assert_eq!(
            matches(&[0x41; 6], &pattern("?? 41 41").unwrap(), 2).unwrap(),
            vec![0, 2]
        );
    }
    #[test]
    fn snapshot_diff() {
        let a = Snapshot {
            creation_filetime: 0,
            pid: 1,
            address: 4096,
            label: "before".into(),
            bytes: vec![1, 2, 3, 4],
        };
        let mut b = a.clone();
        b.bytes = vec![1, 8, 9, 4];
        let d = diff(&a, &b).unwrap();
        assert_eq!(d.len(), 1);
        assert_eq!(d[0].address, 4097);
        assert_eq!(d[0].after, vec![8, 9]);
        b.pid = 2;
        assert!(diff(&a, &b).is_err());
    }
    #[test]
    fn snapshot_diff_rejects_wrapping_imported_ranges() {
        let a = Snapshot {
            creation_filetime: 0,
            pid: 0,
            address: u64::MAX,
            label: "imported".into(),
            bytes: vec![0, 0],
        };
        let mut b = a.clone();
        b.bytes[1] = 1;
        assert!(diff(&a, &b).unwrap_err().to_string().contains("overflow"));
    }
    #[test]
    fn relative() {
        let d = disassemble(
            &[0xe8, 0x10, 0, 0, 0, 0x48, 0x8b, 0x05, 0x10, 0, 0, 0],
            0x1000,
        );
        assert_eq!(d[0].target, Some(0x1015));
        assert_eq!(d[1].memory_reference, Some(0x101c));
    }
}

#[cfg(test)]
mod scan_regression {
    use super::*;
    #[test]
    fn optimized_matches_naive_across_masks_and_alignments() {
        let mut seed = 1234567u64;
        for trial in 0..500 {
            let mut random = || {
                seed = seed.wrapping_mul(6364136223846793005).wrapping_add(1);
                (seed >> 32) as u8
            };
            let data: Vec<_> = (0..128).map(|_| random()).collect();
            let n = trial % 15 + 1;
            let p: Vec<_> = (0..n)
                .map(|_| {
                    let mask = [0, 15, 240, 255][random() as usize % 4];
                    (random() & mask, mask)
                })
                .collect();
            for alignment in [1, 2, 4, 8] {
                let expected: Vec<_> = (0..=data.len() - n)
                    .filter(|i| {
                        i % alignment == 0
                            && p.iter()
                                .enumerate()
                                .all(|(j, (value, mask))| data[i + j] & mask == *value)
                    })
                    .collect();
                assert_eq!(matches(&data, &p, alignment).unwrap(), expected);
            }
        }
    }
}
