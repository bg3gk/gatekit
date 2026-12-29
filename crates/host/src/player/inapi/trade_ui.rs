//! Steam 27290467, keyboard DCTrade. Compare identities across samples,
//! but only dereference objects reached in this locked callback.
use super::{
    Error,
    container_ui::{Ui, copy},
    trade_api,
    ui::{
        identity,
        tree::items::{inventory, model_uuid, order},
    },
};
use gatekit_sdk::inapi::{
    Trade, TradeAction, TradeLocation as Location, TradeMode, TradeRow, UiItemScope, format_uuid,
};
use std::mem::transmute;
type Result<T> = std::result::Result<T, Error>;

#[derive(Clone, PartialEq, Eq)]
pub(super) struct Snapshot {
    pub state: Trade,
    page: u64,
    context: usize,
    local: usize,
    service: usize,
    command: usize,
    actors: Vec<(usize, usize)>,
    bags: Vec<(usize, usize, usize)>,
    bindings: Vec<(usize, usize)>,
}

#[cfg(test)]
pub(super) fn fixture(state: Trade, page: u64) -> Snapshot {
    Snapshot {
        state,
        page,
        context: 1,
        local: 1,
        service: 1,
        command: 1,
        actors: vec![],
        bags: vec![],
        bindings: vec![(2, 3)],
    }
}

fn require(ok: bool) -> Result<()> {
    ok.then_some(()).ok_or(Error::Unavailable)
}
fn integer(base: usize, offset: usize) -> Result<i32> {
    Ok(i32::from_le_bytes(copy(base, offset)?))
}
fn entries(ui: &Ui, base: usize, offset: usize) -> Result<Vec<usize>> {
    order(ui.word(base, offset)?, UiItemScope::Source)
}

impl Snapshot {
    fn actor(&mut self, ui: &Ui, node: usize) -> Result<String> {
        require(ui.word(node, 0)? == ui.peer(0x5597e50, 0x5583280))?;
        self.actors.push((node, ui.word(node, 0xa8)?));
        Ok(format_uuid(model_uuid(node)?))
    }

    // DCTrade exposes raw VMInventory slots, independent of the sorted
    // ListBox projection. Its Objects collection must cover those slots.
    fn bag(&mut self, ui: &Ui, bag: usize, location: Location, owner: &str) -> Result<()> {
        require(ui.word(bag, 0)? == ui.peer(0x55ae550, 0x5599988))?;
        let slots = entries(ui, bag, 0xc0)?;
        if self.state.rows.len() + slots.len() > 512 {
            return Err(Error::Capacity);
        }
        let mut objects = entries(ui, bag, 0xc8)?;
        let mut expected = slots.clone();
        objects.sort_unstable();
        expected.sort_unstable();
        require(objects == expected && !expected.windows(2).any(|p| p[0] == p[1]))?;
        self.bags
            .push((bag, ui.word(bag, 0x100)?, ui.word(bag, 0xc0)?));
        for slot in slots {
            let row = inventory(ui, slot)?;
            let item = ui.word(slot, 0x48)?;
            // ck:719. The item, not its cell or inventory slot, is the
            // MoveTradeItem parameter. Never dispatch TradeItemCommand.
            let price = integer(item, 0x5a8)?;
            let gate = ui.word(item, 0x558)?;
            let movable = self.command != 0
                && matches!(location, Location::Trader | Location::TraderOffer)
                && row.count == 1
                && price > 0
                && (gate == 0 || ui.byte(gate, 0x510)? == 0)
                && entries(ui, item, 0x1e8)?.is_empty();
            self.state.rows.push(TradeRow {
                location,
                owner: owner.to_owned(),
                slot: row.slot.ok_or(Error::Unavailable)? as u16,
                item: format_uuid(row.uuid),
                instance: row.instance,
                quantity: row.count as i32,
                price,
                movable,
            });
            self.bindings.push((slot, item));
        }
        Ok(())
    }
}

fn command(ui: &Ui, dc: usize) -> Result<usize> {
    let c = ui
        .word(dc, 0xa78)?
        .checked_add(16)
        .ok_or(Error::Unavailable)?;
    let vt = ui.word(c, 0)?;
    require(
        vt == ui.peer(0x56d3918, 0x56becd8)
            && ui.word(vt, 0x38)? == ui.peer(0x211a6a0, 0x2119780)
            && ui.word(vt, 0x40)? == ui.peer(0x211a6f0, 0x21197d0)
            && ui.word(c, 0x28)? == dc + 0x40
            && ui.word(c, 0x58)? == dc
            && ui.word(c, 0x60)? == ui.peer(0x1645370, 0x1644300),
    )?;
    Ok(c)
}

fn owner(ui: &Ui, dc: usize, actor: usize) -> Result<(usize, u32)> {
    let game = ui.word(dc, 0x240)?;
    let id = copy::<2>(dc, 0x1c8)?;
    require(ui.word(game, 8)? != 0 && ui.word(actor, 0)? == ui.peer(0x5597e50, 0x5583280))?;
    // SAFETY: ck:515 uses the locked widget's game data and PlayerId.
    let lookup: unsafe extern "C" fn(usize, usize) -> usize =
        unsafe { transmute(ui.peer(0x1301a60, 0x1300a00)) };
    let local = unsafe { lookup(game, dc + 0x1c8) };
    let props = ui.word(actor, 0x420)?;
    if ui.word(local, 0)? != ui.peer(0x55a3e50, 0x558f280)
        || copy::<2>(local, 0x128)? != id
        || ui.word(local, 0x6b8)? != actor
        || ui.word(props, 0)? != ui.peer(0x559a9a8, 0x5585da0)
        || copy::<4>(local, 0x140)? == [255; 4]
        || copy::<4>(props, 0x8f0)? != copy::<4>(local, 0x140)?
        || ui.word(dc, 0xba0)? != actor
    {
        return Err(Error::NotControlled);
    }
    Ok((local, u16::from_le_bytes(id).into()))
}

pub(super) fn sample(ui: &Ui) -> Result<Option<Snapshot>> {
    let Some(node) = ui.page("Trade")? else {
        return Ok(None);
    };
    require(identity::ready())?;
    // SAFETY: current visible widget and sibling pages in the locked root.
    let (page, dc, blocked) = unsafe {
        let mut blocked = false;
        for child in ui.children(ui.root())? {
            let fe = ui.framework(child)?.ok_or(Error::Unavailable)?;
            if !ui.visible(fe) {
                continue;
            }
            require(ui.class_name(fe)? == "ls.UIWidget")?;
            if fe == node {
                require(!ui.flag(ui.prop(fe, ui.peer(0x62274a8, 0x5f9e218), 1)?, 0)?)?;
            } else if ui.flag(ui.prop(fe, ui.peer(0x62274a0, 0x5f9e210), 1)?, 0)?
                || matches!(
                    ui.name(fe)?.as_str(),
                    "Dialog_box" | "GameMenu" | "Dialogue" | "ContextMenu"
                )
            {
                blocked = true;
            }
        }
        let dc = ui.data_context(node)?;
        require(
            ui.word(dc, 0)? == ui.peer(0x55e6c40, 0x55d2040)
                && ui.class_name(dc)? == "gui::DCTrade",
        )?;
        (
            identity::visual(ui, node, true)?,
            dc,
            blocked || !ui.enabled(node),
        )
    };
    require(integer(dc, 0xd7c)? == 0)?;
    let actor = ui.word(dc, 0xb98)?;
    let trader = ui.word(dc, 0xb90)?;
    let (local, player) = owner(ui, dc, actor)?;
    let service = ui.word(dc, 0xbc8)?;
    require(service != 0)?;
    let mode = match ui.byte(dc, 0x790)? {
        0 => TradeMode::Barter,
        3 => TradeMode::Trade,
        _ => return Err(Error::Unavailable),
    };
    let command = if !blocked && mode == TradeMode::Barter && integer(dc, 0xbb4)? == 0 {
        command(ui, dc)?
    } else {
        0
    };
    let mut s = Snapshot {
        page,
        context: dc,
        local,
        service,
        command,
        actors: vec![],
        bags: vec![],
        bindings: vec![],
        state: Trade {
            revision: 0,
            world: 0,
            player,
            mode,
            character: String::new(),
            trader: String::new(),
            party_gold: integer(dc, 0x7a8)?,
            character_total: integer(dc, 0x7c0)?,
            trader_gold: integer(dc, 0x7f8)?,
            trader_total: integer(dc, 0x810)?,
            rows: vec![],
        },
    };
    let character = s.actor(ui, actor)?;
    let vendor = s.actor(ui, trader)?;
    require(character != vendor)?;
    s.bag(ui, ui.word(dc, 0xd90)?, Location::Trader, &vendor)?;
    s.bag(ui, ui.word(dc, 0x828)?, Location::TraderOffer, &vendor)?;
    s.bag(
        ui,
        ui.word(dc, 0x7d8)?,
        Location::CharacterOffer,
        &character,
    )?;
    let members = entries(ui, dc, 0xb78)?;
    require((1..=16).contains(&members.len()))?;
    let mut active = 0;
    for member in members {
        require(ui.word(member, 0)? == ui.peer(0x55ae308, 0x5599740))?;
        let person = ui.word(member, 0x48)?;
        let name = s.actor(ui, person)?;
        active += usize::from(person == actor);
        let bags = entries(ui, member, 0x68)?;
        require((1..=8).contains(&bags.len()))?;
        for bag in bags {
            s.bag(ui, bag, Location::Party, &name)?;
        }
    }
    require(active == 1)?;
    s.state.character = character;
    s.state.trader = vendor;
    Ok(Some(s))
}

pub(super) fn execute(ui: &Ui, snapshot: &Snapshot, action: TradeAction) -> Result<()> {
    let i = trade_api::target(&snapshot.state, &action)?;
    let item = snapshot.bindings[i].1;
    // SAFETY: the command, receiver and item were resolved by this callback.
    let can: unsafe extern "C" fn(usize, usize) -> u8 =
        unsafe { transmute(ui.peer(0x211a6a0, 0x2119780)) };
    require(unsafe { can(snapshot.command, item) } == 1)?;
    let fresh = sample(ui)?.ok_or(Error::Stale)?;
    if &fresh != snapshot {
        return Err(Error::Changed);
    }
    // SAFETY: identical fresh binding after CanExecute. The call may
    // invalidate all rows. Only a new observation can confirm the move.
    let execute: unsafe extern "C" fn(usize, usize) =
        unsafe { transmute(ui.peer(0x211a6f0, 0x21197d0)) };
    unsafe { execute(fresh.command, fresh.bindings[i].1) };
    Ok(())
}
