//! Steam 27290467. Borrow the loaded registries only inside the current
//! server sample. No registry pointer is dereferenced on a later callback.
use super::{
    Local, Source, canonical,
    client::{self, Map, array},
};
use client::Result;
use std::hash::{DefaultHasher, Hash, Hasher};

struct Layout {
    strings: usize,
    stats: usize,
    interrupts: usize,
}
fn layout(dx: bool) -> Layout {
    if dx {
        Layout {
            strings: 0x604c320,
            stats: 0x5fff858,
            interrupts: 0x5fffcf0,
        }
    } else {
        Layout {
            strings: 0x62d5ad0,
            stats: 0x6289178,
            interrupts: 0x6289608,
        }
    }
}
fn word(b: &[u8], i: usize) -> u32 {
    u32::from_le_bytes(b[i..i + 4].try_into().unwrap())
}
fn wide(b: &[u8], i: usize) -> u64 {
    u64::from_le_bytes(b[i..i + 8].try_into().unwrap())
}
fn require(ok: bool) -> Result<()> {
    ok.then_some(()).ok_or("unavailable Stats data".into())
}

pub(super) fn text(m: &Local, base: u64, dx: bool, index: u32) -> Result<Vec<u8>> {
    let table = m.ptr(base, layout(dx).strings)?;
    let slab = (index & 15) as usize;
    let bucket = ((index >> 4) & 65535) as usize;
    let slot = (index >> 20) as usize;
    require(slab < 11)?;
    let d = m.at(table, slab * 0x1200 + 0x1088, 0xc0)?;
    let stride = wide(&d, 0) as usize;
    require(
        (25..=65536).contains(&stride)
            && slot < word(&d, 8) as usize
            && bucket < word(&d, 0x38) as usize,
    )?;
    let page = m.ptr(wide(&d, 0xb8), bucket * 8)?;
    let entry = m.at(page, slot * stride, stride.min(25 + 512))?;
    let len = word(&entry, 8) as usize;
    require(len <= 512 && 24 + len < entry.len() && entry[24 + len] == 0)?;
    Ok(entry[24..24 + len].to_vec())
}

fn lookup(m: &Local, manager: u64, index: u32, stride: usize, limit: usize) -> Result<u64> {
    // Cache only FixedString keys and a unique index. Neither a registry
    // address nor its size proves that a prototype or its price is current.
    thread_local! {
        static SPELL: std::cell::RefCell<client::KeyPosition> = Default::default();
        static INTERRUPT: std::cell::RefCell<client::KeyPosition> = Default::default();
    }
    let map = m.at(manager, 8, 64)?;
    let map = Map::new(&map, limit)?;
    let positions = if stride == 8 { &SPELL } else { &INTERRUPT };
    positions
        .with_borrow_mut(|prior| map.one_u32(m, index, stride, prior))?
        .ok_or("prototype not found".into())
}

/// Check the resolved Target prototype, attack and melee flags and the
/// weapon attack flag. This identifies a role, not a spell by its name.
/// IsDefaultWeaponAction is absent on the ordinary melee attack.
pub(super) fn melee_attack(m: &Local, base: u64, dx: bool, index: u32) -> Result<bool> {
    let root = layout(dx).stats + 8;
    let manager = m.ptr(base, root)?;
    let slot = lookup(m, manager, index, 8, 250_000)?;
    let ptr = m.ptr(slot, 0)?;
    let b = m.at(ptr, 0, 0x29a)?;
    require(word(&b, 8) == index && m.ptr(base, root)? == manager && m.ptr(slot, 0)? == ptr)?;
    Ok(b[4] == 8 && wide(&b, 16) & 0x18 == 0x18 && b[0x299] == 1)
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) enum Price {
    Points(u32),
    Unsupported,
    Unknown,
}
#[derive(Clone, Debug, Hash)]
pub(super) enum Effect {
    Attack,
    Spell(u32),
    Tutorial,
}
#[derive(Debug, Hash)]
pub(super) struct Property {
    pub condition: Vec<u8>,
    pub effect: Effect,
}
#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) struct Binding(u64);
pub(super) struct Interrupt {
    pub binding: Binding,
    pub price: Price,
    pub properties: Option<Vec<Property>>,
}

fn amount(b: &[u8], resource: &[u8], point: [u8; 16]) -> Price {
    if resource != canonical(point) || word(b, 24) != 0 || b[32..48] != [0; 16] {
        return Price::Unsupported;
    }
    let value = f64::from_bits(wide(b, 16));
    if f64::from(value as u32) == value {
        Price::Points(value as u32)
    } else {
        Price::Unsupported
    }
}
fn cost(
    m: &impl Source,
    row: &[u8],
    point: [u8; 16],
    identity: &mut DefaultHasher,
) -> Result<Price> {
    let (address, n) = array(row, 0xb8, 32)?;
    if n == 0 {
        return Ok(Price::Points(0));
    }
    if n != 1 {
        return Ok(Price::Unsupported);
    }
    let b = m.at(address, 0, 48)?;
    b.hash(identity);
    let (p, n) = array(&b, 0, 32)?;
    if n != 1 {
        return Ok(Price::Unsupported);
    }
    let resource = m.at(p, 0, 16)?;
    resource.hash(identity);
    Ok(amount(&b, &resource, point))
}

fn condition(m: &Local, stats: u64, id: u32) -> Result<Vec<u8>> {
    if id == u32::MAX {
        return Ok(Vec::new());
    }
    let (ptr, len) = array(&m.at(stats, 0x408, 16)?, 0, 250_000)?;
    require((id as usize) < len)?;
    let s = m.at(ptr, id as usize * 24, 24)?;
    let n = word(&s, 16) as usize;
    let capacity = word(&s, 20) as usize;
    require(n > 15 && n <= capacity && n <= 512)?;
    let mut b = m.at(wide(&s, 0), 0, n + 1)?;
    require(b.pop() == Some(0))?;
    Ok(b)
}

fn properties(
    m: &Local,
    base: u64,
    dx: bool,
    row: &[u8],
    identity: &mut DefaultHasher,
) -> Result<Vec<Property>> {
    let stats = m.ptr(base, layout(dx).stats)?;
    let (ptr, n) = array(row, 0xd8, 16)?;
    require(n > 0)?;
    let mut result = Vec::with_capacity(n);
    for &link in m.at(ptr, 0, n * 8)?.as_chunks::<8>().0 {
        let at = u64::from_le_bytes(link);
        let b = m.at(at, 0, 0x48)?;
        at.hash(identity);
        b.hash(identity);
        require(array(&b, 0x20, 16)?.1 == 0)?;
        let condition = condition(m, stats, word(&b, 0x30))?;
        let effect = match b[0x45] {
            18 => {
                let args = m.at(at, 0x48, 7)?;
                require(args[4..] == [1, 1, 1])?;
                Effect::Spell(word(&args, 0))
            }
            20 => Effect::Attack,
            51 => Effect::Tutorial,
            _ => return Err("unsupported property".into()),
        };
        result.push(Property { condition, effect })
    }
    require(stats == m.ptr(base, layout(dx).stats)?)?;
    result.hash(identity);
    Ok(result)
}

pub(super) fn interrupt(
    m: &Local,
    base: u64,
    dx: bool,
    index: u32,
    point: [u8; 16],
) -> Result<Interrupt> {
    let slot = layout(dx).interrupts;
    let manager = m.ptr(base, slot)?;
    require(m.at(manager, 0x48, 1)? == [1])?;
    let at = lookup(m, manager, index, 0x220, 16384)?;
    let row = m.at(at, 0, 0x220)?;
    require(word(&row, 0) == index)?;
    let mut identity = DefaultHasher::new();
    (manager, at, &row).hash(&mut identity);
    let price = cost(m, &row, point, &mut identity).unwrap_or(Price::Unknown);
    let properties = properties(m, base, dx, &row, &mut identity).ok();
    require(
        manager == m.ptr(base, slot)?
            && m.at(manager, 0x48, 1)? == [1]
            && at == lookup(m, manager, index, 0x220, 16384)?
            && row == m.at(at, 0, 0x220)?,
    )?;
    Ok(Interrupt {
        binding: Binding(identity.finish()),
        price,
        properties,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    struct CostRow([u8; 48], [u8; 16]);
    impl Source for CostRow {
        fn read(&self, at: u64, len: usize) -> Result<Vec<u8>> {
            match (at, len) {
                (0x10000, 48) => Ok(self.0.to_vec()),
                (0x20000, 16) => Ok(self.1.to_vec()),
                _ => Err("unbound".into()),
            }
        }
    }
    #[test]
    fn resource_shapes_and_missing_data_are_not_interchangeable() {
        let point = 1u128.to_be_bytes();
        let mut m = CostRow([0; 48], canonical(point));
        let mut row = [0u8; 0xc8];
        let read = |m: &CostRow, row: &[u8]| {
            cost(m, row, point, &mut DefaultHasher::new()).unwrap_or(Price::Unknown)
        };
        assert_eq!(read(&m, &row), Price::Points(0));
        row[0xb8..0xc0].copy_from_slice(&0x10000u64.to_le_bytes());
        row[0xc0] = 2;
        row[0xc4] = 2;
        assert_eq!(read(&m, &row), Price::Unsupported);
        row[0xc4] = 1;
        m.0[..8].copy_from_slice(&0x20000u64.to_le_bytes());
        m.0[8] = 1;
        m.0[12] = 1;
        for (value, expected) in [
            (2.0f64, Price::Points(2)),
            (0.0, Price::Points(0)),
            (0.5, Price::Unsupported),
            (-1., Price::Unsupported),
            (f64::NAN, Price::Unsupported),
        ] {
            m.0[16..24].copy_from_slice(&value.to_le_bytes());
            assert_eq!(read(&m, &row), expected);
        }
        m.0[16..24].copy_from_slice(&1f64.to_le_bytes());
        m.1 = [7; 16];
        assert_eq!(read(&m, &row), Price::Unsupported);
        row[0xb8] = 8;
        assert_eq!(read(&m, &row), Price::Unknown);
    }
}
