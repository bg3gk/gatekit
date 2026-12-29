//! Ordinary attacks at the server Story boundary on Steam 27290467.
//! Resolve the actual equipped grant. BG3 retains final admission, movement,
//! attack rolls and resource spending.
pub(in crate::player::inapi) mod roll;

use super::{
    Arguments, CStr, CString, Error, Input, Methods, Scope, Session, Signature, control, cower,
    event_uuid, handle, query, text,
};
use crate::player::inapi::{
    DX11, Fields, Source, World, client,
    components::{kind, points},
    in_world, observe, read_target, selection, server_handles, unchanged, weapon,
};
use gatekit_sdk::inapi::{AttackState, WeaponAttack};

const AP: [u8; 16] = 0x734cbcfb_8922_4b6d_8330_b2a7e4c14b6au128.to_be_bytes();
const ATTACK: &[u8] = &[6, 5, 1];
pub(super) const SHARED: &[Signature] = &[
    (29, 2, "IsDead", &[6, 1]),
    (93, 1, "Attack", ATTACK),
    (125, 2, "GetEquippedWeapon", &[6, 7]),
    (127, 2, "GetEquippedItem", &[6, 4, 7]),
    (545, 2, "GetDistanceTo", &[5, 5, 3]),
    (553, 2, "IsCharacter", &[5, 1]),
    (555, 2, "IsOnStage", &[5, 1]),
    (565, 2, "CanSee", &[5, 5, 1]),
    (613, 2, "GetHitpoints", &[5, 1]),
    (945, 2, "IsEnemy", &[6, 6, 1]),
];

fn turn(
    w: &World<'_, crate::player::inapi::Local>,
    dx: bool,
    actor: &client::Entity,
    enemy: &client::Entity,
) -> client::Result<(u64, u32, u32)> {
    let read = |e: &client::Entity, id, offset, len| {
        let at = w.column(e, kind(w, dx, id)?)?.ok_or(Error::Stale)?;
        w.m.at(at, offset, len)
    };
    let link = |e| -> client::Result<u64> {
        Ok(u64::from_le_bytes(
            read(e, 775, 0, 8)?.as_slice().try_into()?,
        ))
    };
    let combat = link(actor)?;
    if combat == 0 || combat != link(enemy)? {
        return Err(Error::Stale.into());
    }
    let fight = w.entity(combat)?;
    let guid = read(&fight, 776, 0, 16)?;
    let round = i32::from_le_bytes(read(&fight, 666, 64, 4)?.as_slice().try_into()?);
    let active = read(actor, 665, 0, 1)?[0];
    if guid == [0; 16] || round < 1 || active > 1 || w.column(&fight, kind(w, dx, 772)?)?.is_some()
    {
        return Err(Error::Unavailable.into());
    }
    Ok((combat, round as u32, u32::from(active)))
}

fn sample(
    key: WeaponAttack,
    prior: Option<AttackState>,
    fighting: bool,
    hp: i32,
) -> Result<AttackState, Error> {
    let [actor_handle, enemy_handle] = server_handles(
        key.actor.world,
        [key.actor.uuid, key.enemy.uuid],
        prior.map(|s| [s.actor_handle, s.enemy_handle]),
    )?;
    let (_, state, _, _) = observe(Some(key.actor.world), |source, proof, generation| {
        in_world(source, proof, |client| {
            let (selected, _, _) = selection(client, proof, generation)?;
            if selected.instance != key.actor.instance || selected.uuid != key.actor.uuid {
                return Err(Error::NotControlled.into());
            }
            read_target(client, &Fields::new(proof.party), key.enemy, |_| Ok(()))
        })?;
        let w = World::server(source, proof.base, proof.server())?;
        let dx = proof.party == DX11;
        let actor = w.entity(actor_handle)?;
        let enemy = w.entity(enemy_handle)?;
        let mut state = AttackState {
            actor_handle,
            enemy_handle,
            actions: points(&w, dx, &actor, AP)?,
            hp,
            ..Default::default()
        };
        if fighting {
            (state.combat, state.turn, state.active) = turn(&w, dx, &actor, &enemy)?;
            if hp > 0 && state.active == 1 && state.actions > 0 {
                let (spell, charged) = weapon::main_hand(&w, dx, &actor)?;
                if charged {
                    state.spell = spell;
                }
            }
        }
        unchanged(
            w.anchor,
            World::server(source, proof.base, proof.server())?.anchor,
        )?;
        Ok(state)
    })?;
    Ok(state)
}

fn inspect(
    m: &Methods,
    key: WeaponAttack,
    prior: Option<AttackState>,
    actor: &CStr,
    enemy: &CStr,
) -> Result<AttackState, Error> {
    use Input::Text;
    let a = Text(actor);
    let e = Text(enemy);
    let pair = [a, e];
    let bit = |ord, args: &[Input]| {
        query(m, ord, args, |n| match n.value as u32 {
            0 => Ok(false),
            1 => Ok(true),
            _ => Err("invalid boolean"),
        })
        .map_err(|_| Error::Unavailable)
    };
    control(m, actor, &key.actor.uuid())?;
    if !bit(553, &[e])? || bit(29, &[a])? {
        return Err(Error::Stale);
    }
    let hp = query(m, 613, &[e], |n| Ok(n.value as i32)).map_err(|_| Error::Unavailable)?;
    let fighting = bit(695, &[a])? && bit(695, &[e])?;
    let mut state = sample(key, prior, fighting, hp)?;
    let (slot, reach) = match state.spell {
        1 => (c"Melee Main Weapon", 1.5),
        2 => (c"Ranged Main Weapon", 15.),
        _ => return Ok(state),
    };
    let item = |ord, args: &[Input]| {
        query(m, ord, args, text)
            .ok()
            .and_then(|s| event_uuid(&s))
            .ok_or(Error::Unavailable)
    };
    state.weapon = item(125, &[a])?;
    unchanged(state.weapon, item(127, &[a, Text(slot)])?)?;
    let distance = query(m, 545, &pair, |n| Ok(f32::from_bits(n.value as u32)))
        .map_err(|_| Error::Unavailable)?;
    // The supported distance is conservative for short and long weapons.
    // Do not request an approach or treat every visible target as hostile.
    state.available = u32::from(
        distance > 0.
            && distance <= reach
            && bit(555, &[e])?
            && !bit(29, &[e])?
            && bit(945, &pair)?
            && bit(565, &pair)?,
    );
    Ok(state)
}

fn admit(old: AttackState, now: AttackState) -> Result<(), Error> {
    if old.actor_handle != now.actor_handle
        || old.enemy_handle != now.enemy_handle
        || old.combat != now.combat
        || old.turn != now.turn
    {
        return Err(Error::Stale);
    }
    if old.available != 1
        || now.available != 1
        || old.active != now.active
        || old.actions != now.actions
        || old.weapon != now.weapon
        || old.spell != now.spell
        || old.hp != now.hp
    {
        return Err(Error::Changed);
    }
    Ok(())
}

pub(in crate::player::inapi) fn run(
    session: &Session,
    scope: Scope,
    key: WeaponAttack,
    prior: Option<AttackState>,
    dispatch: bool,
    live: impl Fn() -> bool,
    before_dispatch: impl FnOnce(&AttackState) -> Result<(), Error>,
) -> Result<AttackState, Error> {
    use Input::*;
    if !key.valid() {
        return Err(Error::Invalid);
    }
    if !live() {
        return Err(Error::Stale);
    }
    let m = Methods::resolve(session).map_err(|_| Error::Unavailable)?;
    let actor = CString::new(key.actor.uuid()).map_err(|_| Error::Invalid)?;
    let enemy = CString::new(key.enemy.uuid()).map_err(|_| Error::Invalid)?;
    let state = inspect(&m, key, prior, &actor, &enemy)?;
    if dispatch {
        let old = prior.ok_or(Error::Stale)?;
        admit(old, state)?;
        let call = cower::command(session, scope, 93, 3).map_err(|_| Error::Unavailable)?;
        let mut failure = Error::Unavailable;
        Arguments::new(&m)
            .dispatch(ATTACK, &[Text(&actor), Text(&enemy), Integer(0)], |first| {
                if !live() {
                    failure = Error::Stale;
                    return Err("attack cancelled");
                }
                if let Err(error) = before_dispatch(&state) {
                    failure = error;
                    return Err("attack cancelled");
                }
                if !live() {
                    failure = Error::Stale;
                    return Err("attack cancelled");
                }
                failure = Error::OutcomeUnknown;
                // SAFETY: the selected image, callback, signature and argument
                // chain were verified on the server owner before this call.
                Ok(unsafe { call(handle(93, 1), first) })
            })
            .map_err(|_| failure)?;
    }
    Ok(state)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn attack_requires_the_same_funded_offer_and_ignores_notification_metadata() {
        let ready = AttackState {
            actor_handle: 1,
            enemy_handle: 2,
            combat: 3,
            turn: 1,
            active: 1,
            available: 1,
            actions: 1,
            hp: 13,
            weapon: [5; 16],
            spell: 2,
            ..Default::default()
        };
        assert_eq!(
            admit(
                AttackState {
                    request: 8,
                    threshold: 2,
                    ..ready
                },
                ready
            ),
            Ok(())
        );
        for stale in [
            AttackState {
                actor_handle: 4,
                ..ready
            },
            AttackState {
                enemy_handle: 4,
                ..ready
            },
            AttackState { combat: 5, ..ready },
            AttackState { turn: 2, ..ready },
        ] {
            assert_eq!(admit(ready, stale), Err(Error::Stale));
        }
        for changed in [
            AttackState { active: 0, ..ready },
            AttackState {
                actions: 0,
                ..ready
            },
            AttackState {
                available: 0,
                ..ready
            },
            AttackState { spell: 1, ..ready },
            AttackState {
                weapon: [7; 16],
                ..ready
            },
            AttackState { hp: 12, ..ready },
        ] {
            assert_eq!(admit(ready, changed), Err(Error::Changed));
        }
    }
}
