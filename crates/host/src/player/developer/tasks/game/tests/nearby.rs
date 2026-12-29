//! Exercise the catalog script under the same per-poll limits as a live task.
use super::*;
use sdk::inapi::{
    CONTAINER, Found, INAPI_OPEN_WAIT, MAX_ROWS, Nearby, OPEN_CONFIRMED, OPEN_WITH, OpenKey,
    OpenRequest, OpenStatus, OpenTicket, Position, UNKNOWN, YES, encode_nearby,
};

#[test]
#[ignore = "requires GATEKIT_CELL_LIB and the pinned Rust wasm32 target"]
fn catalog_open_checks_unique_container_before_reserving() {
    let code = catalog::compile_example(OPEN_WITH);
    let uuid = 0xa0a59732eb0c489ca8cb488ab858de28_u128.to_be_bytes();
    for (count, matches) in [(11, 0), (11, 2), (11, 1), (32, 1), (128, 1), (MAX_ROWS, 1)] {
        let mut guest = wasm::Task::load(&code).unwrap();
        let selected = Controlled {
            world: HERO.world,
            player: 1,
            uuid: HERO.uuid,
            instance: HERO.instance,
            revision: 1,
            age_micros: 0,
        };
        let point = Position {
            x: 1.,
            y: 2.,
            z: 3.,
            revision: 2,
            age_micros: 0,
        };
        let nearby = Nearby {
            world: HERO.world,
            revision: 3,
            age_micros: 1,
            rows: (0..count)
                .map(|i| Found {
                    kind: CONTAINER,
                    instance: u64::MAX - i as u64,
                    uuid: if i >= count - matches {
                        uuid
                    } else {
                        [255; 16]
                    },
                    x: 1.,
                    y: 2.,
                    z: 3.,
                })
                .collect(),
        };
        let chest = nearby.rows[count - 1].target(HERO.world);
        let mut poll = |row: Resume| {
            let input = row.bytes();
            let before = wasm::metrics();
            let out = guest.poll(&input);
            println!(
                "rows={count} bytes={} fuel={}",
                input.len(),
                wasm::metrics().fuel - before.fuel
            );
            serde_json::from_slice::<Step>(&out.unwrap()).unwrap()
        };
        for (row, key) in [
            (
                Resume::Event(json!({"event":"Start"})),
                sdk::INAPI_PARTY_CONTROLLED,
            ),
            (
                reply(sdk::INAPI_PARTY_CONTROLLED, encode(Ok(selected))),
                sdk::INAPI_CHARACTER_POSITION,
            ),
            (
                reply(sdk::INAPI_CHARACTER_POSITION, encode(Ok(point))),
                sdk::INAPI_WORLD_NEARBY,
            ),
        ] {
            assert!(matches!(poll(row), Step::Inapi{args:(op,_),..} if op==key));
        }
        let next = poll(reply(sdk::INAPI_WORLD_NEARBY, encode_nearby(Ok(nearby))));
        match matches {
            0 => assert!(matches!(next, Step::Error{output} if output=="Container not found")),
            2 => assert!(matches!(next, Step::Error{output} if output=="Ambiguous container")),
            _ => {
                assert!(
                    matches!(next, Step::Inapi { args: (sdk::INAPI_OPEN_KEY, input), .. } if input.is_empty())
                );
                complete(poll, chest);
            }
        }
    }
}

// All deliveries are synthetic. Verify the exact request and each emitted
// receipt before supplying the next reply, including integer values above 2^53.
fn complete(mut poll: impl FnMut(Resume) -> Step, chest: Target) {
    let key = OpenKey {
        world: HERO.world,
        session: u64::MAX,
        id: (1 << 54) + 1,
    };
    let Step::Inapi {
        args: (sdk::INAPI_CHARACTER_OPEN_WITH, request),
        output,
    } = poll(reply(sdk::INAPI_OPEN_KEY, encode(Ok(key))))
    else {
        panic!("expected keyed request")
    };
    let choice = OpenRequest {
        actor: HERO,
        player: 1,
        container: chest,
    };
    assert_eq!(OpenRequest::decode_with(&request), Some((choice, key)));
    assert!(output.contains(&format!("{key:?}")));
    assert!(output.contains(&HERO.instance.to_string()));
    assert!(output.contains(&chest.instance.to_string()));

    let ticket = OpenTicket {
        world: HERO.world,
        id: key.id + 1,
    };
    let Step::Inapi {
        args: (INAPI_OPEN_WAIT, input),
        output,
    } = poll(reply(sdk::INAPI_CHARACTER_OPEN_WITH, encode(Ok(ticket))))
    else {
        panic!("expected wait")
    };
    assert_eq!(OpenTicket::decode(&input), Some(ticket));
    assert_eq!(output, format!("{ticket:?}"));

    let status = OpenStatus {
        state: OPEN_CONFIRMED,
        dispatched: 1,
        answer: YES,
        world_seen: 1,
        ui_seen: 1,
        world_now: UNKNOWN,
        ui_now: UNKNOWN,
        reason: 0,
        dispatch_micros: 2,
        ui_micros: 7,
        answer_micros: 11,
        world_micros: 13,
        world_sample_micros: 0,
        ui_sample_micros: 0,
    };
    let Step::Done { output } = poll(reply(INAPI_OPEN_WAIT, encode(Ok(status)))) else {
        panic!("unexpected request after completion")
    };
    assert_eq!(output, format!("Confirmed {status:?}"));
}
