//! Match the four replay identities against occupied client UUID rows.
//! Keep the second lookup by handle independent of the column scan.
use super::*;
#[path = "ecs/dialogue.rs"]
pub(super) mod dialogue;

pub(super) const VISUAL: usize = 1;
const UUID: usize = 0;
const EQUIPMENT: usize = 2;
const VISIBLE: usize = 3;
const SET: usize = 4;
const DRAWN: usize = 5;
pub(super) const NAMES: [&str; 6] = [
    "ls::uuid::Component",
    "ls::VisualComponent",
    "ecl::EquipmentVisualsComponent",
    "ecl::equipment::VisualsVisibilityStateComponent",
    "eoc::WeaponSetComponent",
    "eoc::unsheath::StateComponent",
];

pub(super) use client::Entity;
use gatekit_session::client::{self, Kind, Map, array};

pub(super) struct World<'a, M> {
    view: client::World<'a, M>,
    pub(super) roots: &'a Roots,
    types: [Kind; 6],
}
impl<'a, M> std::ops::Deref for World<'a, M> {
    type Target = client::World<'a, M>;
    fn deref(&self) -> &Self::Target {
        &self.view
    }
}

impl<'a, M: Source> World<'a, M> {
    fn open(m: &'a M, base: u64, roots: &'a Roots) -> Result<Self> {
        let view = client::World::open(m, base, roots.client, roots.running)?;
        let mut kinds = Vec::new();
        for (i, rva) in roots.components.iter().enumerate() {
            let kind = view
                .kind(*rva as usize)
                .map_err(|e| error(format!("{}: {e}", NAMES[i])))?;
            let id = kind.id;
            let minimum = [16, 8, 72, 64, 1, 21][i];
            check(
                kind.size >= minimum && kinds.iter().all(|k: &Kind| k.id != id),
                &format!("{} id={id} size={} incompatible", NAMES[i], kind.size),
            )?;
            kinds.push(kind);
        }
        Ok(Self {
            view,
            roots,
            types: kinds.try_into().map_err(|_| "missing component type")?,
        })
    }
    pub(super) fn component(&self, e: &Entity, index: usize) -> Result<Option<u64>> {
        self.column(e, self.types[index])
    }
    fn state(&self, e: &Entity, index: usize, offset: usize) -> Result<Option<u8>> {
        self.component(e, index)?
            .map(|p| self.m.at(p, offset, 1).map(|data| data[0]))
            .transpose()
    }
    fn slot(&self, e: &Entity, id: usize, key: u8) -> Result<Option<u64>> {
        let Some(addr) = self.component(e, id)? else {
            return Ok(None);
        };
        let (offset, size) = if id == VISIBLE { (0, 16) } else { (8, 0x88) };
        let header = self.m.at(addr, offset, 64)?;
        Map::new(&header, 256)?.one(self.m, 1, size, |k| k[0] == key)
    }
    fn actor(&self, e: &Entity, dagger: &Entity, transforms: &mut Vec<Value>) -> Result<Value> {
        let model =
            visual::Model::read(self, e).map_err(|why| error(format!("actor model: {why}")))?;
        transforms.push(model.observation());
        let mut slots = Vec::new();
        for key in 3..=6 {
            let mut row = json!({"key":key});
            if let Some(at) = self.slot(e, VISIBLE, key)? {
                let data = self.m.at(at, 0, 10)?;
                let item = wide(&data, 0);
                row["visibility"] = json!({"item":format!("{item:016x}"),"drawn":data[8],"weapon":data[9],"matches_dagger":item==dagger.handle});
            }
            if let Some(at) = self.slot(e, EQUIPMENT, key)? {
                let data = self.m.at(at, 0, 0x81)?;
                let item = wide(&data, 0);
                let (parts, n) = array(&data, 8, 64)?;
                let mut views = Vec::new();
                if n > 0 && item == dagger.handle {
                    for handle in self.m.at(parts, 0, n * 8)?.as_chunks::<8>().0 {
                        let part = self
                            .entity(wide(handle, 0))
                            .map_err(|why| error(format!("slot {key} part: {why}")))?;
                        let child = visual::Model::read(self, &part)
                            .map_err(|why| error(format!("slot {key} model: {why}")))?;
                        let link = model
                            .link(self.m, &child)
                            .map_err(|why| error(format!("slot {key} link: {why}")))?;
                        transforms.push(child.observation());
                        views.push(json!({"entity":part.identity(),"model":child.describe(),"attachment":link}));
                    }
                }
                row["equipment"] = json!({"item":format!("{item:016x}"),"matches_dagger":item==dagger.handle,
                    "request":wide(&data,24)!=0,"loaded":data[0x80],"count":n,"parts":views});
            }
            let equipment = &row["equipment"];
            let visibility = &row["visibility"];
            row["dagger"] = json!(slot_state(equipment, visibility));
            slots.push(row);
        }
        Ok(
            json!({"weapon_set":self.state(e,SET,0)?,"unsheath":self.state(e,DRAWN,0x14)?,
            "model":model.describe(),"slots":slots}),
        )
    }
    fn sample(&self, pair: &Pair) -> Result<(Value, Vec<Value>)> {
        let found = self
            .find(self.types[UUID], &pair.ids)
            .map_err(|why| error(format!("UUID scan: {why}")))?;
        check(
            found[..2].iter().all(Option::is_some)
                && found[2..].iter().all(|e| e.is_none() == pair.restored),
            &format!(
                "Incomplete or stale client UUID set: {:?}",
                found.each_ref().map(Option::is_some)
            ),
        )?;
        let mut records = Vec::new();
        let mut transforms = Vec::new();
        for i in [0, 2] {
            let mut row = json!({"actor_uuid":pair.labels[i],"dagger_uuid":pair.labels[i+1]});
            if let (Some(actor), Some(dagger)) = (&found[i], &found[i + 1]) {
                row["actor"] = actor.identity();
                row["dagger"] = dagger.identity();
                row["view"] = self
                    .actor(actor, dagger, &mut transforms)
                    .map_err(|why| error(format!("{}: {why}", pair.labels[i])))?;
            } else {
                row["absent"] = json!(true);
            }
            records.push(row);
        }
        let types = std::array::from_fn::<_, 6, _>(
            |i| json!({"name":NAMES[i],"rva":self.roots.components[i],"id":self.types[i].id,"stride":self.types[i].stride,"size":self.types[i].size}),
        );
        check(
            client::World::anchor(self.m, self.base, self.roots.client, self.roots.running)?
                == self.anchor,
            "client world changed during read",
        )?;
        Ok((
            json!({"anchor":self.anchor.map(|p|format!("{p:x}")),"types":types,"subjects":records}),
            transforms,
        ))
    }
}

pub(super) fn slot_state(equipment: &Value, visibility: &Value) -> &'static str {
    if equipment["matches_dagger"] == true {
        if visibility["matches_dagger"] == false {
            "different_visibility_owner"
        } else if equipment["count"] != 0 {
            "attached"
        } else if equipment["request"] == true && equipment["loaded"] == 0 {
            "requested"
        } else {
            "no_parts"
        }
    } else if visibility["matches_dagger"] == true {
        "visibility_only"
    } else {
        "not_observed"
    }
}

pub(super) fn stable(memory: &impl Source, base: u64, roots: &Roots, pair: &Pair) -> Result<Value> {
    let sample = || World::open(memory, base, roots)?.sample(pair);
    let (mut first, a) = sample()?;
    let (second, b) = sample()?;
    check(
        first == second,
        "Client entities, slot publication or visual identity changed between observations",
    )?;
    // Animation can advance between reads. Keep both transforms outside
    // the identity comparison and never interpret them as one frame.
    first["transform_samples"] = json!([a, b]);
    Ok(first)
}
