//! Compare complete snapshots of one inventory. The caller verifies the owner,
//! the addressed projection row and the grid's current capacity separately.
use gatekit_sdk::inapi::InventoryMove;
use std::collections::{BTreeMap, BTreeSet};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in crate::player::inapi::ui) struct Entry {
    pub uuid: [u8; 16],
    pub slot: u32,
    pub count: u32,
    pub instance: usize,
}

pub(super) fn expected(before: &[Entry], request: InventoryMove) -> Option<Vec<Entry>> {
    // A missing slot in a filtered view cannot establish vacancy. Work only
    // with assigned indices in the full bag, excluding the unassigned marker.
    if request.to > InventoryMove::MAX_SLOT
        || request.from > InventoryMove::MAX_SLOT
        || request.from == request.to
    {
        return None;
    }
    let mut slots = BTreeSet::new();
    let mut items = BTreeSet::new();
    let mut instances = BTreeSet::new();
    for row in before {
        if row.slot >= u16::MAX as u32
            || row.slot == request.to
            || row.uuid == [0; 16]
            || row.instance == 0
            || row.count == 0
            || !slots.insert(row.slot)
            || !items.insert(row.uuid)
            || !instances.insert(row.instance)
        {
            return None;
        }
    }
    let mut after = before.to_vec();
    let source = after.iter_mut().find(|row| row.slot == request.from)?;
    if source.uuid != request.item.uuid || source.count != request.count {
        return None;
    }
    source.slot = request.to;
    Some(after)
}

pub(super) fn matches(actual: &[Entry], expected: &[Entry]) -> bool {
    if actual.len() != expected.len() {
        return false;
    }
    let mut remaining: BTreeMap<_, _> = expected.iter().map(|row| (row.slot, row)).collect();
    remaining.len() == expected.len()
        && actual
            .iter()
            .all(|row| remaining.remove(&row.slot) == Some(row))
}

#[cfg(test)]
mod tests {
    use super::*;
    use gatekit_sdk::inapi::{UiItemKey, UiKey};

    fn bag() -> ([Entry; 3], InventoryMove) {
        let row = |id, slot, count| Entry {
            uuid: [id; 16],
            slot,
            count,
            instance: (1 << 54) + usize::from(id),
        };
        let rows = [row(1, 7, 1), row(2, 0, 6), row(3, 2, 4)];
        let request = InventoryMove {
            item: UiItemKey {
                owner: UiKey {
                    generation: 4,
                    id: 5,
                    player: 0,
                },
                generation: 8,
                index: 2,
                uuid: rows[1].uuid,
            },
            from: 0,
            to: 16,
            count: 6,
        };
        (rows, request)
    }

    #[test]
    fn slot_is_independent_of_both_projection_and_storage_order() {
        let (before, request) = bag();
        let after = expected(&before, request).unwrap();
        let moved = Entry {
            slot: 16,
            ..before[1]
        };
        let actual = [before[2], before[0], moved];
        assert!(!matches(&before, &after));
        assert!(matches(&actual, &after));
        assert!(expected(&actual, request).is_none());
        let back = InventoryMove {
            from: 16,
            to: 0,
            ..request
        };
        assert!(matches(&before, &expected(&actual, back).unwrap()));
    }

    #[test]
    fn rejects_occupied_or_invalid_targets_and_changed_sources() {
        let (before, request) = bag();
        for to in [
            0,
            2,
            7,
            InventoryMove::MAX_SLOT + 1,
            u16::MAX as u32,
            u32::MAX,
        ] {
            assert!(expected(&before, InventoryMove { to, ..request }).is_none());
        }
        let mut changed = request;
        changed.item.uuid = before[0].uuid;
        for invalid in [
            changed,
            InventoryMove { from: 9, ..request },
            InventoryMove {
                count: 5,
                ..request
            },
        ] {
            assert!(expected(&before, invalid).is_none());
        }
        assert!(expected(&[], request).is_none());
    }

    #[test]
    fn unknown_or_ambiguous_rows_do_not_establish_vacancy() {
        let ([first, source, other], request) = bag();
        for last in [
            Entry {
                slot: first.slot,
                ..other
            },
            Entry {
                uuid: first.uuid,
                ..other
            },
            Entry {
                instance: first.instance,
                ..other
            },
            Entry {
                slot: u16::MAX as u32,
                ..other
            },
            Entry {
                uuid: [0; 16],
                ..other
            },
            Entry { count: 0, ..other },
            Entry {
                instance: 0,
                ..other
            },
        ] {
            assert!(expected(&[first, source, last], request).is_none());
        }
    }

    #[test]
    fn requires_the_entire_stack_vacated_source_and_unchanged_neighbors() {
        let (before, request) = bag();
        let after = expected(&before, request).unwrap();
        assert!(!matches(&after[1..], &after));
        let mut extra = after.clone();
        extra.push(before[1]);
        assert!(!matches(&extra, &after));
        for (i, &row) in after.iter().enumerate() {
            for changed in [
                Entry {
                    slot: request.from,
                    ..row
                },
                Entry {
                    count: row.count + 1,
                    ..row
                },
                Entry {
                    instance: row.instance + (1 << 32),
                    ..row
                },
                Entry {
                    uuid: [5; 16],
                    ..row
                },
                after[(i + 1) % after.len()],
            ] {
                let mut concurrent = after.clone();
                concurrent[i] = changed;
                assert!(!matches(&concurrent, &after));
            }
        }
    }
}
