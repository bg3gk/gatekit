use super::*;

const CURSOR: ReactionCursor = ReactionCursor {
    world: (1 << 53) + 1,
    session: u64::MAX,
    id: 7,
    position: 1,
};

#[test]
fn require_two_distinct_instances_of_one_world() {
    let actor = Target {
        world: CURSOR.world,
        instance: 12,
        uuid: [1; 16],
    };
    let enemy = Target {
        world: CURSOR.world,
        instance: 17,
        uuid: [2; 16],
    };
    let key = WeaponAttack { actor, enemy };
    let mut bytes = [0; WeaponAttack::SIZE];
    key.encode(&mut bytes).unwrap();
    assert_eq!(WeaponAttack::decode(&bytes), Some(key));
    assert_eq!(WeaponAttack::decode(&bytes[1..]), None);
    for enemy in [
        Target {
            world: actor.world + 1,
            ..enemy
        },
        Target {
            instance: actor.instance,
            ..enemy
        },
        Target {
            uuid: actor.uuid,
            ..enemy
        },
        Target {
            uuid: [0; 16],
            ..enemy
        },
        Target {
            instance: 0,
            ..enemy
        },
    ] {
        assert!(!(WeaponAttack { actor, enemy }).valid());
    }
}

#[test]
fn rule_commands_do_not_expand_the_other_server_watch_protocols() {
    for operation in 0..=21 {
        let command = AttackCommand {
            cursor: CURSOR,
            operation,
            request: u64::MAX,
        };
        let reply = encode(Ok(command));
        assert_eq!(AttackCommand::decode(&reply[1..]), Some(command));
        assert_eq!(command.check_echo(&reply), Ok(()));
        let mut other = reply.clone();
        *other.last_mut().unwrap() ^= 1;
        assert_eq!(command.check_echo(&other), Err(Error::OutcomeUnknown));
        if operation > 2 {
            assert!(StoryFlagCommand::decode(&reply[1..]).is_none());
            assert!(CowerCommand::decode(&reply[1..]).is_none());
        }
    }
    let invalid = AttackCommand {
        cursor: CURSOR,
        operation: 22,
        request: 1,
    };
    assert!(!invalid.valid());
}

#[test]
fn a_spent_action_keeps_the_observed_spell_and_actual_roll() {
    let state = AttackState {
        actor_handle: 1 << 53,
        enemy_handle: (1 << 53) + 1,
        combat: 9,
        turn: 1,
        active: 1,
        hp: 2,
        critical_hit: 1,
        threshold: 2,
        action_id: 3,
        action_spell: 2,
        outcome: 3,
        damage: 8,
        roll: AttackRoll {
            original: 20,
            applied: 2,
            threshold: 2,
            natural: 13,
            total: 18,
            dc: 12,
            critical: 1,
            restored: 1,
            elapsed_ns: u64::MAX,
        },
        ..Default::default()
    };
    let row = AttackUpdate {
        cursor: ReactionCursor {
            position: 2,
            ..CURSOR
        },
        state,
    };
    let bytes = encode_attack_update(Ok(Some(row)));
    let decode = |b: &[u8], cursor| server_watch::decode_update::<AttackState>(b, cursor);
    assert_eq!(bytes.len(), ATTACK_UPDATE_SIZE);
    assert_eq!(decode(&bytes, CURSOR), Ok(Some(row)));
    assert_eq!(decode(&bytes, row.cursor), Err(Error::Changed));
    assert_eq!(
        decode(&bytes, ReactionCursor { world: 5, ..CURSOR }),
        Err(Error::Stale)
    );
    for n in 0..bytes.len() {
        assert_eq!(decode(&bytes[..n], CURSOR), Err(Error::Unavailable));
    }
    for invalid in [
        AttackState {
            action_id: 0,
            ..state
        },
        AttackState { damage: 0, ..state },
        AttackState {
            available: 1,
            ..state
        },
        AttackState {
            critical_hit: 2,
            ..state
        },
        AttackState {
            threshold: 1,
            ..state
        },
    ] {
        assert!(!invalid.valid());
    }
}
