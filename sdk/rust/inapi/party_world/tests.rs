use super::*;

const HERO: Controlled = Controlled {
    world: (1 << 53) + 1,
    player: 1,
    uuid: [1; 16],
    instance: (1 << 53) + 2,
    revision: u64::MAX,
    age_micros: 12,
};
const COMPANION: Target = Target {
    world: HERO.world,
    instance: HERO.instance + 1,
    uuid: [2; 16],
};
const START: ReactionCursor = ReactionCursor {
    world: HERO.world,
    session: u64::MAX,
    id: 4,
    position: 0,
};
const ZONE: ZoneKey = ZoneKey {
    actor: HERO,
    trigger: [3; 16],
    x: 53.561577,
    y: 18.058441,
    z: -426.28915,
};

fn party() -> PartyState {
    PartyState {
        player: HERO.player,
        controlled: HERO.target(),
        members: [
            HERO.target(),
            COMPANION,
            PartyState::EMPTY,
            PartyState::EMPTY,
        ],
        count: 2,
        request: 0,
    }
}

#[test]
fn selection_follows_the_exact_member_across_reordering() {
    let mut state = party();
    assert_eq!(state.operation(COMPANION), Ok(2));
    state.members.swap(0, 1);
    assert_eq!(state.operation(COMPANION), Ok(1));
    state.controlled = COMPANION;
    assert_eq!(state.operation(COMPANION), Err(Error::Invalid));
    assert_eq!(state.operation(HERO.target()), Ok(2));
    let replacement = Target {
        instance: HERO.instance + 2,
        ..HERO.target()
    };
    state.members[1] = replacement;
    assert!(state.valid());
    assert_eq!(state.operation(HERO.target()), Err(Error::Stale));
    assert_eq!(
        state.operation(Target {
            world: HERO.world + 1,
            ..replacement
        }),
        Err(Error::Stale)
    );
}

#[test]
fn reject_ambiguous_incomplete_or_padded_rosters() {
    for count in [0, 1, 3, 5, u32::MAX] {
        assert!(!PartyState { count, ..party() }.valid());
    }
    assert!(
        !PartyState {
            player: 0,
            ..party()
        }
        .valid()
    );
    assert!(
        !PartyState {
            controlled: PartyState::EMPTY,
            ..party()
        }
        .valid()
    );
    for member in [
        Target {
            instance: HERO.instance,
            ..COMPANION
        },
        Target {
            uuid: HERO.uuid,
            ..COMPANION
        },
        Target {
            world: HERO.world + 1,
            ..COMPANION
        },
        Target {
            uuid: [0; 16],
            ..COMPANION
        },
        Target {
            instance: 0,
            ..COMPANION
        },
    ] {
        let mut state = party();
        state.members[1] = member;
        assert!(!state.valid());
    }
}

#[test]
fn roster_round_trip_and_stale_subscription() {
    let row = PartyUpdate {
        cursor: ReactionCursor {
            position: 1,
            ..START
        },
        state: party(),
    };
    let bytes = encode_party_update(Ok(Some(row)));
    assert_eq!(bytes.len(), 210);
    assert_eq!(server_watch::decode_update(&bytes, START), Ok(Some(row)));
    assert_eq!(
        server_watch::decode_update::<PartyState>(&bytes, row.cursor),
        Err(Error::Changed)
    );
    let stale = ReactionCursor {
        world: START.world + 1,
        ..START
    };
    assert_eq!(
        server_watch::decode_update::<PartyState>(&bytes, stale),
        Err(Error::Stale)
    );
    let mut wrong = row;
    wrong.state.request = 42;
    assert_eq!(
        encode_party_update(Ok(Some(wrong))),
        [Error::Unavailable as u8]
    );
}

#[test]
fn trigger_and_coordinates_require_a_complete_finite_key() {
    let mut bytes = [0; 80];
    ZONE.encode(&mut bytes).unwrap();
    assert_eq!(ZoneKey::decode(&bytes), Some(ZONE));
    assert_eq!(ZoneKey::decode(&bytes[1..]), None);
    for range in [0..8, 8..12, 12..28, 28..36, 36..44, 52..68] {
        let mut other = bytes;
        other[range].fill(0);
        assert_eq!(ZoneKey::decode(&other), None);
    }
    for offset in [68, 72, 76] {
        let mut other = bytes;
        other[offset..offset + 4].copy_from_slice(&f32::NAN.to_le_bytes());
        assert_eq!(ZoneKey::decode(&other), None);
    }
}

#[test]
fn membership_and_command_acknowledgement_are_independent() {
    let mut cursor = START;
    for (inside, request) in [(0, 0), (0, 1), (1, 0), (1, u64::MAX), (0, 0)] {
        let state = ZoneState {
            actor: HERO.target(),
            trigger: ZONE.trigger,
            x: ZONE.x,
            y: ZONE.y,
            z: ZONE.z,
            inside,
            request,
        };
        let row = ZoneUpdate {
            state,
            cursor: ReactionCursor {
                position: cursor.position + 1,
                ..cursor
            },
        };
        let mut bytes = encode_zone_update(Ok(Some(row)));
        assert_eq!(bytes.len(), 106);
        assert_eq!(server_watch::decode_update(&bytes, cursor), Ok(Some(row)));
        bytes[94] = 2;
        assert_eq!(
            server_watch::decode_update::<ZoneState>(&bytes, cursor),
            Err(Error::Unavailable)
        );
        cursor = row.cursor;
    }
    assert_eq!(
        server_watch::decode_update::<ZoneState>(
            &encode_zone_update(Err(Error::NotControlled)),
            cursor
        ),
        Err(Error::NotControlled)
    );
}

#[test]
fn four_party_slots_and_one_walk_have_separate_limits() {
    for operation in 0..=5 {
        let command = PartyCommand {
            cursor: ReactionCursor {
                position: 1,
                ..START
            },
            operation,
            request: u64::MAX,
        };
        assert_eq!(command.valid(), operation <= 4);
        if command.valid() {
            let reply = encode(Ok(command));
            assert_eq!(PartyCommand::decode(&reply[1..]), Some(command));
            assert_eq!(ZoneCommand::decode(&reply[1..]).is_some(), operation <= 1);
            let mut wrong = reply;
            wrong[37] ^= 1;
            assert_eq!(command.check_echo(&wrong), Err(Error::OutcomeUnknown));
        }
    }
}
