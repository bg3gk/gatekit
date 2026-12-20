//! The retail UI path tests a selector before accessing a separate
//! 16-bit-key to input-slot map. Only copy the map on that branch.
//! The key's relationship to PlayerId needs an independent observation.
use super::*;
use std::collections::BTreeSet;

#[derive(Clone, Copy)]
pub(in super::super) struct Ui {
    pub(in super::super) resources: usize,
    pub(in super::super) players: usize,
}

fn address(pointer: u64) -> Result<u64> {
    check(
        pointer >= 0x10000 && pointer.is_multiple_of(8),
        "Unpublished UI reference",
    )?;
    Ok(pointer)
}

impl Ui {
    fn primary(&self, w: &World<impl Source>, roots: &mut Vec<u64>) -> Result<Option<u16>> {
        let m = w.m;
        let players = m.ptr(w.base, self.players)?;
        let table = m.at(players, 0x74, 12)?;
        roots.push(players);
        if word(&table, 0) == 0 {
            return Ok(None);
        }
        let buckets = address(wide(&table, 4))?;
        roots.push(buckets);
        let mut p = wide(&m.at(buckets, 0, 8)?, 0);
        let mut seen = BTreeSet::new();
        while p != 0 {
            check(
                seen.len() < 64 && seen.insert(p),
                "Invalid primary player list",
            )?;
            let entry = m.at(address(p)?, 0, 12)?;
            roots.push(p);
            if entry[8] == 0 {
                return Ok(Some(small(&entry, 10)));
            }
            p = wide(&entry, 0);
        }
        Ok(None)
    }

    pub(super) fn sample(&self, w: &World<impl Source>, roots: &mut Vec<u64>) -> Result<Value> {
        let m = w.m;
        let resources = m.ptr(w.base, self.resources)?;
        let ui = m.ptr(resources, 0x130)?;
        roots.extend([resources, ui]);
        let selector = word(&m.at(ui, 0x2d88, 4)?, 0);
        let mut result = json!({"selector":selector,"key_identity":"unverified"});
        if selector != 1 {
            return Ok(result);
        }
        let provider = m.ptr(ui, 0x2da8)?;
        let table = m.at(provider, 0x34, 12)?;
        let count = word(&table, 0) as usize;
        check(count <= 4096, "UI lookup bucket limit exceeded")?;
        roots.push(provider);
        result["primary_key"] = json!(self.primary(w, roots)?);
        let mut records = Vec::new();
        if count != 0 {
            let buckets = address(wide(&table, 4))?;
            roots.push(buckets);
            let bytes = m.at(buckets, 0, count * 8)?;
            let mut nodes = BTreeSet::new();
            let mut keys = BTreeSet::new();
            for (index, bucket) in bytes.as_chunks::<8>().0.iter().enumerate() {
                let mut p = u64::from_le_bytes(*bucket);
                while p != 0 {
                    check(
                        nodes.len() < 64 && nodes.insert(p),
                        "Cyclic or excessive UI lookup",
                    )?;
                    let row = m.at(address(p)?, 0, 17)?;
                    let key = small(&row, 8);
                    // The engine sign-extends the word before unsigned division.
                    let position = (key as i16 as u64 % count as u64) as usize;
                    check(
                        keys.insert(key) && position == index,
                        "Ambiguous UI lookup key",
                    )?;
                    let slot = row[16] as i8;
                    check((-1..4).contains(&slot), "Invalid UI slot code")?;
                    records.push(json!({"key":key,"slot":slot}));
                    roots.push(p);
                    p = wide(&row, 0);
                }
            }
        }
        result["bindings"] = json!(records);
        Ok(result)
    }
}
