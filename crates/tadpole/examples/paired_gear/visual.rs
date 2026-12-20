//! These are allocation identities, not engine generation counters. Match the
//! child on both sides of the attachment before interpreting either endpoint.
use super::*;
use ecs::{Entity, VISUAL, World};

struct Rig {
    object: u64,
    bones: u64,
    count: usize,
    slots: u64,
    sockets: usize,
    identity: Value,
}

impl Rig {
    fn read<M: Source>(world: &World<M>, header: &[u8]) -> Result<Option<Self>> {
        if header[0x91] == 0 {
            return Ok(None);
        }
        check(
            header[0x91] <= header[0x90] && header[0x91] < 32,
            "invalid skeleton list",
        )?;
        let m = world.m;
        let slot = m.ptr(wide(header, 0x88), 0)?;
        let object = m.ptr(slot, 8)?;
        let rig = m.at(object, 0, 0x9a)?;
        let count = small(&rig, 0x98) as usize;
        let bones = wide(&rig, 0x40);
        let id = word(&rig, 12);
        let slots = wide(&rig, 0x88);
        let sockets = word(&rig, 0x94) as usize;
        check(
            m.ptr(wide(&rig, 0), 80)? == world.base + world.roots.pose
                && (1..=2048).contains(&count)
                && bones >= 0x10000
                && sockets <= 4096
                && sockets <= word(&rig, 0x90) as usize,
            "unconfirmed posed skeleton",
        )?;
        let identity = json!({"slot":format!("{slot:x}"),"object":format!("{object:x}"),"id":id,
            "name":m.label(id),"bones":format!("{bones:x}"),"count":count});
        Ok(Some(Self {
            object,
            bones,
            count,
            slots,
            sockets,
            identity,
        }))
    }
    fn endpoint(&self, m: &impl Source, kind: u8, index: usize, name: u32) -> Result<Value> {
        let (bone, attachment) = match kind {
            1 => (index, Value::Null),
            2 if index < self.sockets => {
                let socket = m.at(self.slots, index * 104, 48)?;
                let target = small(&socket, 46) as usize;
                check(word(&socket, 40) == name, "socket name changed")?;
                (target, json!({"index":index,"name":m.label(name)}))
            }
            _ => return Err(error("unknown attachment endpoint")),
        };
        check(bone < self.count, "bone index outside skeleton")?;
        let row = m.at(self.bones, bone * 8, 6)?;
        let label = word(&row, 0);
        Ok(
            json!({"rig":format!("{:x}",self.object),"kind":kind,"name":m.label(name),"name_id":name,
            "socket":attachment,"bone":bone,"bone_name":m.label(label),"bone_id":label,"parent":small(&row,4) as i16}),
        )
    }
}

pub(super) struct Model {
    object: u64,
    parent: u64,
    children: u64,
    count: usize,
    identity: Value,
    transform: [f32; 10],
    rig: Option<Rig>,
}

impl Model {
    pub(super) fn read<M: Source>(world: &World<M>, entity: &Entity) -> Result<Self> {
        let location = world
            .component(entity, VISUAL)?
            .ok_or("visual component not published")?;
        let m = world.m;
        let object = m.ptr(location, 0)?;
        let data = m.at(object, 0, 0xd8)?;
        let transform = std::array::from_fn(|i| f32::from_bits(word(&data, 8 + 4 * i)));
        check(
            transform.iter().all(|v| v.is_finite()),
            "unpublished visual transform",
        )?;
        let count = word(&data, 0xc4) as usize;
        check(
            count <= 512 && count <= word(&data, 0xc0) as usize,
            "invalid visual children",
        )?;
        let rig = Rig::read(world, &data)?;
        let parent = wide(&data, 0xc8);
        let children = wide(&data, 0xb8);
        let resource = wide(&data, 0xd0);
        let scene = wide(&data, 0x38);
        let name = if resource == 0 {
            None
        } else {
            m.label(word(&m.at(resource, 0x20, 4)?, 0))
        };
        let identity = json!({"visual":format!("{object:x}"),"resource":format!("{resource:x}"),"resource_name":name,
            "scene":format!("{scene:x}"),"skeleton":rig.as_ref().map(|r|&r.identity)});
        Ok(Self {
            transform,
            object,
            parent,
            children,
            count,
            identity,
            rig,
        })
    }
    pub(super) fn describe(&self) -> &Value {
        &self.identity
    }
    pub(super) fn observation(&self) -> Value {
        json!({"visual":format!("{:x}",self.object),"rotation":self.transform[..4],
            "position":self.transform[4..7],"scale":self.transform[7..]})
    }
    pub(super) fn link(&self, m: &impl Source, child: &Self) -> Result<Value> {
        check(
            self.object != child.object && child.parent == self.object && self.count != 0,
            "visual parent mismatch",
        )?;
        let data = m.at(self.children, 0, self.count * 48)?;
        let mut links = data
            .as_chunks::<48>()
            .0
            .iter()
            .enumerate()
            .filter(|(_, a)| wide(*a, 0) == child.object);
        let (i, row) = links.next().ok_or("child not attached")?;
        check(links.next().is_none(), "ambiguous visual attachment")?;
        let from = child.rig.as_ref().ok_or("missing weapon skeleton")?;
        let to = self.rig.as_ref().ok_or("missing actor skeleton")?;
        let source = from.endpoint(m, row[28], word(row, 8) as usize, word(row, 20))?;
        let target = to.endpoint(m, row[29], word(row, 12) as usize, word(row, 16))?;
        let offset = [36, 40, 44].map(|at| f32::from_bits(word(row, at)));
        check(
            offset.iter().all(|v| v.is_finite()),
            "non-finite attachment offset",
        )?;
        Ok(json!({"index":i,"source":source,"target":target,"flags":word(row,24),"offset":offset}))
    }
}
