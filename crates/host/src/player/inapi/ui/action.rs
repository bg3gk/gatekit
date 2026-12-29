//! Noesis dispatch on the owner thread. The receipt book supplies the last
//! cancellable boundary. Only a verified action policy can prepare a click.
use super::super::container_ui::copy;
use super::*;
use gatekit_sdk::inapi::{ActivationRequest, UiItemKey};
use std::mem::transmute;

pub(in crate::player::inapi) mod inventory;
pub(in crate::player::inapi::ui) mod movement;
pub(super) mod resume;
pub(in crate::player::inapi) mod tabs;

// These values are comparison tokens only. Re-resolve the live route
// before every use. Never dereference an address copied from a ticket.
#[derive(Clone, PartialEq)]
pub(super) struct TabIdentity {
    binding: Binding,
    owner: usize,
    player: u32,
    actor: [u8; 16],
    instance: u64,
    command: String,
}

#[cfg(test)]
impl TabIdentity {
    pub(super) fn fixture(actor: u8, owner: usize, parameter: usize) -> Self {
        Self {
            binding: Binding {
                node: 1,
                click: 0,
                command: 2,
                parameter,
                context: 3,
            },
            owner,
            player: 1,
            actor: [actor; 16],
            instance: 4,
            command: "ToggleInventory".into(),
        }
    }
}

impl From<&tabs::OptionRow> for TabIdentity {
    fn from(row: &tabs::OptionRow) -> Self {
        Self {
            binding: row.binding.clone(),
            owner: row.owner,
            player: row.player,
            actor: row.tab.actor,
            instance: row.instance,
            command: row.tab.command.clone(),
        }
    }
}

fn inline(bytes: &[u8; 32], expected: &str) -> bool {
    let n = expected.len();
    n < 24
        && bytes[7] != 0
        && bytes[..4] == (n as u32).to_le_bytes()
        && bytes[8..8 + n] == *expected.as_bytes()
        && bytes[8 + n] == 0
}

fn phase(ui: &Ui, global: usize, offset: usize, index: usize, expected: u32) -> Result<()> {
    let owner = ui.word(global, 0)?;
    let machine = ui.word(owner, offset)?;
    let state = ui.word(machine, index)?;
    require(
        ui.word(state, 8)? == machine
            && copy::<4>(state, 16)? == expected.to_le_bytes()
            && copy::<4>(machine, index + 8)? == expected.to_le_bytes()
            && ui.word(machine, index)? == state,
    )
}

pub(in crate::player::inapi) fn gameplay_phase(ui: &Ui) -> Result<()> {
    phase(ui, ui.peer(0x6264c10, 0x5fdb270), 0x90, 0, 18)?;
    phase(ui, ui.peer(0x627ad40, 0x5ff13f0), 0xa0, 8, 13)
}

// The client can still expose a UI root with world zero during loading.
// Only Menu/Uninitialized authorizes pre-world delivery (r2204, r2215).
pub(super) fn menu_phase(ui: &Ui) -> Result<()> {
    phase(ui, ui.peer(0x6264c10, 0x5fdb270), 0x90, 0, 7)?;
    phase(ui, ui.peer(0x627ad40, 0x5ff13f0), 0xa0, 8, 1)
}

// Traverse unnamed wrappers within each named panel. Crossing into other
// panels would match unrelated controls and visit thousands of descendants.
// Each verified keyboard template determines its own boundaries.
pub(in crate::player::inapi) fn branch(
    ui: &Ui,
    root: usize,
    names: &[&[u8]],
    remaining: &mut usize,
) -> Result<Vec<usize>> {
    let mut found = vec![0; names.len()];
    let mut stack = vec![root];
    // SAFETY: only children of this live locked subtree enter the stack.
    unsafe {
        while let Some(node) = stack.pop() {
            let (n, child) = ui.visual_slots(node)?;
            *remaining = remaining.checked_sub(n as usize).ok_or(Error::Capacity)?;
            for i in 0..n {
                let visual = child(node, i);
                require(visual != 0)?;
                let Some(fe) = ui.framework(visual)? else {
                    stack.push(visual);
                    continue;
                };
                // Long names cannot match a key or be anonymous.
                ui.with_name(fe, 32, |key| {
                    if key.is_empty() {
                        stack.push(visual);
                    } else if let Some(slot) = names.iter().position(|&s| s == key) {
                        if found[slot] != 0 {
                            return Err(Error::Ambiguous);
                        }
                        found[slot] = fe;
                    }
                    Ok(())
                })
                .transpose()?;
            }
        }
    }
    Ok(found)
}

pub(super) fn nullable_bool(bytes: [u8; 2]) -> Result<bool> {
    match bytes {
        [1, 0] => Ok(false),
        [1, 1] => Ok(true),
        _ => Err(Error::Unavailable),
    }
}

/// # Safety
/// The current locked traversal must have identified a live ToggleButton.
pub(super) unsafe fn checked(ui: &Ui, node: usize) -> Result<bool> {
    // ck:384. Copy the nullable value before calling another getter.
    let get: unsafe extern "C" fn(usize) -> usize =
        unsafe { transmute(ui.peer(0x469f1f0, 0x4684dd0)) };
    nullable_bool(copy(unsafe { get(node) }, 0)?)
}

pub(in crate::player::inapi) fn interactive(ui: &Ui, path: &[usize]) -> Result<bool> {
    for &node in path {
        // SAFETY: the verified live route only contains framework elements.
        unsafe {
            require(ui.framework(node)? == Some(node))?;
            let hit = ui.prop(node, ui.peer(0x62034f8, 0x5f7a1e8), 1)?;
            if !ui.visible(node) || !ui.enabled(node) || !ui.flag(hit, 0)? {
                return Ok(false);
            }
        }
    }
    Ok(true)
}

fn selection(
    ui: &Ui,
    request: ActivationRequest,
    path: &[usize],
    expected: &TabIdentity,
) -> Result<tabs::OptionRow> {
    let panel = *path.first().ok_or(Error::Stale)?;
    let row = tabs::read(ui, panel)?
        .into_iter()
        .find(|r| Some(&r.node) == path.last())
        .ok_or(Error::Stale)?;
    if &TabIdentity::from(&row) != expected
        || request.actor.uuid != row.tab.actor
        || request.actor.instance != row.instance
        || request.player != row.player
    {
        return Err(Error::Stale);
    }
    Ok(row)
}

fn prepare(
    ui: &Ui,
    request: ActivationRequest,
    path: &[usize],
    expected: Option<&TabIdentity>,
) -> Result<(Binding, Option<&'static str>)> {
    let Some(expected) = expected else {
        return Ok((resume::prepare(ui, request, path)?, None));
    };
    let row = selection(ui, request, path, expected)?;
    if row.tab.selected {
        return Err(Error::Invalid);
    }
    require(row.tab.available && interactive(ui, path)?)?;
    Ok((row.binding, Some(row.current.ok_or(Error::Changed)?)))
}
#[cfg(test)]
mod tests;

fn require(ok: bool) -> Result<()> {
    ok.then_some(()).ok_or(Error::Unavailable)
}

fn locked(pred: usize, session: &image::Session, request: ActivationRequest) -> Result<Ui> {
    require(identity::ready())?;
    // SAFETY: only the authenticated post-predicate callback calls this module.
    unsafe {
        Ui::locked(
            pred,
            session.base,
            session.image.name == "bg3.exe",
            request.actor.world,
        )
    }
}

fn reveal(ui: &Ui, request: ActivationRequest, key: UiItemKey) -> Result<(usize, usize, bool)> {
    let initial = scope()?;
    let changes = identity::changes();
    // Check the effective source even when the filter still has focus.
    // A changed view invalidates the previous key before any dispatch.
    let (path, list, target) = {
        let mut tree = TREE.try_lock().map_err(|_| Error::Busy)?;
        let path = tree.action_path(ui, initial, key.owner)?;
        let list = *path.last().ok_or(Error::Stale)?;
        (path, list, tree.reveal(ui, list, key)?)
    };
    let panel = *path.first().ok_or(Error::Stale)?;
    let (actor, selected, _) = tabs::character(ui, panel)?;
    if actor.target() != request.actor || actor.player != request.player {
        return Err(Error::NotControlled);
    }
    require(interactive(ui, &path)?)?;
    let mut tree = TREE.try_lock().map_err(|_| Error::Busy)?;
    if tree.action_path(ui, initial, key.owner)? != path {
        return Err(Error::Stale);
    }
    drop(tree);
    let (slot, inside) = target.verify(ui, selected)?;
    if scope()? != initial || identity::changes() != changes {
        return Err(Error::Changed);
    }
    Ok((list, slot, inside))
}

pub(in crate::player::inapi) fn activate(
    pred: usize,
    session: &image::Session,
    request: ActivationRequest,
    dispatch: impl FnOnce(Option<&'static str>, bool) -> Result<()>,
) -> Result<()> {
    let ui = locked(pred, session, request)?;
    require(request.move_item.is_none())?;
    if let Some(key) = request.reveal {
        let (list, slot, inside) = reveal(&ui, request, key)?;
        dispatch(None, inside)?;
        if !inside {
            // SAFETY: ck:750. Current ListBox and member of its effective
            // source, on the UI thread. No lock or borrow crosses the call.
            let scroll: unsafe extern "C" fn(usize, usize) =
                unsafe { transmute(ui.peer(0x4657df0, 0x463d9d0)) };
            unsafe { scroll(list, slot) };
        }
        return Ok(());
    }
    let initial = scope()?;
    let changes = identity::changes();
    let resolve = || {
        let mut tree = TREE.try_lock().map_err(|_| Error::Busy)?;
        let path = tree.action_path(&ui, initial, request.button)?;
        Ok::<_, Error>((path, tree.tab_identity(request.button)))
    };
    let (path, expected) = resolve()?;
    let prepared = prepare(&ui, request, &path, expected.as_ref())?;
    let (binding, previous) = &prepared;
    // CanExecute is an engine call. Resolve again from the root before
    // inspecting any visual, even if the collection itself did not change.
    revalidate(
        &prepared,
        || binding.can_execute(&ui),
        || {
            let (current, identity) = resolve()?;
            if current != path || identity != expected {
                return Err(Error::Changed);
            }
            let result = prepare(&ui, request, &current, identity.as_ref())?;
            if scope()? != initial || identity::changes() != changes {
                return Err(Error::Changed);
            }
            Ok(result)
        },
    )?;
    commit(
        || dispatch(*previous, false),
        || {
            if expected.is_some() {
                // SAFETY: verified LSRadioButton ICommandSource dispatch, Steam 27290467.
                unsafe { binding.invoke_source(&ui) };
                return;
            }
            // SAFETY: the live button and slot were checked in this same phase.
            // The commit performs no UI calls. OnClick can destroy its receiver.
            unsafe { binding.click() }
        },
    )
}

fn revalidate<T: PartialEq>(
    before: &T,
    can_execute: impl FnOnce() -> Result<()>,
    after: impl FnOnce() -> Result<T>,
) -> Result<()> {
    can_execute()?;
    if before != &after()? {
        return Err(Error::Changed);
    }
    Ok(())
}

fn commit(dispatch: impl FnOnce() -> Result<()>, invoke: impl FnOnce()) -> Result<()> {
    dispatch()?;
    invoke();
    Ok(())
}

pub(in crate::player::inapi) fn confirmed(
    pred: usize,
    session: &image::Session,
    request: ActivationRequest,
    previous: Option<&'static str>,
) -> Result<bool> {
    let ui = locked(pred, session, request)?;
    let changes = identity::changes();
    let observed = if let Some(key) = request.reveal {
        reveal(&ui, request, key)?.2
    } else if let Some(previous) = previous {
        let (path, expected) = {
            let mut tree = TREE.try_lock().map_err(|_| Error::Busy)?;
            (
                tree.action_path(&ui, scope()?, request.button)?,
                tree.tab_identity(request.button).ok_or(Error::Stale)?,
            )
        };
        let row = selection(&ui, request, &path, &expected)?;
        selection_result(
            previous,
            row.current,
            &row.tab.command,
            row.tab.content_visible,
        )?
    } else {
        resume::observed(&ui, request)?
    };
    Ok(observed && changes == identity::changes())
}

// A competing selection ends observation. A later unrelated visit to
// the requested tab must never confirm this ticket.
fn selection_result(
    previous: &str,
    current: Option<&str>,
    requested: &str,
    content: bool,
) -> Result<bool> {
    match current {
        Some(active) if active == requested => Ok(content),
        Some(active) if active != previous => Err(Error::Changed),
        _ => Ok(false),
    }
}

#[derive(PartialEq, Eq, Clone)]
pub(in crate::player::inapi) struct Binding {
    node: usize,
    click: usize,
    command: usize,
    parameter: usize,
    context: usize,
}

impl Binding {
    /// # Safety
    /// Only a freshly revalidated binding with an authenticated OnClick
    /// slot can enter this call. Do not inspect the receiver on return.
    pub(super) unsafe fn click(&self) {
        let click: unsafe extern "C" fn(usize) = unsafe { transmute(self.click) };
        unsafe { click(self.node) }
    }

    pub(super) fn toggle(ui: &Ui, node: usize, context: usize, parameter: usize) -> Result<Self> {
        // ck:368 and ck:393. OnClick first dispatches the virtual OnToggle.
        let table = ui.peer(0x56e5288, 0x56d0630);
        let click = ui.peer(0x469f540, 0x4685120);
        require(
            ui.word(node, 0)? == table
                && ui.word(table, 0x478)? == click
                && ui.word(table, 0x498)? == ui.peer(0x469f3b0, 0x4684f90),
        )?;
        let source = node.checked_add(0x278).ok_or(Error::Unavailable)?;
        let (command, bound) = Self::pair(ui, source, ui.peer(0x56e5198, 0x56d0540))?;
        // ck:651. Compare the adjusted ICommand with DCOptionsBase.ValueChanged.
        require(bound == parameter && ui.word(context, 0x8a8)?.checked_add(16) == Some(command))?;
        Self::receiver(ui, command, context)?;
        Ok(Self {
            node,
            click,
            command,
            parameter,
            context,
        })
    }

    // Steam 27290467 LSButton and ICommandSource. A verified class alone
    // does not authorize an action. The policy checks the actual receiver,
    // command and parameter before calling CanExecute.
    fn read(ui: &Ui, node: usize, context: usize) -> Result<Self> {
        let table = ui.peer(0x56d6208, 0x56c16e0);
        let interface = ui.peer(0x56d66b8, 0x56c15f0);
        let click = ui.peer(0x2125d00, 0x2124d10);
        require(ui.word(node, 0)? == table && ui.word(table, 0x478)? == click)?;
        Self::source(ui, node, context, interface, click)
    }

    fn radio(ui: &Ui, node: usize, context: usize) -> Result<Self> {
        require(ui.word(node, 0)? == ui.peer(0x56e0d68, 0x56cc118))?;
        Self::source(ui, node, context, ui.peer(0x56e0c78, 0x56cc028), 0)
    }

    pub(in crate::player::inapi) fn editor(
        ui: &Ui,
        node: usize,
        context: usize,
        offset: usize,
    ) -> Result<Self> {
        require(ui.word(node, 0)? == ui.peer(0x56d6208, 0x56c16e0))?;
        let (command, parameter) = Self::pair(ui, node + 0x278, ui.peer(0x56d66b8, 0x56c15f0))?;
        require(
            parameter == context && ui.word(context, offset)?.checked_add(16) == Some(command),
        )?;
        Self::receiver(ui, command, context)?;
        Ok(Self {
            node,
            command,
            context,
            parameter,
            click: 0,
        })
    }

    pub(in crate::player::inapi) unsafe fn invoke_source(&self, ui: &Ui) {
        let invoke: unsafe extern "C" fn(usize, usize) =
            unsafe { transmute(ui.peer(0x4763430, 0x4749010)) };
        unsafe { invoke(self.node + 0x278, self.node) }
    }
    pub(in crate::player::inapi) fn receiver(
        ui: &Ui,
        command: usize,
        context: usize,
    ) -> Result<()> {
        let vt = ui.word(command, 0)?;
        require(
            vt == ui.peer(0x56d3918, 0x56becd8)
                && ui.word(vt, 0x38)? == ui.peer(0x211a6a0, 0x2119780)
                && ui.word(vt, 0x40)? == ui.peer(0x211a6f0, 0x21197d0)
                && ui.word(command, 0x28)? == context + 0x40
                && ui.word(command, 0x58)? == context
                && ui.word(command, 0x50)? == ui.peer(0x55926d0, 0x557d798)
                && copy::<4>(command, 0x68)? == [0; 4],
        )
    }
    pub(in crate::player::inapi) fn pair(
        ui: &Ui,
        source: usize,
        interface: usize,
    ) -> Result<(usize, usize)> {
        require(ui.word(source, 0)? == interface)?;
        let get = |slot, entry| {
            require(ui.word(interface, slot)? == entry)?;
            // SAFETY: live ICommandSource with the verified getter at this slot.
            let f: unsafe extern "C" fn(usize) -> usize = unsafe { transmute(entry) };
            Ok(unsafe { f(source) })
        };
        let command = get(0x30, ui.peer(0x469aca0, 0x4680880))?;
        let parameter = get(0x38, ui.peer(0x469ad60, 0x4680940))?;
        require(get(0x40, ui.peer(0x469add0, 0x46809b0))? == 0)?;
        Ok((command, parameter))
    }
    fn source(
        ui: &Ui,
        node: usize,
        context: usize,
        interface: usize,
        click: usize,
    ) -> Result<Self> {
        let source = node.checked_add(0x278).ok_or(Error::Unavailable)?;
        let (command, parameter) = Self::pair(ui, source, interface)?;
        Self::receiver(ui, command, context)?;
        require(
            ui.word(context, 0x1d0)? == command.checked_sub(16).ok_or(Error::Unavailable)?
                && ui.word(command, 0x60)? == ui.peer(0x18857c4, 0x1884324)
                && ui.word(parameter, 0)? == ui.peer(0x55970a8, 0x55824d8),
        )?;
        Ok(Self {
            node,
            click,
            command,
            parameter,
            context,
        })
    }

    pub(in crate::player::inapi) fn can_execute(&self, ui: &Ui) -> Result<()> {
        // SAFETY: read checked the current command and its CanExecute slot.
        let can: unsafe extern "C" fn(usize, usize) -> u8 =
            unsafe { transmute(ui.peer(0x211a6a0, 0x2119780)) };
        require(unsafe { can(self.command, self.parameter) } == 1)
    }
}
