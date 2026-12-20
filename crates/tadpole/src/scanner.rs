use crate::{
    Result,
    analysis::{matches, pattern},
    error,
    memory::Process,
};
use serde::Serialize;
#[derive(Serialize)]
pub struct ScanReport {
    pub addresses: Vec<u64>,
    pub scanned_bytes: u64,
    pub attempted_bytes: u64,
    pub elapsed_ms: u128,
    pub stop_reason: &'static str,
    pub unreadable: Vec<(u64, u64)>,
    pub truncated: bool,
}
/// Scan committed readable regions in 1 MiB chunks with overlap, never merging across gaps.
pub fn scan(
    process: &Process,
    signature: &str,
    writable_only: bool,
    max_hits: usize,
) -> Result<ScanReport> {
    scan_with_limits(process, signature, writable_only, max_hits, None, None)
}
/// Optional byte budget counts attempted reads; duration is checked between synchronous reads.
pub fn scan_with_limits(
    process: &Process,
    signature: &str,
    writable_only: bool,
    max_hits: usize,
    max_bytes: Option<u64>,
    duration_ms: Option<u64>,
) -> Result<ScanReport> {
    if max_bytes == Some(0) || duration_ms.is_some_and(|n| n == 0 || n > 3_600_000) {
        return Err(error(
            "scan max_bytes must be positive; duration_ms 1..3600000",
        ));
    }
    let began = std::time::Instant::now();
    if max_hits == 0 || max_hits > 1_000_000 {
        return Err(error("max_hits must be 1..1000000"));
    }
    let p = pattern(signature)?;
    if p.len() > 1024 * 1024 {
        return Err(error("signature exceeds 1 MiB"));
    }
    let mut r = ScanReport {
        addresses: vec![],
        scanned_bytes: 0,
        attempted_bytes: 0,
        elapsed_ms: 0,
        stop_reason: "regions_complete",
        unreadable: vec![],
        truncated: false,
    };
    let mut tail = vec![];
    let mut previous_end = None;
    'regions: for region in process
        .regions()?
        .into_iter()
        .filter(|r| r.readable && (!writable_only || r.writable))
    {
        let mut offset = 0;
        while offset < region.size {
            let remaining = max_bytes.map_or(u64::MAX, |cap| cap.saturating_sub(r.attempted_bytes));
            if remaining == 0 {
                r.truncated = true;
                r.stop_reason = "byte_limit";
                break 'regions;
            }
            if duration_ms.is_some_and(|n| began.elapsed() >= std::time::Duration::from_millis(n)) {
                r.truncated = true;
                r.stop_reason = "time_limit";
                break 'regions;
            }
            let n = (region.size - offset).min(1024 * 1024).min(remaining) as usize;
            let address = region.base + offset;
            r.attempted_bytes += n as u64;
            match process.read(address, n) {
                Ok(bytes) => {
                    let window_base = append_window(&mut tail, &mut previous_end, address, &bytes)?;
                    r.scanned_bytes += n as u64;
                    for i in matches(&tail, &p, 1)? {
                        r.addresses.push(window_base + i as u64);
                        if r.addresses.len() >= max_hits {
                            r.truncated = true;
                            r.stop_reason = "result_limit";
                            break 'regions;
                        }
                    }
                    let keep = (p.len() - 1).min(tail.len());
                    tail = tail[tail.len() - keep..].to_vec();
                }
                Err(_) => {
                    r.unreadable.push((address, n as u64));
                    tail.clear();
                    previous_end = None;
                }
            }
            offset += n as u64;
        }
    }
    r.elapsed_ms = began.elapsed().as_millis();
    Ok(r)
}

fn append_window(
    tail: &mut Vec<u8>,
    previous_end: &mut Option<u64>,
    address: u64,
    bytes: &[u8],
) -> Result<u64> {
    if *previous_end != Some(address) {
        tail.clear();
    }
    let base = address
        .checked_sub(tail.len() as u64)
        .ok_or_else(|| error("scan overlap address underflow"))?;
    *previous_end = Some(
        address
            .checked_add(bytes.len() as u64)
            .ok_or_else(|| error("scan extent overflow"))?,
    );
    tail.extend_from_slice(bytes);
    Ok(base)
}

#[derive(Clone, Serialize)]
pub struct PointerPath {
    pub root: u64,
    pub offsets: Vec<i64>,
}
/// Reverse pointer search over a bounded captured range. Each path resolves with Process::pointer.
/// Restrict the root to a module for ASLR stability. Intermediate pointers may lie outside this range
/// and therefore will not be discovered; coverage is explicitly bounded by caller input.
pub fn pointer_paths(
    bytes: &[u8],
    base: u64,
    target: u64,
    max_offset: u64,
    depth: usize,
    max_paths: usize,
) -> Result<Vec<PointerPath>> {
    if depth == 0
        || depth > 8
        || max_paths == 0
        || max_paths > 100000
        || max_offset > i64::MAX as u64
    {
        return Err(error(
            "pointer search limits: depth 1..8, paths 1..100000, offset <=i64::MAX",
        ));
    }
    pointer_paths_signed(bytes, base, target, max_offset, depth, max_paths, false)
}
/// Indexed search with optional negative offsets and cycle rejection within each candidate path.
pub fn pointer_paths_signed(
    bytes: &[u8],
    base: u64,
    target: u64,
    max_offset: u64,
    depth: usize,
    max_paths: usize,
    negative: bool,
) -> Result<Vec<PointerPath>> {
    if !(1..=8).contains(&depth)
        || !(1..=100000).contains(&max_paths)
        || max_offset > i64::MAX as u64
        || base.checked_add(bytes.len() as u64).is_none()
    {
        return Err(error("invalid bounded pointer search limits/range"));
    }
    let mut index: Vec<(u64, u64)> = bytes
        .as_chunks::<8>()
        .0
        .iter()
        .enumerate()
        .map(|(i, b)| (u64::from_le_bytes(*b), base + (i * 8) as u64))
        .collect();
    index.sort_unstable();
    let mut frontier = vec![(
        PointerPath {
            root: target,
            offsets: vec![],
        },
        vec![target],
    )];
    let mut result = vec![];
    for _ in 0..depth {
        let mut next = vec![];
        for (chain, visited) in frontier {
            let low = chain.root.saturating_sub(max_offset);
            let high = if negative {
                chain.root.saturating_add(max_offset)
            } else {
                chain.root
            };
            let begin = index.partition_point(|(value, _)| *value < low);
            let end = index.partition_point(|(value, _)| *value <= high);
            for &(value, root) in &index[begin..end] {
                if visited.contains(&root) {
                    continue;
                }
                let offset = (chain.root as i128 - value as i128) as i64;
                let mut offsets = vec![offset];
                offsets.extend_from_slice(&chain.offsets);
                let path = PointerPath { root, offsets };
                result.push(path.clone());
                if result.len() >= max_paths {
                    return Ok(result);
                }
                let mut seen = visited.clone();
                seen.push(root);
                next.push((path, seen));
            }
        }
        if next.is_empty() {
            break;
        }
        frontier = next;
    }
    Ok(result)
}

#[cfg(test)]
mod pointer_tests {
    use super::*;
    #[test]
    fn negative_offsets_and_cycles_are_explicit() {
        let bytes: Vec<u8> = [0x1010u64, 0x1000]
            .into_iter()
            .flat_map(u64::to_le_bytes)
            .collect();
        let paths = pointer_paths_signed(&bytes, 0x1000, 0x100c, 8, 8, 100, true).unwrap();
        assert!(
            paths
                .iter()
                .any(|p| p.root == 0x1000 && p.offsets == vec![-4])
        );
        assert!(paths.iter().all(|p| p.offsets.len() <= 2));
        assert!(
            !pointer_paths(&bytes, 0x1000, 0x100c, 8, 8, 100)
                .unwrap()
                .iter()
                .any(|p| p.offsets.contains(&-4))
        );
    }
    #[test]
    fn reverse_two_levels() {
        let mut b = vec![0; 24];
        b[0..8].copy_from_slice(&0x1008u64.to_le_bytes());
        b[8..16].copy_from_slice(&0x2000u64.to_le_bytes());
        let paths = pointer_paths(&b, 0x1000, 0x2004, 8, 2, 100).unwrap();
        assert!(
            paths
                .iter()
                .any(|p| p.root == 0x1000 && p.offsets == vec![0, 4])
        );
    }
}

#[cfg(test)]
mod stream_tests {
    use super::*;
    #[test]
    fn patterns_cross_adjacent_windows_but_never_skipped_ranges() {
        let p = pattern("41 42 43").unwrap();
        let mut tail = vec![];
        let mut end = None;
        let base = append_window(&mut tail, &mut end, 0x1000, b"AB").unwrap();
        assert_eq!(base, 0x1000);
        assert!(matches(&tail, &p, 1).unwrap().is_empty());
        let base = append_window(&mut tail, &mut end, 0x1002, b"C").unwrap();
        assert_eq!(base, 0x1000);
        assert_eq!(matches(&tail, &p, 1).unwrap(), vec![0]);
        tail = tail[tail.len() - 2..].to_vec();
        let base = append_window(&mut tail, &mut end, 0x2000, b"CABC").unwrap();
        assert_eq!(base, 0x2000);
        assert_eq!(matches(&tail, &p, 1).unwrap(), vec![1]);
    }
}
