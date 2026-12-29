//! Join party and inventory references inside a single immutable archive.
//! Entity indices and metadata positions never identify actors across saves.
use crate::{
    content::portraits::{Components, offset, span},
    fail,
};
use gatekit_packages::{
    archive::{Archive, bytes, u32le},
    lsf,
};
use gatekit_session::saves::{metadata, modules::saved_modules};
use serde_json::{Value, json};
use std::{
    collections::{BTreeMap, HashMap},
    io,
};
mod appearance;
mod equipment;
pub(super) use appearance::enrich;

use super::ZERO;
const VISUAL: &str = "game.visual.v5.GameObjectVisualComponent";
const TEMPLATE: &str = "game.templates.v0.TemplateComponent";

pub(super) struct Save {
    pub members: Vec<Value>,
    pub host: Option<String>,
    pub modules: Vec<(String, String)>,
}

fn text(payload: &[u8], row: &[u8], at: usize) -> io::Result<String> {
    let pos = offset(row, at)?;
    if pos == usize::MAX {
        return Ok(String::new());
    }
    let len = u32le(row, at + 8)? as usize;
    if len > 4096 {
        return Err(fail("Oversized portrait field"));
    }
    std::str::from_utf8(span(payload, pos, len)?)
        .map(str::to_owned)
        .map_err(io::Error::other)
}

// The leader's name can also match a guest. Require a single avatar in
// the entire snapshot and a positive metadata match for that same owner.
fn sole_host(avatars: &BTreeMap<u32, &[u8]>, named: Option<u32>, active: &[u32]) -> Option<u32> {
    let id = named?;
    (avatars.len() == 1 && avatars.contains_key(&id) && active.contains(&id)).then_some(id)
}

pub(super) fn read(archive: &mut Archive) -> io::Result<Save> {
    let info: Value = serde_json::from_slice(&archive.read_bounded("SaveInfo.json", 4 << 20)?)?;
    let tree = lsf::decode(&archive.read_bounded("meta.lsf", 8 << 20)?)?;
    let leader = metadata(&tree)?.get("LeaderName");
    let modules = saved_modules(&tree)?
        .ok_or_else(|| fail("Missing save module settings"))?
        .into_iter()
        .map(|m| (m.uuid, m.version64.to_owned()))
        .collect();
    let globals = archive.read_bounded("Globals.lsf", 64 << 20)?;
    let blob = lsf::new_age(&globals)?;
    let c = Components::parse(&blob)?;
    let active = c.active()?;
    let labels = info["Active Party"]["Characters"]
        .as_array()
        .filter(|v| v.len() == active.len() && v.len() <= 64)
        .ok_or_else(|| fail("Mismatched active party"))?;
    let party = c.rows("game.party.v0.MemberComponent", 48)?;
    let summons = c
        .optional_rows("game.summons.v2.IsSummonComponent", 48, Some(&active))?
        .unwrap_or_default();
    let avatars = c
        .optional_rows("game.avatar.v0.AvatarComponent", 16, None)?
        .unwrap_or_default();
    let named = leader.and_then(|name| c.named_avatar(name).ok());
    let host_id = sole_host(&avatars, named, &active);
    let inventory = equipment::Inventory::new(&c)?;
    let mut members = Vec::new();
    let mut host = None;
    for (order, (&owner, label)) in active.iter().zip(labels).enumerate() {
        let row = party[&owner];
        if row[40] != 1 || summons.contains_key(&owner) {
            continue;
        }
        let guid = lsf::guid(&c.entity(owner)?)?;
        if guid == ZERO {
            return Err(fail("Empty party GUID"));
        }
        if Some(owner) == host_id {
            host = Some(guid.clone())
        }
        let mut m = json!({
            "active":true, "order":order, "owner":owner, "guid":guid,
            "avatar":avatars.contains_key(&owner), "origin":label["Origin"], "race":label["Race"],
            "membership":{"party":lsf::guid(span(c.payload,offset(row,16)?,16)?)?,
                "group":lsf::guid(row)?,"mirror":lsf::guid(&row[24..])?,
                "byte40":row[40],"reciprocal":true}
        });
        match extract(&c, owner, &mut m).and_then(|()| inventory.gear(&c, owner)) {
            Ok(gear) => m["gear"] = json!(gear),
            Err(error) => m["unavailable"] = json!(error.to_string()),
        }
        members.push(m);
    }
    Ok(Save {
        members,
        host,
        modules,
    })
}

fn extract(c: &Components, owner: u32, m: &mut Value) -> io::Result<()> {
    let optional = |name: &str, size| -> io::Result<_> {
        Ok(c.optional_rows(name, size, Some(&[owner]))?
            .and_then(|rows| rows.get(&owner).copied()))
    };
    let required =
        |name: &str, size| optional(name, size)?.ok_or_else(|| fail(&format!("Missing {name}")));
    let b = c.payload;
    let visual = required(VISUAL, 56)?;
    m["actor_template"] = json!(text(b, required(TEMPLATE, 24)?, 0)?);
    m["template"] = json!(text(b, visual, 0)?);
    m["scene"] = json!(
        text(b, visual, 32)?
            .rsplit_once("_(")
            .and_then(|(_, suffix)| suffix.strip_suffix(')'))
    );
    m["visual_scale"] = json!(f32::from_le_bytes(bytes(visual, 48)?));
    m["origin_uuid"] = json!(lsf::guid(required(
        "game.character_creation.v0.OriginComponent",
        16
    )?)?);
    let stats = required(
        "game.character_creation.v1.CharacterCreationStatsComponent",
        88,
    )?;
    m["stats"] = json!({"race":lsf::guid(stats)?,"subrace":lsf::guid(&stats[16..])?,"byte32":stats[32],"ref40":offset(b,offset(stats,40)?)?});
    m["camp_presence"] = json!(optional("game.camp.v1.PresenceComponent", 1)?.is_some());
    m["camp_trigger"] = json!(optional("game.camp.v0.TriggerComponent", 8)?.is_some());
    for (name, key) in [
        ("game.v0.StateComponent", "wardrobe_state"),
        (
            "game.character.v0.EquipmentVisualComponent",
            "equipment_visual",
        ),
    ] {
        m[key] = Value::Null;
        let rows = c.optional_rows(name, 8, Some(&[owner]))?;
        if key == "wardrobe_state" {
            m["wardrobe_table_absent"] = json!(rows.is_none());
        }
        if let Some(r) = rows.and_then(|rows| rows.get(&owner).copied())
            && offset(r, 0)? != usize::MAX
        {
            m[key] = json!(offset(b, offset(r, 0)?)?);
        }
    }
    if let Some(r) = optional(
        "game.visual.v5.CharacterCreationTemplateOverrideComponent",
        16,
    )? {
        m["template_override"] = json!(text(b, r, 0)?)
    }
    if let Some(r) = optional("game.shapeshift.v1.SharedShapeshiftComponent", 72)? {
        m["shape"]["shared_32"] = json!(r[32]);
    }
    if let Some(r) = optional("game.shapeshift.v6.ServerShapeshiftComponent", 16)?
        && offset(r, 0)? != usize::MAX
    {
        let buf = c.sequence::<1>(r, 0, 1 << 20)?.as_flattened();
        m["shape"]["server_bytes"] = json!(buf.len());
        if buf.len() == 688 {
            m["shape"]["server_template"] = json!(text(b, buf, 32)?);
            // A disguise can supply its visual separately from a full form.
            m["shape"]["visual_template"] = json!(text(b, buf, 256).ok());
            m["shape"]["visual_icon"] = json!(text(b, buf, 296).ok());
        }
    }
    let mut overrides = vec![];
    if let Some(r) = optional(
        "game.materialparameteroverride.v0.MaterialParameterOverride",
        32,
    )? && offset(r, 0)? != usize::MAX
    {
        for v in c.sequence::<32>(r, 0, 256)? {
            overrides.push(lsf::guid(v)?);
        }
    }
    m["script"] = json!(overrides);
    if let Some(r) = optional(
        "game.character_creation.v0.AppearanceVisualTagComponent",
        16,
    )? && offset(r, 0)? != usize::MAX
    {
        m["visual_tags"] = json!(guids(c, r, 0)?);
    }
    let r = required("game.character_creation.v3.AppearanceComponent", 112)?;
    m["choices"] = json!(guids(c, r, 0)?);
    if offset(r, 48)? != usize::MAX {
        m["appearance_48"] = json!(guids(c, r, 48)?);
    }
    for (at, key) in [
        (32, "skin"),
        (64, "left_eye"),
        (80, "right_eye"),
        (96, "hair"),
    ] {
        m["colors"][key]["uuid"] = json!(lsf::guid(&r[at..])?);
    }
    let mut materials = Vec::new();
    if offset(r, 16)? != usize::MAX {
        for v in c.sequence::<48>(r, 16, 128)? {
            let uuid = lsf::guid(v)?;
            if uuid == ZERO {
                continue;
            }
            let values = [32, 36, 40].map(|i| f32::from_le_bytes(v[i..i + 4].try_into().unwrap()));
            if values.iter().any(|v| !v.is_finite()) {
                return Err(fail("Invalid material value"));
            }
            materials.push(json!({"uuid":uuid,"secondary":lsf::guid(&v[16..])?,"values":values}));
        }
    }
    m["materials"] = json!(materials);
    Ok(())
}

fn guids(c: &Components, r: &[u8], at: usize) -> io::Result<Vec<String>> {
    if offset(r, at)? == usize::MAX && offset(r, at + 8)? == usize::MAX {
        return Ok(vec![]);
    }
    c.sequence::<16>(r, at, 256)?
        .iter()
        .map(|v| lsf::guid(v))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn host_requires_one_active_avatar_matching_the_leader() {
        let row = &[0; 16][..];
        let mut avatars = BTreeMap::from([(32, row)]);
        assert_eq!(sole_host(&avatars, Some(32), &[2, 32]), Some(32));
        assert_eq!(sole_host(&avatars, Some(32), &[2]), None);
        assert_eq!(sole_host(&avatars, None, &[32]), None);
        assert_eq!(sole_host(&avatars, Some(2), &[2, 32]), None);
        avatars.insert(2, row);
        assert_eq!(sole_host(&avatars, Some(32), &[2, 32]), None);
        assert_eq!(sole_host(&avatars, Some(32), &[32]), None);
    }
}
