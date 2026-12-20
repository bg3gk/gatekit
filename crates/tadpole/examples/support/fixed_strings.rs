//! Bounded FixedString lookups in the verified retail renderer, build 27290467.
use gatekit_tadpole::{Result, error, memory::Process};
use std::collections::{BTreeMap, BTreeSet};

const SLABS: usize = 11;
const SLAB_BYTES: usize = 0x1200;
const BLOCK: usize = 256 << 10;
const HEADER: usize = 24;
const MAX_NAME: usize = 512;

pub(crate) fn word(data: &[u8], at: usize) -> u32 {
    u32::from_le_bytes(data[at..at + 4].try_into().unwrap())
}
pub(crate) fn wide(data: &[u8], at: usize) -> u64 {
    u64::from_le_bytes(data[at..at + 8].try_into().unwrap())
}

#[derive(Clone, Copy)]
pub(super) struct Roots {
    pub table: u64,
    pub male: u64,
}
impl Roots {
    pub fn for_image(name: &str) -> Result<Self> {
        match name {
            "bg3_dx11.exe" => Ok(Self {
                table: 0x604c320,
                male: 0x5eedb08,
            }),
            "bg3.exe" => Ok(Self {
                table: 0x62d5ad0,
                male: 0x6176d88,
            }),
            _ => Err(error("Expected a retail BG3 renderer")),
        }
    }
}

fn address(base: u64, offset: usize, len: usize) -> Result<u64> {
    let start = base
        .checked_add(offset as u64)
        .ok_or("FixedString address overflow")?;
    if base < 0x10000
        || start
            .checked_add(len as u64)
            .is_none_or(|end| end > 0x8000_0000_0000)
    {
        return Err(error("Invalid FixedString address"));
    }
    Ok(start)
}

pub(super) struct FixedStrings<'a> {
    process: &'a Process,
    table: Vec<u8>,
}

impl<'a> FixedStrings<'a> {
    pub fn open(process: &'a Process, base: u64, roots: Roots) -> Result<Self> {
        let pointer = wide(
            &process.read(address(base, roots.table as usize, 8)?, 8)?,
            0,
        );
        let size = SLABS * SLAB_BYTES;
        let table = process.read(address(pointer, 0, size)?, size)?;
        let reader = Self { process, table };
        let key = word(&process.read(address(base, roots.male as usize, 4)?, 4)?, 0);
        let name = reader.text(key)?;
        if name != "MALE" {
            return Err(error(format!(
                "Unexpected FixedString gender sentinel: {name:?}"
            )));
        }
        Ok(reader)
    }

    pub fn text(&self, id: u32) -> Result<String> {
        self.matching([id], &BTreeSet::new())?
            .remove(&id)
            .ok_or_else(|| error(format!("Invalid fixed string {id:#x}")))
    }

    pub fn matching(
        &self,
        ids: impl IntoIterator<Item = u32>,
        names: &BTreeSet<&str>,
    ) -> Result<BTreeMap<u32, String>> {
        lookup(&self.table, ids, names, |start, len| {
            self.process.read(start, len)
        })
    }
}

// A key's low four bits select a slab, the next sixteen a bucket and the
// high twelve a slot. Read the bucket pointers once per slab. Only inspect
// slots referenced by the snapshot of the owning map, including sparse maps.
fn lookup(
    table: &[u8],
    ids: impl IntoIterator<Item = u32>,
    names: &BTreeSet<&str>,
    mut read: impl FnMut(u64, usize) -> Result<Vec<u8>>,
) -> Result<BTreeMap<u32, String>> {
    let slab = |id: u32| (id & 15) as usize;
    let bucket = |id: u32| ((id >> 4) & 0xffff) as usize;
    let slot = |id: u32| (id >> 20) as usize;
    let mut ids = ids
        .into_iter()
        .filter(|&id| id != u32::MAX)
        .collect::<Vec<_>>();
    ids.sort_unstable_by_key(|&id| (slab(id), bucket(id), slot(id)));
    ids.dedup();
    let mut found = BTreeMap::new();
    let lengths = names.iter().map(|s| s.len()).collect::<BTreeSet<_>>();
    let mut budget = 256usize << 20;
    for keys in ids.chunk_by(|&a, &b| slab(a) == slab(b)) {
        let base = slab(keys[0]) * SLAB_BYTES;
        let meta = table
            .get(base..base + SLAB_BYTES)
            .ok_or("Invalid FixedString slab")?;
        let stride = wide(meta, 0x1088) as usize;
        let slots = word(meta, 0x1090) as usize;
        let count = word(meta, 0x10c0) as usize;
        let low = bucket(keys[0]);
        let high = bucket(*keys.last().unwrap());
        if !(25..=65536).contains(&stride)
            || high >= count
            || keys.iter().any(|&id| slot(id) >= slots)
        {
            return Err(error(format!(
                "Invalid FixedString bucket {:#x}, stride={stride}, slots={slots}, buckets={count}",
                keys[0]
            )));
        }
        let bytes = 8 * (high - low + 1);
        let pointers = read(address(wide(meta, 0x1140), 8 * low, bytes)?, bytes)?;
        let per_block = BLOCK / stride;
        for group in keys
            .chunk_by(|&a, &b| bucket(a) == bucket(b) && slot(a) / per_block == slot(b) / per_block)
        {
            let page = wide(&pointers, 8 * (bucket(group[0]) - low));
            let first = slot(group[0]);
            let last = slot(*group.last().unwrap());
            let span = (last - first) * stride + stride.min(HEADER + MAX_NAME + 1);
            budget = budget
                .checked_sub(span)
                .ok_or("FixedString read budget exceeded")?;
            let data = read(address(page, first * stride, span)?, span)?;
            for &id in group {
                let start = (slot(id) - first) * stride;
                let len = word(&data, start + 8) as usize;
                if len > MAX_NAME || (!lengths.is_empty() && !lengths.contains(&len)) {
                    continue;
                }
                if len + HEADER >= stride || data.get(start + HEADER + len) != Some(&0) {
                    return Err(error(format!("Unterminated FixedString {id:#x}")));
                }
                let text = std::str::from_utf8(&data[start + HEADER..start + HEADER + len])?;
                if names.is_empty() || names.contains(text) {
                    found.insert(id, text.to_owned());
                }
            }
        }
    }
    Ok(found)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn table() -> Vec<u8> {
        let mut meta = vec![0; SLAB_BYTES];
        meta[0x1088..0x1090].copy_from_slice(&64u64.to_le_bytes());
        meta[0x1090..0x1094].copy_from_slice(&4096u32.to_le_bytes());
        meta[0x10c0..0x10c4].copy_from_slice(&2u32.to_le_bytes());
        meta[0x1140..0x1148].copy_from_slice(&0x10000u64.to_le_bytes());
        meta
    }

    #[test]
    fn exact_handles_use_batched_reads_and_keep_distinct_ids() -> Result<()> {
        let mut reads = 0;
        let ids = (0..4096u32).flat_map(|n| [n << 20, (n << 20) | 16]);
        let values = lookup(
            &table(),
            ids,
            &BTreeSet::from(["test", "abcd"]),
            |address, len| {
                reads += 1;
                if address == 0x10000 {
                    assert_eq!(len, 16);
                    return Ok([0x20000u64.to_le_bytes(), 0x60000u64.to_le_bytes()].concat());
                }
                assert_eq!(len, BLOCK);
                let mut data = vec![0; len];
                let offset = 64 * 13;
                data[offset + 8..offset + 12].copy_from_slice(&4u32.to_le_bytes());
                data[offset + 24..offset + 28].copy_from_slice(if address == 0x20000 {
                    b"test"
                } else {
                    b"abcd"
                });
                Ok(data)
            },
        )?;
        assert_eq!(reads, 3);
        assert_eq!(values.len(), 2);
        assert_eq!(values[&(13 << 20)], "test");
        assert_eq!(values[&((13 << 20) | 16)], "abcd");
        Ok(())
    }

    #[test]
    fn invalid_indices_fail_before_reading_any_bucket() {
        for id in [15, 2 << 4] {
            assert!(lookup(&table(), [id], &BTreeSet::new(), |_, _| panic!()).is_err());
        }
        assert!(address(u64::MAX, 1, 8).is_err());
        assert!(address(0, 0, 64).is_err());
    }
}
