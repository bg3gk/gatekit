//! Immutable, disk-backed scan generations. A failed refinement cannot destroy the prior set.
use crate::{Result, error, memory::Process, scalar::Kind};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{
    fs::File,
    io::{Read, Seek, SeekFrom, Write},
    path::Path,
};
const CHUNK: usize = 1024 * 1024;
#[derive(Serialize, Deserialize)]
pub struct Segment {
    address: u64,
    size: usize,
    first: usize,
    slots: usize,
    offset: u64,
    sha256: String,
}
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Scan {
    pub pid: u32,
    pub creation_filetime: u64,
    pub kind: Kind,
    pub alignment: usize,
    pub candidates: u64,
    pub segments: Vec<Segment>,
    pub source: String,
    pub captured_bytes: u64,
    pub source_truncated: bool,
    pub source_unreadable: Vec<(u64, u64)>,
    pub consistency: String,
}
fn validate(kind: Kind, alignment: usize) -> Result<()> {
    if alignment == 0 || alignment > 4096 || kind.width() > 8 {
        return Err(error("scan alignment must be 1..4096"));
    }
    Ok(())
}
fn hash(bytes: &[u8]) -> String {
    format!("{:x}", Sha256::digest(bytes))
}
fn slots(address: u64, size: usize, width: usize, alignment: usize) -> (usize, usize) {
    let first = ((alignment as u64 - address % alignment as u64) % alignment as u64) as usize;
    let count = if first + width > size {
        0
    } else {
        (size - first - width) / alignment + 1
    };
    (first, count)
}
fn bit(mask: &[u8], slot: usize) -> bool {
    mask[slot / 8] & (1 << (slot % 8)) != 0
}
fn insert(mask: &mut [u8], slot: usize) {
    mask[slot / 8] |= 1 << (slot % 8);
}
impl Scan {
    pub fn load(directory: &Path) -> Result<Self> {
        let manifest = File::open(directory.join("scan.json"))?;
        if manifest.metadata()?.len() > 64 * 1024 * 1024 {
            return Err(error("scan manifest exceeds 64MiB"));
        }
        let value: Self = serde_json::from_reader(std::io::BufReader::new(manifest))?;
        validate(value.kind, value.alignment)?;
        let mut expected_offset = 0u64;
        let mut total_bytes = 0u64;
        let mut total_slots = 0u64;
        for s in &value.segments {
            if s.size == 0
                || s.size > CHUNK
                || s.offset != expected_offset
                || s.sha256.len() != 64
                || !s.sha256.bytes().all(|v| v.is_ascii_hexdigit())
                || slots(s.address, s.size, value.kind.width(), value.alignment)
                    != (s.first, s.slots)
                || s.address.checked_add(s.size as u64).is_none()
            {
                return Err(error("invalid scan segment"));
            }
            expected_offset = expected_offset
                .checked_add(s.size as u64)
                .and_then(|n| n.checked_add(s.slots.div_ceil(8) as u64))
                .ok_or_else(|| error("scan file extent overflow"))?;
            total_bytes = total_bytes
                .checked_add(s.size as u64)
                .ok_or_else(|| error("scan byte total overflow"))?;
            total_slots = total_slots
                .checked_add(s.slots as u64)
                .ok_or_else(|| error("scan candidate limit overflow"))?;
        }
        if File::open(directory.join("scan.bin"))?.metadata()?.len() != expected_offset
            || total_bytes != value.captured_bytes
            || value.candidates > total_slots
        {
            return Err(error("scan manifest totals or data extent mismatch"));
        }
        Ok(value)
    }
    fn new(pid: u32, lifetime: u64, kind: Kind, alignment: usize, source: String) -> Self {
        Self { pid,creation_filetime:lifetime,kind,alignment,candidates:0,segments:vec![],source,captured_bytes:0,source_truncated:false,source_unreadable:vec![],consistency:"non-atomic snapshots; process lifetime checked, address reuse not detected; generation committed by scan.json last".into() }
    }
    fn append(&mut self, file: &mut File, address: u64, bytes: &[u8], mask: &[u8]) -> Result<()> {
        let (first, count) = slots(address, bytes.len(), self.kind.width(), self.alignment);
        if mask.len() != count.div_ceil(8) {
            return Err(error("candidate bitmap length mismatch"));
        }
        let offset = file.stream_position()?;
        let mut record = Vec::with_capacity(bytes.len() + mask.len());
        record.extend_from_slice(bytes);
        record.extend_from_slice(mask);
        file.write_all(&record)?;
        self.candidates += (0..count).filter(|i| bit(mask, *i)).count() as u64;
        self.captured_bytes += bytes.len() as u64;
        self.segments.push(Segment {
            address,
            size: bytes.len(),
            first,
            slots: count,
            offset,
            sha256: hash(&record),
        });
        Ok(())
    }
    fn commit(&self, file: File, directory: &Path) -> Result<()> {
        file.sync_all()?;
        let mut manifest = std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(directory.join("scan.json"))?;
        manifest.write_all(&serde_json::to_vec_pretty(self)?)?;
        manifest.sync_all()?;
        Ok(())
    }
}
fn output(directory: &Path) -> Result<File> {
    std::fs::create_dir(directory)?;
    Ok(std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(directory.join("scan.bin"))?)
}
fn initial_mask(
    kind: Kind,
    address: u64,
    bytes: &[u8],
    alignment: usize,
    value: Option<&[u8]>,
) -> Result<Vec<u8>> {
    let (first, count) = slots(address, bytes.len(), kind.width(), alignment);
    let mut mask = vec![0; count.div_ceil(8)];
    for slot in 0..count {
        let index = first + slot * alignment;
        if value.is_none_or(|v| {
            kind.compare(v, &bytes[index..index + kind.width()], "equal")
                .unwrap_or(false)
        }) {
            insert(&mut mask, slot);
        }
    }
    Ok(mask)
}
/// Create unknown/exact typed candidates from a checksummed all-region capture.
/// Adjacent checked chunks are bridged with at most width-1 retained bytes; gaps stay excluded.
pub fn from_capture(
    source: &Path,
    destination: &Path,
    kind: Kind,
    alignment: usize,
    value: Option<&str>,
) -> Result<Scan> {
    validate(kind, alignment)?;
    let value = value.map(|v| kind.encode(v)).transpose()?;
    let capture = crate::captures::load(source)?;
    let mut input = File::open(source.join("memory.bin"))?;
    let mut result = Scan::new(
        capture.pid,
        capture.creation_filetime,
        kind,
        alignment,
        source.display().to_string(),
    );
    result.source_truncated = capture.truncated;
    result.source_unreadable = capture.unreadable;
    let mut out = output(destination)?;
    let keep = kind.width() - 1;
    let mut tail: Vec<u8> = vec![];
    let mut previous_end = None;
    for segment in capture.chunks {
        let bytes = crate::captures::read(&mut input, &segment)?;
        if previous_end != Some(segment.address) {
            tail.clear();
        }
        if !tail.is_empty() && keep != 0 {
            let address = segment.address - tail.len() as u64;
            let mut bridge = tail.clone();
            bridge.extend_from_slice(&bytes[..bytes.len().min(keep)]);
            let mask = initial_mask(kind, address, &bridge, alignment, value.as_deref())?;
            result.append(&mut out, address, &bridge, &mask)?;
        }
        let mask = initial_mask(kind, segment.address, &bytes, alignment, value.as_deref())?;
        result.append(&mut out, segment.address, &bytes, &mask)?;
        if bytes.len() >= keep {
            tail = bytes[bytes.len() - keep..].to_vec();
        } else {
            tail.extend_from_slice(&bytes);
            if tail.len() > keep {
                tail.drain(..tail.len() - keep);
            }
        }
        previous_end = Some(segment.address + bytes.len() as u64);
    }
    result.commit(out, destination)?;
    Ok(result)
}
/// Bounded direct range; no 1MiB boundary omissions because only the final scalar is cut.
pub fn begin(
    p: &Process,
    destination: &Path,
    address: u64,
    size: usize,
    kind: Kind,
    alignment: usize,
    value: Option<&str>,
) -> Result<Scan> {
    validate(kind, alignment)?;
    if size == 0 || size > CHUNK {
        return Err(error(
            "direct scan range must be 1..1MiB; larger scans use capture_all + scan_from_capture",
        ));
    }
    address
        .checked_add(size as u64)
        .ok_or_else(|| error("range overflow"))?;
    let bytes = p.read(address, size)?;
    let value = value.map(|v| kind.encode(v)).transpose()?;
    let mask = initial_mask(kind, address, &bytes, alignment, value.as_deref())?;
    let mut result = Scan::new(
        p.pid,
        p.creation_filetime,
        kind,
        alignment,
        "live range".into(),
    );
    let mut out = output(destination)?;
    result.append(&mut out, address, &bytes, &mask)?;
    result.commit(out, destination)?;
    Ok(result)
}
fn read(file: &mut File, segment: &Segment) -> Result<(Vec<u8>, Vec<u8>)> {
    file.seek(SeekFrom::Start(segment.offset))?;
    let mut bytes = vec![0; segment.size + segment.slots.div_ceil(8)];
    file.read_exact(&mut bytes)?;
    if hash(&bytes) != segment.sha256 {
        return Err(error("scan record checksum mismatch"));
    }
    let mask = bytes.split_off(segment.size);
    Ok((bytes, mask))
}
pub fn refine(
    p: &Process,
    source: &Path,
    destination: &Path,
    mode: &str,
    value: Option<&str>,
) -> Result<Scan> {
    let old = Scan::load(source)?;
    if old.pid != p.pid || old.creation_filetime != p.creation_filetime {
        return Err(error("scan process lifetime mismatch"));
    }
    refine_with(old, source, destination, mode, value, |address, size| {
        p.read(address, size)
    })
}
fn refine_with(
    old: Scan,
    source: &Path,
    destination: &Path,
    mode: &str,
    value: Option<&str>,
    mut reader: impl FnMut(u64, usize) -> Result<Vec<u8>>,
) -> Result<Scan> {
    if ![
        "changed",
        "unchanged",
        "increased",
        "decreased",
        "equal",
        "not_equal",
    ]
    .contains(&mode)
    {
        return Err(error("unknown scan predicate"));
    }
    if ["equal", "not_equal"].contains(&mode) != value.is_some() {
        return Err(error(
            "equal/not_equal require value; relative predicates omit value",
        ));
    }
    let value = value.map(|v| old.kind.encode(v)).transpose()?;
    let mut input = File::open(source.join("scan.bin"))?;
    let mut result = Scan::new(
        old.pid,
        old.creation_filetime,
        old.kind,
        old.alignment,
        source.display().to_string(),
    );
    result.source_truncated = old.source_truncated;
    result.source_unreadable = old.source_unreadable;
    let mut out = output(destination)?;
    for segment in old.segments {
        let (before, oldmask) = read(&mut input, &segment)?;
        if !(0..segment.slots).any(|s| bit(&oldmask, s)) {
            continue;
        }
        // An unreadable surviving range aborts this generation; the previous generation stays usable.
        let after = reader(segment.address, segment.size)?;
        if after.len() != before.len() {
            return Err(error("scan refinement short read"));
        }
        let mut mask = vec![0; oldmask.len()];
        for slot in 0..segment.slots {
            if !bit(&oldmask, slot) {
                continue;
            }
            let index = segment.first + slot * old.alignment;
            let comparison = value
                .as_deref()
                .unwrap_or(&before[index..index + old.kind.width()]);
            if old
                .kind
                .compare(comparison, &after[index..index + old.kind.width()], mode)?
            {
                insert(&mut mask, slot);
            }
        }
        result.append(&mut out, segment.address, &after, &mask)?;
    }
    result.commit(out, destination)?;
    Ok(result)
}
pub fn results(source: &Path, offset: u64, limit: usize) -> Result<serde_json::Value> {
    if limit == 0 || limit > 100000 {
        return Err(error("scan result page limit 1..100000"));
    }
    let scan = Scan::load(source)?;
    let mut file = File::open(source.join("scan.bin"))?;
    let mut index = 0u64;
    let mut values = vec![];
    for segment in &scan.segments {
        let (bytes, mask) = read(&mut file, segment)?;
        for slot in 0..segment.slots {
            if !bit(&mask, slot) {
                continue;
            }
            if index >= offset && values.len() < limit {
                let i = segment.first + slot * scan.alignment;
                values.push(serde_json::json!({"address":segment.address+i as u64,"value":scan.kind.display(&bytes[i..i+scan.kind.width()])?,"hex":crate::analysis::hex(&bytes[i..i+scan.kind.width()])}));
            }
            index += 1;
        }
        if values.len() == limit {
            break;
        }
    }
    Ok(
        serde_json::json!({"candidates":scan.candidates,"offset":offset,"values":values,"next_offset":offset.saturating_add(values.len() as u64).min(scan.candidates),"values_are":"saved generation baseline, not fresh live reads","source_truncated":scan.source_truncated,"source_unreadable":scan.source_unreadable}),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn scan_manifest_rejects_impossible_totals_and_data_trailers() {
        let root = crate::test_support::scratch().join(format!(
            "tadpole-scan-integrity-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let mut file = output(&root).unwrap();
        let mut scan = Scan::new(1, 2, Kind::U32, 4, "test".into());
        scan.append(&mut file, 0x1000, &1u32.to_le_bytes(), &[1])
            .unwrap();
        scan.commit(file, &root).unwrap();
        let original = std::fs::read(root.join("scan.json")).unwrap();
        let mut value: serde_json::Value = serde_json::from_slice(&original).unwrap();
        value["excluded_segments"] = serde_json::json!([0]);
        std::fs::write(root.join("scan.json"), serde_json::to_vec(&value).unwrap()).unwrap();
        assert!(Scan::load(&root).is_err());
        value.as_object_mut().unwrap().remove("excluded_segments");
        value["candidates"] = serde_json::json!(2);
        std::fs::write(root.join("scan.json"), serde_json::to_vec(&value).unwrap()).unwrap();
        assert!(Scan::load(&root).is_err());
        std::fs::write(root.join("scan.json"), original).unwrap();
        let mut file = std::fs::OpenOptions::new()
            .append(true)
            .open(root.join("scan.bin"))
            .unwrap();
        file.write_all(&[0]).unwrap();
        drop(file);
        assert!(Scan::load(&root).is_err());
        crate::test_support::remove_owned_temp(&root);
    }
    #[test]
    fn capture_boundaries_include_every_scalar_once_and_never_bridge_gaps() {
        use crate::captures::{Capture, Chunk};
        let root = crate::test_support::scratch().join(format!(
            "tadpole-scan-boundaries-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&root).unwrap();
        let source = root.join("source");
        std::fs::create_dir(&source).unwrap();
        let bytes: Vec<u8> = (1..=25).collect();
        std::fs::write(source.join("memory.bin"), &bytes).unwrap();
        let mut chunks = vec![];
        let mut offset = 0;
        // Tiny adjoining chunks exercise scalars spanning multiple boundaries, then a gap.
        for (address, size) in [
            (0x1000, 1),
            (0x1001, 2),
            (0x1003, 1),
            (0x1004, 12),
            (0x2000, 9),
        ] {
            chunks.push(Chunk {
                address,
                size,
                offset: offset as u64,
                sha256: hash(&bytes[offset..offset + size]),
            });
            offset += size;
        }
        let capture = Capture {
            pid: 1,
            creation_filetime: 2,
            chunks,
            unreadable: vec![],
            captured_bytes: 25,
            truncated: false,
            started: "1".into(),
            finished: "2".into(),
            consistency: "test".into(),
        };
        std::fs::write(
            source.join("manifest.json"),
            serde_json::to_vec(&capture).unwrap(),
        )
        .unwrap();
        for alignment in [1, 2, 4, 8] {
            let destination = root.join(format!("scan-{alignment}"));
            let scan = from_capture(&source, &destination, Kind::U64, alignment, None).unwrap();
            let page = results(&destination, 0, 100).unwrap();
            let addresses: Vec<u64> = page["values"]
                .as_array()
                .unwrap()
                .iter()
                .map(|v| v["address"].as_u64().unwrap())
                .collect();
            let expected: Vec<u64> = (0x1000u64..=0x1008)
                .chain(0x2000..=0x2001)
                .filter(|v| v % alignment as u64 == 0)
                .collect();
            assert_eq!(addresses, expected);
            assert_eq!(scan.candidates, expected.len() as u64);
        }
        crate::test_support::remove_owned_temp(&root);
    }
    #[test]
    fn generations_preserve_candidates_and_reject_failed_or_tampered_refinement() {
        let root = crate::test_support::scratch().join(format!(
            "tadpole-scans-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir(&root).unwrap();
        let first = root.join("first");
        let mut out = output(&first).unwrap();
        let mut scan = Scan::new(1, 2, Kind::I32, 4, "test".into());
        let before: Vec<u8> = [-7i32, 3, 5]
            .into_iter()
            .flat_map(i32::to_le_bytes)
            .collect();
        scan.append(&mut out, 0x1000, &before, &[7]).unwrap();
        scan.commit(out, &first).unwrap();
        let second = root.join("second");
        let after: Vec<u8> = [-6i32, 3, 10]
            .into_iter()
            .flat_map(i32::to_le_bytes)
            .collect();
        let next = refine_with(
            Scan::load(&first).unwrap(),
            &first,
            &second,
            "increased",
            None,
            |_, _| Ok(after.clone()),
        )
        .unwrap();
        assert_eq!(next.candidates, 2);
        let third = root.join("third");
        let next = refine_with(
            Scan::load(&second).unwrap(),
            &second,
            &third,
            "equal",
            Some("10"),
            |_, _| Ok(after.clone()),
        )
        .unwrap();
        assert_eq!(next.candidates, 1);
        let page = results(&third, 0, 1).unwrap();
        assert_eq!(page["values"][0]["address"], 0x1008);
        assert_eq!(page["values"][0]["value"], "10");
        let failed = root.join("failed");
        assert!(
            refine_with(
                Scan::load(&third).unwrap(),
                &third,
                &failed,
                "changed",
                None,
                |_, _| Err(error("gone"))
            )
            .is_err()
        );
        assert!(!failed.join("scan.json").exists());
        assert_eq!(Scan::load(&third).unwrap().candidates, 1);
        std::fs::write(third.join("scan.bin"), vec![0; 13]).unwrap();
        assert!(results(&third, 0, 10).is_err());
        // All deletion paths are owned children of this newly created temporary root.
        crate::test_support::remove_owned_temp(&root);
    }
    #[test]
    fn exact_float_alignment_and_nan_semantics() {
        let bytes: Vec<u8> = [0f32, -0f32, f32::NAN, 1.5]
            .into_iter()
            .flat_map(f32::to_le_bytes)
            .collect();
        assert_eq!(
            initial_mask(Kind::F32, 0x1000, &bytes, 4, Some(&0f32.to_le_bytes())).unwrap(),
            vec![3]
        );
        assert_eq!(
            initial_mask(Kind::F32, 0x1000, &bytes, 4, Some(&f32::NAN.to_le_bytes())).unwrap(),
            vec![0]
        );
        assert_eq!(slots(0x1001, 16, 4, 4), (3, 3));
    }
}
