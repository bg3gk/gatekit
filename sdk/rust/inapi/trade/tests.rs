use super::*;

fn page() -> Trade {
    let trader = format_uuid([2; 16]);
    let item = TradeRow {
        location: TradeLocation::Trader,
        owner: trader.clone(),
        slot: u16::MAX,
        item: format_uuid([3; 16]),
        instance: (1 << 53) + 1,
        quantity: 1,
        price: 14,
        movable: true,
    };
    Trade {
        revision: u64::MAX,
        world: 1 << 53,
        player: 1,
        mode: TradeMode::Barter,
        character: format_uuid([1; 16]),
        trader,
        party_gold: 50,
        trader_gold: 75,
        character_total: 12,
        trader_total: 0,
        rows: vec![
            TradeRow {
                location: TradeLocation::CharacterOffer,
                owner: format_uuid([4; 16]),
                item: format_uuid([5; 16]),
                instance: 1 << 53,
                price: 12,
                movable: false,
                ..item.clone()
            },
            item,
        ],
    }
}

#[test]
fn independent_quotes_totals_owners_and_exact_handles_survive_transport() {
    let mut offer = page();
    offer.rows[1].location = TradeLocation::TraderOffer;
    offer.trader_total = 14;
    let empty = Trade {
        rows: vec![],
        character_total: 0,
        ..page()
    };
    for sample in [Some(page()), Some(offer), Some(empty), None] {
        let bytes = encode_trade(Ok(sample.clone()));
        assert_eq!(wire::decode(&bytes), Ok(sample));
        for n in 0..bytes.len() {
            assert!(wire::decode(&bytes[..n]).is_err());
        }
    }
    for error in [Error::NoWorld, Error::Busy, Error::Changed, Error::Stale] {
        assert_eq!(wire::decode(&encode_trade(Err(error))), Err(error));
    }
}

#[test]
fn corrupt_or_oversized_pages_never_return_partial_rows() {
    let mut bytes = encode_trade(Ok(Some(page())));
    for offset in [22, 23, bytes.len() - 1] {
        let saved = bytes[offset];
        bytes[offset] = 0xff;
        assert_eq!(wire::decode(&bytes), Err(Error::Unavailable));
        bytes[offset] = saved;
    }
    bytes.push(0);
    assert_eq!(wire::decode(&bytes), Err(Error::Unavailable));
    let mut sample = page();
    sample.rows = (1..=512_u128)
        .map(|id| TradeRow {
            item: format_uuid(id.to_be_bytes()),
            instance: id as u64,
            slot: id as u16,
            ..sample.rows[1].clone()
        })
        .collect();
    let full = encode_trade(Ok(Some(sample.clone())));
    assert_eq!(full.len(), TRADE_MAX_BYTES);
    assert_eq!(wire::decode(&full).unwrap().unwrap(), sample);
    sample.rows.push(page().rows.pop().unwrap());
    assert_eq!(
        wire::decode(&encode_trade(Ok(Some(sample)))),
        Err(Error::Capacity)
    );
}

#[test]
fn one_item_can_appear_in_two_models_but_not_twice_in_one() {
    let mut sample = page();
    sample.rows.push(sample.rows[1].clone());
    assert_eq!(sample.validate(), Err(Error::Ambiguous));
    sample.rows[2].location = TradeLocation::TraderOffer;
    sample.rows[2].movable = false;
    sample.rows[1].movable = false;
    assert_eq!(sample.validate(), Ok(()));
    sample.rows[2].owner = sample.character.clone();
    assert_eq!(sample.validate(), Err(Error::Unavailable));
}

#[test]
fn only_single_items_on_the_trader_side_can_be_movable_in_barter() {
    let mut sample = page();
    sample.mode = TradeMode::Trade;
    assert_eq!(sample.validate(), Err(Error::Unavailable));
    sample.rows[1].movable = false;
    assert_eq!(sample.validate(), Ok(()));
    sample.mode = TradeMode::Barter;
    sample.rows[0].movable = true;
    assert_eq!(sample.validate(), Err(Error::Unavailable));
    sample.rows[0].movable = false;
    sample.rows[1].movable = true;
    sample.rows[1].price = 0;
    assert_eq!(sample.validate(), Err(Error::Unavailable));
    sample.rows[1].price = 14;
    sample.rows[1].quantity = 2;
    assert_eq!(sample.validate(), Err(Error::Unavailable));
    sample.rows[1].movable = false;
    assert_eq!(sample.validate(), Ok(()));
    sample.rows[1].quantity = 0;
    assert_eq!(sample.validate(), Err(Error::Unavailable));
}

#[test]
fn command_requires_precise_source_identity_and_direction() {
    let mut action = TradeAction {
        revision: u64::MAX,
        player: 1,
        item: format_uuid([0xab; 16]),
        instance: (1 << 53) + 1,
        location: TradeLocation::Trader,
    };
    for location in [TradeLocation::Trader, TradeLocation::TraderOffer] {
        action.location = location;
        let mut bytes = action.bytes().unwrap();
        assert_eq!(TradeAction::decode(&bytes), Some(action.clone()));
        assert_eq!(TradeAction::decode(&bytes[1..]), None);
        bytes[TradeAction::SIZE - 1] = TradeLocation::Party as u8;
        assert_eq!(TradeAction::decode(&bytes), None);
    }
    for invalid in [
        TradeAction {
            revision: 0,
            ..action.clone()
        },
        TradeAction {
            instance: 0,
            ..action.clone()
        },
        TradeAction {
            player: 0,
            ..action.clone()
        },
        TradeAction {
            location: TradeLocation::CharacterOffer,
            ..action.clone()
        },
        TradeAction {
            item: format_uuid([0; 16]),
            ..action.clone()
        },
        TradeAction {
            item: action.item.to_uppercase(),
            ..action
        },
    ] {
        assert_eq!(invalid.bytes(), Err(Error::Invalid));
    }
}

#[test]
fn dispatch_receipt_preserves_refusals_and_uncertainty() {
    use TradeStatus::*;
    for status in [Pending, Dispatched, Rejected(Error::Stale), Unknown] {
        assert_eq!(decode_status(&encode_trade_status(Ok(status))), Ok(status));
    }
    assert_eq!(decode_status(&[0, 1, 1]), Err(Error::Unavailable));
    assert_eq!(decode_status(&[0, 2, 0]), Err(Error::Unavailable));
    assert_eq!(decode_status(&[0, 4, 0]), Err(Error::Unavailable));
}
