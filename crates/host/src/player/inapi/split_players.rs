//! Join the two local view models to their selected, client-controlled actors.
//! Model addresses are witnesses inside the current UI callback only.
use super::{
    Error, Local, Source, Target, World, client, dialogue, identity, in_world, observe, unchanged,
    world,
};

thread_local! {
    static PLAYERS: std::cell::RefCell<client::Archetypes> = Default::default();
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) struct Player {
    /// Client party user, distinct from the local UI identifier.
    pub player: u32,
    pub local: u16,
    /// Salted client entity of this local registration.
    pub key: u64,
    pub actor: Target,
    pub model: usize,
}

#[derive(Clone, Copy, Debug, PartialEq)]
struct Row {
    selected: u64,
    player: Player,
}

fn pair(mut rows: [Row; 2]) -> Result<[Row; 2], Error> {
    rows.sort_unstable_by_key(|r| r.player.local);
    let [a, b] = rows.map(|r| r.player);
    if a.local == b.local
        || a.player == b.player
        || a.actor.uuid == b.actor.uuid
        || a.actor.instance == b.actor.instance
        || a.model == b.model
        || a.key == b.key
        || rows[0].selected == rows[1].selected
    {
        return Err(Error::Ambiguous);
    }
    Ok(rows)
}

fn wide(data: &[u8], offset: usize) -> u64 {
    u64::from_le_bytes(data[offset..offset + 8].try_into().unwrap())
}

fn registry(source: &impl Source, data: &[u8]) -> client::Result<[(u64, u64); 2]> {
    client::Map::new(data, 8192)?;
    let (keys, count) = client::array(data, 32, 8192)?;
    match count {
        2 => (),
        0 | 1 => return Err(Error::Unavailable.into()),
        _ => return Err(Error::Ambiguous.into()),
    }
    let handles = source.at(keys, 0, 16)?;
    let models = wide(data, 48);
    Ok([
        (wide(&handles, 0), source.ptr(models, 0)?),
        (wide(&handles, 8), source.ptr(models, 8)?),
    ])
}

fn owner(is_local: u8, local: u16, user: u32, member: u32, properties: u32) -> Result<(), Error> {
    if is_local != 1 || local == 0 || local == u16::MAX || user != member || user != properties {
        return Err(Error::NotControlled);
    }
    Ok(())
}

fn sample(
    w: &World<'_, Local>,
    layout: super::Layout,
    generation: u64,
) -> client::Result<[Row; 2]> {
    let ui = dialogue::Layout::for_image(layout.image)?;
    let kind = |slot, id, size| -> client::Result<_> {
        let k = w.kind(slot)?;
        if k.size != size || k.id != id {
            return Err(Error::Unavailable.into());
        }
        Ok(k)
    };
    let players = kind(ui.local_player_slot(), 1821, 64)?;
    let [registry_owner] = PLAYERS
        .with_borrow_mut(|cache| w.singletons([players], cache, generation))?
        .ok_or(Error::Ambiguous)?;
    let slot = w
        .column(&registry_owner, players)?
        .ok_or(Error::Unavailable)?;
    let entries = registry(w.m, &w.m.at(slot, 0, 64)?)?;
    let control = kind(layout.control, 523, 1)?;
    let character = kind(layout.character, 749, 1)?;
    let member = kind(layout.member, 998, 56)?;
    let uuid = kind(layout.uuid, 2082, 16)?;
    let header = |at: u64, tables: [u64; 2], length| -> client::Result<_> {
        let data = w.m.at(at, 0, length)?;
        if wide(&data, 0) != w.base + tables[0] || wide(&data, 0x10) != w.base + tables[1] {
            return Err(Error::Unavailable.into());
        }
        Ok(data)
    };
    let row = |i: usize| -> client::Result<Row> {
        let (key, model) = entries[i];
        w.entity(key)?;
        let view = header(model, ui.player, 0x6c0)?;
        let local = u16::from_le_bytes(view[0x128..0x12a].try_into()?);
        let user = u32::from_le_bytes(view[0x140..0x144].try_into()?);
        let selected = wide(&view, 0x6b8);
        let actor = header(selected, ui.character, 0x428)?;
        let handle = wide(&actor, 0xa8);
        let props = header(wide(&actor, 0x420), ui.properties, 0x8f4)?;
        let assigned = u32::from_le_bytes(props[0x8f0..0x8f4].try_into()?);
        let entity = w.entity(handle)?;
        let party = w.column(&entity, member)?.ok_or(Error::NotControlled)?;
        let party_user = u32::from_le_bytes(w.m.at(party, 0, 4)?.as_slice().try_into()?);
        // ck:261, 264, 265 and 267. Host and peer are not local player IDs.
        owner(view[0xe0], local, user, party_user, assigned)?;
        w.column(&entity, control)?.ok_or(Error::NotControlled)?;
        w.column(&entity, character)?.ok_or(Error::Unavailable)?;
        let guid = w.column(&entity, uuid)?.ok_or(Error::Unavailable)?;
        let who = identity(
            user,
            entity.handle,
            handle,
            w.m.at(guid, 0, 16)?.as_slice().try_into()?,
        )?;
        Ok(Row {
            selected,
            player: Player {
                key,
                player: who.player,
                local,
                actor: Target {
                    world: generation,
                    uuid: who.uuid,
                    instance: who.instance,
                },
                model: model.try_into()?,
            },
        })
    };
    let [a, b] = [0, 1].map(row);
    Ok(pair([a?, b?])?)
}

pub(super) fn players() -> Result<[Player; 2], Error> {
    observe(None, |source, proof: world::Inspection, generation| {
        let read = || in_world(source, proof, |w| sample(w, proof.party, generation));
        Ok(unchanged(read()?, read()?)?.map(|r| r.player))
    })
    .map(|(_, players, _, _)| players)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn row(id: u8) -> Row {
        Row {
            selected: 200 + u64::from(id),
            player: Player {
                key: 100 + u64::from(id),
                local: id.into(),
                player: 10 - u32::from(id),
                actor: Target {
                    world: 7,
                    uuid: [id; 16],
                    instance: 300 + u64::from(id),
                },
                model: 400 + usize::from(id),
            },
        }
    }

    #[test]
    fn registry_requires_two_complete_salted_keys_and_aligned_models() {
        struct Memory(u64);
        impl Source for Memory {
            fn read(&self, at: u64, len: usize) -> client::Result<Vec<u8>> {
                match (at, len) {
                    (0x10000, 16) => Ok([0x200000003u64, 0x100000003]
                        .into_iter()
                        .flat_map(u64::to_le_bytes)
                        .collect()),
                    (0x20000, 8) => Ok(0x40000u64.to_le_bytes().to_vec()),
                    (0x20008, 8) => Ok(self.0.to_le_bytes().to_vec()),
                    _ => panic!("unexpected registry read"),
                }
            }
        }
        let mut data = [0u8; 64];
        for (offset, value) in [(16, 0x30000u64), (32, 0x10000), (48, 0x20000)] {
            data[offset..offset + 8].copy_from_slice(&value.to_le_bytes());
        }
        for offset in [8, 24, 28, 40, 44, 56] {
            data[offset] = 2;
        }
        let valid = Memory(0x50000);
        assert_eq!(
            registry(&valid, &data).unwrap(),
            [(0x200000003, 0x40000), (0x100000003, 0x50000)]
        );
        assert!(registry(&Memory(0x50001), &data).is_err());
        data[28] = 1;
        assert!(registry(&valid, &data).is_err());
        data[44] = 1;
        assert_eq!(
            registry(&valid, &data).map_err(super::super::failure),
            Err(Error::Unavailable)
        );
    }

    #[test]
    fn registry_order_and_user_number_do_not_select_a_view() {
        let [a, b] = [row(1), row(2)];
        assert_eq!(pair([b, a]), Ok([a, b]));
        assert_eq!(owner(1, a.player.local, 9, 9, 9), Ok(()));
        for (flag, local, member, properties) in [
            (1, 1, 1, 9),
            (1, 1, 9, 1),
            (1, 0, 9, 9),
            (1, u16::MAX, 9, 9),
            (0, 1, 9, 9),
            (2, 1, 9, 9),
        ] {
            assert_eq!(
                owner(flag, local, 9, member, properties),
                Err(Error::NotControlled)
            );
        }
    }

    #[test]
    fn reject_shared_identities_and_changed_registrations() {
        let [a, b] = [row(1), row(2)];
        let reject = |change: fn(&mut Row, Row)| {
            let mut duplicate = b;
            change(&mut duplicate, a);
            assert_eq!(pair([a, duplicate]), Err(Error::Ambiguous));
        };
        reject(|b, a| b.player.key = a.player.key);
        reject(|b, a| b.selected = a.selected);
        reject(|b, a| b.player.local = a.player.local);
        reject(|b, a| b.player.player = a.player.player);
        reject(|b, a| b.player.model = a.player.model);
        reject(|b, a| b.player.actor.uuid = a.player.actor.uuid);
        reject(|b, a| b.player.actor.instance = a.player.actor.instance);
        let mut replaced = b;
        replaced.player.key ^= 1 << 32;
        assert_eq!(unchanged([a, b], [a, replaced]), Err(Error::Stale));
    }
}
