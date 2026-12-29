use super::*;
use crate::player::inapi::{Query, ui_watch};
use gatekit_sdk::{
    self as sdk,
    inapi::{TRADE_MAX_BYTES, TradeRow, TradeTicket, TradeWatch},
};

type Book = ui_watch::Book<Policy>;
const OWNER: &str = "native:example/barter:1";
fn sample(offered: bool) -> Trade {
    let trader = "00000000-0000-0000-0000-000000000002".to_string();
    Trade {
        revision: 0,
        world: 0,
        player: 1,
        mode: TradeMode::Barter,
        character: "00000000-0000-0000-0000-000000000001".into(),
        trader: trader.clone(),
        party_gold: 100,
        trader_gold: 30,
        character_total: 0,
        trader_total: if offered { 8 } else { 0 },
        rows: vec![TradeRow {
            location: if offered {
                TradeLocation::TraderOffer
            } else {
                TradeLocation::Trader
            },
            item: "00000000-0000-0000-0000-000000000003".into(),
            owner: trader,
            slot: 0,
            quantity: 1,
            price: 8,
            movable: true,
            instance: (1 << 56) + 1,
        }],
    }
}
fn action(s: &Trade) -> TradeAction {
    let row = &s.rows[0];
    TradeAction {
        revision: s.revision,
        player: s.player,
        item: row.item.clone(),
        instance: row.instance,
        location: row.location,
    }
}
fn show(b: &mut Book, trade: Trade, page: u64) {
    b.publish(&Ok(Some(trade_ui::fixture(trade, page))));
}
fn start() -> (Book, u64) {
    let mut b = Book::default();
    b.clear(4);
    let key = b.watch(OWNER).unwrap();
    show(&mut b, sample(false), 1);
    (b, key)
}

#[test]
fn watch_preserves_both_edges_before_drain_and_expires_on_stop() {
    let (mut b, key) = start();
    show(&mut b, sample(false), 1);
    show(&mut b, sample(true), 1);
    show(&mut b, sample(false), 1);
    let [first, added, last] = std::array::from_fn(|_| b.next(OWNER, key).unwrap().unwrap());
    assert_eq!(first.rows, last.rows);
    assert_eq!(first.trader_total, 0);
    assert_eq!(added.rows[0].location, TradeLocation::TraderOffer);
    assert_eq!(added.trader_total, 8);
    assert_eq!(last.trader_total, 0);
    assert_ne!(first.revision, last.revision);
    assert_eq!(b.next(OWNER, key), Err(Error::Busy));
    assert_eq!(b.submit(OWNER, action(&first)), Err(Error::Stale));
    b.stop(OWNER, key).unwrap();
    show(&mut b, sample(true), 1);
    assert_eq!(b.next(OWNER, key), Err(Error::Stale));
}

#[test]
fn revalidate_page_quote_and_instance_before_dispatch() {
    for change in 0..3 {
        let (mut b, key) = start();
        let row = b.next(OWNER, key).unwrap().unwrap();
        let ticket = b.submit(OWNER, action(&row)).unwrap();
        let mut changed = sample(false);
        match change {
            0 => changed.rows[0].price += 1,
            1 => changed.rows[0].instance += 1,
            _ => {}
        }
        show(&mut b, changed, if change == 2 { 2 } else { 1 });
        assert!(b.commit(|_, _| panic!()).is_none());
        assert_eq!(
            b.status(OWNER, ticket),
            Ok(TradeStatus::Rejected(Error::Stale))
        );
    }
}

#[test]
fn command_receipt_does_not_publish_or_allow_a_second_send() {
    let (mut b, key) = start();
    let row = b.next(OWNER, key).unwrap().unwrap();
    let ticket = b.submit(OWNER, action(&row)).unwrap();
    assert_eq!(b.submit(OWNER, action(&row)), Err(Error::Busy));
    let work = b
        .commit(|owner, world| {
            assert_eq!((owner, world), (OWNER, 4));
            Ok(())
        })
        .unwrap();
    work.receipt.set(TradeStatus::Dispatched).unwrap();
    assert_eq!(b.status(OWNER, ticket), Ok(TradeStatus::Dispatched));
    show(&mut b, sample(false), 1);
    assert_eq!(b.next(OWNER, key), Err(Error::Busy));
    assert_eq!(b.submit(OWNER, action(&row)), Err(Error::Stale));
    assert!(b.commit(|_, _| panic!()).is_none());
    b.clear(5);
    assert_eq!(b.status(OWNER, ticket), Err(Error::Stale));
}

#[test]
fn direct_purchase_and_wrong_side_are_ineligible() {
    let mut s = sample(false);
    let a = action(&s);
    s.mode = TradeMode::Trade;
    assert_eq!(target(&s, &a), Err(Error::Unavailable));
    s.mode = TradeMode::Barter;
    s.rows[0].location = TradeLocation::Party;
    assert_eq!(target(&s, &a), Err(Error::Stale));
    assert_eq!(target(&s, &action(&s)), Err(Error::Unavailable));
    let mut s = sample(true);
    s.rows[0].quantity = 2;
    assert_eq!(target(&s, &action(&s)), Err(Error::Unavailable));
}

#[test]
fn native_transport_bounds() {
    for (op, input, output) in [
        (sdk::INAPI_TRADE_READ, 0, TRADE_MAX_BYTES),
        (sdk::INAPI_TRADE_WATCH, 0, TradeWatch::SIZE + 1),
        (sdk::INAPI_TRADE_NEXT, TradeWatch::SIZE, TRADE_MAX_BYTES),
        (
            sdk::INAPI_TRADE_STOP,
            TradeWatch::SIZE,
            TradeWatch::SIZE + 1,
        ),
        (
            sdk::INAPI_TRADE_SUBMIT,
            TradeAction::SIZE,
            TradeTicket::SIZE + 1,
        ),
        (sdk::INAPI_TRADE_STATUS, TradeTicket::SIZE, 3),
    ] {
        let route = Query::for_request(op, input).unwrap();
        assert_eq!((route.input, route.output), (input, output));
        let mut bytes = vec![1; input];
        if op == sdk::INAPI_TRADE_SUBMIT {
            // Independent wire fixture for a trader inventory row.
            bytes[12..48].copy_from_slice(sample(false).rows[0].item.as_bytes());
            bytes[input - 1] = TradeLocation::Trader as u8;
            let mut invalid = bytes.clone();
            invalid[input - 1] = TradeLocation::Party as u8;
            assert!((route.invoke)(OWNER, &invalid).is_none());
        }
        if input != 0 {
            assert!((route.invoke)(OWNER, &bytes[1..]).is_none());
        }
        for owner in ["", "wasm:example/barter:1", "native:example/barter:bad"] {
            let reply = (route.invoke)(owner, &bytes).unwrap();
            let fixed = matches!(
                op,
                sdk::INAPI_TRADE_WATCH | sdk::INAPI_TRADE_STOP | sdk::INAPI_TRADE_SUBMIT
            );
            assert_eq!(reply.len(), if fixed { output } else { 1 });
            assert_eq!(reply[0], Error::Stale as u8);
            assert!(reply[1..].iter().all(|&byte| byte == 0));
        }
    }
}
