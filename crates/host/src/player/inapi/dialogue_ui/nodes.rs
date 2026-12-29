//! Dialogue manager map used by ck:655 and the node array consumed by ck:767.
//! Copy only. Never invoke the manager from the presentation thread.
use super::*;

fn uuid(text: &[u8; 37]) -> Result<Id> {
    let mut id = [0; 16];
    let mut n = 0;
    for (i, &byte) in text[..36].iter().enumerate() {
        if matches!(i, 8 | 13 | 18 | 23) {
            require(byte == b'-')?;
        } else {
            let digit = (byte as char).to_digit(16).ok_or(Error::Unavailable)? as u8;
            id[n / 2] = (id[n / 2] << 4) | digit;
            n += 1;
        }
    }
    require(text[36] == 0 && id != [0; 16])?;
    Ok(id)
}

// FixedString layout ck:152. UUID slots must have room for the trailing NUL.
fn resolve(ui: &Ui, id: u32) -> Result<Id> {
    let slab = (id & 15) as usize;
    let bucket = ((id >> 4) & 65535) as usize;
    let slot = (id >> 20) as usize;
    require(slab < 11)?;
    let table = ui.word(ui.peer(0x62d5ad0, 0x604c320), 0)?;
    let meta = table.checked_add(slab * 0x1200).ok_or(Error::Unavailable)?;
    let stride = ui.word(meta, 0x1088)?;
    require(
        (61..=65536).contains(&stride)
            && slot < dword(meta, 0x1090)? as usize
            && bucket < dword(meta, 0x10c0)? as usize,
    )?;
    let page = ui.word(ui.word(meta, 0x1140)?, bucket * 8)?;
    require(dword(page, slot * stride + 8)? == 36)?;
    uuid(&copy(page, slot * stride + 24)?)
}

pub(super) fn instance(ui: &Ui, key: u32) -> Result<usize> {
    let game = ui.word(ui.peer(0x62932d0, 0x60099e0), 0)?;
    let manager = ui.word(game, 0x150)?;
    let buckets = dword(manager, 0x24)?;
    require((1..=65536).contains(&buckets))?;
    let mut cell = ui.word(ui.word(manager, 0x28)?, (key % buckets) as usize * 8)?;
    for _ in 0..64 {
        if cell == 0 {
            break;
        }
        if dword(cell, 8)? == key {
            let addr = ui.word(cell, 16)?;
            require(dword(addr, 0)? == key)?;
            return Ok(addr);
        }
        cell = ui.word(cell, 0)?;
    }
    Err(Error::Unavailable)
}

pub(super) fn current(ui: &Ui, at: usize) -> Result<Id> {
    resolve(ui, dword(at, 0xd0)?)
}
pub(super) fn answer(ui: &Ui, at: usize, index: u32) -> Result<(Id, bool)> {
    let count = dword(at, 0x2c)?;
    require(index < count && count <= 256)?;
    let array = ui.word(at, 0x20)?;
    let off = index as usize * 16;
    let node = ui.word(array, off)?;
    Ok((
        resolve(ui, dword(node, 8)?)?,
        ui.byte(array, off + 12)? != 0,
    ))
}

#[cfg(test)]
#[test]
fn uuid_is_canonical_and_requires_exact_shape() {
    let mut text = *b"aa11bb22-33cc-44dd-55ee-66778899ff00\0";
    assert_eq!(
        uuid(&text).unwrap(),
        0xaa11bb2233cc44dd55ee66778899ff00u128.to_be_bytes()
    );
    text[8] = b'0';
    assert!(uuid(&text).is_err());
}
