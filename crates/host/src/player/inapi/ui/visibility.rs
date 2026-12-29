//! Steam 27290467. Only the keyboard Character Panel's decorative header
//! accepts a literal Visibility override. The sheet itself is binding driven.
use super::super::{container_ui::copy, world};
use super::{Error, Result, Ui, action, identity, tree};
use gatekit_sdk::inapi::UiVisibility;
use std::mem::transmute;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in crate::player::inapi) struct State {
    pub effective: UiVisibility,
    pub local: Option<UiVisibility>,
    pub available: bool,
    // Comparison tokens only. No object is retained between callbacks.
    actor: [u8; 16],
    instance: u64,
    player: u32,
    selected: usize,
    context: usize,
}

fn require(ok: bool) -> Result<()> {
    ok.then_some(()).ok_or(Error::Unavailable)
}

// GetLocalValue (ck:872) can return an expression or a non-null unset
// sentinel. Only accept a plain inline value whose address is also the
// effective value returned by ck:381. Never follow a complex value pointer.
fn plain(ui: &Ui, node: usize, property: usize, effective: usize, provider: u8) -> Result<bool> {
    let count = u32::from_le_bytes(copy(node, 0x2c)?) as usize;
    if count > 256 {
        return Err(Error::Capacity);
    }
    let mut storage = [0; 256 * 16];
    let slots = &mut storage[..count * 16];
    if count > 0 {
        require(world::local(ui.word(node, 0x20)?, slots))?;
    }
    let mut entries = slots
        .as_chunks::<16>()
        .0
        .iter()
        .filter(|s| s[..8] == property.to_le_bytes());
    let Some(entry) = entries.next() else {
        return Ok(provider == u8::MAX);
    };
    if entries.next().is_some() {
        return Err(Error::Ambiguous);
    }
    let stored = usize::from_le_bytes(entry[8..].try_into().unwrap());
    let [source, flags] = copy(stored, 8)?;
    Ok(stored == effective && source == provider && flags & 0x24 == 0)
}

fn literal(provider: u8, simple: bool, effective: UiVisibility) -> (Option<UiVisibility>, bool) {
    match (provider, simple) {
        (0, true) => (Some(effective), true),
        (u8::MAX, true) if effective == UiVisibility::Visible => (None, true),
        _ => (None, false),
    }
}

pub(in crate::player::inapi) fn sample(ui: &Ui, path: &[usize]) -> Result<State> {
    let &[panel, root, .., parent, node] = path else {
        return Err(Error::Unavailable);
    };
    action::gameplay_phase(ui)?;
    let (actor, selected, context) = action::tabs::character(ui, panel)?;
    // SAFETY: character authenticated the open page. Path addresses are
    // comparisons until confirmed against live children, even on readback.
    unsafe {
        require(ui.children(panel)?.as_slice() == [root] && ui.framework(root)? == Some(root))?;
        let mut budget = 256usize;
        for edge in path[1..].windows(2) {
            let children = ui.children(edge[0])?;
            budget = budget.checked_sub(children.len()).ok_or(Error::Capacity)?;
            require(children.contains(&edge[1]))?;
        }
        require(ui.framework(node)? == Some(node) && ui.data_context(node)? == context)?;
        let decor = match ui.name(node)?.as_str() {
            "HeaderDecor" => {
                require(
                    ui.find(root, c"HeaderContents")? == parent
                        && ui.find(root, c"HeaderDecor")? == node
                        && ui.class_name(node)? == "Image"
                        && ui.class_name(parent)? == "Grid"
                        && ui.visible(parent)
                        && ui.enabled(parent)
                        && ui.data_context(parent)? == context
                        && !ui.flag(ui.prop(node, ui.peer(0x62034f8, 0x5f7a1e8), 1)?, 0)?,
                )?;
                require(action::branch(ui, parent, &[b"HeaderDecor"], &mut budget)? == [node])?;
                true
            }
            "CharacterSheetPage" => {
                require(
                    ui.find(root, c"CharacterSheetPage")? == node && ui.class_name(node)? == "Grid",
                )?;
                false
            }
            _ => return Err(Error::Unavailable),
        };
        let slot = ui.peer(0x6203588, 0x5f7a278);
        let property = ui.word(slot, 0)?;
        let value = ui.prop(node, slot, 4)?;
        let effective =
            tree::visibility(u32::from_le_bytes(copy(value, 0)?)).ok_or(Error::Unavailable)?;
        // ck:870 and ck:873. A provider alone cannot rule out a binding.
        let source: unsafe extern "C" fn(usize, usize) -> u8 =
            transmute(ui.peer(0x46065e0, 0x45ec1c0));
        let expression: unsafe extern "C" fn(usize, usize) -> usize =
            transmute(ui.peer(0x46067e0, 0x45ec3c0));
        let provider = source(node, property);
        let simple = expression(node, property) == 0 && plain(ui, node, property, value, provider)?;
        let (local, supported) = literal(provider, simple, effective);
        Ok(State {
            effective,
            local,
            available: decor
                && supported
                && ui.enabled(node)
                && ui.visible(node) == (effective == UiVisibility::Visible),
            actor: actor.uuid,
            instance: actor.instance,
            player: actor.player,
            selected,
            context,
        })
    }
}

fn check(expected: State, current: State) -> Result<()> {
    if expected != current {
        return Err(Error::Changed);
    }
    require(current.available)
}

pub(in crate::player::inapi) fn apply(
    ui: &Ui,
    path: &[usize],
    expected: State,
    value: Option<UiVisibility>,
) -> Result<State> {
    let epoch = identity::changes();
    check(expected, sample(ui, path)?)?;
    if epoch != identity::changes() {
        return Err(Error::Changed);
    }
    if expected.local == value {
        return Ok(expected);
    }
    let node = *path.last().ok_or(Error::Unavailable)?;
    // SAFETY: sample established a current image in this locked callback.
    // Both setters can run listeners. Do not dereference node after dispatch.
    unsafe {
        if let Some(visibility) = value {
            let set: unsafe extern "C" fn(usize, u32) = transmute(ui.peer(0x45f6590, 0x45dc170));
            set(
                node,
                match visibility {
                    UiVisibility::Collapsed => 0,
                    UiVisibility::Hidden => 1,
                    UiVisibility::Visible => 2,
                },
            );
        } else {
            let clear: unsafe extern "C" fn(usize, usize) =
                transmute(ui.peer(0x4606a20, 0x45ec600));
            clear(node, ui.word(ui.peer(0x6203588, 0x5f7a278), 0)?);
        }
    }
    if epoch != identity::changes() {
        return Err(Error::OutcomeUnknown);
    }
    let actual = sample(ui, path).map_err(|_| Error::OutcomeUnknown)?;
    let wanted = State {
        local: value,
        effective: value.unwrap_or(UiVisibility::Visible),
        ..expected
    };
    if actual != wanted || epoch != identity::changes() {
        return Err(Error::OutcomeUnknown);
    }
    Ok(actual)
}

#[cfg(test)]
pub(in crate::player::inapi) fn fixture(local: Option<UiVisibility>) -> State {
    State {
        effective: local.unwrap_or(UiVisibility::Visible),
        local,
        available: true,
        actor: [1; 16],
        instance: 2,
        player: 1,
        selected: 3,
        context: 4,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use UiVisibility::*;

    #[test]
    fn defaults_and_literals_have_distinct_restorations() {
        assert_eq!(literal(255, true, Visible), (None, true));
        assert_eq!(literal(0, true, Visible), (Some(Visible), true));
        assert_eq!(literal(0, true, Hidden), (Some(Hidden), true));
        assert_eq!(literal(0, false, Visible), (None, false));
        assert_eq!(literal(255, true, Hidden), (None, false));
        assert_eq!(literal(1, true, Visible), (None, false));
    }

    #[test]
    fn owner_and_provider_changes_invalidate_the_edit() {
        let old = fixture(None);
        assert_eq!(check(old, old), Ok(()));
        assert_eq!(check(old, fixture(Some(Visible))), Err(Error::Changed));
        assert_eq!(
            check(old, State { instance: 9, ..old }),
            Err(Error::Changed)
        );
        let bound = State {
            available: false,
            ..old
        };
        assert_eq!(check(bound, bound), Err(Error::Unavailable));
    }
}
