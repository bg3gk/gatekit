//! Copy all local registrations, keeping input slots and UI identifiers
//! separate. Neither map order nor an ECS row number is a player index.
use super::*;
use gatekit_session::client::{Kind, Map};
use std::collections::{BTreeMap, BTreeSet};

struct Registry {
    address: u64,
    items: BTreeMap<u64, u64>,
}

impl Registry {
    fn key_for(&self, object: u64) -> Result<u64> {
        self.items
            .iter()
            .find_map(|(key, &value)| (object == value).then_some(*key))
            .ok_or_else(|| error("Unregistered view model"))
    }
}

// The generic dialogue observer requires a unique local row. Here the
// singleton component is still unique, but the map may contain two keys.
fn registrations(
    w: &World<impl Source>,
    kinds: [Kind; 3],
    roots: &mut Vec<u64>,
) -> Result<[Registry; 3]> {
    let m = w.m;
    let (directory, n) = array(&m.at(w.anchor[4], 0, 16)?, 0, 65536)?;
    check(directory == w.anchor[5], "Registry directory changed")?;
    let rows = m.at(directory, 0, n * 8)?;
    let mut found = [None, None, None];
    for (index, bytes) in rows.as_chunks::<8>().0.iter().enumerate() {
        let storage = u64::from_le_bytes(*bytes);
        if storage == 0 {
            continue;
        }
        let header = m.at(storage, 0, 0x200)?;
        for (k, kind) in kinds.iter().enumerate() {
            if (header[kind.id / 8] & (1 << (kind.id % 8))) == 0 {
                continue;
            }
            let loc = &header[0x1c0..];
            let map = Map::new(loc, 1 << 20)?;
            let (keys, count) = array(loc, 32, 1 << 20)?;
            if count == 0 {
                continue;
            }
            check(
                count == 1 && found[k].is_none() && small(&header, 0x128) as usize == index,
                "Ambiguous VM singleton",
            )?;
            let h = wide(&m.at(keys, 0, 8)?, 0);
            let cell = map
                .one(m, 8, 4, |row| wide(row, 0) == h)?
                .ok_or("Missing singleton row")?;
            let row = m.at(cell, 0, 4)?;
            let entity = w.entity(h)?;
            let identity = entity.identity();
            check(
                identity["storage"] == index
                    && identity["page"] == small(&row, 0)
                    && identity["row"] == small(&row, 2),
                "VM singleton moved",
            )?;
            let at = w.column(&entity, *kind)?.ok_or("Missing VM column")?;
            roots.extend([h, storage, keys, at]);
            found[k] = Some(at);
        }
    }
    let [Some(players), Some(characters), Some(dialogues)] = found else {
        return Err(error("Missing VM registration"));
    };
    let read = |address, limit| -> Result<Registry> {
        let map = m.at(address, 0, 64)?;
        Map::new(&map, limit)?;
        let (keys, count) = array(&map, 32, limit)?;
        let values = wide(&map, 48);
        let mut items = BTreeMap::new();
        if count > 0 {
            let owner = m.at(keys, 0, count * 8)?;
            let ptr = m.at(values, 0, count * 8)?;
            let mut seen = BTreeSet::new();
            for i in 0..count {
                let (key, value) = (wide(&owner, i * 8), wide(&ptr, i * 8));
                check(
                    key != 0
                        && value >= 0x10000
                        && value.is_multiple_of(8)
                        && items.insert(key, value).is_none()
                        && seen.insert(value),
                    "Invalid or duplicate VM registration",
                )?;
            }
        }
        Ok(Registry { address, items })
    };
    let maps = [
        read(players, 4)?,
        read(characters, 8192)?,
        read(dialogues, 64)?,
    ];
    for map in &maps {
        let data = m.at(map.address, 0, 64)?;
        roots.extend([wide(&data, 32), wide(&data, 48)]);
    }
    Ok(maps)
}

fn flag(data: &[u8], at: usize) -> Result<bool> {
    check(data[at] <= 1, "Unpublished boolean property")?;
    Ok(data[at] != 0)
}

pub(super) fn read(w: &World<impl Source>, l: &Layout, roots: &mut Vec<u64>) -> Result<Value> {
    let mut types = BTreeSet::new();
    let mut kind = |slot, size| -> Result<Kind> {
        let k = w.kind(slot)?;
        check(
            k.size == size && types.insert(k.id),
            "Wrong registration type",
        )?;
        roots.push(k.id as u64);
        Ok(k)
    };
    let kinds = [
        kind(l.player_slot, 64)?,
        kind(l.character_slot, 64)?,
        kind(l.vm_slot, 64)?,
    ];
    let serial = kind(l.instance_slot, 4)?;
    let [players, characters, dialogues] = registrations(w, kinds, roots)?;
    let header = |address, tables: [u64; 2], len| -> Result<Vec<u8>> {
        let bytes = w.m.at(address, 0, len)?;
        check(
            wide(&bytes, 0) == w.base + tables[0] && wide(&bytes, 16) == w.base + tables[1],
            "Unexpected VM identity",
        )?;
        Ok(bytes)
    };
    let mut rows = Vec::new();
    for (&key, &player) in &players.items {
        let entity = w.entity(key)?;
        let local = header(player, l.player, 0x6c0)?;
        let user = word(&local, 0x140);
        let selected = wide(&local, 0x6b8);
        roots.extend([key, player, selected]);
        let mut row = json!({"registration":entity.identity(),"IsLocalPlayer":flag(&local,0xe0)?,
            "IsHost":flag(&local,0xf8)?,"PeerId":word(&local,0x110),"PlayerId":small(&local,0x128),
            "UserId":user,"IsControllerCursorActive":flag(&local,0x620)?});
        if selected != 0 {
            let actor = header(selected, l.character, 0x428)?;
            let h = characters.key_for(selected)?;
            check(
                wide(&actor, 0xa8) == h,
                "Selected character handle mismatch",
            )?;
            let ptr = wide(&actor, 0x420);
            let props = header(ptr, l.properties, 0x9d1)?;
            let owner = word(&props, 0x8f0);
            let active = wide(&props, 0x9b0);
            roots.extend([h, ptr, active]);
            row["selected"] = json!({"entity":w.entity(h)?.identity(),"OwnerUserID":owner,
                "same_user_code":user==owner,"IsListening":flag(&props,0x9d0)?,"has_active_dialogue":active!=0});
            if active != 0 {
                let id = dialogues.key_for(active)?;
                let e = w.entity(id)?;
                let column = w
                    .column(&e, serial)?
                    .ok_or("Missing active dialogue instance")?;
                let scalar = word(&w.m.at(column, 0, 4)?, 0);
                let model = header(active, l.vm, 0x344)?;
                check(word(&model, 0x340) == scalar, "Dialogue instance changed")?;
                let speaker = wide(&model, 0x48);
                roots.extend([id, column, speaker]);
                row["dialogue"] = json!({"entity":e.identity(),"DialogInstanceID":scalar as i32,
                    "Layout":word(&model,0x68),"ShowAnswers":flag(&model,0x300)?,
                    "has_dialogue_character":speaker!=0,"same_character_object":speaker==selected});
            }
        }
        rows.push(row);
    }
    Ok(json!({"players":rows,"dialogue_count":dialogues.items.len()}))
}
