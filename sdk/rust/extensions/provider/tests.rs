use super::*;
use crate::extensions::{Contract, Reason, Watched};

crate::service! {
    pub mod inventory {
        operation: "sample/store/inventory", generation: 1,
        side: "client", phase: "query", description: "Read the count.",
        request Id { id: u8 }, response Count { units: i32 },
    }
}

crate::service! {
    pub mod restock {
        operation: "sample/store/restock", generation: 1,
        side: "client", phase: "action", description: "Change the count.",
        request Add { n: i32 }, response Updated { total: i32 },
    }
}

crate::service! {
    pub mod shipment {
        operation: "sample/store/shipment", generation: 1,
        side: "client", phase: "event", description: "A shipment arrived.",
        request Id { id: u8 }, response Arrival { units: i32 },
    }
}

const INVENTORY: Contract<inventory::Id, inventory::Count> =
    crate::extension!(inventory, Fair, r#"{"id":1}"#);
const RESTOCK: Contract<restock::Add, restock::Updated> =
    crate::extension!(restock, Cheat, r#"{"n":1}"#);
const SHIPMENT: Contract<shipment::Id, shipment::Arrival> =
    crate::extension!(shipment, Fair, r#"{"id":1}"#);

fn shop() -> Provider<i32> {
    let mut provider = Provider::new(|_| 0i32);
    provider.query(INVENTORY, |value, _, _| {
        Ok(inventory::Count { units: *value })
    });
    provider.watched(SHIPMENT.with_query(INVENTORY));
    provider.action(RESTOCK, |value, _, add| {
        let total = value.checked_add(add.n).ok_or(Error::Capacity)?;
        let fact = SHIPMENT.with_query(INVENTORY).stage(
            shipment::Id { id: 1 },
            shipment::Arrival { units: add.n },
            inventory::Count { units: total },
        )?;
        *value = total;
        Ok((restock::Updated { total }, Some(fact)))
    });
    provider
}

fn call() -> Call {
    Call {
        world: (1 << 53) + 1,
        id: u64::MAX,
        caller: "sample/client".into(),
    }
}

#[test]
fn interrupted_starts_expire_while_detached_peer_calls_remain_cancellable() {
    use crate::extensions::consumer::{cancel, resume};
    use std::cell::Cell;
    thread_local! {
        static DROPS: Cell<i32> = const { Cell::new(0) };
    }
    struct Guard;
    impl Drop for Guard {
        fn drop(&mut self) {
            DROPS.set(DROPS.get() + 1);
        }
    }
    let mut guest = Provider::new(|_| ());
    guest.query(INVENTORY, |_, _, _| {
        Ok(inventory::Count { units: DROPS.get() })
    });
    guest.listener(RESTOCK, |_, input, ready| async move {
        if input.n == 3 {
            cancel(1).await?;
            return Ok(restock::Updated { total: DROPS.get() });
        }
        let _guard = Guard;
        if input.n == 1 {
            let mut events = SHIPMENT.listen(shipment::Id { id: 1 }).await?;
            ready.started(restock::Updated { total: 0 })?;
            events.next().await?;
        }
        let count = INVENTORY.request(inventory::Id { id: 1 }).await?;
        Ok(restock::Updated { total: count.units })
    });
    let id = |id| Call { id, ..call() };
    let start =
        |task, mode: i32| encode_call(1, &id(task), None, &mode.to_le_bytes(), None).unwrap();
    let reply = |task, bytes| resume(1, &id(task), Ok(bytes)).unwrap();
    let handle = [8u64.to_le_bytes(), call().world.to_le_bytes()].concat();
    guest.process(&start(1, 1)).unwrap();
    guest.process(&reply(1, handle.clone())).unwrap();
    guest.process(&reply(1, vec![0; 16])).unwrap();

    // Host cannot return the peer's synchronous response before the
    // next dispatch. That dispatch instead delivers a parked listener.
    guest.process(&start(2, 2)).unwrap();
    guest.process(&reply(2, handle.clone())).unwrap();
    let mut row = [1u64.to_le_bytes(), 9u64.to_le_bytes()].concat();
    row.extend(12i32.to_le_bytes());
    guest.process(&reply(1, row)).unwrap();
    assert_eq!(DROPS.get(), 1);
    guest.process(&reply(1, handle.clone())).unwrap();

    // A fresh query expires another interrupted start, leaving the
    // deferred query from listener 1 alive until explicit cancellation.
    guest.process(&start(3, 2)).unwrap();
    guest.process(&reply(3, handle)).unwrap();
    let status = encode_call(0, &id(4), None, &[1], None).unwrap();
    assert_eq!(guest.process(&status).unwrap(), [0, 2, 0, 0, 0]);
    let cancel = guest.process(&start(5, 3)).unwrap();
    assert_eq!(
        decode_reply(&[RESTOCK.schema()], 0, &cancel),
        Some(Reply::Cancel(1))
    );
    assert_eq!(
        guest.process(&reply(5, Vec::new())).unwrap(),
        [0, 3, 0, 0, 0]
    );
    for task in 1..=3 {
        assert!(guest.process(&reply(task, vec![0; 4])).is_none());
    }
    assert_eq!(DROPS.get(), 3);
}

#[test]
fn a_rejected_first_park_and_an_accepted_first_wake_can_report_the_same_error() {
    use crate::extensions::consumer::{reject_park, resume};
    let mut guest = Provider::new(|_| ());
    guest.listener(RESTOCK, |_, _, ready| async move {
        let mut events = SHIPMENT.listen(shipment::Id { id: 1 }).await?;
        ready.started(restock::Updated { total: 0 })?;
        assert_eq!(events.next().await, Err(Error::Stale));
        let count = INVENTORY.request(inventory::Id { id: 1 }).await?;
        Ok(restock::Updated { total: count.units })
    });
    guest.query(INVENTORY, |_, _, _| Ok(inventory::Count { units: 0 }));
    let handle = [9u64.to_le_bytes(), call().world.to_le_bytes()].concat();
    let id = |id| Call { id, ..call() };
    for task in [1, 2] {
        guest
            .process(&encode_call(0, &id(task), None, &1i32.to_le_bytes(), None).unwrap())
            .unwrap();
        guest
            .process(&resume(0, &id(task), Ok(handle.clone())).unwrap())
            .unwrap();
        guest
            .process(&resume(0, &id(task), Ok(vec![0; 16])).unwrap())
            .unwrap();
        let reply = if task == 1 {
            resume(0, &id(task), Err(Error::Stale))
        } else {
            reject_park(0, &id(task), Error::Stale)
        }
        .unwrap();
        let out = guest.process(&reply).unwrap();
        assert!(matches!(
            decode_reply(&[RESTOCK.schema()], 0, &out),
            Some(Reply::Request(_))
        ));
    }
    // Host lost admission for the rejected start's follow-up query.
    // The accepted listener's query can still complete after another call.
    let query = encode_call(1, &id(3), None, &[1], None).unwrap();
    guest.process(&query).unwrap();
    assert!(
        guest
            .process(&resume(0, &id(2), Ok(handle.clone())).unwrap())
            .is_none()
    );
    assert!(
        guest
            .process(&reject_park(0, &id(1), Error::Stale).unwrap())
            .is_none()
    );
    guest
        .process(&resume(0, &id(1), Ok(handle)).unwrap())
        .unwrap();
    let reply = resume(0, &id(1), Ok(7i32.to_le_bytes().to_vec())).unwrap();
    assert_eq!(guest.process(&reply).unwrap(), [0, 7, 0, 0, 0]);
}

#[test]
fn standalone_event_has_no_snapshot_and_only_an_action_can_wait() {
    use crate::extensions::consumer::resume;
    let mut guest = Provider::new(|_| ());
    guest.listener(RESTOCK, |_, _, ready| async move {
        let mut stream = SHIPMENT.listen(shipment::Id { id: 7 }).await?;
        ready.started(restock::Updated { total: 0 })?;
        let fact = stream.next().await?;
        Ok(restock::Updated {
            total: fact.value.units,
        })
    });
    let catalog = [RESTOCK.schema()];
    let start = encode_call(0, &call(), None, &3i32.to_le_bytes(), None).unwrap();
    let mut lookup = guest.process(&start).unwrap();
    let Some(Reply::Request(request)) = decode_reply(&catalog, 0, &lookup) else {
        panic!()
    };
    assert_eq!(request.schema, SHIPMENT.schema());
    assert!(request.handle.is_none());
    let handle = [7u64.to_le_bytes(), call().world.to_le_bytes()].concat();
    lookup.extend(&handle);
    lookup.push(7);
    assert!(decode_reply(&catalog, 0, &lookup).is_none());
    let reply = |bytes| resume(0, &call(), Ok(bytes)).unwrap();
    let mut open = guest.process(&reply(handle)).unwrap();
    let Some(Reply::Stream(request)) = decode_reply(&catalog, 0, &open) else {
        panic!()
    };
    assert_eq!(request.after, u64::MAX);
    assert!(!request.watch);
    assert_eq!(request.key, [7]);
    assert_eq!(request.handle, (7, call().world));
    assert_eq!(request.output, None);
    for end in 0..open.len() {
        assert!(decode_reply(&catalog, 0, &open[..end]).is_none());
    }
    assert!(decode_reply(&[INVENTORY.schema()], 0, &open).is_none());
    let flag = open.len() - 2;
    open[flag] = 1;
    assert!(decode_reply(&catalog, 0, &open).is_none());
    open[flag] = 0;
    open.extend(0i32.to_le_bytes());
    assert!(decode_reply(&catalog, 0, &open).is_none());
    let mut park = guest.process(&reply(vec![0; 16])).unwrap();
    let Some(Reply::Stream(request)) = decode_reply(&catalog, 0, &park) else {
        panic!()
    };
    assert_eq!(request.after, 0);
    assert_eq!(request.output, Some(&[0; 4][..]));
    park.pop();
    assert!(decode_reply(&catalog, 0, &park).is_none());
    let mut row = [1u64.to_le_bytes(), u64::MAX.to_le_bytes()].concat();
    row.extend(4i32.to_le_bytes());
    assert_eq!(guest.process(&reply(row)).unwrap(), [0, 4, 0, 0, 0]);
    for malformed in [
        vec![6],
        vec![6; 8],
        vec![6; 10],
        [vec![6], vec![0; 8]].concat(),
    ] {
        assert!(decode_reply(&catalog, 0, &malformed).is_none());
    }
}

#[test]
fn watch_reopens_on_gap_without_a_second_ack_or_an_invented_entry() {
    use crate::extensions::consumer::resume;
    let mut guest = Provider::new(|_| ());
    guest.listener(RESTOCK, |_, _, ready| async move {
        let stock = SHIPMENT.with_query(INVENTORY);
        let key = shipment::Id { id: 1 };
        let mut watch = stock.observe(key, |q| q.units >= 10).await?;
        ready.started(restock::Updated {
            total: watch.initial().units,
        })?;
        assert_eq!(watch.next().await, Err(Error::Changed));
        let mut fresh = stock.observe(key, |q| q.units >= 10).await?;
        assert_eq!(fresh.initial().units, 12);
        let exit = fresh.next().await?;
        assert!(!exit.entered);
        Ok(restock::Updated {
            total: exit.value.units,
        })
    });
    let catalog = [RESTOCK.schema()];
    let start = encode_call(0, &call(), None, &1i32.to_le_bytes(), None).unwrap();
    let mut out = guest.process(&start).unwrap();
    let reply = |bytes| resume(0, &call(), Ok(bytes)).unwrap();
    for (position, units) in [(0u64, 0i32), (310, 12)] {
        assert!(matches!(
            decode_reply(&catalog, 0, &out),
            Some(Reply::Request(_))
        ));
        let handle = [3u64.to_le_bytes(), call().world.to_le_bytes()].concat();
        let open = guest.process(&reply(handle)).unwrap();
        let Some(Reply::Stream(request)) = decode_reply(&catalog, 0, &open) else {
            panic!()
        };
        assert!(request.watch);
        assert_eq!(request.after, u64::MAX);
        let mut snapshot = [position.to_le_bytes(), 0u64.to_le_bytes()].concat();
        snapshot.extend(units.to_le_bytes());
        out = guest.process(&reply(snapshot)).unwrap();
        let Some(Reply::Stream(request)) = decode_reply(&catalog, 0, &out) else {
            panic!()
        };
        assert_eq!(request.after, position);
        assert_eq!(request.output.is_some(), position == 0);
        if position == 0 {
            out = guest
                .process(&resume(0, &call(), Err(Error::Changed)).unwrap())
                .unwrap();
        }
    }
    for (position, units) in [(311u64, 14i32), (312, 8)] {
        let mut row = [position.to_le_bytes(), 1u64.to_le_bytes()].concat();
        row.extend(1i32.to_le_bytes());
        row.extend(units.to_le_bytes());
        out = guest.process(&reply(row)).unwrap();
        if position == 311 {
            let Some(Reply::Stream(request)) = decode_reply(&catalog, 0, &out) else {
                panic!()
            };
            assert_eq!(request.output, None);
            assert_eq!(request.after, position);
        }
    }
    assert_eq!(out, [0, 8, 0, 0, 0]);
}

#[test]
fn relay_pins_call_identity_and_rejects_malformed_steps() {
    use crate::extensions::consumer::resume;
    let mut provider = Provider::new(|_| ());
    provider.relay(RESTOCK, |_, add| async move {
        let count = INVENTORY.request(inventory::Id { id: 1 }).await?;
        Ok(restock::Updated {
            total: count.units + add.n,
        })
    });
    let catalog = decode_catalog(&provider.process(&[]).unwrap()).unwrap();
    let start = encode_call(0, &call(), None, &12i32.to_le_bytes(), None).unwrap();
    let first = provider.process(&start).unwrap();
    let Some(Reply::Request(lookup)) = decode_reply(&catalog, 0, &first) else {
        panic!()
    };
    assert_eq!(lookup.schema, INVENTORY.schema());
    assert_eq!(lookup.handle, None);
    for end in 0..first.len() {
        assert!(decode_reply(&catalog, 0, &first[..end]).is_none());
    }
    assert!(decode_reply(&[INVENTORY.schema()], 0, &first).is_none());
    let token = u64::MAX;
    let next = resume(
        0,
        &call(),
        Ok([token.to_le_bytes(), call().world.to_le_bytes()].concat()),
    )
    .unwrap();
    let second = provider.process(&next).unwrap();
    let Some(Reply::Request(invoke)) = decode_reply(&catalog, 0, &second) else {
        panic!()
    };
    assert_eq!(invoke.handle, Some((token, call().world)));
    assert_eq!(invoke.input, [1]);
    let mut extra = second;
    extra.push(0);
    assert!(decode_reply(&catalog, 0, &extra).is_none());
    let done = resume(0, &call(), Ok(3i32.to_le_bytes().to_vec())).unwrap();
    assert_eq!(provider.process(&done), Some(vec![0, 15, 0, 0, 0]));
    assert!(provider.process(&done).is_none());
    assert_eq!(provider.process(&start), Some(first.clone()));
    let rejected = resume(0, &call(), Err(Error::Unavailable)).unwrap();
    assert_eq!(
        provider.process(&rejected),
        Some(vec![2, Error::Unavailable as u8])
    );
    assert_eq!(provider.process(&start), Some(first));
    let changed = Call { id: 1, ..call() };
    assert!(
        provider
            .process(&resume(0, &changed, Err(Error::Stale)).unwrap())
            .is_none()
    );
}

#[test]
fn long_owners_keep_package_rules_and_control_characters_are_rejected() {
    let longest = format!("a/{}01", "x-".repeat(62));
    assert_eq!(longest.len(), 128);
    assert!(crate::valid_package_id(&longest));
    assert!(!crate::valid_package_id(&(longest + "x")));
    for invalid in [
        "a/-b", "a/b-", "a/b--c", "a/0b", "a/B", "a/b_c", "a/café", "a/com1", "nul/x", "a/b/c",
        "a/", "/a",
    ] {
        assert!(!crate::valid_package_id(invalid), "{invalid}");
    }
    for caller in ["a\0b", "a\u{7f}b", "a\u{80}b", "a\u{9f}b", "\u{2003}"] {
        assert!(
            Call {
                caller: caller.into(),
                ..call()
            }
            .encode()
            .is_none()
        );
    }
    let unicode = Call {
        caller: "旅人".into(),
        ..call()
    };
    let encoded = unicode.encode().unwrap();
    assert_eq!(Call::decode(&mut encoded.as_slice()), Some(unicode));
}

#[test]
fn package_markers_and_wire_records_match_the_catalog() {
    let catalog = decode_catalog(&shop().process(&[]).unwrap()).unwrap();
    macro_rules! check {
        ($op:ident, $i:expr) => {{
            let schema = &catalog[$i];
            assert_eq!(
                $op::KEY,
                format!("{}\t{}", schema.operation, schema.generation)
            );
            let mut input = vec![1; schema.request_size()];
            let mut output = vec![2; schema.response_size()];
            let request = $op::__Input::decode(&input).unwrap();
            let reply = $op::__Output::decode(&output).unwrap();
            input.fill(0);
            output.fill(0);
            request.encode(&mut input).unwrap();
            reply.encode(&mut output).unwrap();
            assert_eq!(input, vec![1; schema.request_size()]);
            assert_eq!(output, vec![2; schema.response_size()]);
        }};
    }
    check!(inventory, 0);
    check!(shipment, 1);
    check!(restock, 2);
}

#[test]
fn staged_events_require_the_whole_registered_declaration() {
    let send =
        |event: Watched<shipment::Id, shipment::Arrival, inventory::Id, inventory::Count>| {
            let mut provider = Provider::new(|_| ());
            provider.watched(event);
            provider.action(RESTOCK, |_, _, add| {
                let fact = SHIPMENT.with_query(INVENTORY).stage(
                    shipment::Id { id: 1 },
                    shipment::Arrival { units: add.n },
                    inventory::Count { units: add.n },
                )?;
                Ok((restock::Updated { total: add.n }, Some(fact)))
            });
            let request = encode_call(1, &call(), None, &1i32.to_le_bytes(), None).unwrap();
            provider.process(&request)
        };
    assert!(send(SHIPMENT.with_query(INVENTORY)).is_some());
    let other = crate::extension!(shipment, Cheat, r#"{"id":1}"#);
    assert!(send(other.with_query(INVENTORY)).is_none());
    let other = crate::extension!(inventory, Fair, r#"{"id":2}"#);
    assert!(send(SHIPMENT.with_query(other)).is_none());
}

#[test]
fn catalog_requires_unique_operations_and_complete_matching_links() {
    let catalog = shop().process(&[]).unwrap();
    let schemas = decode_catalog(&catalog).unwrap();
    assert_eq!(
        schemas,
        [
            INVENTORY.schema(),
            SHIPMENT.with_query(INVENTORY).schema(),
            RESTOCK.schema()
        ]
    );
    assert!(decode_catalog(&[]).is_none());
    assert!(decode_catalog(&[0; WASM_SCRATCH_BYTES + 1]).is_none());
    assert!(decode_catalog(&catalog[..catalog.len() - 1]).is_none());
    assert!(decode_catalog(&catalog.repeat(2)).is_none());
    let event = schemas[1].encode().unwrap();
    assert!(decode_catalog(&event).is_none());
    let mut query = INVENTORY.schema();
    query.response[0].scalar = "u32".into();
    assert_eq!(query.response_size(), schemas[0].response_size());
    assert!(decode_catalog(&[query.encode().unwrap(), event].concat()).is_none());
}

#[test]
fn decode_requires_exact_phase_payload_and_error() {
    let mut store = shop();
    let schemas = decode_catalog(&store.process(&[]).unwrap()).unwrap();
    let encoded = encode_call(2, &call(), None, &i32::MAX.to_le_bytes(), None).unwrap();
    let mut bytes = store.process(&encoded).unwrap();
    let Reply::Done {
        output,
        event: Some((1, data)),
    } = decode_reply(&schemas, 2, &bytes).unwrap()
    else {
        panic!("expected one fact")
    };
    assert_eq!(output, i32::MAX.to_le_bytes());
    assert_eq!(data[0], 1);
    assert_eq!(&data[1..5], i32::MAX.to_le_bytes());
    assert_eq!(&data[5..], output);
    // Truncation after the response must not silently drop the event.
    for n in 0..bytes.len() {
        assert!(decode_reply(&schemas, 2, &bytes[..n]).is_none());
    }
    assert!(decode_reply(&schemas, 0, &bytes).is_none());
    assert!(decode_reply(&schemas, 1, &bytes).is_none());
    assert!(decode_reply(&schemas, 3, &bytes).is_none());
    bytes[5] = 0;
    assert!(decode_reply(&schemas, 2, &bytes).is_none());
    bytes[5] = 1;
    bytes.push(0);
    assert!(decode_reply(&schemas, 2, &bytes).is_none());
    assert!(decode_reply(&schemas, 2, &[1, 1, 0]).is_none());
    for malformed in [&[2, 0][..], &[2, 255], &[2, 1, 0], &[3]] {
        assert!(decode_reply(&schemas, 2, malformed).is_none());
    }
    let failure = store.process(&encoded).unwrap();
    assert_eq!(
        decode_reply(&schemas, 2, &failure),
        Some(Reply::Rejected(Error::Capacity))
    );
    let request = encode_call(0, &call(), None, &[1], None).unwrap();
    assert_eq!(
        &store.process(&request).unwrap()[1..],
        i32::MAX.to_le_bytes()
    );
    let new = Call {
        world: call().world + 1,
        ..call()
    };
    let request = encode_call(0, &new, None, &[1], None).unwrap();
    assert_eq!(store.process(&request).unwrap(), [0; 5]);
}

#[test]
fn malformed_input_and_unexpected_continuations_never_reach_handlers() {
    let mut store = shop();
    let mut target = Target {
        world: call().world,
        uuid: [15; 16],
        instance: u64::MAX,
    };
    let mut request = encode_call(0, &call(), Some(target), &[1], None).unwrap();
    for n in 1..request.len() {
        assert!(store.process(&request[..n]).is_none());
    }
    target.world += 1;
    assert!(encode_call(0, &call(), Some(target), &[1], None).is_none());
    assert!(encode_call(0, &call(), None, &[], None).is_none());
    assert!(encode_call(0, &call(), None, &[0; MAX_RECORD + 1], None).is_none());
    request.push(0);
    assert!(store.process(&request).is_none());
    let decision = Decision {
        original: 1,
        value: 1,
        reason: Reason::Original,
        proposals: vec![],
    };
    for (slot, data) in [(0, &[1][..]), (1, &[1]), (2, &[0; 4])] {
        let input = encode_call(slot, &call(), None, data, Some(&decision)).unwrap();
        assert!(store.process(&input).is_none());
    }
}
