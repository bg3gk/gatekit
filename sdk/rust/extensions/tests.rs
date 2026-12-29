use super::*;

crate::service! {
    pub mod reserve {
        operation: "sample/shop/reserve", generation: 5,
        side: "client", phase: "action", description: "Reserve an item.",
        request Input { sku: [u32; 1], key: u64 },
        response Receipt { ticket: u64 },
    }
}

crate::service! {
    pub mod discount {
        operation: "sample/shop/discount", generation: 1,
        side: "client", phase: "transform", description: "Adjust the discount in copper pieces.",
        request Price { sku: u64, original: i32, tax: u8 },
        response Offer { kind: u8, value: i32 },
    }
}

const RESERVE: Contract<reserve::Input, reserve::Receipt> =
    crate::extension!(reserve, Fair, r#"{"sku":[1],"key":"9007199254740993"}"#);

crate::service! {
    pub mod remaining {
        operation: "sample/shop/remaining", generation: 2,
        side: "client", phase: "query", description: "Count units by item.",
        request Item { sku: [u32; 1] }, response Quantity { units: i64 },
    }
}

crate::service! {
    pub mod sale {
        operation: "sample/shop/sale", generation: 5,
        side: "client", phase: "event", description: "A completed sale.",
        request Item { sku: [u32; 1] }, response Sale { quantity: u32 },
    }
}

const SALE: Contract<sale::Item, sale::Sale> = crate::extension!(sale, Fair, r#"{"sku":[1]}"#);
const REMAINING: Contract<remaining::Item, remaining::Quantity> =
    crate::extension!(remaining, Fair, r#"{"sku":[1]}"#);
const DISCOUNT: Contract<discount::Price, discount::Offer> = crate::extension!(
    discount,
    Cheat,
    r#"{"sku":"1","original":12,"tax":1}"#,
    cancel
);

#[test]
fn lookup_and_invocation_carry_the_same_exact_schema() {
    let expected = RESERVE.schema();
    assert_eq!(crate::export_service!(reserve).0, RESERVE.service);
    let world = (1u64 << 53) + 1;
    let request = reserve::Input {
        sku: [u32::MAX],
        key: world + 1,
    };
    let data = RESERVE.native_request(Some(world), Some(request)).unwrap();
    let mut input = data.as_slice();
    assert_eq!(wire::id(&mut input), Some(world));
    let lookup = RESERVE.native_request(None, None).unwrap();
    assert!(input.starts_with(&lookup));
    assert_eq!(Schema::decode(&mut input), Some(expected.clone()));
    assert_eq!(reserve::Input::decode(input), Some(request));
    let mut record = [0; reserve::Input::SIZE];
    request.encode(&mut record).unwrap();
    assert_eq!(input, record);
    assert_eq!(expected.response_size(), 8);
    for n in 0..lookup.len() {
        assert!(Schema::decode(&mut &lookup[..n]).is_none());
    }
    for change in 0..4 {
        let mut different = expected.clone();
        match change {
            0 => different.request[0].array = false,
            1 => different.request[1].scalar = "i64".into(),
            2 => different.request.swap(0, 1),
            _ => different.fair = false,
        }
        assert_eq!(different.request_size(), expected.request_size());
        assert_ne!(different.encode().unwrap(), lookup);
        assert_ne!(different, expected);
    }
}

#[test]
fn fact_and_state_envelopes_follow_the_exported_key_layout() {
    assert_eq!(crate::export_service!(sale).0, SALE.service);
    assert_eq!(crate::export_service!(remaining).0, REMAINING.service);
    let key = sale::Item { sku: [u32::MAX] };
    let query = remaining::Item { sku: key.sku };
    let mut bytes = [0; sale::Item::SIZE];
    key.encode(&mut bytes).unwrap();
    assert_eq!(remaining::Item::decode(&bytes), Some(query));
    query.encode(&mut bytes).unwrap();
    assert_eq!(sale::Item::decode(&bytes), Some(key));
    let sale = sale::Sale { quantity: 5 };
    let stock = remaining::Quantity { units: i64::MIN };
    let schema = SALE.with_query(REMAINING).schema();
    let mut request = SALE.encode_request(&schema, None, Some(key)).unwrap();
    abi::append(&mut request, sale).unwrap();
    abi::append(&mut request, stock).unwrap();
    let mut payload = request.as_slice();
    assert_eq!(Schema::decode(&mut payload), Some(schema));
    assert_eq!(payload.split_off(..bytes.len()).unwrap(), bytes);
    let mut quantity = [0; sale::Sale::SIZE];
    sale.encode(&mut quantity).unwrap();
    assert_eq!(sale::Sale::decode(&quantity), Some(sale));
    assert_eq!(payload.split_off(..quantity.len()).unwrap(), quantity);
    let mut state = [0; remaining::Quantity::SIZE];
    stock.encode(&mut state).unwrap();
    assert_eq!(payload, state);
}

#[test]
fn watch_requires_one_matching_query_and_preserves_independent_generations() {
    let independent = SALE.schema();
    let linked = SALE.with_query(REMAINING).schema();
    for schema in [&independent, &linked] {
        let mut bytes = schema.encode().unwrap();
        bytes.extend([1, 2, 3]);
        let mut input = bytes.as_slice();
        assert_eq!(Schema::decode(&mut input).as_ref(), Some(schema));
        assert_eq!(input, [1, 2, 3]);
    }
    assert_eq!(linked.query.as_deref(), Some(&REMAINING.schema()));
    assert_ne!(linked.encode(), independent.encode());
    for change in 0..7 {
        let mut different = linked.clone();
        let query = different.query.as_mut().unwrap();
        match change {
            0 => query.operation = "other/shop/remaining".into(),
            1 => query.operation = independent.operation.clone(),
            2 => query.request[0].array = false,
            3 => query.phase = "action".into(),
            4 => query.query = linked.query.clone(),
            5 => different.phase = "query".into(),
            _ => different.cancel = true,
        }
        assert!(different.encode().is_none());
    }
    // Splicing two valid envelopes cannot introduce a second level.
    let mut malformed = independent.encode().unwrap();
    malformed.extend(linked.encode().unwrap());
    let len = malformed.len() as u16;
    malformed[..2].copy_from_slice(&len.to_le_bytes());
    assert!(Schema::decode(&mut malformed.as_slice()).is_none());
}

#[test]
fn malformed_contracts_never_reach_the_exchange() {
    let mut schema = RESERVE.schema();
    for bad in ["unqualified", "another/reserve", "sample/shop/\nreserve"] {
        schema.operation = bad.to_owned();
        assert!(schema.encode().is_none());
    }
    for bad in ["", "  ", "first\0second", "before\rafter"] {
        let mut schema = RESERVE.schema();
        schema.description = bad.to_owned();
        assert!(schema.encode().is_none());
    }
    for change in 0..8 {
        let mut schema = DISCOUNT.schema();
        match change {
            0 => schema.response.swap(0, 1),
            1 => schema.request[1].scalar = "u32".into(),
            2 => schema.request[0].scalar = "f32".into(),
            3 => schema.request[0].count = 0,
            4 => schema.request[0].name = "tax".into(),
            5 => schema.request[0].count = usize::MAX,
            6 => schema.description = "a".repeat(MAX_SCHEMA),
            _ => schema.generation = 0,
        }
        assert!(schema.encode().is_none());
    }
    let wrong =
        Contract::<reserve::Input, reserve::Receipt>::__new(discount::SERVICE, false, "{}", false);
    assert_eq!(wrong.native_request(None, None), Err(Error::Invalid));
    let mut data = RESERVE.schema().encode().unwrap();
    let i = data.windows(6).position(|w| w == b"action").unwrap();
    data[i + 6] = 2; // noncanonical boolean
    assert!(Schema::decode(&mut data.as_slice()).is_none());
}

#[test]
fn the_callback_consumes_one_complete_input_and_keeps_the_caller() {
    fn reserve_item(call: Call, input: reserve::Input) -> Result<reserve::Receipt, Error> {
        assert_eq!(call.caller, "sample/customer");
        assert_eq!(call.id, u64::MAX);
        assert_eq!(call.world, (1 << 53) + 1);
        match input.sku {
            [1] => Ok(reserve::Receipt { ticket: input.key }),
            [2] => Err(Error::Stale),
            _ => panic!("fault in provider"),
        }
    }
    let handler = crate::extension_handler!(reserve, reserve_item);
    let mut data = Call {
        id: u64::MAX,
        world: (1 << 53) + 1,
        caller: "sample/customer".into(),
    }
    .encode()
    .unwrap();
    let at = data.len();
    data.extend(1u32.to_le_bytes());
    data.extend(u64::MAX.to_le_bytes());
    let run = |bytes: &[u8], len: usize| {
        let mut output = [0; 8];
        let code =
            unsafe { (handler.entry)(bytes.as_ptr(), bytes.len(), output.as_mut_ptr(), len) };
        (code, u64::from_le_bytes(output))
    };
    assert_eq!(run(&data, 8), (0, u64::MAX));
    let mut receipt = [0; reserve::Receipt::SIZE];
    reserve::Receipt { ticket: u64::MAX }
        .encode(&mut receipt)
        .unwrap();
    assert_eq!(
        reserve::Receipt::decode(&receipt).unwrap().ticket,
        run(&data, 8).1
    );
    for n in 0..data.len() {
        assert_eq!(run(&data[..n], 8), (Error::Invalid as i32, 0));
    }
    assert_eq!(run(&data, 7), (Error::Invalid as i32, 0));
    data[at] = 2;
    assert_eq!(run(&data, 8), (Error::Stale as i32, 0));
    data[at] = 3;
    assert_eq!(run(&data, 8), (Error::Unavailable as i32, 0));
    data[..8].fill(0);
    assert_eq!(run(&data, 8), (Error::Invalid as i32, 0));
}

#[test]
fn decisions_preserve_owners_extremes_and_faults() {
    assert_eq!(
        crate::import_service!(discount, "Discount").0,
        DISCOUNT.service
    );
    let bytes = DISCOUNT
        .native_request(
            None,
            Some(discount::Price {
                sku: u64::MAX,
                original: i32::MIN,
                tax: 1,
            }),
        )
        .unwrap();
    let mut input = bytes.as_slice();
    let point = Schema::decode(&mut input).unwrap();
    assert!(point.cancel && !point.fair);
    assert_eq!(point.original(input), Some(i32::MIN));
    let mut record = [0; discount::Price::SIZE];
    discount::Price::decode(input)
        .unwrap()
        .encode(&mut record)
        .unwrap();
    assert_eq!(input, record);
    let replacement = discount::Offer {
        kind: 1,
        value: i32::MAX,
    };
    let mut reply = [0; discount::Offer::SIZE];
    replacement.encode(&mut reply).unwrap();
    assert_eq!(discount::Offer::decode(&reply), Some(replacement));
    assert_eq!(Proposal::decode(&reply), Proposal::Replace(i32::MAX));
    assert_eq!(point.original(&input[1..]), None);
    let proposals = (0..MAX_PROPOSALS)
        .map(|n| Contribution {
            owner: format!("{}/m{n:02}", "a".repeat(124)),
            token: u64::MAX - n as u64,
            proposal: [
                Proposal::Abstain,
                Proposal::Cancel,
                Proposal::Replace(i32::MAX),
                Proposal::Invalid,
            ][n % 4],
        })
        .collect();
    let mut decision = Decision {
        original: i32::MIN,
        value: i32::MIN,
        reason: Reason::Invalid,
        proposals,
    };
    let mut bytes = decision.encode().unwrap();
    assert!(bytes.len() <= MAX_DECISION);
    assert_eq!(Decision::decode(&bytes), Some(decision.clone()));
    bytes[4] ^= 1;
    assert_eq!(Decision::decode(&bytes), None);
    bytes[4] ^= 1;
    for n in [0, 1, 8, 9, 10, 137, bytes.len() - 1] {
        assert_eq!(Decision::decode(&bytes[..n]), None);
    }
    bytes.push(0);
    assert_eq!(Decision::decode(&bytes), None);
    bytes.pop();
    *bytes.last_mut().unwrap() = 1;
    assert_eq!(Decision::decode(&bytes), None);
    decision.proposals.push(decision.proposals[0].clone());
    assert!(decision.encode().is_none());
    for data in [
        &[0, 1, 0, 0, 0][..],
        &[2, 0, 0, 0, 1],
        &[3, 0, 0, 0, 0],
        &[1, 0, 0, 0],
    ] {
        assert_eq!(Proposal::decode(data), Proposal::Invalid);
    }
}
