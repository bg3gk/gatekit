//! The query echo supplies the owner and first index. The reply carries
//! one generation for all rows, including the initial unpinned request.
use super::*;

crate::__gatekit_record! {
    Address { generation: u64, offset: u32 }
}
crate::__gatekit_record! {
    Page { generation: u64, source: u8, scope: u8, known: u8, total: u32 }
}
crate::__gatekit_record! {
    Row { uuid: [u8; 16], count: u32, assigned: u8, slot: u32, viewport: u8, visual: u8, container: u64 }
}

pub(super) const ITEMS_SIZE: usize = READ_SIZE + Address::SIZE;
pub(super) const ITEM_SIZE: usize = ITEMS_SIZE + 16;
const _: () = assert!(
    ITEM_SIZE <= FIND_MAX
        && UI_MAX_ITEMS <= UI_MAX_NODES
        && 1 + ITEM_SIZE + Header::SIZE + Page::SIZE + UI_MAX_ITEMS * Row::SIZE <= UI_MAX_BYTES
);

pub(super) fn address(
    bytes: &mut Vec<u8>,
    owner: UiKey,
    generation: u64,
    offset: u32,
) -> Result<(), Error> {
    owner
        .encode(slot(bytes, UiKey::SIZE))
        .ok_or(Error::Internal)?;
    Address { generation, offset }
        .encode(slot(bytes, Address::SIZE))
        .ok_or(Error::Internal)
}

pub(super) fn parse_address(bytes: &[u8]) -> Option<(UiKey, u64, u32)> {
    let (owner, tail) = bytes.split_at_checked(UiKey::SIZE)?;
    let a = Address::decode(tail)?;
    Some((UiKey::decode(owner)?, a.generation, a.offset))
}

fn range(query: &UiQuery) -> Option<(UiKey, u64, u32)> {
    match *query {
        UiQuery::Items {
            owner,
            generation,
            offset,
        } => Some((owner, generation, offset)),
        UiQuery::Item { key } => Some((key.owner, key.generation, key.index)),
        _ => None,
    }
}

pub(super) fn valid(query: &UiQuery, batch: &UiBatch) -> bool {
    let (Some((owner, generation, offset)), Some(page)) = (range(query), &batch.items) else {
        return false;
    };
    if owner.player != 0
        || page.owner != owner
        || page.generation == 0
        || (generation != 0 && generation != page.generation)
        || page.rows.len() > UI_MAX_ITEMS
    {
        return false;
    }
    let Some(end) = offset.checked_add(page.rows.len() as u32) else {
        return false;
    };
    if page.total.is_some_and(|total| end > total) {
        return false;
    }
    if let UiQuery::Item { key } = query {
        if !batch.complete || page.rows.len() != 1 || page.rows[0].key != *key {
            return false;
        }
    } else if batch
        .next
        .is_some_and(|next| next != end || next <= offset || Some(next) == page.total)
        || (batch.complete && page.total.is_some_and(|total| end != total))
    {
        return false;
    }
    if page.source == UiItemSource::Unknown || page.scope == UiItemScope::Unknown {
        return !batch.complete && batch.next.is_none() && page.rows.is_empty();
    }
    for (i, row) in page.rows.iter().enumerate() {
        if row.key.owner != owner
            || row.key.generation != page.generation
            || row.key.index != offset + i as u32
            || row.key.uuid == [0; 16]
            || row.visual == UiItemVisual::Present(Some(0))
            || (row.viewport != UiViewport::Unknown
                && !matches!(row.visual, UiItemVisual::Present(_)))
            || page.rows[..i].iter().any(|other| {
                other.key.uuid == row.key.uuid
                    || (matches!(row.visual, UiItemVisual::Present(Some(_)))
                        && row.visual == other.visual)
            })
        {
            return false;
        }
    }
    true
}

pub(super) fn pack(bytes: &mut Vec<u8>, page: UiItems) -> Option<()> {
    Page {
        generation: page.generation,
        source: match page.source {
            UiItemSource::Unknown => 0,
            UiItemSource::Inventory => 1,
        },
        scope: match page.scope {
            UiItemScope::Unknown => 0,
            UiItemScope::Source => 1,
            UiItemScope::View => 2,
        },
        known: page.total.is_some().into(),
        total: page.total.unwrap_or_default(),
    }
    .encode(slot(bytes, Page::SIZE))?;
    for row in page.rows {
        let (visual, container) = match row.visual {
            UiItemVisual::Unknown => (0, 0),
            UiItemVisual::Unrealized => (1, 0),
            UiItemVisual::Present(id) => (2, id.unwrap_or_default()),
        };
        Row {
            uuid: row.key.uuid,
            count: row.count,
            assigned: row.slot.is_some().into(),
            slot: row.slot.unwrap_or_default(),
            viewport: match row.viewport {
                UiViewport::Unknown => 0,
                UiViewport::Outside => 1,
                UiViewport::Partial => 2,
                UiViewport::Inside => 3,
                UiViewport::Hidden => 4,
            },
            visual,
            container,
        }
        .encode(slot(bytes, Row::SIZE))?;
    }
    Some(())
}

fn optional(known: u8, value: u32) -> Option<Option<u32>> {
    match (known, value) {
        (0, 0) => Some(None),
        (1, value) => Some(Some(value)),
        _ => None,
    }
}

pub(super) fn parse(query: &UiQuery, mut bytes: &[u8], count: usize) -> Option<UiItems> {
    let (owner, _, offset) = range(query)?;
    let page = Page::decode(bytes.split_off(..Page::SIZE)?)?;
    if count > UI_MAX_ITEMS || bytes.len() != count * Row::SIZE {
        return None;
    }
    let mut items = UiItems {
        owner,
        generation: page.generation,
        source: match page.source {
            0 => UiItemSource::Unknown,
            1 => UiItemSource::Inventory,
            _ => return None,
        },
        scope: match page.scope {
            0 => UiItemScope::Unknown,
            1 => UiItemScope::Source,
            2 => UiItemScope::View,
            _ => return None,
        },
        total: optional(page.known, page.total)?,
        rows: Vec::with_capacity(count),
    };
    for (i, bytes) in bytes.as_chunks::<{ Row::SIZE }>().0.iter().enumerate() {
        let row = Row::decode(bytes)?;
        items.rows.push(UiItem {
            key: UiItemKey {
                owner,
                generation: page.generation,
                index: offset.checked_add(i as u32)?,
                uuid: row.uuid,
            },
            count: row.count,
            slot: optional(row.assigned, row.slot)?,
            viewport: match row.viewport {
                0 => UiViewport::Unknown,
                1 => UiViewport::Outside,
                2 => UiViewport::Partial,
                3 => UiViewport::Inside,
                4 => UiViewport::Hidden,
                _ => return None,
            },
            visual: match (row.visual, row.container) {
                (0, 0) => UiItemVisual::Unknown,
                (1, 0) => UiItemVisual::Unrealized,
                (2, id) => UiItemVisual::Present((id != 0).then_some(id)),
                _ => return None,
            },
        });
    }
    Some(items)
}
