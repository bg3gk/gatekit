//! Keyboard GameMenu policy. Paused belongs to the UI state machine.
//! The client gameplay phase remains Running on both sides of the click.
use super::*;
pub(in crate::player::inapi::ui) mod stack;

const PATH: [(&str, &str); 4] = [
    ("ls.UIWidget", "GameMenu"),
    ("Grid", ""),
    ("StackPanel", "PanelButtons"),
    ("ls.LSButton", "ResumeButton"),
];

fn eligible(
    index: usize,
    class: &str,
    name: &str,
    visible: bool,
    enabled: bool,
    hit_test: bool,
) -> bool {
    PATH.get(index) == Some(&(class, name)) && visible && enabled && hit_test
}

fn page_flag(ui: &Ui, page: usize, v: u32, d: u32) -> Result<bool> {
    // SAFETY: only live UIWidgets and Boolean dependency properties.
    let value = unsafe { ui.prop(page, ui.peer(v, d), 1)? };
    ui.flag(value, 0)
}

fn overlay(name: &str) -> bool {
    matches!(
        name,
        "NotificationWidget" | "ScreenFade" | "CrossplayOverlay" | "AlwaysOnTopOverlay"
    )
}

fn pages(ui: &Ui, menu: Option<usize>) -> Result<Option<usize>> {
    let mut hotbar = None;
    let mut seen = false;
    // SAFETY: the current locked ContentRoot owns these visual children.
    unsafe {
        for child in ui.children(ui.root())? {
            let page = ui.framework(child)?.ok_or(Error::Unavailable)?;
            require(ui.class_name(page)? == "ls.UIWidget")?;
            let name = ui.name(page)?;
            let visible = ui.visible(page);
            if name == "GameMenu" {
                if menu.is_none() {
                    return Ok(None);
                }
                require(!seen && visible && Some(page) == menu)?;
                seen = true;
            } else if name == "HotBar" {
                require(hotbar.replace(page).is_none())?;
                if visible != menu.is_none() {
                    return Ok(None);
                }
            } else if visible && menu.is_some() {
                require(overlay(&name))?;
            }
            if visible {
                require(
                    !page_flag(ui, page, 0x62274a0, 0x5f9e210)?
                        && !page_flag(ui, page, 0x62274a8, 0x5f9e218)?,
                )?;
            }
        }
    }
    require(seen == menu.is_some())?;
    Ok(hotbar)
}

pub(super) fn prepare(ui: &Ui, request: ActivationRequest, path: &[usize]) -> Result<Binding> {
    let &[menu, _, _, button] = path else {
        return Err(Error::Unavailable);
    };
    let hotbar = pages(ui, Some(menu))?.ok_or(Error::Unavailable)?;
    // SAFETY: each visual was resolved through the current owner and its
    // complete cookie chain. No pointer from the request is used.
    let dc = unsafe {
        let dc = ui.data_context(menu)?;
        for (index, &node) in path.iter().enumerate() {
            require(ui.framework(node)? == Some(node) && ui.data_context(node)? == dc)?;
            let hit = ui.prop(node, ui.peer(0x62034f8, 0x5f7a1e8), 1)?;
            require(eligible(
                index,
                &ui.class_name(node)?,
                &ui.name(node)?,
                ui.visible(node),
                ui.enabled(node),
                ui.flag(hit, 0)?,
            ))?;
        }
        dc
    };
    let binding = Binding::read(ui, button, dc)?;
    require(inline(&copy(binding.parameter, 16)?, "CloseGameMenu"))?;
    let id = ui.modal_owner(request.actor, request.player, hotbar, dc)?;
    stack::verify(ui, id, hotbar, Some(menu))?;
    Ok(binding)
}

pub(in crate::player::inapi::ui) fn keyboard_owner(
    ui: &Ui,
    page: usize,
    hud: bool,
) -> Result<(u16, u64, usize)> {
    let actor = crate::player::inapi::controlled()?;
    let local = if hud {
        let hotbar = pages(ui, None)?.ok_or(Error::Unavailable)?;
        require(hotbar == page)?;
        let owner = ui.owner(actor.target(), actor.player)?;
        stack::verify(ui, owner.id, hotbar, None)?;
        owner.id
    } else {
        ui.keyboard_player(actor.target(), actor.player)?
    };
    Ok((
        local,
        actor.instance,
        stack::recipient(ui, page, Some(local))?,
    ))
}

pub(super) fn observed(ui: &Ui, request: ActivationRequest) -> Result<bool> {
    let Some(hotbar) = pages(ui, None)? else {
        return Ok(false);
    };
    let owner = ui.owner(request.actor, request.player)?;
    stack::verify(ui, owner.id, hotbar, None)?;
    Ok(true)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reject_hidden_or_disabled_ancestor_and_substituted_controls() {
        for (index, (class, name)) in PATH.into_iter().enumerate() {
            assert!(eligible(index, class, name, true, true, true));
            assert!(!eligible(index, class, name, false, true, true));
            assert!(!eligible(index, class, name, true, false, true));
            assert!(!eligible(index, class, name, true, true, false));
            assert!(!eligible(index, class, "SaveGameButton", true, true, true));
            assert!(!eligible(index, "Image", name, true, true, true));
            assert!(!eligible(
                (index + 1) % PATH.len(),
                class,
                name,
                true,
                true,
                true
            ));
        }
        assert!(!overlay("Options"));
        assert!(!overlay("MessageBox"));
        assert!(!overlay("GameMenu"));
    }

    #[test]
    fn require_whole_command_parameter() {
        let mut arg = [0_u8; 32];
        arg[0] = 13;
        arg[7] = 1;
        arg[8..21].copy_from_slice(b"CloseGameMenu");
        assert!(inline(&arg, "CloseGameMenu"));
        assert!(!inline(&arg, "CloseGame"));
        arg[21] = b'!';
        assert!(!inline(&arg, "CloseGameMenu"));
        arg[21] = 0;
        arg[7] = 0;
        assert!(!inline(&arg, "CloseGameMenu"));
    }
}
