//! Steam 27290467 keyboard menu and character creation under the UI lock.
use super::ui::{
    action::{self, Binding, branch, gameplay_phase},
    identity,
};
use super::{
    Error,
    container_ui::{Ui, copy},
};
use gatekit_sdk::inapi::{Creation, CreationAction, CreationGroup, CreationPage};
use std::mem::transmute;
type Result<T> = std::result::Result<T, Error>;

#[derive(Clone, PartialEq, Eq)]
pub(super) struct Snapshot {
    pub state: Creation,
    page: u64,
    context: usize,
    commands: [Option<Command>; 2],
}

#[derive(Clone, PartialEq, Eq)]
struct Command {
    node: u64,
    binding: Binding,
}

#[cfg(test)]
pub(super) fn fixture(state: Creation) -> Snapshot {
    Snapshot {
        state,
        page: 1,
        context: 1,
        commands: [None, None],
    }
}

fn require(ok: bool) -> Result<()> {
    ok.then_some(()).ok_or(Error::Unavailable)
}

const OPTIONS: [(&str, usize); 2] = [("NextIdentity", 0x3b80), ("PrevIdentity", 0x3b88)];

fn selected(value: u8) -> Result<&'static str> {
    match value {
        0 => Ok("Male"),
        1 => Ok("Female"),
        2 => Ok("Neutral"),
        _ => Err(Error::Unavailable),
    }
}

fn owner(ui: &Ui, dc: usize) -> Result<u32> {
    let table = ui.word(dc, 0)?;
    require(
        table == ui.peer(0x55e40a0, 0x55cf4a0)
            && ui.word(table, 0x10)? == ui.peer(0x1615bd0, 0x1614b60),
    )?;
    let game = ui.word(dc, 0x240)?;
    let id = copy::<2>(dc, 0x1c8)?;
    require(ui.word(game, 8)? != 0)?;
    // SAFETY: ck:515 uses the widget's own PlayerId and game data.
    let lookup: unsafe extern "C" fn(usize, usize) -> usize =
        unsafe { transmute(ui.peer(0x1301a60, 0x1300a00)) };
    let local = unsafe { lookup(game, dc + 0x1c8) };
    require(
        ui.word(local, 0)? == ui.peer(0x55a3e50, 0x558f280)
            && copy::<2>(local, 0x128)? == id
            && u32::from_le_bytes(copy(local, 0x140)?) != u32::MAX
            && ui.word(dc, 0x1428)? != 0,
    )?;
    Ok(u16::from_le_bytes(id).into())
}

// The flow selector is hidden by design. Confirm it against both visible
// button groups, independent of their position or any extra tabs.
fn group(index: i32, gameplay: bool, appearance: bool) -> CreationGroup {
    match (index, gameplay, appearance) {
        (0, true, false) => CreationGroup::Gameplay,
        (1, false, true) => CreationGroup::Appearance,
        _ => CreationGroup::Other,
    }
}

fn controls(ui: &Ui, page: usize) -> Result<[usize; 7]> {
    let mut remaining = 512;
    let mut within = |root, names: &[&[u8]]| branch(ui, root, names, &mut remaining);
    let widget = within(page, &[b"widgetBase"])?[0];
    require(widget != 0)?;
    let base = within(
        widget,
        &[b"flowPage", b"centralBottomControls", b"appearancePage"],
    )?;
    require(base[1] != 0)?;
    let groups = within(base[1], &[b"gameplayPageButtons", b"appearancePageButtons"])?;
    let mut result = [base[0], groups[0], groups[1], 0, 0, 0, 0];
    let mut anchor = base[2];
    for name in [
        b"appearanceRightSidePanels".as_slice(),
        b"appearancePanel",
        b"generalPanel",
        b"basePanel",
        b"scrollSection",
        b"IdentityContainer",
    ] {
        if anchor == 0 {
            return Ok(result);
        }
        anchor = within(anchor, &[name])?[0];
    }
    if anchor != 0 {
        result[3] = anchor;
        result[4..].copy_from_slice(&within(
            anchor,
            &[b"IdentityTxt", b"NextIdentity", b"PrevIdentity"],
        )?);
    }
    Ok(result)
}
fn editor(ui: &Ui, page: usize, snapshot: &mut Snapshot, check: bool) -> Result<()> {
    let dc = snapshot.context;
    snapshot.state.player = owner(ui, dc)?;
    // ck:1391. Unlike the TextBlock this value belongs to DCCharacterCreation.
    snapshot.state.selected = Some(selected(ui.byte(dc, 0x18e0)?)?.into());
    let [flow, gameplay, appearance, container, label, next, prev] = controls(ui, page)?;
    if [flow, gameplay, appearance].contains(&0) {
        return Ok(());
    }
    // SAFETY: all controls are current descendants found in this callback.
    unsafe {
        require(ui.class_name(flow)? == "ListBox" && ui.data_context(flow)? == dc)?;
        let index = i32::from_le_bytes(copy(ui.prop(flow, ui.peer(0x6203ee8, 0x5f7abd8), 4)?, 0)?);
        snapshot.state.group = group(index, ui.visible(gameplay), ui.visible(appearance));
        if snapshot.state.group != CreationGroup::Appearance
            || container == 0
            || label == 0
            || !ui.visible(container)
            || !ui.visible(label)
        {
            return Ok(());
        }
        require(
            ui.class_name(container)? == "Grid"
                && ui.data_context(container)? == dc
                && ui.word(label, 0xa8)? == container,
        )?;
        snapshot.state.displayed = Some(ui.label(label, dc)?);
        if snapshot.state.modal.is_some() {
            return Ok(());
        }
        gameplay_phase(ui)?;
        for (i, node) in [next, prev].into_iter().enumerate() {
            if node == 0
                || ui.word(node, 0xa8)? != container
                || ui.data_context(node)? != dc
                || !action::interactive(ui, &[page, container, node])?
            {
                continue;
            }
            let (name, offset) = OPTIONS[i];
            let Ok(binding) = Binding::editor(ui, node, dc, offset) else {
                continue;
            };
            if check && binding.can_execute(ui).is_err() {
                continue;
            }
            snapshot.commands[i] = Some(Command {
                node: identity::visual(ui, node, true)?,
                binding,
            });
            snapshot.state.available.push(name.to_owned());
        }
    }
    Ok(())
}

pub(super) fn sample(ui: &Ui) -> Result<Option<Snapshot>> {
    observe(ui, true)
}

fn observe(ui: &Ui, check: bool) -> Result<Option<Snapshot>> {
    require(identity::ready())?;
    let mut target = None;
    let mut modal = None;
    let mut unknown = false;
    // SAFETY: live widget roots under the verified UI owner lock.
    unsafe {
        let pages = ui.children(ui.root())?;
        if pages.len() > 80 {
            return Err(Error::Capacity);
        }
        let focus: unsafe extern "C" fn(usize) -> u8 = transmute(ui.peer(0x45f6240, 0x45dbe20));
        for child in pages {
            let node = ui.framework(child)?.ok_or(Error::Unavailable)?;
            if !ui.visible(node) {
                continue;
            }
            require(ui.class_name(node)? == "ls.UIWidget")?;
            let name = ui.name(node)?;
            let blocking = ui.flag(ui.prop(node, ui.peer(0x62274a0, 0x5f9e210), 1)?, 0)?;
            let closing = ui.flag(ui.prop(node, ui.peer(0x62274a8, 0x5f9e218), 1)?, 0)?;
            let kind = match name.as_str() {
                "MainMenu" => Some(CreationPage::MainMenu),
                "CharacterCreation" => Some(CreationPage::CharacterCreation),
                _ => None,
            };
            if let Some(kind) = kind {
                require(!closing && !blocking)?;
                if target.replace((node, kind)).is_some() {
                    return Err(Error::Ambiguous);
                }
            } else if blocking || name == "Dialog_box" {
                if modal.replace(name).is_some() {
                    return Err(Error::Ambiguous);
                }
            } else if closing
                || focus(node) != 0
                || !matches!(
                    name.as_str(),
                    "ScreenFade"
                        | "NotificationWidget"
                        | "CrossplayOverlay"
                        | "AlwaysOnTopOverlay"
                        | "ModDownloadingWidget"
                )
            {
                unknown = true;
            }
        }
        let Some((node, page)) = target else {
            return Ok(None);
        };
        require(!unknown)?;
        let dc = ui.data_context(node)?;
        let mut snapshot = Snapshot {
            state: Creation {
                revision: 0,
                player: 0,
                page,
                group: CreationGroup::Other,
                modal,
                selected: None,
                displayed: None,
                available: vec![],
            },
            page: identity::visual(ui, node, true)?,
            context: dc,
            commands: [None, None],
        };
        if page == CreationPage::MainMenu {
            require(ui.class_name(dc)? == "gui::DCMainMenu")?;
            snapshot.state.player = u16::from_le_bytes(copy(dc, 0x1c8)?).into();
            snapshot.state.group = CreationGroup::Menu;
        } else {
            editor(ui, node, &mut snapshot, check)?;
        }
        Ok(Some(snapshot))
    }
}

pub(super) fn execute(ui: &Ui, snapshot: &Snapshot, action: CreationAction) -> Result<()> {
    let i = OPTIONS
        .iter()
        .position(|&(name, _)| name == action.option)
        .ok_or(Error::Invalid)?;
    // CanExecute was evaluated during the current sample. Re-resolve under
    // the same lock before dispatch, never dereference a queued address.
    let fresh = observe(ui, false)?.ok_or(Error::Stale)?;
    if &fresh != snapshot || fresh.state.player != action.player {
        return Err(Error::Changed);
    }
    let cmd = fresh.commands[i].as_ref().ok_or(Error::Unavailable)?;
    // SAFETY: verified ICommandSource and parameter on a current LSButton.
    // Execution may destroy the source. No visual is accessed afterwards.
    unsafe { cmd.binding.invoke_source(ui) }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn selection_is_independent_of_visibility_and_rejects_unknown_values() {
        assert_eq!(
            [0, 1, 2].map(selected),
            [Ok("Male"), Ok("Female"), Ok("Neutral")]
        );
        assert_eq!(selected(3), Err(Error::Unavailable));
        for (index, left, right) in [
            (0, false, true),
            (1, true, false),
            (1, true, true),
            (1, false, false),
            (2, false, true),
        ] {
            assert_eq!(group(index, left, right), CreationGroup::Other);
        }
    }
}
