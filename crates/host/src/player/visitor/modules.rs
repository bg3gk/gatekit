//! Observe the ordered descriptors carried by the borrowed Globals visitor.
//! Steam 27290467 writes the array to [rdi+98h] and passes that same rdi as
//! rdx at the Osiris call. Only use after checking the image, owner, writer
//! table and mode. UUID is at +8 and Version64 at +0x30.
use super::super::world::local;
use gatekit_packages::{changes::valid_uuid, lsf, storage::Module};
use std::collections::{BTreeMap, BTreeSet};

const STRIDE: usize = 0x78;

/// The immutable deployed archive list is evidence for a digest only when
/// one source declares the observed UUID and its Version64 agrees.
pub(super) struct Sources(BTreeMap<String, Option<Module>>);

impl Sources {
    pub(super) fn new(modules: &[Module]) -> Self {
        let mut sources = BTreeMap::new();
        for module in modules {
            sources
                .entry(module.uuid.to_ascii_lowercase())
                .and_modify(|entry| *entry = None)
                .or_insert_with(|| Some(module.clone()));
        }
        Self(sources)
    }

    fn identify(&self, observed: &mut [Module]) {
        for row in observed {
            row.sha256 = self
                .0
                .get(&row.uuid)
                .and_then(Option::as_ref)
                .filter(|m| m.version == row.version)
                .and_then(|m| m.sha256.clone());
        }
    }

    pub(super) fn declarations(&self, visitor: usize) -> Option<Vec<Module>> {
        let mut rows = observe(visitor, local)?;
        self.identify(&mut rows);
        Some(rows)
    }
}

fn observe(visitor: usize, read: impl Fn(usize, &mut [u8]) -> bool) -> Option<Vec<Module>> {
    let get = |address| {
        let mut bytes = [0; 16];
        read(address, &mut bytes).then_some(bytes)
    };
    if visitor < 0x10000 || !visitor.is_multiple_of(8) {
        return None;
    }
    let header = visitor.checked_add(0x98)?;
    let before = get(header)?;
    let base = usize::from_le_bytes(before[..8].try_into().ok()?);
    let capacity = u32::from_le_bytes(before[8..12].try_into().ok()?);
    let count = u32::from_le_bytes(before[12..].try_into().ok()?);
    // Bound work on the game thread. An empty list cannot confirm the root module.
    if count == 0 || count > capacity || count > 1024 || base < 0x10000 || !base.is_multiple_of(8) {
        return None;
    }
    base.checked_add(count as usize * STRIDE)?;
    let mut ids = BTreeSet::new();
    let mut rows = Vec::with_capacity(count as usize);
    for i in 0..count as usize {
        let record = base + i * STRIDE;
        let key = get(record + 8)?;
        let mut version = [0; 8];
        if !read(record + 0x30, &mut version) {
            return None;
        }
        let uuid = lsf::guid(&key).ok()?;
        if !valid_uuid(&uuid) || !ids.insert(key) {
            return None;
        }
        rows.push(Module {
            uuid,
            version: u64::from_le_bytes(version).to_string(),
            sha256: None,
        });
    }
    (get(header)? == before).then_some(rows)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::Cell;

    #[test]
    fn ambiguous_missing_and_different_versions_do_not_supply_digests() {
        let observed = Module {
            uuid: "aaaaaaaa-1234-1234-1234-123456789abc".into(),
            version: "13".into(),
            sha256: None,
        };
        let source = Module {
            uuid: observed.uuid.to_uppercase(),
            sha256: Some("a".repeat(64)),
            ..observed.clone()
        };
        let another = Module {
            version: "14".into(),
            ..source.clone()
        };
        for sources in [
            vec![],
            vec![observed.clone()],
            vec![another.clone()],
            vec![source.clone(), another],
            vec![source.clone(), observed.clone()],
            vec![source.clone(), source.clone()],
        ] {
            let mut rows = [observed.clone()];
            Sources::new(&sources).identify(&mut rows);
            assert_eq!(rows[0], observed);
        }
        let mut rows = [observed];
        Sources::new(std::slice::from_ref(&source)).identify(&mut rows);
        assert_eq!(rows[0].sha256, source.sha256);
    }

    #[test]
    fn probe_reads_only_ordered_fields_and_rejects_a_changed_header() {
        let changed = Cell::new(false);
        let visits = Cell::new(0);
        let read = |address, buf: &mut [u8]| {
            let raw: [u64; 2] = match address {
                0x10098 => {
                    visits.set(visits.get() + 1);
                    let n = if changed.get() && visits.get() == 2 {
                        1
                    } else {
                        2
                    };
                    [0x20000, n << 32 | 2]
                }
                0x20008 => [1, 0],
                0x20030 => [13, 17],
                0x20080 => [2, 0],
                0x200a8 => [19, 23],
                _ => panic!("Unexpected observation"),
            };
            buf.copy_from_slice(&raw.map(u64::to_le_bytes).as_flattened()[..buf.len()]);
            true
        };
        assert_eq!(
            observe(0x10000, read).unwrap(),
            [
                ("00000001-0000-0000-0000-000000000000", "13"),
                ("00000002-0000-0000-0000-000000000000", "19")
            ]
            .map(|(uuid, version)| Module {
                uuid: uuid.into(),
                version: version.into(),
                sha256: None
            })
        );
        visits.set(0);
        changed.set(true);
        assert_eq!(observe(0x10000, read), None);
        assert_eq!(observe(0x10000, |_, _| false), None);
    }
}
