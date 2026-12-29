use super::*;
const HERO: Target = Target {
    world: 11,
    instance: 30,
    uuid: [1; 16],
};
const OTHER: Target = Target {
    world: 11,
    instance: 31,
    uuid: [2; 16],
};
const PARTY_SAMPLE: Sample = Sample {
    epoch: 5,
    handles: [40, 41, 0, 0],
    state: State::Party(PartyState {
        controlled: HERO,
        player: 1,
        members: [HERO, OTHER, PartyState::EMPTY, PartyState::EMPTY],
        count: 2,
        request: 0,
    }),
};
#[test]
fn a_selection_change_expires_the_observation_even_after_return() {
    let s = PARTY_SAMPLE;
    assert_eq!(s.authorize(2, 7, 6, 3, 3, 5), Ok(Action::Select(OTHER)));
    assert_eq!(s.authorize(2, 7, 6, 3, 3, 7), Err(Error::Changed));
    assert_eq!(s.authorize(0, 7, 6, 3, 3, 7), Ok(Action::Read));
    assert_eq!(s.authorize(1, 7, 6, 3, 3, 5), Err(Error::Invalid));
    assert_eq!(s.authorize(3, 7, 6, 3, 3, 5), Err(Error::Invalid));
    assert_ne!(
        s,
        Sample {
            handles: [40, 99, 0, 0],
            ..s
        }
    );
}
#[test]
fn a_request_is_consumed_even_when_delivery_is_delayed() {
    let zone = Sample {
        state: State::Zone(ZoneState {
            actor: HERO,
            trigger: [3; 16],
            x: 1.,
            y: 2.,
            z: 3.,
            inside: 0,
            request: 0,
        }),
        ..PARTY_SAMPLE
    };
    for (sample, op) in [(PARTY_SAMPLE, 2), (zone, 1)] {
        assert!(sample.authorize(op, 8, 7, 4, 4, 5).is_ok());
        assert_eq!(sample.authorize(op, 8, 8, 4, 4, 5), Err(Error::Stale));
        assert_eq!(sample.authorize(op, 9, 8, 4, 5, 5), Err(Error::Stale));
        assert_eq!(sample.authorize(op, 9, 8, 5, 5, 6), Err(Error::Changed));
    }
}
