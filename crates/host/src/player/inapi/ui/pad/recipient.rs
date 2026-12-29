//! Steam 27290467, ck:271–273, 301–324 and 1422–1423. The mode switch
//! belongs to the shared interface. Resolve the current local UI key by
//! joining the exact unassigned joystick handle, device code and membership.
//! No SDL index or array position is a local player ID.
use super::{Error, Result, Ui};
use crate::player::inapi::{Local, failure, unchanged};
use gatekit_session::client::{self, Source};
use std::cell::Cell;

pub(super) fn recipient(ui: &Ui, world: u64, joystick: usize) -> Result<(u32, u8)> {
    let switch = ui.peer(0x63da3e8, 0x6150c08);
    let layout = if ui.flag(switch, 0)? { 2 } else { 1 };
    if joystick == 0 || world == 0 || layout != 2 {
        return Ok((0, layout));
    }
    let source = Local {
        reads: Cell::new(192),
        bytes: Cell::new(80 << 10),
    };
    let read = || {
        let manager = ui.word(ui.peer(0x62d5990, 0x604c1e0), 0)? as u64;
        let resources = ui.word(ui.peer(0x62d20b0, 0x6048958), 0)? as u64;
        let route = lookup(&source, manager, resources, joystick as u64).map_err(failure)?;
        Ok::<_, Error>((manager, resources, route))
    };
    let (_, _, route) = unchanged(read()?, read()?)?;
    if !ui.flag(switch, 0)? {
        return Err(Error::Changed);
    }
    Ok((route.map_or(0, |(_, _, local)| u32::from(local)), layout))
}

fn lookup(
    m: &impl Source,
    manager: u64,
    resources: u64,
    joystick: u64,
) -> client::Result<Option<(u16, u8, u16)>> {
    // A descriptor may outlive a removal. The caller also checks that
    // SDL still has this exact handle open on both sides of the read.
    let mut device = None;
    let records = m.at(manager, 0x430 + 3 * 40, 8 * 40)?;
    for (i, row) in records.as_chunks::<40>().0.iter().enumerate() {
        if row[..8] == joystick.to_le_bytes() {
            let code = u16::from_le_bytes(row[16..18].try_into()?);
            if usize::from(code) != i + 3 || device.replace(code).is_some() {
                return Err(Error::Ambiguous.into());
            }
        }
    }
    let Some(code) = device else { return Ok(None) };
    let mut slot = None;
    let lists = m.at(manager, 0x190, 64)?;
    for i in 0..4 {
        let (list, n) = client::array(&lists, i * 16, 16)?;
        if n == 0 {
            continue;
        }
        for &member in m.at(list, 0, n * 2)?.as_chunks::<2>().0 {
            if member == code.to_le_bytes() && slot.replace(i as u8).is_some() {
                return Err(Error::Ambiguous.into());
            }
        }
    }
    let Some(slot) = slot else { return Ok(None) };
    let ui = m.ptr(resources, 0x130)?;
    if m.at(ui, 0x2d88, 4)? != 1u32.to_le_bytes() {
        return Ok(None);
    }
    let provider = m.ptr(ui, 0x2da8)?;
    let count = u32::from_le_bytes(m.at(provider, 0x34, 4)?.as_slice().try_into()?) as usize;
    if count == 0 {
        return Ok(None);
    }
    if count > 4096 {
        return Err(Error::Capacity.into());
    }
    let buckets = m.ptr(provider, 0x38)?;
    let mut found = None;
    let mut visited = Vec::new();
    let heads = m.at(buckets, 0, count * 8)?;
    for (index, &head) in heads.as_chunks::<8>().0.iter().enumerate() {
        let mut node = u64::from_le_bytes(head);
        while node != 0 {
            if visited.len() == 64 {
                return Err(Error::Capacity.into());
            }
            let row = m.at(node, 0, 17)?;
            let key = u16::from_le_bytes(row[8..10].try_into()?);
            if key as i16 as usize % count != index || visited.contains(&key) {
                return Err(Error::Ambiguous.into());
            }
            visited.push(key);
            if row[16] == slot && (matches!(key, 0 | u16::MAX) || found.replace(key).is_some()) {
                return Err(Error::Ambiguous.into());
            }
            node = u64::from_le_bytes(row[..8].try_into()?);
        }
    }
    Ok(found.map(|local| (code, slot, local)))
}

#[cfg(test)]
mod tests {
    use super::*;
    const MANAGER: u64 = 0x10000;
    const RESOURCES: u64 = 0x11000;
    const HANDLE: u64 = 0x100002108;
    struct Memory(Vec<u8>);
    impl Source for Memory {
        fn read(&self, at: u64, n: usize) -> client::Result<Vec<u8>> {
            let i = (at - MANAGER) as usize;
            Ok(self.0.get(i..i + n).ok_or("outside")?.to_vec())
        }
    }
    impl Memory {
        fn put(&mut self, offset: usize, v: u64) {
            self.0[offset..offset + 8].copy_from_slice(&v.to_le_bytes());
        }
        fn map(&self) -> Result<Option<(u16, u8, u16)>> {
            lookup(self, MANAGER, RESOURCES, HANDLE).map_err(failure)
        }
        fn registered() -> Self {
            let mut m = Self(vec![0; 0x5300]);
            m.put(0x430 + 5 * 40, HANDLE);
            m.put(0x440 + 5 * 40, 5);
            m.put(0x190 + 16, 0x10800);
            m.put(0x198 + 16, 0x100000001);
            m.put(0x800, 5);
            m.put(0x1130, 0x12000);
            m.put(0x4d88, 1);
            m.put(0x4da8, 0x15000);
            m.put(0x5034, 2);
            m.put(0x5038, 0x15100);
            m.put(0x5108, 0x15200);
            m.put(0x5208, 37);
            m.put(0x5210, 1);
            m
        }
    }
    #[test]
    fn follow_handle_to_current_local_key() {
        let mut m = Memory::registered();
        assert_eq!(m.map(), Ok(Some((5, 1, 37))));
        m.put(0x5208, 19);
        assert_eq!(m.map(), Ok(Some((5, 1, 19))));
        for (offset, v) in [(0x5210, 0), (0x4d88, 0), (0x800, 4), (0x430 + 5 * 40, 4)] {
            let mut m = Memory::registered();
            m.put(offset, v);
            assert_eq!(m.map(), Ok(None));
        }
    }
    #[test]
    fn conflicting_membership_and_cyclic_keys_fail_closed() {
        let mut m = Memory::registered();
        m.put(0x190, 0x10800);
        m.put(0x198, 0x100000001);
        assert_eq!(m.map(), Err(Error::Ambiguous));
        let mut m = Memory::registered();
        m.put(0x5200, 0x15200);
        assert_eq!(m.map(), Err(Error::Ambiguous));
        m.put(0x5034, 4097);
        assert_eq!(m.map(), Err(Error::Capacity));
    }
}
