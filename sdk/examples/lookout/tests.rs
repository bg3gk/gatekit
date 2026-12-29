use super::*;

#[test]
fn independent_listeners_follow_a_burst_and_cancel_by_id() {
    use gatekit_sdk::{
        extensions::{
            Call,
            consumer::resume,
            provider::{Reply, decode_catalog, decode_reply, encode_call},
        },
        inapi::Target,
        services::Record,
    };
    fn append<T: Record>(row: &mut Vec<u8>, value: T) {
        let start = row.len();
        row.resize(start + T::LAYOUT.size, 0);
        value.encode(&mut row[start..]).unwrap();
    }
    let hero = Target {
        world: 9,
        uuid: [2; 16],
        instance: 7,
    };
    let call = |id| Call {
        world: hero.world,
        id,
        caller: "sample/test".into(),
    };
    let command = |id, mode| encode_call(0, &call(id), Some(hero), &[mode], None).unwrap();
    let next = |id, bytes| resume(0, &call(id), Ok(bytes)).unwrap();
    let mut guest = publications();
    let schemas = decode_catalog(&guest.process(&[]).unwrap()).unwrap();
    let report = |guest: &mut Provider<()>| {
        let query = encode_call(1, &call(42), None, &[1], None).unwrap();
        let result = guest.process(&query).unwrap();
        let Some(Reply::Done {
            output,
            event: None,
        }) = decode_reply(&schemas, 1, &result)
        else {
            panic!()
        };
        status::Report::decode(output).unwrap()
    };
    let start = |guest: &mut Provider<()>, id, mode, position: u64, value| {
        let mut out = guest.process(&command(id, mode)).unwrap();
        if mode == 1 {
            let Some(Reply::Request(req)) = decode_reply(&schemas, 0, &out) else {
                panic!()
            };
            assert_eq!(req.schema, SCORE.schema());
            out = guest
                .process(&next(
                    id,
                    [11u64.to_le_bytes(), hero.world.to_le_bytes()].concat(),
                ))
                .unwrap();
        }
        let Some(Reply::Request(req)) = decode_reply(&schemas, 0, &out) else {
            panic!()
        };
        assert_eq!(req.schema, WRITTEN.schema());
        out = guest
            .process(&next(
                id,
                [12u64.to_le_bytes(), hero.world.to_le_bytes()].concat(),
            ))
            .unwrap();
        let Some(Reply::Stream(req)) = decode_reply(&schemas, 0, &out) else {
            panic!()
        };
        assert_eq!(req.watch, mode == 2);
        assert_eq!(req.after, u64::MAX);
        let mut row = [position.to_le_bytes(), 0u64.to_le_bytes()].concat();
        if req.watch {
            append(
                &mut row,
                score::Score {
                    value,
                    revision: position,
                },
            );
        }
        out = guest.process(&next(id, row)).unwrap();
        let Some(Reply::Stream(req)) = decode_reply(&schemas, 0, &out) else {
            panic!()
        };
        assert_eq!(req.after, position);
        assert_eq!(follow::Reader::decode(req.output.unwrap()).unwrap().id, id);
    };
    let event = 1u64 << 60;
    let watch = event + 1;
    start(&mut guest, event, 1, 0, 0);
    start(&mut guest, watch, 2, 0, 0);
    for (revision, before, value, task) in [
        (1u64, 0, 12, watch),
        (2, 12, 24, watch),
        (3, 24, 36, watch + 1),
        (4, 36, 12, watch + 1),
    ] {
        let mut row = [revision.to_le_bytes(), (100 + revision).to_le_bytes()].concat();
        append(
            &mut row,
            written::Fact {
                world: hero.world,
                uuid: hero.uuid,
                instance: hero.instance,
                before,
                value,
                revision,
                key: revision,
                ticket: revision,
            },
        );
        let out = guest.process(&next(event, row.clone())).unwrap();
        let Some(Reply::Request(req)) = decode_reply(&schemas, 0, &out) else {
            panic!()
        };
        assert_eq!(req.handle, Some((11, hero.world)));
        let mut observed = Vec::new();
        append(&mut observed, score::Score { value, revision });
        let out = guest.process(&next(event, observed.clone())).unwrap();
        assert!(
            matches!(decode_reply(&schemas,0,&out), Some(Reply::Stream(req)) if req.output.is_none() && req.after == revision)
        );
        row.extend(observed);
        let out = guest.process(&next(task, row.clone())).unwrap();
        assert!(
            matches!(decode_reply(&schemas,0,&out), Some(Reply::Stream(req)) if req.output.is_none() && req.after == revision)
        );
        let seen = report(&mut guest);
        assert_eq!((seen.event, seen.watch), (event, task));
        assert_eq!(
            (seen.facts, seen.observed, seen.observed_revision),
            (revision, value, revision)
        );
        assert_eq!(
            (seen.entries, seen.exits),
            (u64::from(revision == 2), u64::from(revision == 4))
        );
        if revision == 2 {
            let out = guest.process(&command(70, 4)).unwrap();
            assert_eq!(decode_reply(&schemas, 0, &out), Some(Reply::Cancel(watch)));
            guest.process(&next(70, Vec::new())).unwrap();
            assert_eq!(report(&mut guest).watch, 0);
            start(&mut guest, watch + 1, 2, 2, 24);
            assert_eq!(report(&mut guest).initial, 24);
            assert!(guest.process(&next(watch, row)).is_none());
        }
    }
    guest
        .process(&resume(0, &call(event), Err(Error::Stale)).unwrap())
        .unwrap();
    let final_state = report(&mut guest);
    assert_eq!(
        (final_state.event, final_state.event_error),
        (0, Error::Stale as u8)
    );
    assert_eq!(final_state.watch, watch + 1);
    let new = Call {
        world: 10,
        ..call(1)
    };
    let query = encode_call(1, &new, None, &[1], None).unwrap();
    let out = guest.process(&query).unwrap();
    let reset = status::Report::decode(&out[1..]).unwrap();
    assert_eq!(
        (reset.world, reset.event, reset.watch, reset.facts),
        (10, 0, 0, 0)
    );
    assert!(
        guest
            .process(&resume(0, &call(watch + 1), Err(Error::Stale)).unwrap())
            .is_none()
    );
}
