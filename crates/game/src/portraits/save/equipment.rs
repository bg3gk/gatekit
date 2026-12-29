use super::*;

pub(super) struct Inventory {
    entities: HashMap<[u8; 16], u32>,
}

impl Inventory {
    pub(super) fn new(c: &Components) -> io::Result<Self> {
        let ids = c.sequence::<16>(c.payload, 8, 1 << 20)?;
        let mut entities = HashMap::with_capacity(ids.len());
        for (index, id) in ids.iter().enumerate() {
            if entities.insert(*id, index as u32).is_some() {
                // Keep unrelated duplicates from invalidating intact actors.
                entities.insert(*id, u32::MAX);
            }
        }
        Ok(Self { entities })
    }

    pub(super) fn gear(&self, c: &Components, actor: u32) -> io::Result<Vec<Value>> {
        let b = c.payload;
        let entity = |r: &[u8], at: usize| -> io::Result<u32> {
            let guid = bytes::<16>(b, offset(r, at)?)?;
            self.entities
                .get(&guid)
                .copied()
                .filter(|&v| v != u32::MAX)
                .ok_or_else(|| fail("Unknown or ambiguous inventory entity"))
        };
        let owned = c.selected_rows("game.inventory.v0.OwnerComponent", 24, Some(&[actor]))?;
        let inv = owned
            .get(&actor)
            .ok_or_else(|| fail("Missing actor inventory"))?;
        let main = entity(inv, 16)?;
        let mut slots = BTreeMap::new();
        for entry in c.sequence::<8>(inv, 0, 32)? {
            let id = entity(entry, 0)?;
            if id == main {
                continue;
            }
            let owners = c.selected_rows("game.inventory.v1.IsOwnedComponent", 8, Some(&[id]))?;
            if entity(
                owners
                    .get(&id)
                    .ok_or_else(|| fail("Missing inventory owner"))?,
                0,
            )? != actor
            {
                return Err(fail("Inconsistent inventory owner"));
            }
            let data = c.selected_rows("game.inventory.v1.ContainerComponent", 32, Some(&[id]))?;
            let row = data
                .get(&id)
                .ok_or_else(|| fail("Missing equipment container"))?;
            if *row == [0xff; 32] {
                continue;
            }
            let keys = c.sequence::<2>(row, 0, 512)?;
            let values = c.sequence::<8>(row, 16, 512)?;
            if keys.len() != values.len() {
                return Err(fail("Equipment map size mismatch"));
            }
            for (key, value) in keys.iter().zip(values) {
                let slot = u16::from_le_bytes(*key);
                // The portrait omits helmets, weapons and lower-body gear.
                if !matches!(slot, 1 | 2 | 17) {
                    continue;
                }
                let item = entity(b, offset(value, 0)?)?;
                if slots.insert(slot, (item, id)).is_some() {
                    return Err(fail("Ambiguous equipment slot"));
                }
            }
        }
        let ids: Vec<_> = slots.values().map(|&(item, _)| item).collect();
        if ids.is_empty() {
            return Ok(vec![]);
        }
        let rows = |name: &str, size| c.selected_rows(name, size, Some(&ids));
        let members = rows("game.inventory.v0.MemberComponent", 8)?;
        let wield = rows("game.inventory.v0.WieldingComponent", 8)?;
        let dyes = c
            .optional_rows("game.item.v0.DyeComponent", 16, Some(&ids))?
            .unwrap_or_default();
        let templates = rows(TEMPLATE, 24)?;
        let visuals = rows(VISUAL, 56)?;
        let mut layers = Vec::new();
        for (slot, (item, container)) in slots {
            let p = offset(
                members
                    .get(&item)
                    .ok_or_else(|| fail("Missing equipment member"))?,
                0,
            )?;
            let link = span(b, p, 10)?;
            if entity(link, 0)? != container
                || u16::from_le_bytes(bytes(link, 8)?) != slot
                || entity(
                    wield
                        .get(&item)
                        .ok_or_else(|| fail("Missing equipment wielder"))?,
                    0,
                )? != actor
            {
                return Err(fail("Inconsistent equipped item references"));
            }
            let template = text(
                b,
                templates
                    .get(&item)
                    .ok_or_else(|| fail("Missing item template"))?,
                0,
            )?;
            let visual = visuals
                .get(&item)
                .ok_or_else(|| fail("Missing item visual"))?;
            layers.push(json!({"slot":slot,"item_guid":lsf::guid(&c.entity(item)?)?,
                "template":template,"visual_template":text(b,visual,0)?,"icon":text(b,visual,32)?,
                "dye":dyes.get(&item).map(|x|lsf::guid(x)).transpose()?}));
        }
        Ok(layers)
    }
}
