//! Steam 27290467 keyboard Gameplay options. The setting owns the value,
//! while its realized toggle owns IsChecked and the click route.
use super::super::container_ui::copy;
use super::{
    Error, Result, Ui,
    action::{self, Binding},
    identity,
    tree::items,
};
use gatekit_sdk::inapi::{FOLLOW_FLYING_CREATURES, UiCheck, UiItemScope, UiViewport};

#[derive(Clone, PartialEq, Eq)]
pub(in crate::player::inapi) struct Snapshot {
    pub state: UiCheck,
    page: u64,
    button: u64,
    context: usize,
    options: usize,
    model: usize,
    binding: Option<Binding>,
}

#[cfg(test)]
pub(in crate::player::inapi) fn fixture(state: UiCheck, page: u64) -> Snapshot {
    Snapshot {
        state,
        page,
        button: 2,
        context: 3,
        options: 4,
        model: 5,
        binding: None,
    }
}

fn require(ok: bool) -> Result<()> {
    ok.then_some(()).ok_or(Error::Unavailable)
}

fn setting(
    rows: &[usize],
    mut option: impl FnMut(usize) -> Result<Option<u16>>,
) -> Result<Option<usize>> {
    let mut found = None;
    for &model in rows {
        if option(model)? == Some(FOLLOW_FLYING_CREATURES) && found.replace(model).is_some() {
            return Err(Error::Ambiguous);
        }
    }
    Ok(found)
}

fn blocked(ui: &Ui, page: usize) -> Result<bool> {
    // SAFETY: visible widget roots from this locked traversal.
    unsafe {
        for child in ui.children(ui.root())? {
            let node = ui.framework(child)?.ok_or(Error::Unavailable)?;
            if !ui.visible(node) {
                continue;
            }
            require(ui.class_name(node)? == "ls.UIWidget")?;
            if ui.flag(ui.prop(node, ui.peer(0x62274a8, 0x5f9e218), 1)?, 0)?
                || node != page
                    && (!matches!(
                        ui.name(node)?.as_str(),
                        "ModDownloadingWidget" | "CrossplayOverlay"
                    ) || ui.flag(ui.prop(node, ui.peer(0x62274a0, 0x5f9e210), 1)?, 0)?)
            {
                return Ok(true);
            }
        }
    }
    Ok(false)
}

pub(in crate::player::inapi) fn sample(ui: &Ui) -> Result<Option<Snapshot>> {
    observe(ui, true)
}

fn observe(ui: &Ui, check: bool) -> Result<Option<Snapshot>> {
    let Some(page) = ui.page("GameOptions")? else {
        return Ok(None);
    };
    require(identity::ready())?;
    action::gameplay_phase(ui)?;
    let mut remaining = 256;
    let mut within = |root, name: &[u8]| -> Result<usize> {
        let node = action::branch(ui, root, &[name], &mut remaining)?[0];
        require(node != 0)?;
        Ok(node)
    };
    // SAFETY: the page and its named descendants are resolved from the
    // current locked root. No retained address enters the traversal.
    unsafe {
        require(ui.class_name(page)? == "ls.UIWidget")?;
        let context = ui.data_context(page)?;
        // ck:652. DCOptions is shared with other tabs.
        require(
            ui.class_name(context)? == "gui::DCOptions"
                && u32::from_le_bytes(copy(context, 0x790)?) == 3,
        )?;
        let list = within(page, b"Options")?;
        require(ui.class_name(list)? == "ListBox" && ui.data_context(list)? == context)?;
        // ck:698, ck:748. Use the page's displayed Options collection.
        let options = ui.word(context, 0x7a8)?;
        require(ui.word(ui.prop(list, ui.peer(0x6203be0, 0x5f7a8d0), 8)?, 0)? == options)?;
        let rows = items::order(options, UiItemScope::Source)?;
        let Some(model) = setting(&rows, |row| {
            if ui.word(row, 0)? != ui.peer(0x55bc618, 0x55a7a48) {
                return Ok(None);
            }
            // ck:643. Several settings share a template and name.
            Ok(Some(u16::from_le_bytes(copy(row, 0xa0)?)))
        })?
        else {
            return Ok(None);
        };
        let Some(&(row, presenter)) = items::containers(ui, list)?.get(&model) else {
            return Ok(None);
        };
        let mut node = row;
        for part in [
            b"Border".as_slice(),
            b"Container",
            b"content",
            b"TickBoxButton",
        ] {
            node = within(node, part)?;
        }
        require(
            ui.class_name(node)? == "ls.LSToggleButton"
                && ui.data_context(node)? == model
                && ui.class_name(model)? == "ls.VMTickBoxSetting",
        )?;
        let checked = action::checked(ui, node)?;
        let value = ui.flag(model, 0xf8)?; // ck:644, independent of IsChecked.
        let page_id = identity::visual(ui, page, true)?;
        let button = identity::visual(ui, node, true)?;
        // ck:394. A three-state override could turn true into null. Failure
        // to establish an actionable layout still permits the two reads.
        let three_state = ui.flag(ui.prop(node, ui.peer(0x62045f0, 0x5f7b2e0), 1)?, 0)?;
        // CanExecute may re-enter the UI. Do not use visuals again after it.
        let binding = if checked == value
            && !three_state
            && !blocked(ui, page)?
            && action::interactive(ui, &[page, list, row, node])?
            && items::viewport::read(ui, node, presenter) == Ok(UiViewport::Inside)
        {
            Binding::toggle(ui, node, context, model)
                .ok()
                .filter(|binding| !check || binding.can_execute(ui).is_ok())
        } else {
            None
        };
        Ok(Some(Snapshot {
            state: UiCheck {
                revision: 0,
                world: 0,
                option: FOLLOW_FLYING_CREATURES,
                checked,
                value,
                available: binding.is_some(),
            },
            page: page_id,
            button,
            context,
            options,
            model,
            binding,
        }))
    }
}

fn current<'a>(fresh: &'a Snapshot, expected: &Snapshot) -> Result<&'a Binding> {
    if fresh != expected {
        return Err(Error::Changed);
    }
    fresh.binding.as_ref().ok_or(Error::Unavailable)
}

pub(in crate::player::inapi) fn execute(ui: &Ui, snapshot: &Snapshot) -> Result<()> {
    // The watch sampled CanExecute immediately before commit. Resolve
    // the full path again in case it changed while evaluating the command.
    let fresh = observe(ui, false)?.ok_or(Error::Stale)?;
    let binding = current(&fresh, snapshot)?;
    // SAFETY: the live OnClick and OnToggle slots were checked in this
    // callback. The independent value must be observed after dispatch.
    unsafe { binding.click() }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_indeterminate_toggle_is_not_an_unchecked_setting() {
        assert_eq!(action::nullable_bool([1, 0]), Ok(false));
        assert_eq!(action::nullable_bool([1, 1]), Ok(true));
        for invalid in [[0, 0], [0, 1], [1, 2], [2, 1]] {
            assert_eq!(action::nullable_bool(invalid), Err(Error::Unavailable));
        }
    }

    #[test]
    fn identify_one_setting_even_when_visual_templates_repeat() {
        let option = |model| {
            Ok(match model {
                1 => Some(49),
                2 | 4 => Some(FOLLOW_FLYING_CREATURES),
                _ => None,
            })
        };
        assert_eq!(setting(&[1, 3], option), Ok(None));
        assert_eq!(setting(&[3, 2, 1], option), Ok(Some(2)));
        assert_eq!(setting(&[2, 4], option), Err(Error::Ambiguous));
    }

    #[test]
    fn identical_labels_and_values_cannot_authorize_a_recycled_row() {
        let old = fixture(
            UiCheck {
                world: 1,
                revision: 1,
                checked: true,
                value: true,
                available: false,
                option: FOLLOW_FLYING_CREATURES,
            },
            1,
        );
        assert_eq!(current(&old, &old).err(), Some(Error::Unavailable));
        for replacement in [
            Snapshot {
                page: 7,
                ..old.clone()
            },
            Snapshot {
                model: 7,
                ..old.clone()
            },
            Snapshot {
                button: 7,
                ..old.clone()
            },
            Snapshot {
                options: 7,
                ..old.clone()
            },
        ] {
            assert_eq!(current(&replacement, &old).err(), Some(Error::Changed));
        }
    }
}
