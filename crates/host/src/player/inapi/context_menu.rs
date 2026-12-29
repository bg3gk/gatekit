//! Steam 27290467, keyboard and mouse. Ask the game to build its world
//! menu, then invoke the realized Open item's own command and parameter.
//! All Noesis and native addresses are borrowed for one UI callback.
use super::{
    Error,
    container_ui::{Owner, Ui, copy},
    in_world, observe, opening,
};
use gatekit_sdk::inapi::OpenRequest;
use std::mem::transmute;

type Result<T> = std::result::Result<T, Error>;

const OPEN: u32 = 3;
const NO_ENTITY: u64 = 0xffc0_0000_0000_0000;
const MAX_ROWS: usize = 48;

fn require(ok: bool) -> Result<()> {
    ok.then_some(()).ok_or(Error::Unavailable)
}

fn dword(at: usize, offset: usize) -> Result<u32> {
    Ok(u32::from_le_bytes(copy(at, offset)?))
}

// No dialogue, other container, combat, turn mode, casting or controller UI.
fn preflight(ui: &Ui, request: OpenRequest) -> Result<(Owner, u64)> {
    opening::validate(request)?;
    let owner = ui.owner(request.actor, request.player)?;
    require(ui.byte(ui.peer(0x63da3e8, 0x6150c08), 0)? == 0)?;
    if ui.word(owner.ui, 0x708)? != 0 {
        return Err(Error::Busy);
    }
    let (_, world, _, _) = observe(Some(request.actor.world), |source, proof, _| {
        in_world(source, proof, |world| {
            let actor = world.entity(request.actor.instance)?;
            for (v, d) in [
                (0x62f0f08, 0x6067758),
                (0x6307b40, 0x607e390),
                (0x630795c, 0x607e1ac),
            ] {
                let kind = world.kind(ui.peer(v, d) - ui.base())?;
                if world.column(&actor, kind)?.is_some() {
                    return Err(Error::Busy.into());
                }
            }
            Ok(world.anchor[3])
        })
    })?;
    Ok((owner, world))
}

fn hud(ui: &Ui) -> Result<usize> {
    let mut required = [0; 4];
    // SAFETY: only inspect direct children of this callback's content root.
    unsafe {
        let children = ui.children(ui.root())?;
        require(children.len() <= 80)?;
        for child in children {
            let Some(fe) = ui.framework(child)? else {
                continue;
            };
            if !ui.visible(fe) {
                continue;
            }
            let index = match ui.name(fe)?.as_str() {
                "WorldContextMenu" => 0,
                "HotBar" => 1,
                "Minimap" => 2,
                "HudIndicator" => 3,
                "TargetInfo" | "TurnModeInfo" | "CombatantsOverlay" | "WorldTooltips"
                | "CombatLog" | "OverheadInfo" | "PassiveRoll" | "AlwaysOnTopOverlay"
                | "CursorText" | "PlayerPortraits" | "Overlay" | "NotificationWidget"
                | "DragAndDropPreview" | "ScreenFade" | "CrossplayOverlay" => continue,
                _ => return Err(Error::Busy),
            };
            if required[index] != 0 {
                return Err(Error::Ambiguous);
            }
            required[index] = fe;
        }
    }
    require(!required.contains(&0))?;
    Ok(required[0])
}

#[derive(PartialEq, Eq)]
struct Menu {
    popup: usize,
    model: usize,
    reference: usize,
    target: u64,
    open: bool,
    visible: bool,
}

impl Menu {
    fn idle(&self) -> bool {
        !self.open && !self.visible && self.target == NO_ENTITY
    }

    fn ready(&self, expected: u64) -> Result<bool> {
        if self.target == NO_ENTITY {
            return Ok(false);
        }
        require(self.target == expected)?;
        Ok(self.open && self.visible)
    }
}

fn menu(ui: &Ui) -> Result<Menu> {
    let page = hud(ui)?;
    // SAFETY: resolve the attached ContextMenu only on WorldContextEntity.
    unsafe {
        let entity = ui.find(page, c"WorldContextEntity")?;
        require(ui.class_name(entity)? == "ls.LSEntityObject" && ui.visible(entity))?;
        let model = ui.data_context(entity)?;
        require(
            ui.word(model, 0)? == ui.peer(0x55c8e48, 0x55b4228)
                && ui.word(model, 0x10)? == ui.peer(0x55c8e10, 0x55b4250),
        )?;
        let popup = ui.word(ui.prop(entity, ui.peer(0x6204680, 0x5f7b370), 8)?, 0)?;
        require(ui.class_name(popup)? == "ls.ContextMenu")?;
        // A new menu wraps the invalid handle. Closing a menu may instead
        // clear the reference. Never treat a hidden live handle as empty.
        let reference = ui.word(model, 0x88)?;
        let target = if reference == 0 {
            NO_ENTITY
        } else {
            require(ui.word(reference, 0)? == ui.peer(0x56d0e68, 0x56bc1e8))?;
            ui.word(reference, 0x10)? as u64
        };
        Ok(Menu {
            popup,
            model,
            reference,
            target,
            open: ui.flag(ui.prop(popup, ui.peer(0x6204638, 0x5f7b328), 1)?, 0)?,
            visible: ui.flag(model, 0x70)?,
        })
    }
}

fn queue_slot(capacity: usize, head: usize, buffer: usize) -> Result<(usize, usize)> {
    require((1..=65536).contains(&capacity) && buffer != 0 && head <= isize::MAX as usize)?;
    let slot = buffer
        .checked_add((head % capacity) * 64)
        .ok_or(Error::Unavailable)?;
    Ok((slot, (head / capacity) * 2))
}

// Check the exact producer generation. A full ring must never turn a
// request to display the menu into a wait on the UI thread.
fn queue_ready(ui: &Ui, owner: Owner, world: u64) -> Result<()> {
    let index = dword(ui.peer(0x631d960, 0x60941b0), 0)? as usize;
    let current = ui.word(ui.word(ui.peer(0x6292868, 0x6008f98), 0)?, 0)?;
    require(current as u64 == world && index < 8192)?;
    let system = ui.word(ui.word(current, 0x30)?, index * 0xf8)?;
    let scale = f32::from_bits(dword(ui.word(owner.game, 0x2c8)?, 0xdc)?);
    require((0.25..=8.).contains(&scale))?;
    let (slot, sequence) = queue_slot(
        ui.word(system, 0x40)?,
        ui.word(system, 0x80)?,
        ui.word(system, 0x48)?,
    )?;
    if ui.word(slot, 0)? != sequence {
        return Err(Error::Busy);
    }
    Ok(())
}

/// # Safety
/// Run once immediately after the stock UI predicate update, still under
/// its owner lock. The caller owns the single pending operation.
pub(in crate::player) unsafe fn popup(pred: usize, request: OpenRequest) -> Result<()> {
    let ui = unsafe { Ui::from_pred(pred)? };
    let (owner, world) = preflight(&ui, request)?;
    let current = menu(&ui)?;
    if !current.idle() {
        return Err(Error::Busy);
    }
    queue_ready(&ui, owner, world)?;
    // This point only places the menu. The second reference supplies the
    // exact world entity independently of cursor, camera or screen size.
    const POINT: u64 = (360f32.to_bits() as u64) << 32 | 512f32.to_bits() as u64;
    let empty = [NO_ENTITY, 0];
    let target = [request.container.instance, world];
    let show: unsafe extern "C" fn(usize, u64, *const u16, *const [u64; 2], *const [u64; 2]) =
        unsafe { transmute(ui.peer(0x131f160, 0x131e100)) };
    unsafe { show(owner.game, POINT, &owner.id, &empty, &target) };
    Ok(())
}

#[derive(Clone, Copy, PartialEq, Eq)]
struct Row {
    model: usize,
    id: u32,
    action: u32,
    enabled: bool,
    legal: bool,
    warning: u8,
}

fn choose(rows: &[Row]) -> Result<Row> {
    let mut selected = None;
    for (i, &row) in rows.iter().enumerate() {
        if rows[..i]
            .iter()
            .any(|other| other.id == row.id || other.model == row.model)
        {
            return Err(Error::Ambiguous);
        }
        if row.action == OPEN && selected.replace(row).is_some() {
            return Err(Error::Ambiguous);
        }
    }
    let row = selected.ok_or(Error::Unavailable)?;
    require(row.enabled && row.legal && row.warning == 0)?;
    Ok(row)
}

// The collection and the visual tree can have different orders.
fn open_row(ui: &Ui, source: usize) -> Result<Row> {
    let data = ui.word(source, 0x18)?;
    let n = dword(source, 0x20)? as usize;
    require((1..=MAX_ROWS).contains(&n) && n <= dword(source, 0x24)? as usize)?;
    let mut rows = Vec::with_capacity(n);
    for i in 0..n {
        let model = ui.word(data, i * 8)?;
        require(
            ui.word(model, 0)? == ui.peer(0x55e8aa8, 0x55d3ea0)
                && ui.word(model, 0x10)? == ui.peer(0x55e8a70, 0x55d3e68)
                && !ui.flag(model, 0xc8)?,
        )?;
        rows.push(Row {
            model,
            id: dword(model, 0xe0)?,
            action: dword(model, 0xf8)?,
            enabled: ui.flag(model, 0x80)?,
            legal: ui.flag(model, 0xb0)?,
            warning: ui.byte(model, 0x110)?,
        });
    }
    choose(&rows)
}

/// # Safety
/// The popup is the attached menu in this callback's live tree.
unsafe fn visual(ui: &Ui, popup: usize, model: usize) -> Result<Option<usize>> {
    let mut stack = vec![popup];
    let mut count = 0;
    let mut result = None;
    while let Some(node) = stack.pop() {
        count += 1;
        // SAFETY: each node came from the same live visual tree.
        unsafe {
            if let Some(fe) = ui.framework(node)?
                && ui.class_name(fe)? == "ls.ContextMenuItem"
                && ui.data_context(fe)? == model
            {
                require(ui.enabled(fe) && ui.visible(fe))?;
                if result.replace(fe).is_some() {
                    return Err(Error::Ambiguous);
                }
            }
            stack.extend(ui.children(node)?);
            require(count + stack.len() <= 768)?;
        }
    }
    Ok(result)
}

// ContextActionPressed indexes a different, native vector using ActionId.
// The builder resets that context immediately after copying the chosen row.
fn native_open(row: &[u8; 0x80], target: u64) -> bool {
    row[0x18..0x20] == target.to_le_bytes()
        && row[0x70..0x74] == 1u32.to_le_bytes()
        && row[0x74..0x78] == OPEN.to_le_bytes()
        && row[0x7a..0x7c] == [1, 1]
}

fn native_row(ui: &Ui, owner: Owner, request: OpenRequest, id: u32) -> Result<usize> {
    let context = ui.word(owner.ui, 0x7f0)?;
    let table = ui.word(context, 0)?;
    require(
        table == ui.peer(0x56bbd18, 0x56a70b0)
            && ui.word(table, 0x20)? == ui.peer(0x12087b0, 0x1207740)
            // The builder also copies a separate list at +0x18. Only
            // accept the single-target form, with no extra entries.
            && dword(context, 0x24)? == 0
            && ui.word(context, 0x28)? as u64 == request.container.instance
            && ui.word(context, 0x30)? as u64 == request.actor.instance,
    )?;
    let count = dword(context, 0x5c)?;
    require(id < count && count <= dword(context, 0x58)? && count as usize <= MAX_ROWS)?;
    let data = ui.word(context, 0x50)?;
    let record = copy(data, id as usize * 0x80)?;
    require(native_open(&record, request.container.instance))?;
    Ok(data)
}

#[derive(PartialEq, Eq)]
struct Binding {
    owner: Owner,
    world: u64,
    menu: Menu,
    source: usize,
    row: Row,
    native: usize,
    item: usize,
    command: usize,
    parameter: usize,
}

fn binding(ui: &Ui, request: OpenRequest) -> Result<Option<Binding>> {
    let (owner, world) = preflight(ui, request)?;
    let menu = menu(ui)?;
    if !menu.ready(request.container.instance)? {
        return Ok(None);
    }
    // SAFETY: read the stock ItemsSource from this player's attached popup.
    let source = ui.word(
        unsafe { ui.prop(menu.popup, ui.peer(0x6203be0, 0x5f7a8d0), 8)? },
        0,
    )?;
    if source == 0 || dword(source, 0x20)? == 0 {
        return Ok(None);
    }
    let row = open_row(ui, source)?;
    let Some(item) = (unsafe { visual(ui, menu.popup, row.model)? }) else {
        return Ok(None);
    };
    let native = native_row(ui, owner, request, row.id)?;

    // Only the verified MenuItem ICommandSource adjustment and its actual
    // bound ICommand and boxed parameter authorize a call.
    let interface = item.checked_add(0x2a8).ok_or(Error::Unavailable)?;
    let methods = ui.word(interface, 0)?;
    let getter = ui.peer(0x46b0200, 0x4695de0);
    require(
        ui.word(methods, 0x30)? == getter
            && ui.word(methods, 0x38)? == ui.peer(0x46b0190, 0x4695d70),
    )?;
    let (component, parameter, command) = unsafe {
        let get: unsafe extern "C" fn(usize) -> usize = transmute(getter);
        (
            ui.word(ui.prop(item, ui.peer(0x62048c0, 0x5f7b5b0), 8)?, 0)?,
            ui.word(ui.prop(item, ui.peer(0x62048b8, 0x5f7b5a8), 8)?, 0)?,
            get(interface),
        )
    };
    require(
        component.checked_add(0x10) == Some(command)
            && unsafe { ui.class(parameter)? } == ui.word(ui.peer(0x628f5e0, 0x6005d58), 0)?
            && dword(parameter, 0x10)? == row.id,
    )?;
    let table = ui.word(command, 0)?;
    let dc = ui.word(command, 0x58)?;
    require(
        table == ui.peer(0x56d3918, 0x56becd8)
            && ui.word(table, 0x38)? == ui.peer(0x211a6a0, 0x2119780)
            && ui.word(table, 0x40)? == ui.peer(0x211a6f0, 0x21197d0)
            && ui.word(dc, 0x5f8)? == component
            && dc.checked_add(0x40) == Some(ui.word(command, 0x28)?)
            && ui.word(command, 0x38)? == dc
            && ui.word(command, 0x40)? == ui.peer(0x15adff0, 0x15acf60)
            && ui.word(command, 0x60)? == ui.peer(0x15ae3f0, 0x15ad360)
            && ui.word(dc, 0x240)? == owner.game
            && u16::from_le_bytes(copy(dc, 0x1c8)?) == owner.id,
    )?;
    Ok(Some(Binding {
        owner,
        world,
        menu,
        source,
        row,
        native,
        item,
        command,
        parameter,
    }))
}

/// # Safety
/// Same owner and phase as `popup`. `before` must retire the pending
/// submission without invoking game code or releasing the UI lock.
/// False means the popup is still pending. True means Execute was called,
/// with no claim about the result of that deferred command.
pub(in crate::player) unsafe fn execute(
    pred: usize,
    request: OpenRequest,
    before: impl FnOnce() -> Result<()>,
) -> Result<bool> {
    let ui = unsafe { Ui::from_pred(pred)? };
    let Some(bound) = binding(&ui, request)? else {
        return Ok(false);
    };
    let can: unsafe extern "C" fn(usize, usize) -> u8 =
        unsafe { transmute(ui.peer(0x211a6a0, 0x2119780)) };
    let run: unsafe extern "C" fn(usize, usize) =
        unsafe { transmute(ui.peer(0x211a6f0, 0x21197d0)) };
    // CanExecute may use a default predicate. Recheck both row eligibility
    // and binding after it returns, before spending the submission.
    require(unsafe { can(bound.command, bound.parameter) } == 1)?;
    if binding(&ui, request)?.as_ref() != Some(&bound) {
        return Err(Error::Stale);
    }
    before()?;
    unsafe { run(bound.command, bound.parameter) };
    Ok(true)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fresh_and_closed_menus_are_idle_only_without_a_live_target() {
        let mut menu = Menu {
            popup: 1,
            model: 2,
            reference: 3,
            target: NO_ENTITY,
            open: false,
            visible: false,
        };
        assert!(menu.idle());
        assert!(!menu.ready(7).unwrap());
        menu.reference = 0;
        assert!(menu.idle());
        menu.reference = 4;
        menu.target = 7;
        assert!(!menu.idle());
        assert!(!menu.ready(7).unwrap());
        assert!(menu.ready(8).is_err());
        menu.visible = true;
        assert!(!menu.ready(7).unwrap());
        menu.open = true;
        assert!(menu.ready(7).unwrap());
        menu.target = NO_ENTITY;
        assert!(!menu.idle());
        assert!(!menu.ready(7).unwrap());
    }

    const ROW: Row = Row {
        model: 13,
        id: 2,
        action: OPEN,
        enabled: true,
        legal: true,
        warning: 0,
    };

    #[test]
    fn open_uses_the_bound_id_not_the_first_item_or_action_type() {
        let other = Row {
            model: 11,
            id: OPEN,
            action: 7,
            legal: false,
            ..ROW
        };
        for rows in [[other, ROW], [ROW, other]] {
            assert_eq!(choose(&rows).unwrap().id, 2);
        }
        assert!(choose(&[other]).is_err());
        for ambiguous in [
            Row {
                action: OPEN,
                ..other
            },
            Row {
                id: ROW.id,
                ..other
            },
            Row {
                model: ROW.model,
                ..other
            },
        ] {
            assert!(matches!(choose(&[ROW, ambiguous]), Err(Error::Ambiguous)));
        }
    }

    #[test]
    fn type_alone_cannot_authorize_open() {
        for blocked in [
            Row {
                legal: false,
                ..ROW
            },
            Row {
                enabled: false,
                ..ROW
            },
            Row { warning: 1, ..ROW },
        ] {
            assert!(choose(&[blocked]).is_err());
        }
    }

    #[test]
    fn native_record_must_match_full_handle_action_and_both_permissions() {
        let target = 0x0180_0001_0000_0012u64;
        let mut row = [0; 0x80];
        row[0x18..0x20].copy_from_slice(&target.to_le_bytes());
        row[0x70] = 1;
        row[0x74] = 3;
        row[0x7a..0x7c].fill(1);
        assert!(native_open(&row, target));
        assert!(!native_open(&row, target ^ (1 << 32)));
        for offset in [0x70, 0x74, 0x7a, 0x7b] {
            let mut changed = row;
            changed[offset] = 0;
            assert!(!native_open(&changed, target));
        }
    }

    #[test]
    fn menu_queue_uses_the_current_turn_without_wrapping() {
        assert_eq!(queue_slot(4, 9, 100).unwrap(), (164, 4));
        assert!(queue_slot(0, 1, 1).is_err());
        assert!(queue_slot(4, 1, usize::MAX).is_err());
        assert!(queue_slot(1, usize::MAX, 1).is_err());
    }
}
