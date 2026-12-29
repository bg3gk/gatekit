use super::*;
use gatekit_sdk::inapi::{InventoryMove, UiItemKey};

fn transfer() -> ActivationRequest {
    let mut r = request();
    r.move_item = Some(InventoryMove {
        item: UiItemKey {
            owner: r.button,
            generation: (1 << 60) + 1,
            index: 2,
            uuid: [3; 16],
        },
        from: 0,
        to: 16,
        count: 6,
    });
    r
}

#[test]
fn reservation_binds_stack_positions_and_binding_even_after_confirmation() {
    let mut b = Book::default();
    let key = b.reserve(7, 9, "").unwrap();
    let r = transfer();
    let ticket = b.submit(r, key, "").unwrap();
    let entry = b.current(ticket).unwrap();
    assert_eq!(entry.commit(true), Err(Error::Invalid));
    entry.commit(false).unwrap();
    entry.finish(Ok(false));
    assert_eq!(entry.status.state, ACTIVATION_PENDING);
    assert_eq!(b.submit(r, key, ""), Ok(ticket));
    let entry = b.current(ticket).unwrap();
    assert_eq!(entry.commit(false), Err(Error::Stale));
    entry.finish(Ok(true));
    assert_eq!(
        (entry.status.state, entry.status.dispatched),
        (ACTIVATION_CONFIRMED, 1)
    );
    let m = r.move_item.unwrap();
    for changed in [
        InventoryMove { from: 1, ..m },
        InventoryMove { to: 2, ..m },
        InventoryMove { count: 4, ..m },
        InventoryMove {
            item: UiItemKey {
                generation: m.item.generation + 1,
                ..m.item
            },
            ..m
        },
        InventoryMove {
            item: UiItemKey {
                uuid: [4; 16],
                ..m.item
            },
            ..m
        },
        InventoryMove {
            item: UiItemKey { index: 3, ..m.item },
            ..m
        },
    ] {
        let other = ActivationRequest {
            move_item: Some(changed),
            ..r
        };
        assert_eq!(b.submit(other, key, ""), Err(Error::Conflict));
    }
    assert_eq!(b.submit(r, key, ""), Ok(ticket));
    assert!(!b.needs_ui());
}

#[test]
fn cancellation_or_lost_confirmation_cannot_dispatch_again() {
    for sent in [false, true] {
        let mut b = Book::default();
        let key = b.reserve(7, 9, "").unwrap();
        let other = b.reserve(7, 9, "").unwrap();
        let r = transfer();
        let ticket = b.submit(r, key, "").unwrap();
        let entry = b.current(ticket).unwrap();
        if sent {
            entry.commit(false).unwrap();
            entry.finish(Err(Error::Changed));
            assert_eq!(entry.status.state, ACTIVATION_UNKNOWN_COMPLETION);
        } else {
            entry.cancel();
            assert_eq!(entry.status.state, ACTIVATION_CANCELLED);
        }
        let terminal = entry.status;
        assert_eq!(terminal.dispatched, u8::from(sent));
        assert_eq!(entry.commit(false), Err(Error::Stale));
        assert_eq!(b.submit(r, key, ""), Ok(ticket));
        if sent {
            assert_eq!(b.submit(r, other, ""), Err(Error::Conflict));
        }
        b.current(ticket).unwrap().finish(Ok(true));
        assert_eq!(b.current(ticket).unwrap().status, terminal);
        assert!(!b.needs_ui());
    }
}
