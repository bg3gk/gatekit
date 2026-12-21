//! Disk-backed streaming captures for unknown-value scans. Captures are live and non-atomic.
use crate::{Result, error, memory::Process};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{
    collections::BTreeMap,
    io::{Read, Seek, SeekFrom, Write},
    path::Path,
};
#[derive(Serialize, Deserialize)]
pub struct Chunk {
    pub address: u64,
    pub offset: u64,
    pub size: usize,
    pub sha256: String,
}
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Capture {
    pub pid: u32,
    pub creation_filetime: u64,
    pub chunks: Vec<Chunk>,
    pub unreadable: Vec<(u64, u64)>,
    pub captured_bytes: u64,
    pub truncated: bool,
    pub started: String,
    pub finished: String,
    pub consistency: String,
}
fn now() -> String {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_nanos()
        .to_string()
}
pub fn capture(
    p: &Process,
    directory: &Path,
    max_bytes: u64,
    writable_only: bool,
) -> Result<Capture> {
    if max_bytes == 0 {
        return Err(error("max_bytes must be positive"));
    }
    std::fs::create_dir(directory)?;
    let mut data = std::fs::OpenOptions::new()
        .create_new(true)
        .write(true)
        .open(directory.join("memory.bin"))?;
    let mut result=Capture{pid:p.pid,creation_filetime:p.creation_filetime,chunks:vec![],unreadable:vec![],captured_bytes:0,truncated:false,started:now(),finished:String::new(),consistency:"non-atomic live capture; unreadable chunks excluded; virtual-address reuse is not detected".into()};
    for region in p
        .regions()?
        .into_iter()
        .filter(|r| r.readable && (!writable_only || r.writable))
    {
        let mut offset = 0;
        while offset < region.size {
            let remaining = max_bytes.saturating_sub(result.captured_bytes);
            if remaining == 0 {
                result.truncated = true;
                break;
            }
            let size = (region.size - offset).min(1024 * 1024).min(remaining) as usize;
            let address = region.base + offset;
            match p.read(address, size) {
                Ok(bytes) => {
                    let position = data.stream_position()?;
                    data.write_all(&bytes)?;
                    result.chunks.push(Chunk {
                        address,
                        offset: position,
                        size,
                        sha256: format!("{:x}", Sha256::digest(&bytes)),
                    });
                    result.captured_bytes += size as u64;
                }
                Err(_) => result.unreadable.push((address, size as u64)),
            }
            offset += size as u64;
        }
        if result.truncated {
            break;
        }
    }
    data.sync_all()?;
    result.finished = now();
    let mut manifest = std::fs::OpenOptions::new()
        .create_new(true)
        .write(true)
        .open(directory.join("manifest.json"))?;
    manifest.write_all(&serde_json::to_vec_pretty(&result)?)?;
    manifest.sync_all()?;
    Ok(result)
}
pub(crate) fn load(path: &Path) -> Result<Capture> {
    let file = std::fs::File::open(path.join("manifest.json"))?;
    if file.metadata()?.len() > 64 * 1024 * 1024 {
        return Err(error("capture manifest exceeds 64MiB"));
    }
    let c: Capture = serde_json::from_reader(std::io::BufReader::new(file))?;
    let mut end = 0u64;
    let mut total = 0u64;
    for chunk in &c.chunks {
        if chunk.size == 0
            || chunk.size > 1024 * 1024
            || chunk.address < end
            || chunk.sha256.len() != 64
            || !chunk.sha256.bytes().all(|b| b.is_ascii_hexdigit())
        {
            return Err(error("invalid/overlapping capture chunk metadata"));
        }
        end = chunk
            .address
            .checked_add(chunk.size as u64)
            .ok_or_else(|| error("capture address overflow"))?;
        chunk
            .offset
            .checked_add(chunk.size as u64)
            .ok_or_else(|| error("capture file offset overflow"))?;
        total = total
            .checked_add(chunk.size as u64)
            .ok_or_else(|| error("capture size overflow"))?;
    }
    if total != c.captured_bytes {
        return Err(error("capture total differs from manifest chunks"));
    }
    Ok(c)
}
pub fn inspect(directory: &Path) -> Result<Capture> {
    load(directory)
}
/// Read a saved virtual address range across adjacent checked capture chunks. Never fills holes.
pub fn read_range(directory: &Path, address: u64, size: usize) -> Result<Vec<u8>> {
    if size == 0 || size > 16 * 1024 * 1024 || address.checked_add(size as u64).is_none() {
        return Err(error(
            "capture_read range must be 1..16MiB without overflow",
        ));
    }
    let capture = load(directory)?;
    let mut data = std::fs::File::open(directory.join("memory.bin"))?;
    let mut result = Vec::with_capacity(size);
    let mut current = address;
    let mut index = capture
        .chunks
        .partition_point(|chunk| chunk.address <= current)
        .checked_sub(1)
        .ok_or_else(|| error("capture does not contain requested address"))?;
    while result.len() < size {
        let chunk = capture
            .chunks
            .get(index)
            .ok_or_else(|| error("capture range ends in an unavailable gap"))?;
        let offset: usize = current
            .checked_sub(chunk.address)
            .ok_or_else(|| error("capture range crosses an unavailable gap"))?
            .try_into()?;
        if offset >= chunk.size {
            return Err(error("capture range crosses an unavailable gap"));
        }
        let bytes = read(&mut data, chunk)?;
        let count = (size - result.len()).min(chunk.size - offset);
        result.extend_from_slice(&bytes[offset..offset + count]);
        current += count as u64;
        index += 1;
    }
    Ok(result)
}
pub(crate) fn read(file: &mut std::fs::File, c: &Chunk) -> Result<Vec<u8>> {
    if c.size > 1024 * 1024 {
        return Err(error("capture chunk exceeds 1 MiB"));
    }
    file.seek(SeekFrom::Start(c.offset))?;
    let mut bytes = vec![0; c.size];
    file.read_exact(&mut bytes)?;
    if !format!("{:x}", Sha256::digest(&bytes)).eq_ignore_ascii_case(&c.sha256) {
        return Err(error("capture data checksum mismatch"));
    }
    Ok(bytes)
}
#[derive(Serialize)]
pub struct Candidate {
    pub address: u64,
    pub before: u64,
    pub after: u64,
}
#[derive(Serialize)]
pub struct Comparison {
    pub candidates: Vec<Candidate>,
    pub compared_bytes: u64,
    pub unmatched_chunks: usize,
    pub truncated: bool,
    pub consistency: &'static str,
}
pub fn compare(
    before: &Path,
    after: &Path,
    width: usize,
    mode: &str,
    max_hits: usize,
) -> Result<Comparison> {
    if ![1, 2, 4, 8].contains(&width)
        || !["changed", "unchanged", "increased", "decreased"].contains(&mode)
        || max_hits == 0
        || max_hits > 1000000
    {
        return Err(error(
            "comparison requires width 1/2/4/8, changed/unchanged/increased/decreased, max_hits 1..1000000",
        ));
    }
    let a = load(before)?;
    let b = load(after)?;
    if a.pid != b.pid || a.creation_filetime != b.creation_filetime {
        return Err(error("captures belong to different process lifetimes"));
    }
    let mut fa = std::fs::File::open(before.join("memory.bin"))?;
    let mut fb = std::fs::File::open(after.join("memory.bin"))?;
    let index: BTreeMap<_, _> = b.chunks.iter().map(|c| ((c.address, c.size), c)).collect();
    let mut result = Comparison {
        candidates: vec![],
        compared_bytes: 0,
        unmatched_chunks: 0,
        truncated: false,
        consistency: "compares matching live-capture ranges; address equality does not prove object identity",
    };
    for x in &a.chunks {
        let Some(y) = index.get(&(x.address, x.size)) else {
            result.unmatched_chunks += 1;
            continue;
        };
        let bx = read(&mut fa, x)?;
        let by = read(&mut fb, y)?;
        for i in (0..bx.len().saturating_sub(width - 1)).step_by(width) {
            let mut vx = [0; 8];
            let mut vy = [0; 8];
            vx[..width].copy_from_slice(&bx[i..i + width]);
            vy[..width].copy_from_slice(&by[i..i + width]);
            let (vx, vy) = (u64::from_le_bytes(vx), u64::from_le_bytes(vy));
            result.compared_bytes += width as u64;
            if match mode {
                "changed" => vx != vy,
                "unchanged" => vx == vy,
                "increased" => vy > vx,
                _ => vy < vx,
            } {
                result.candidates.push(Candidate {
                    address: x.address + i as u64,
                    before: vx,
                    after: vy,
                });
                if result.candidates.len() >= max_hits {
                    result.truncated = true;
                    return Ok(result);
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
    fn disk_comparison_detects_change_and_tampering() {
        let root = crate::test_support::scratch().join(format!(
            "tadpole-capture-test-{}-{}",
            std::process::id(),
            now()
        ));
        std::fs::create_dir(&root).unwrap();
        for (name, bytes) in [
            ("before", vec![1, 0, 0, 0, 2, 0, 0, 0]),
            ("after", vec![1, 0, 0, 0, 7, 0, 0, 0]),
        ] {
            let dir = root.join(name);
            std::fs::create_dir(&dir).unwrap();
            std::fs::write(dir.join("memory.bin"), &bytes).unwrap();
            let cap = Capture {
                pid: 1,
                creation_filetime: 123,
                chunks: bytes
                    .as_chunks::<4>()
                    .0
                    .iter()
                    .enumerate()
                    .map(|(i, part)| Chunk {
                        address: 0x1000 + (i * 4) as u64,
                        offset: (i * 4) as u64,
                        size: 4,
                        sha256: format!("{:x}", Sha256::digest(part)),
                    })
                    .collect(),
                unreadable: vec![],
                captured_bytes: 8,
                truncated: false,
                started: "1".into(),
                finished: "2".into(),
                consistency: "fixture".into(),
            };
            std::fs::write(dir.join("manifest.json"), serde_json::to_vec(&cap).unwrap()).unwrap();
        }
        let r = compare(
            &root.join("before"),
            &root.join("after"),
            4,
            "increased",
            100,
        )
        .unwrap();
        assert_eq!(r.candidates.len(), 1);
        assert_eq!(r.candidates[0].address, 0x1004);
        assert_eq!(r.candidates[0].after, 7);
        assert_eq!(
            read_range(&root.join("before"), 0x1002, 4).unwrap(),
            vec![0, 0, 2, 0]
        );
        assert!(read_range(&root.join("before"), 0x1006, 4).is_err());
        let manifest = root.join("before/manifest.json");
        let original = std::fs::read(&manifest).unwrap();
        let mut metadata = load(&root.join("before")).unwrap();
        let mut unexpected = serde_json::to_value(&metadata).unwrap();
        unexpected["excluded_chunks"] = serde_json::json!([0]);
        std::fs::write(&manifest, serde_json::to_vec(&unexpected).unwrap()).unwrap();
        assert!(load(&root.join("before")).is_err());
        metadata.chunks[1].address = 0x1008;
        std::fs::write(&manifest, serde_json::to_vec(&metadata).unwrap()).unwrap();
        assert!(read_range(&root.join("before"), 0x1002, 4).is_err());
        metadata.chunks[1].address = 0x1002;
        std::fs::write(&manifest, serde_json::to_vec(&metadata).unwrap()).unwrap();
        assert!(inspect(&root.join("before")).is_err());
        std::fs::write(manifest, original).unwrap();
        std::fs::write(root.join("after/memory.bin"), [0; 8]).unwrap();
        assert!(compare(&root.join("before"), &root.join("after"), 4, "changed", 100).is_err());
        crate::test_support::remove_owned_temp(&root);
    }
}
