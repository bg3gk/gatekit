//! In-memory sessions and independently compiled SDK guests. The shop's
//! namespace is absent at startup, even from the initial route table.
use super::*;
use gatekit_session::inspector::tasks::Key;

const FIRST: Key = Key {
    id: 1,
    generation: 1,
};
const SECOND: Key = Key {
    id: 1,
    generation: 3,
};
const FRESH: Key = Key {
    id: 2,
    generation: 1,
};

fn candidate() -> ScriptCandidate {
    ScriptCandidate::load(&OWNER).unwrap().unwrap()
}

#[test]
fn invalid_script_transfer_has_no_side_effects() {
    for data in [
        &[][..],
        b"wasm",
        &vec![0; gatekit_session::inspector::tasks::MAX_WASM + 1],
    ] {
        assert!(ScriptCandidate::load(data).is_err());
        assert!(ScriptCandidate::transform(data, "sample/rule").is_err());
    }
}

#[test]
#[ignore = "requires rustc with wasm32-unknown-unknown"]
fn repeated_publication_releases_the_store_slots_and_journals() -> io::Result<()> {
    let f = Fixture::without_provider(None);
    f.session.publish_script(candidate(), FIRST, None, 1)?;
    let mut current = FIRST;
    for generation in 2..=34 {
        let published = catalog(f.session).unwrap();
        assert_eq!(published.len(), 4);
        assert!(published.iter().all(|row| row.script == Some(current)));
        let previous = f.operation(supply::OPERATION);
        assert_eq!(f.write(12), 12);
        let (store, slot, journal) = {
            let (Endpoint::Script(owner), event) = lookup(f.session, &SUPPLIED.schema()).unwrap()
            else {
                panic!("Expected a Console owner");
            };
            (
                Arc::downgrade(&owner),
                Arc::downgrade(&event),
                Arc::downgrade(event.journal.as_ref().unwrap()),
            )
        };
        if generation <= 33 {
            let next = Key {
                generation,
                ..current
            };
            f.session
                .publish_script(candidate(), next, Some(current), 1)?;
            current = next;
        } else {
            f.session.scripts.cancel(current)?;
        }
        assert!(store.upgrade().is_none());
        assert!(slot.upgrade().is_none());
        assert!(journal.upgrade().is_none());
        assert_eq!(supply(&f, &previous, 12), Err(Error::Stale));
    }
    assert!(catalog(f.session).unwrap().is_empty());
    Ok(())
}

#[test]
#[ignore = "requires rustc with wasm32-unknown-unknown"]
fn late_binding_keeps_a_whole_action_admitted_including_transform() -> io::Result<()> {
    let client = compile("script_client")?;
    assert!(
        ScriptCandidate::load(&client).is_err(),
        "Console providers cannot import peers"
    );
    let f = Fixture::without_provider(Some(&client));
    let request = f.operation("sample/a/order");
    assert_eq!(supply(&f, &request, 0), Err(Error::Unavailable));
    assert!(lookup(f.session, &STOCK.schema()).is_err());
    // No subscriber is necessary. The peer can use the very same token.
    assert_eq!(candidate().owner(), "sample/shop");
    f.session.publish_script(candidate(), FIRST, None, 1)?;
    assert_eq!(supply(&f, &request, 0), Ok(12));
    initialize(f.second, join::<8>)?;
    REPLACE_DURING_PROPOSAL.replace(Some(candidate()));
    assert_eq!(supply(&f, &request, 0), Ok(20));
    assert!(REPLACE_DURING_PROPOSAL.take().is_none());
    let score = f.operation(stock::OPERATION);
    assert_eq!(f.execute(&score, Some(f.second)), Ok(20));
    let mut wrong = score.clone();
    wrong.schema.response[0].scalar = "u32".into();
    assert_eq!(score.schema.response_size(), wrong.schema.response_size());
    assert_eq!(f.execute(&wrong, Some(f.second)), Err(Error::Invalid));
    f.session.scripts.cancel(FIRST)?;
    assert_eq!(f.execute(&score, Some(f.second)), Err(Error::Stale));
    assert_eq!(supply(&f, &request, 0), Err(Error::Unavailable));
    f.session.publish_script(candidate(), FRESH, None, 1)?;
    assert_eq!(f.execute(&score, None), Err(Error::Stale));
    assert_eq!(supply(&f, &request, 0), Ok(8));
    f.session.scripts.cancel(FRESH)?;
    Ok(())
}

#[test]
#[ignore = "requires rustc with wasm32-unknown-unknown"]
fn replacement_is_atomic_and_closes_only_superseded_readers() -> io::Result<()> {
    let installed = Fixture::new();
    assert!(
        installed
            .session
            .publish_script(candidate(), FIRST, None, 1)
            .is_err()
    );
    let f = Fixture::without_provider(Some(&READER));
    assert!(
        f.session
            .publish_script(candidate(), FIRST, None, 2)
            .is_err()
    );
    f.session.publish_script(candidate(), FIRST, None, 1)?;
    let old = catalog(f.session).unwrap();
    let event = f.follow(QUERY);
    f.follow(WATCH);
    assert_eq!(f.write(12), 12);
    f.dispatch();
    assert!(
        f.session
            .publish_script(candidate(), FRESH, None, 1)
            .is_err()
    );
    let incompatible = ScriptCandidate::load(&compile("alternate")?)
        .unwrap()
        .unwrap();
    let error = f
        .session
        .publish_script(
            incompatible,
            Key {
                generation: 2,
                ..FIRST
            },
            Some(FIRST),
            1,
        )
        .unwrap_err();
    assert!(error.to_string().contains("schema changed"));
    assert_eq!(catalog(f.session).unwrap(), old);
    assert_eq!(f.write(12), 24);
    f.dispatch();
    let read = f.follow(STATUS);
    assert_eq!((read.facts, read.entries, read.fresh), (2, 1, 24));
    // The failed preparation consumed an issued generation number.
    f.session
        .publish_script(candidate(), SECOND, Some(FIRST), 1)?;
    assert!(f.session.scripts.cancel(FIRST).is_err());
    assert!(!f.session.script_active(FIRST) && f.session.script_active(SECOND));
    f.dispatch();
    let ended = f.follow(STATUS);
    assert_eq!((ended.error, ended.drops), (Error::Stale as u8, 2));
    let next = f.follow(WATCH);
    assert_ne!(next.token, event.token);
    assert_eq!((next.initial, next.position), (0, 0));
    f.session.scripts.cancel(SECOND)?;
    f.dispatch();
    assert_eq!(f.follow(STATUS).drops, 3);
    f.session.publish_script(candidate(), FRESH, None, 1)?;
    f.follow(EVENTS);
    f.session.leave(1)?;
    assert!(!f.session.script_active(FRESH));
    f.session.enter(2, Role::Host, None, vec![])?;
    assert!(lookup(f.session, &SUPPLIED.schema()).is_err());
    Ok(())
}

#[test]
#[ignore = "requires rustc with wasm32-unknown-unknown"]
fn a_fault_never_publishes_a_partial_fact_or_reserves_the_namespace() -> io::Result<()> {
    let f = Fixture::without_provider(Some(&READER));
    for (id, amount, expected) in [
        (1, -1, Error::Unavailable),
        (2, -2, Error::Unavailable),
        (3, -3, Error::Invalid),
        (4, 12, Error::Capacity),
    ] {
        let key = Key { id, generation: 1 };
        f.session.publish_script(candidate(), key, None, 1)?;
        let action = f.operation(supply::OPERATION);
        let previous = f.follow(EVENTS);
        let event = lookup(f.session, &SUPPLIED.schema()).unwrap().1;
        if expected == Error::Capacity {
            event
                .access(f.session, 1, |journal| {
                    journal.exhaust();
                    Ok(())
                })
                .unwrap();
        }
        assert_eq!(supply(&f, &action, amount), Err(expected));
        if amount == -2 {
            assert_eq!(metrics().last_trap, Some(wasmi::TrapCode::OutOfFuel));
        }
        assert!(!f.session.script_active(key));
        assert_eq!(event.access(f.session, 1, |_| Ok(())), Err(Error::Stale));
        assert_eq!(supply(&f, &action, 12), Err(Error::Stale));
        f.dispatch();
        let ended = f.follow(STATUS);
        assert_eq!(
            (ended.error, ended.drops, ended.facts),
            (Error::Stale as u8, previous.drops + 1, 0)
        );
    }
    Ok(())
}
