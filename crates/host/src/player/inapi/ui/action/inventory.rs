//! Inventory interaction. The UI provides an owned snapshot. Only the
//! matching client command drain may issue a request against live ECS data.
use super::{movement::Entry, *};
use crate::player::inapi::{self as game, Field, Local, Source, World, client};
use gatekit_sdk::inapi::{InventoryMove, UiFind, UiQuery};

fn same_control(a: gatekit_sdk::inapi::Controlled, b: gatekit_sdk::inapi::Controlled) -> bool {
    a.target() == b.target() && a.player == b.player
}

pub(in crate::player::inapi) struct Plan {
    pub(in crate::player::inapi) queue: usize,
    changes: u64,
    bag: usize,
    before: Vec<Entry>,
    after: Vec<Entry>,
}

// The addressed list may use a different template. Require the real
// inventory surface to allow an indexed drop for this actor as well.
fn grid(ui: &Ui, scope: Scope, panel: usize, actor: usize, dc: usize) -> Result<()> {
    let path = {
        let mut tree = TREE.try_lock().map_err(|_| Error::Busy)?;
        let query = UiFind::new("CharacterPanel", "InventoryHolder", "list")?;
        let page = tree.sample(ui, scope, UiQuery::Find(query))?;
        let [holder] = page.nodes.as_slice() else {
            return Err(Error::Unavailable);
        };
        tree.action_path(ui, scope, holder.key)?
    };
    let list = *path.last().ok_or(Error::Stale)?;
    require(path.first() == Some(&panel) && interactive(ui, &path)?)?;
    let mut pending = vec![list];
    let mut remaining = 192usize;
    let mut grid = None;
    // SAFETY: traverse only current children under the predicate lock.
    unsafe {
        require(ui.data_context(list)? == actor && ui.class_name(list)? == "ListBox")?;
        while let Some(node) = pending.pop() {
            let kind = ui.class_name(node)?;
            if kind == "ls.LSGrid" {
                require(
                    grid.replace(node).is_none()
                        && ui.data_context(node)? == actor
                        && ui.enabled(node)
                        && ui.visible(node),
                )?;
                let container = ui.prop(node, ui.peer(0x62273d8, 0x5f9e030), 8)?;
                let automatic = ui.prop(node, ui.peer(0x62273a8, 0x5f9e100), 1)?;
                let allow = ui.prop(node, ui.peer(0x62034c0, 0x5f7a1b0), 1)?;
                require(
                    ui.word(container, 0)? == ui.word(actor, 0x388)?
                        && !ui.flag(automatic, 0)?
                        && ui.flag(allow, 0)?,
                )?;
                continue;
            }
            if node != list && matches!(kind.as_str(), "ListBox" | "ListBoxItem") {
                continue;
            }
            let (n, child) = ui.visual_slots(node)?;
            remaining = remaining.checked_sub(n as usize).ok_or(Error::Capacity)?;
            for i in 0..n {
                let ch = child(node, i);
                require(ch != 0 && ui.word(ch, 0xa8)? == node)?;
                pending.push(ch);
            }
        }
    }
    let grid = grid.ok_or(Error::Unavailable)?;
    // ck:423, 534, 535. Evaluate both predicates, never start a drag.
    for (offset, parameter, handler) in [
        (0x5e8, list, ui.peer(0x15af820, 0x15ae790)),
        (0x4f8, grid, ui.peer(0x15bb318, 0x15ba288)),
    ] {
        let cmd = ui
            .word(dc, offset)?
            .checked_add(0x10)
            .ok_or(Error::Unavailable)?;
        let table = ui.word(cmd, 0)?;
        let can = ui.peer(0x211a6a0, 0x2119780);
        require(
            table == ui.peer(0x56d3918, 0x56becd8)
                && ui.word(table, 0x38)? == can
                && ui.word(cmd, 0x28)? == dc + 0x40
                && ui.word(cmd, 0x38)? == dc
                && ui.word(cmd, 0x58)? == dc
                && ui.word(cmd, 0x60)? == handler,
        )?;
        // SAFETY: checked current command interface and typed parameter.
        let predicate: unsafe extern "C" fn(usize, usize) -> u8 = unsafe { transmute(can) };
        require(unsafe { predicate(cmd, parameter) } == 1)?;
    }
    Ok(())
}

fn snapshot(
    pred: usize,
    session: &image::Session,
    request: ActivationRequest,
    prior: Option<&Plan>,
) -> Result<(usize, u64, usize, Vec<Entry>)> {
    let ui = locked(pred, session, request)?;
    let key = request.move_item.ok_or(Error::Invalid)?.item;
    let scope0 = scope()?;
    let changes = identity::changes();
    let path = TREE
        .try_lock()
        .map_err(|_| Error::Busy)?
        .action_path(&ui, scope0, key.owner)?;
    let panel = *path.first().ok_or(Error::Stale)?;
    let (actor, selected, dc) = tabs::character(&ui, panel)?;
    if actor.target() != request.actor || actor.player != request.player {
        return Err(Error::NotControlled);
    }
    let tab = tabs::read(&ui, panel)?;
    require(tab[0].tab.selected && tab[0].tab.content_visible && interactive(&ui, &path)?)?;
    if prior.is_none() {
        grid(&ui, scope0, panel, selected, dc)?;
        if changes != identity::changes()
            || TREE
                .try_lock()
                .map_err(|_| Error::Busy)?
                .action_path(&ui, scope0, key.owner)?
                != path
        {
            return Err(Error::Changed);
        }
        let (current, model, context) = tabs::character(&ui, panel)?;
        if !same_control(current, actor) || (model, context) != (selected, dc) {
            return Err(Error::Changed);
        }
    }
    let owner = ui.owner(request.actor, request.player)?;
    let drag = ui.word(owner.ui, 0x6b8)?;
    if ui.word(drag, 0xf0)? != request.actor.instance as usize
        || ui.word(drag, 0x208)? != 0
        || ui.byte(drag, 0x210)? != 0
        || u32::from_le_bytes(copy(ui.word(drag, 0x110)?, 0x20)?) != 0
    {
        return Err(Error::Busy);
    }
    let mut tree = TREE.try_lock().map_err(|_| Error::Busy)?;
    if tree.action_path(&ui, scope0, key.owner)? != path {
        return Err(Error::Stale);
    }
    let (bag, rows) = tree.bag(
        &ui,
        *path.last().ok_or(Error::Stale)?,
        selected,
        key,
        prior.is_none(),
    )?;
    if changes != identity::changes() || scope0 != scope()? {
        return Err(Error::Changed);
    }
    if let Some(plan) = prior
        && movement::matches(&rows, &plan.after)
    {
        tree.invalidate_bag(selected);
    }
    Ok((dc + 0x40, changes, bag, rows))
}

pub(in crate::player::inapi) fn prepare(
    pred: usize,
    session: &image::Session,
    request: ActivationRequest,
) -> Result<Plan> {
    let (queue, changes, bag, before) = snapshot(pred, session, request, None)?;
    let after = movement::expected(&before, request.move_item.ok_or(Error::Invalid)?)
        .ok_or(Error::Invalid)?;
    Ok(Plan {
        queue,
        changes,
        bag,
        before,
        after,
    })
}

impl Plan {
    pub(in crate::player::inapi) fn same_inventory(&self, other: &Self) -> bool {
        self.queue == other.queue
            && self.bag == other.bag
            && self.changes == other.changes
            && movement::matches(&self.before, &other.before)
    }

    pub(in crate::player::inapi) fn confirm(
        &self,
        pred: usize,
        session: &image::Session,
        request: ActivationRequest,
    ) -> Result<bool> {
        let (queue, _, bag, rows) = snapshot(pred, session, request, Some(self))?;
        if queue != self.queue || bag != self.bag {
            return Err(Error::Changed);
        }
        if movement::matches(&rows, &self.before) {
            return Ok(false);
        }
        if !movement::matches(&rows, &self.after) {
            return Err(Error::Changed);
        }
        self.verify(request, &self.after)?;
        Ok(true)
    }

    fn verify(&self, request: ActivationRequest, rows: &[Entry]) -> Result<usize> {
        let (_, world, _, _) = game::observe(Some(request.actor.world), |s, p, _| {
            let server = World::server(s, p.base, p.server())?;
            let uuid = Field::new(p.party.uuid, 2082, 16).resolve(&server)?;
            let [actor] = server.find(uuid, &[game::canonical(request.actor.uuid)])?;
            check(
                &server,
                p.party,
                actor.ok_or(Error::Stale)?.handle,
                None,
                rows,
            )?;
            game::unchanged(server.anchor, World::server(s, p.base, p.server())?.anchor)?;
            game::in_world(s, p, |w| {
                check(w, p.party, request.actor.instance, Some(self.bag), rows)?;
                Ok(w.anchor[3] as usize)
            })
        })?;
        Ok(world)
    }

    pub(in crate::player::inapi) fn send(
        &self,
        session: &image::Session,
        ctx: usize,
        request: ActivationRequest,
        commit: impl FnOnce() -> Result<()>,
    ) -> Result<()> {
        let m = request.move_item.ok_or(Error::Invalid)?;
        let world = self.verify(request, &self.before)?;
        let context = usize::from_le_bytes(copy(ctx, 0)?);
        require(usize::from_le_bytes(copy(context, 0)?) == world)?;
        let vk = session.image.name == "bg3.exe";
        let index = u32::from_le_bytes(copy(session.base, if vk { 0x62e37c4 } else { 0x605a014 })?)
            as usize;
        require(index < 65536)?;
        let systems = usize::from_le_bytes(copy(world, 0x30)?);
        let protocol = usize::from_le_bytes(copy(systems, index * 0xf8)?);
        require(protocol >= 65536 && u32::from_le_bytes(copy(protocol, 0x6c)?) == 0)?;
        let item = self
            .before
            .iter()
            .find(|row| row.uuid == m.item.uuid)
            .ok_or(Error::Stale)?
            .instance;
        let dest = [m.to as u16, 1];
        let address = session.base + if vk { 0x1fa8da0 } else { 0x1fa7b60 };
        if identity::changes() != self.changes {
            return Err(Error::Changed);
        }
        commit()?;
        // SAFETY: Steam 27290467, the same synchronous call and optional
        // slot layout as the single-item branch in the panel drop handler.
        // The ECS world and context belong to this command drain only.
        type Move =
            unsafe extern "C" fn(usize, &u64, &usize, &usize, &[u16; 2], u32, &usize, u8, u8, u8);
        let submit: Move = unsafe { transmute(address) };
        unsafe {
            submit(
                context,
                &request.actor.instance,
                &item,
                &self.bag,
                &dest,
                0,
                &self.bag,
                0,
                0,
                0,
            )
        };
        // The same-inventory branch appends one 48-byte MoveToSlot request.
        // Confirm the payload before returning control to its consumer.
        let count = u32::from_le_bytes(copy(protocol, 0x6c)?);
        if count != 1 {
            return Err(Error::Changed);
        }
        let data = usize::from_le_bytes(copy(protocol, 0x60)?);
        let payload = copy::<48>(data, 0)?;
        if !matches_payload(&payload, self.bag, m.from as u16, m.to as u16) {
            return Err(Error::Changed);
        }
        Ok(())
    }
}

fn matches_payload(payload: &[u8; 48], bag: usize, from: u16, to: u16) -> bool {
    payload[..8] == bag.to_le_bytes()
        && payload[8..10] == from.to_le_bytes()
        && payload[10..12] == to.to_le_bytes()
        && payload[12..16] == [0; 4]
        && payload[40] == 1
}

#[test]
fn control_survives_a_fresh_sample_but_not_replacement() {
    use gatekit_sdk::inapi::Controlled;
    let a = Controlled {
        world: 1,
        player: 1,
        uuid: [1; 16],
        instance: 9,
        revision: 10,
        age_micros: 1,
    };
    let b = Controlled {
        revision: 11,
        age_micros: 8,
        ..a
    };
    assert!(same_control(a, b));
    assert!(!same_control(a, Controlled { instance: 10, ..b }));
    assert!(!same_control(a, Controlled { player: 2, ..b }));
    assert!(!same_control(a, Controlled { world: 2, ..b }));
}

#[test]
fn dispatch_requires_the_exact_whole_stack_request() {
    let mut data = [0u8; 48];
    data[0] = 9;
    data[10] = 16;
    data[40] = 1;
    assert!(matches_payload(&data, 9, 0, 16));
    for offset in [0, 7, 8, 9, 10, 11, 12, 15, 40] {
        let mut other = data;
        other[offset] ^= 1;
        assert!(!matches_payload(&other, 9, 0, 16));
    }
}

// Check both worlds by UUID. Only the client shares VM instance handles.
fn check(
    w: &World<'_, Local>,
    l: game::Layout,
    actor: u64,
    expected: Option<usize>,
    rows: &[Entry],
) -> client::Result<()> {
    let s = w.m;
    let entity = w.entity(actor)?;
    let owner = Field::new(l.inventory_owner, 877, 24).resolve(w)?;
    let at = w.column(&entity, owner)?.ok_or(Error::NotControlled)?;
    let bag = u64::from_le_bytes(s.at(at, 16, 8)?.try_into().unwrap());
    if expected.is_some_and(|id| id != bag as usize) {
        return Err(Error::NotControlled.into());
    }
    let inventory = w.entity(bag)?;
    let field =
        |v, d, id, size| Field::new(if l == game::VULKAN { v } else { d }, id, size).resolve(w);
    let container = field(0x6307b70, 0x607e3c0, 868, 64)?;
    let data = field(0x6307b84, 0x607e3d4, 869, 4)?;
    let parent = field(0x6307b7c, 0x607e3cc, 872, 8)?;
    let locked = field(0x6307b74, 0x607e3c4, 871, 1)?;
    let stack = field(0x6307b68, 0x607e3b8, 878, 32)?;
    let owned = w.column(&inventory, parent)?.ok_or(Error::NotControlled)?;
    if s.at(owned, 0, 8)? != actor.to_le_bytes() || w.column(&inventory, locked)?.is_some() {
        return Err(Error::NotControlled.into());
    }
    let ty = w.column(&inventory, data)?.ok_or(Error::Unavailable)?;
    let desc = s.at(ty, 0, 4)?;
    let limit = u16::from_le_bytes([desc[2], desc[3]]);
    require(desc[0] == 0 && (limit == 0 || limit as u32 > InventoryMove::MAX_SLOT))?;
    let map = w.column(&inventory, container)?.ok_or(Error::Stale)?;
    let bytes = s.at(map, 0, 64)?;
    client::Map::new(&bytes, 512)?;
    let (keys, n) = client::array(&bytes, 32, 512)?;
    if n != rows.len() || n == 0 {
        return Err(Error::Changed.into());
    }
    let keys = s.at(keys, 0, n * 2)?;
    let values = s.at(s.ptr(map, 48)?, 0, n * 16)?;
    let mut slots = std::collections::BTreeMap::new();
    for (key, value) in keys
        .as_chunks::<2>()
        .0
        .iter()
        .zip(values.as_chunks::<16>().0)
    {
        slots.insert(
            u16::from_le_bytes(*key),
            u64::from_le_bytes(value[..8].try_into().unwrap()),
        );
    }
    let uuid = Field::new(l.uuid, 2082, 16).resolve(w)?;
    let member = Field::new(l.inventory_member, 873, 16).resolve(w)?;
    for row in rows {
        let slot = (row.slot as u16).to_le_bytes();
        let handle = slots.remove(&(row.slot as u16)).ok_or(Error::Changed)?;
        if expected.is_some() && handle != row.instance as u64 {
            return Err(Error::Stale.into());
        }
        let item = w.entity(handle)?;
        if let Some(at) = w.column(&item, stack)? {
            let arrays = s.at(at, 0, 32)?;
            let (items, ni) = client::array(&arrays, 0, 512)?;
            let (entries, ne) = client::array(&arrays, 16, 512)?;
            // Only the direct, single-member stack form is supported.
            require(ni == 1 && ne == 1 && s.at(items, 0, 8)? == handle.to_le_bytes())?;
            let quantity = s.at(entries, 0, 8)?;
            if quantity[..2] != [0, 0] || quantity[4..] != row.count.to_le_bytes() {
                return Err(Error::Changed.into());
            }
        } else if row.count != 1 {
            return Err(Error::Changed.into());
        }
        let id = w.column(&item, uuid)?.ok_or(Error::Stale)?;
        let loc = w.column(&item, member)?.ok_or(Error::Changed)?;
        let fields = s.at(loc, 0, 10)?;
        if s.at(id, 0, 16)? != game::canonical(row.uuid)
            || fields[..8] != bag.to_le_bytes()
            || fields[8..] != slot
        {
            return Err(Error::Changed.into());
        }
    }
    Ok(())
}
