//! Resolve the interned campaign and game UUIDs in world and save observations.
//! Process-local string keys are meaningful only for the selected image.
use super::{Provider, copy, local, pointer, protocol::Slot, word};
use crate::player::storage::canonical;

pub(in crate::player) struct Selection {
    pub slot: Slot,
    campaign: String,
    game: String,
}

impl Selection {
    pub(in crate::player) fn matches(&self, campaign: &str, game: &str) -> bool {
        self.campaign == campaign && self.game == game
    }
}

fn resolve(table: usize, key: u32) -> Option<String> {
    // Candlekeep ck:151 and ck:152. Copy exactly one entry, including its
    // length and terminator. Do not call the game's resolver on another thread.
    if key == u32::MAX {
        return None;
    }
    let slab = (key & 15) as usize;
    let bucket = ((key >> 4) & 0xffff) as usize;
    let index = (key >> 20) as usize;
    let meta = copy::<0xc0>(&local, table, slab * 0x1200 + 0x1088)?;
    let stride = usize::from_le_bytes(meta[..8].try_into().ok()?);
    const UUID_ENTRY: usize = 0x18 + 36 + 1;
    if !(UUID_ENTRY..=65536).contains(&stride)
        || bucket >= word(&meta, 0x38) as usize
        || index >= word(&meta, 8) as usize
    {
        return None;
    }
    let buckets = pointer(&meta, 0xb8)?;
    let page = pointer(&copy::<8>(&local, buckets, bucket * 8)?, 0)?;
    let data = copy::<UUID_ENTRY>(&local, page, index * stride)?;
    if word(&data, 8) != 36 || data[UUID_ENTRY - 1] != 0 {
        return None;
    }
    canonical(std::str::from_utf8(&data[0x18..][..36]).ok()?)
}

impl Provider {
    pub(in crate::player) fn uuid_at(strings: usize, key: u32) -> Option<String> {
        let read = || {
            let table = pointer(&copy::<8>(&local, strings, 0)?, 0)?;
            Some((table, resolve(table, key)?))
        };
        let first = read()?;
        (read()? == first).then_some(first.1)
    }

    pub(in crate::player) fn uuid(&self, key: u32) -> Option<String> {
        Self::uuid_at(self.base + self.image.strings, key)
    }

    pub(in crate::player) fn select(&self, slot: Slot) -> Option<Selection> {
        let read = || {
            let table = pointer(&copy::<8>(&local, self.base, self.image.strings)?, 0)?;
            Some((
                table,
                resolve(table, slot.keys[0])?,
                resolve(table, slot.keys[1])?,
            ))
        };
        let first = read()?;
        if read()? != first {
            return None;
        }
        let (_, campaign, game) = first;
        Some(Selection {
            slot,
            campaign,
            game,
        })
    }
}
