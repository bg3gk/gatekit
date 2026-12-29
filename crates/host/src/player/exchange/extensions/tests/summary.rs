//! In-memory admissions and journal snapshots. No guest or native provider
//! needs to run during a read, even if the caller is itself a provider.
use super::*;
use sdk::inapi::{
    INSPECT_SECTIONS, SUMMARY_FIELDS, SUMMARY_SCHEMA, SUMMARY_SECTIONS, SUMMARY_VALUE,
    SectionCursor, SummaryKey, Target,
};

sdk::summary_section! {
    pub mod inventory {
        operation: "sample/shop/supplied", generation: 1, policy: Fair,
        description: "Units held by the controlled character.", response Count { units: u64 },
    }
}

const KEY: SummaryKey = SummaryKey {
    summary_world: 1,
    uuid: [7; 16],
    instance: (1 << 58) + 1,
    status: 0,
};
const HERO: Option<([u8; 16], u64)> = Some((KEY.uuid, KEY.instance));
const TARGET: Target = Target {
    world: KEY.summary_world,
    uuid: KEY.uuid,
    instance: KEY.instance,
};

#[test]
fn summary_reads_inside_a_native_action_without_reentering_the_provider() {
    fn count_units(call: Call, input: supply::Add) -> Result<supply::Receipt> {
        let frame = ACTIVE.with_borrow(Clone::clone).unwrap();
        let client = CLIENT.get().unwrap();
        // A nested invocation is forbidden. Reading previously published
        // data needs neither that invocation nor a borrow of the guest.
        let _guard = frame.provider.guest().try_lock().unwrap();
        assert!(matches!(STOCK.lookup(client), Err(Error::Busy)));
        let read = || {
            summary_sections(frame.session, call.world, HERO)
                .0
                .remove(0)
                .value
        };
        assert_eq!(read(), Err(Error::Unavailable));
        inventory::SECTION.emit_summary(
            client,
            EVENT.get(),
            sdk::inapi::Target {
                world: call.world,
                uuid: KEY.uuid,
                instance: KEY.instance,
            },
            Ok(inventory::Count {
                units: input.amount as u64,
            }),
        )?;
        let units = inventory::Count::decode(&read()?)
            .ok_or(Error::Invalid)?
            .units;
        Ok(supply::Receipt {
            quantity: units as i32,
        })
    }

    let f = Fixture::new();
    remove(f.provider, f.handle("event").token).unwrap();
    remove(f.provider, f.handle("action").token).unwrap();
    f.provider.call(0, 0, || {
        let client = CLIENT.get().unwrap();
        EVENT.set(
            inventory::SECTION
                .publish_event(client, sdk::export_service!(inventory), None)
                .unwrap(),
        );
        SUPPLY
            .publish(
                client,
                sdk::export_service!(supply),
                sdk::extension_handler!(supply, count_units),
            )
            .unwrap();
    });
    assert_eq!(f.execute(&f.handle("action"), None), Ok(12));
}

fn model() -> (Fixture, Schema, u64) {
    let f = Fixture::new();
    assert_eq!(summary_sections(f.session, 1, HERO), (vec![], None));
    remove(f.provider, f.handle("event").token).unwrap();
    let schema = inventory::SECTION.schema();
    let token = register(f.provider, Some(f.session), true, schema.clone(), None, 0).unwrap();
    (f, schema, token)
}

fn publish(f: &Fixture, schema: &Schema, token: u64, key: SummaryKey, units: u64) -> Result<()> {
    let (provider, operation) = lookup(f.session, &SUPPLY.schema())?;
    let frame = Invocation {
        session: f.session,
        provider,
        caller: None,
        operation,
        point: OnceCell::new(),
        emitted: Cell::new(false),
        call: Call {
            world: 1,
            id: 17,
            caller: "console".into(),
        },
    };
    let mut bytes = vec![0; SummaryKey::SIZE];
    key.encode(&mut bytes).unwrap();
    bytes.extend(units.to_le_bytes());
    stream::emit(&frame, schema, token, &bytes)?;
    assert_eq!(
        stream::emit(&frame, schema, token, &bytes),
        Err(Error::Conflict)
    );
    Ok(())
}

#[test]
fn summary_scopes_latest_fact_to_world_and_hero_and_preserves_all_bits() {
    let (f, schema, token) = model();
    let read = |hero| {
        let (mut rows, error) = summary_sections(f.session, f.session.extension_world(), hero);
        assert_eq!(error, None);
        assert_eq!(rows.len(), 1);
        let row = rows.pop().unwrap();
        assert_eq!((row.token, &row.schema), (token, &schema));
        (row.revision, row.value)
    };
    assert_eq!(read(HERO), (0, Err(Error::Unavailable)));
    publish(&f, &schema, token, KEY, u64::MAX).unwrap();
    assert_eq!(read(HERO), (1, Ok(u64::MAX.to_le_bytes().to_vec())));
    assert_eq!(read(None), (0, Err(Error::Unavailable)));
    for hero in [(KEY.uuid, KEY.instance + 1), ([8; 16], KEY.instance)] {
        assert_eq!(read(Some(hero)), (0, Err(Error::Stale)));
    }
    let invalid = |key| publish(&f, &schema, token, key, 0);
    assert_eq!(
        invalid(SummaryKey {
            summary_world: 2,
            ..KEY
        }),
        Err(Error::Stale)
    );
    assert_eq!(
        invalid(SummaryKey {
            uuid: [0; 16],
            ..KEY
        }),
        Err(Error::Invalid)
    );
    assert_eq!(
        invalid(SummaryKey { instance: 0, ..KEY }),
        Err(Error::Invalid)
    );
    assert_eq!(
        invalid(SummaryKey { status: 255, ..KEY }),
        Err(Error::Invalid)
    );
    assert_eq!(read(HERO), (1, Ok(u64::MAX.to_le_bytes().to_vec())));
    publish(
        &f,
        &schema,
        token,
        SummaryKey {
            status: Error::Unavailable as u8,
            ..KEY
        },
        123,
    )
    .unwrap();
    assert_eq!(read(HERO), (2, Err(Error::Unavailable)));
    publish(&f, &schema, token, KEY, 0).unwrap();
    assert_eq!(read(HERO), (3, Ok(vec![0; 8])));
    f.session.leave(1).unwrap();
    f.session.enter(2, Role::Host, None, vec![]).unwrap();
    assert_eq!(read(HERO), (0, Err(Error::Unavailable)));
}

#[test]
fn summary_rechecks_the_discovered_slot_after_replacement_and_removal() {
    let (f, schema, token) = model();
    publish(&f, &schema, token, KEY, 5).unwrap();
    let register_as =
        |ctx, schema, expected| register(ctx, Some(f.session), true, schema, None, expected);
    assert_eq!(register_as(f.first, schema.clone(), 0), Err(Error::Invalid));
    assert_eq!(
        register_as(f.provider, schema.clone(), 0),
        Err(Error::Conflict)
    );
    let mut changed = schema.clone();
    changed.response[0].scalar = "i64".into();
    assert_eq!(register_as(f.provider, changed, token), Err(Error::Invalid));
    let select = || stream::summary::select(f.session, 1);
    let before = select();
    let new = register_as(f.provider, schema.clone(), token).unwrap();
    assert_ne!(new, token);
    assert_eq!(before.sample(1, HERO).0[0].value, Err(Error::Stale));
    assert_eq!(select().sample(1, HERO).0[0].value, Err(Error::Unavailable));
    assert_eq!(publish(&f, &schema, token, KEY, 7), Err(Error::Stale));
    publish(&f, &schema, new, KEY, 8).unwrap();
    let before = select();
    remove(f.provider, new).unwrap();
    assert_eq!(before.sample(1, HERO).0[0].value, Err(Error::Stale));
    assert_eq!(select().sample(1, HERO), (vec![], None));
}

#[test]
fn summary_budgets_reject_oversize_and_keep_other_slots_readable() {
    let (f, schema, token) = model();
    let replace = |schema| register(f.provider, Some(f.session), true, schema, None, token);
    let mut oversized = schema.clone();
    oversized.response[0].array = true;
    oversized.response[0].count = SUMMARY_VALUE / 8 + 1;
    assert_eq!(replace(oversized), Err(Error::Capacity));
    let mut wide = schema.clone();
    wide.response = (0..=SUMMARY_FIELDS)
        .map(|i| Field {
            name: format!("f{i}"),
            ..schema.response[0].clone()
        })
        .collect();
    assert!(wide.encode().unwrap().len() <= SUMMARY_SCHEMA);
    assert_eq!(replace(wide), Err(Error::Capacity));
    let mut verbose = schema.clone();
    verbose.description = "x".repeat(SUMMARY_SCHEMA);
    assert_eq!(replace(verbose), Err(Error::Capacity));
    publish(&f, &schema, token, KEY, 11).unwrap();
    let mut registry = f.provider.registered.write().unwrap();
    assert_eq!(
        summary_sections(f.session, 1, HERO),
        (vec![], Some(Error::Busy))
    );
    // Model a guest export group with a manifest matching every slot.
    let mut schemas: Vec<_> = (0..=SUMMARY_SECTIONS)
        .map(|i| Schema {
            operation: format!("sample/shop/count{i:02}"),
            ..schema.clone()
        })
        .collect();
    schemas.push(SUPPLY.schema());
    let exports: Vec<_> = schemas.iter().map(contract).collect();
    registry.provided =
        guest::entries("sample/shop", &exports, &schemas, f.provider.generation()).unwrap();
    drop(registry);
    let (_, slot) = lookup(f.session, &schemas[0]).unwrap();
    let (_, ready) = lookup(f.session, &schemas[1]).unwrap();
    publish(&f, &schemas[1], ready.token, KEY, 13).unwrap();
    let busy = slot.journal.as_ref().unwrap().lock().unwrap();
    let (rows, error) = summary_sections(f.session, 1, HERO);
    assert_eq!(error, Some(Error::Capacity));
    assert_eq!(rows.len(), SUMMARY_SECTIONS);
    assert_eq!(rows[0].value, Err(Error::Busy));
    assert_eq!(rows[1].value, Ok(13_u64.to_le_bytes().to_vec()));
    assert!(rows[2..].iter().all(|s| s.value == Err(Error::Unavailable)));
    assert!(
        rows.iter()
            .zip(&schemas)
            .all(|(s, expected)| &s.schema == expected)
    );
    drop(busy);
    let selected = stream::summary::select(f.session, 1);
    guest::close(&f.provider.registered.read().unwrap());
    assert!(
        selected
            .sample(1, HERO)
            .0
            .iter()
            .all(|s| s.value == Err(Error::Stale))
    );
    assert_eq!(summary_sections(f.session, 1, HERO), (vec![], None));
}

// One owner exports several generations of an event. Deliberately register
// them in reverse order to distinguish discovery order from token order.
fn install_pages(f: &Fixture, count: u32) -> Vec<Schema> {
    let mut schemas: Vec<_> = (0..count)
        .map(|index| Schema {
            generation: u32::MAX - index,
            ..inventory::SECTION.schema()
        })
        .collect();
    schemas.push(SUPPLY.schema());
    let exports = schemas.iter().map(contract).collect::<Vec<_>>();
    let slots = guest::entries("sample/shop", &exports, &schemas, f.provider.generation()).unwrap();
    f.provider.registered.write().unwrap().provided = slots;
    schemas.pop();
    schemas.reverse();
    schemas
}

#[test]
fn inspection_visits_every_registration_once_and_keeps_values_live() {
    let f = Fixture::new();
    let read = |after| section_page(f.session, TARGET, after).unwrap();
    assert_eq!(read(None).next, None);
    assert!(read(None).sections.is_empty());
    for count in [4, 5, 6, 7] {
        let schemas = install_pages(&f, count);
        let mut after = None;
        let mut visited = Vec::new();
        loop {
            let index = visited.len();
            let schema = &schemas[index];
            let token = lookup(f.session, schema).unwrap().1.token;
            let value = (1 << 53) + index as u64;
            publish(&f, schema, token, KEY, value).unwrap();
            let page = read(after);
            assert_eq!(page.sections[0].value, Ok(value.to_le_bytes().to_vec()));
            assert_eq!(
                page.sections.len(),
                INSPECT_SECTIONS.min(schemas.len() - index)
            );
            visited.extend(page.sections.into_iter().map(|row| row.schema));
            after = page.next;
            if visited.len() == schemas.len() {
                assert_eq!(after, None);
                break;
            }
            assert_eq!(after.unwrap().offset as usize, visited.len());
        }
        assert_eq!(visited, schemas);
        let (preview, error) = summary_sections(f.session, TARGET.world, HERO);
        assert_eq!(error, (count > 4).then_some(Error::Capacity));
        assert_eq!(
            preview.into_iter().map(|r| r.schema).collect::<Vec<_>>(),
            schemas[..SUMMARY_SECTIONS]
        );
    }
}

#[test]
fn inspection_bounds_the_registry_scan_even_for_unrelated_slots() {
    let (f, _, _) = model();
    let limit = stream::summary::VISITS - f.session.extension_endpoints().len();
    let fill = |size| {
        let mut registry = f.provider.registered.write().unwrap();
        while registry.provided.len() < size {
            let op = Export {
                operation: "sample/shop/batch".into(),
                generation: registry.provided.len() as u32,
            };
            let key = Key {
                op: op.clone(),
                phase: "batch".into(),
                request: 1,
                response: 1,
            };
            assert!(registry.provided.insert(op, Slot::Batch(key)).is_none());
        }
    };
    fill(limit);
    assert_eq!(
        section_page(f.session, TARGET, None)
            .unwrap()
            .sections
            .len(),
        1
    );
    fill(limit + 1);
    assert_eq!(section_page(f.session, TARGET, None), Err(Error::Capacity));
    assert_eq!(summary_sections(f.session, TARGET.world, HERO).1, None);
    f.provider.registered.write().unwrap().provided.clear();
}

#[test]
fn inspection_rejects_changed_membership_and_never_pages_past_a_busy_registry() {
    let f = Fixture::new();
    let schemas = install_pages(&f, 5);
    let read = |after| section_page(f.session, TARGET, after);
    let next = read(None).unwrap().next.unwrap();
    let other = Target {
        instance: TARGET.instance + 1,
        ..TARGET
    };
    assert_eq!(
        section_page(f.session, other, Some(next)),
        Err(Error::Changed)
    );
    for offset in [0, 1, 6, u32::MAX - 1] {
        assert_eq!(
            read(Some(SectionCursor { offset, ..next })),
            Err(Error::Invalid)
        );
    }
    let (_, third) = lookup(f.session, &schemas[2]).unwrap();
    let lock = third.journal.as_ref().unwrap().lock().unwrap();
    assert_eq!(
        read(Some(next)).unwrap().sections[0].value,
        Err(Error::Busy)
    );
    drop(lock);
    let registry = f.provider.registered.write().unwrap();
    assert_eq!(read(Some(next)), Err(Error::Busy));
    drop(registry);
    // The replacement advertises exactly the same schemas but new tokens.
    assert_eq!(install_pages(&f, 5), schemas);
    assert_eq!(read(Some(next)), Err(Error::Changed));
    let next = read(None).unwrap().next;
    let next = read(next).unwrap().next;
    assert!(next.is_some());
    guest::close(&f.provider.registered.read().unwrap());
    assert_eq!(read(next), Err(Error::Changed));
    assert!(read(None).unwrap().sections.is_empty());
    f.session.leave(1).unwrap();
    f.session.enter(2, Role::Host, None, vec![]).unwrap();
    assert_eq!(read(next), Err(Error::Stale));
}
