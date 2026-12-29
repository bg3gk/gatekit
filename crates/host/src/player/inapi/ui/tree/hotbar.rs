//! The keyboard HUD's realized slot and its own open mouse tooltip.
//! Each request starts at a fresh surface. A visual can survive a deck
//! switch or be rebound to a different action between two requests.
use super::{Error, Result, Tree, UI_MAX_TEXT, Ui, UiBatch, UiKey, copy, items};
use crate::player::inapi::{controlled, world};
use gatekit_sdk::inapi::{UI_TOOLTIP_BYTES, UiSlot};
use std::ffi::CStr;

mod inline;

fn require(condition: bool) -> Result<()> {
    condition.then_some(()).ok_or(Error::Unavailable)
}

fn unique<T>(found: &mut Option<T>, value: T) -> Result<()> {
    if found.replace(value).is_some() {
        return Err(Error::Ambiguous);
    }
    Ok(())
}

impl Tree {
    pub(super) fn slot(
        &mut self,
        ui: &Ui,
        owner: UiKey,
        bar: u8,
        index: u32,
        batch: &mut UiBatch,
    ) -> Result<()> {
        let (page, parent) = self.resolve(ui, owner)?;
        require(parent.is_none() && ui.page("HotBar")? == Some(page))?;
        let actor = controlled()?;
        let local = ui.owner(actor.target(), actor.player)?;
        // SAFETY: owner checked DCHotBar, the selected actor and UIData
        // under this lock. Only traverse the same visible keyboard page.
        unsafe {
            let dc = ui.data_context(page)?;
            require(
                ui.word(dc, 0xab8)? as u64 == actor.instance
                    && items::model_uuid(local.selected)? == actor.uuid,
            )?;
            // ck:707–709. A filter can leave every grid realized and visible.
            require(ui.word(dc, 0x858)? == 0 && !ui.flag(dc, 0x878)? && !ui.flag(dc, 0x890)?)?;
            let grid = find_grid(ui, page, bar)?;
            let (host, content) = assignment(ui, grid, index)?;
            // ck:602,603,605. Interpret the borrowed action only after
            // matching the visible presenter, concrete class and table.
            require(
                ui.word(content, 0)? == ui.peer(0x55b78a0, 0x55a2ca8)
                    && ui.class_name(content)? == "ls.VMCharacterAction",
            )?;
            batch.slot = Some(UiSlot {
                actor: actor.uuid,
                bar,
                index,
                action: u16::from_le_bytes(copy(content, 0x98)?).into(),
                prototype: prototype(copy(content, 0x3c8)?)?,
                tooltip: tooltip(ui, host, content)?,
            });
        }
        Ok(())
    }
}

fn prototype(header: [u8; 32]) -> Result<String> {
    let n = u32::from_le_bytes(header[..4].try_into().unwrap()) as usize;
    require((1..=UI_MAX_TEXT).contains(&n))?;
    let mut owned = [0; UI_MAX_TEXT + 1];
    let bytes = if header[7] != 0 {
        require(n < 24)?;
        &header[8..=8 + n]
    } else {
        let address = usize::from_le_bytes(header[8..16].try_into().unwrap());
        let capacity = u32::from_le_bytes(header[4..8].try_into().unwrap()) as usize;
        require(capacity >= n && address >= 65536 && address.checked_add(n).is_some())?;
        require(world::local(address, &mut owned[..=n]))?;
        &owned[..=n]
    };
    CStr::from_bytes_with_nul(bytes)
        .ok()
        .and_then(|s| s.to_str().ok())
        .map(str::to_owned)
        .ok_or(Error::Unavailable)
}

// SAFETY: the caller supplies the current HotBar. Stop at the grid
// boundary, before any item templates or nested controls.
unsafe fn find_grid(ui: &Ui, page: usize, bar: u8) -> Result<usize> {
    let mut todo = vec![(page, None)];
    let mut remaining = 2048;
    let mut found = None;
    while let Some((node, mut list)) = todo.pop() {
        remaining -= 1;
        unsafe {
            if let Some(fe) = ui.framework(node)? {
                if !ui.visible(fe) {
                    continue;
                }
                if let Some((is_list, is_container)) =
                    ui.with_name(fe, b"HotbarItemsList".len(), |s| {
                        (s == b"HotbarItemsList", s == b"Container")
                    })
                {
                    if is_list {
                        let model = ui.data_context(fe)?;
                        require(ui.class_name(model)? == "ls.VMHotBar")?;
                        if ui.byte(model, 0x70)? != bar {
                            continue;
                        }
                        list = Some(model);
                    } else if is_container
                        && let Some(model) = list
                        && ui.class_name(fe)? == "ls.LSGrid"
                    {
                        require(ui.data_context(fe)? == model)?;
                        unique(&mut found, fe)?;
                        continue;
                    }
                }
            }
            let children = ui.children(node)?;
            if children.len() + todo.len() > remaining {
                return Err(Error::Capacity);
            }
            todo.extend(children.into_iter().map(|child| (child, list)));
        }
    }
    found.ok_or(Error::Unavailable)
}

// SAFETY: only direct children of the live keyboard grid supply slot
// contexts. MainAttack also uses VMHotBarSlot outside this collection.
unsafe fn assignment(ui: &Ui, grid: usize, index: u32) -> Result<(usize, usize)> {
    let mut found = None;
    unsafe {
        for row in ui.children(grid)? {
            let row = ui.framework(row)?.ok_or(Error::Unavailable)?;
            let slot = ui.data_context(row)?;
            require(ui.class_name(slot)? == "ls.VMHotBarSlot")?;
            if u32::try_from(i32::from_le_bytes(copy(slot, 0xa8)?)) == Ok(index) {
                require(ui.visible(row))?;
                unique(&mut found, (row, slot))?;
            }
        }
        let (row, slot) = found.ok_or(Error::Unavailable)?;
        let content = ui.word(slot, 0x160)?;
        require(content != 0)?;
        let button = child(ui, row, "contentContainer", "ls.LSButton", slot)?;
        let host = child(ui, button, "Slot", "Grid", slot)?;
        child(ui, host, "cnt", "ContentPresenter", content)?;
        Ok((host, content))
    }
}

// SAFETY: only called on a current visual. Require the live template
// relationship rather than a name left in an old namescope.
unsafe fn child(ui: &Ui, parent: usize, name: &str, kind: &str, dc: usize) -> Result<usize> {
    let mut found = None;
    unsafe {
        for node in ui.children(parent)? {
            if let Some(fe) = ui.framework(node)?
                && ui.with_name(fe, name.len(), |s| s == name.as_bytes()) == Some(true)
            {
                require(
                    ui.visible(fe) && ui.class_name(fe)? == kind && ui.data_context(fe)? == dc,
                )?;
                unique(&mut found, fe)?;
            }
        }
    }
    found.ok_or(Error::Unavailable)
}

fn same_popup(host: usize, attached: usize, owner: usize, current: usize) -> bool {
    host != 0 && attached != 0 && host == owner && attached == current
}

// SAFETY: host is the current Grid in HotBarSlotStyle. Never follow
// Mouse's owner or retained instance as an independent source of visuals.
unsafe fn tooltip(ui: &Ui, host: usize, content: usize) -> Result<Option<String>> {
    let view = ui.word(host, 0x98)?;
    require(view != 0 && ui.word(ui.root(), 0x98)? == view)?;
    let mouse = ui.word(view, 0x78)?;
    if mouse == 0 || ui.word(mouse, 0x10)? != view {
        return Ok(None);
    }
    unsafe {
        // ck:758,762,764. ToolTipService.ToolTip is configured even when
        // closed. Its *instance* must be open and owned by this exact Grid.
        let tip = ui.word(ui.prop(host, ui.peer(0x6203db0, 0x5f7aaa0), 8)?, 0)?;
        if !same_popup(host, tip, ui.word(mouse, 0xa8)?, ui.word(mouse, 0xb0)?)
            || ui.word(tip, 0x98)? != view
            || ui.class_name(tip)? != "ls.LSTooltip"
            || !ui.flag(ui.prop(tip, ui.peer(0x6203cd0, 0x5f7a9c0), 1)?, 0)?
        {
            return Ok(None);
        }
        tooltip_text(ui, tip, content)
    }
}

fn append(text: &mut String, line: &str) -> Result<()> {
    if line.trim().is_empty() || line == "[ForceUpdate]" {
        return Ok(());
    }
    if text.len() + usize::from(!text.is_empty()) + line.len() > UI_TOOLTIP_BYTES {
        return Err(Error::Capacity);
    }
    if !text.is_empty() {
        text.push('\n');
    }
    text.push_str(line);
    Ok(())
}

// SAFETY: start at the verified open tooltip. The inner spell template
// has its own model. Join at the outer ContentPresenter before collecting
// any localized TextBlock labels, excluding pin hints and adjacent popups.
unsafe fn tooltip_text(ui: &Ui, tip: usize, content: usize) -> Result<Option<String>> {
    let mut todo = vec![(tip, false)];
    let mut remaining = 512;
    let mut presenter = None;
    let mut text = String::new();
    while let Some((node, mut inside)) = todo.pop() {
        remaining -= 1;
        unsafe {
            if let Some(fe) = ui.framework(node)? {
                if !ui.visible(fe) {
                    continue;
                }
                if ui.with_name(fe, b"tooltipContent".len(), |s| s == b"tooltipContent")
                    == Some(true)
                {
                    unique(&mut presenter, fe)?;
                    require(ui.class_name(fe)? == "ContentPresenter")?;
                    inside = ui.data_context(fe)? == content;
                }
                if inside
                    && ui.class_name(fe)? == "TextBlock"
                    && let Ok(dc) = ui.data_context(fe)
                {
                    let mut line = ui.label(fe, dc)?;
                    // The spell description uses generated Span/Run children
                    // even when TextBlock.Text is the empty default.
                    if matches!(line.as_str(), "" | "[ForceUpdate]")
                        && ui.with_name(fe, b"TechnicalDescription".len(), |name| {
                            name == b"TechnicalDescription"
                        }) == Some(true)
                    {
                        line = inline::read(ui, fe)?;
                    }
                    append(&mut text, &line)?;
                }
            }
            let children = ui.children(node)?;
            if children.len() + todo.len() > remaining {
                return Err(Error::Capacity);
            }
            todo.extend(children.into_iter().rev().map(|child| (child, inside)));
        }
    }
    Ok((!text.is_empty()).then_some(text))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn popup_needs_both_the_slot_owner_and_its_attached_instance() {
        assert!(same_popup(1, 2, 1, 2));
        // The mouse retains a non-null instance after the owner clears.
        assert!(!same_popup(1, 2, 0, 2));
        assert!(!same_popup(1, 2, 3, 2));
        assert!(!same_popup(1, 2, 1, 3));
        assert!(!same_popup(1, 0, 1, 0));
    }

    #[test]
    fn prototype_keeps_the_declared_length_and_terminator() {
        let mut header = [0; 32];
        let id = b"Projectile_Jump";
        header[..4].copy_from_slice(&(id.len() as u32).to_le_bytes());
        header[7] = 1;
        header[8..8 + id.len()].copy_from_slice(id);
        assert_eq!(prototype(header).unwrap(), "Projectile_Jump");
        header[8 + id.len()] = b'x';
        assert_eq!(prototype(header), Err(Error::Unavailable));
        header[0] = 24;
        assert_eq!(prototype(header), Err(Error::Unavailable));

        let long = c"Target_BurningSeals_Necrotic";
        let n = long.to_bytes().len() as u32;
        let mut heap = [0; 32];
        heap[..4].copy_from_slice(&n.to_le_bytes());
        heap[4..8].copy_from_slice(&n.to_le_bytes());
        heap[8..16].copy_from_slice(&(long.as_ptr() as usize).to_le_bytes());
        assert_eq!(prototype(heap).unwrap(), long.to_str().unwrap());
        heap[4..8].copy_from_slice(&(n - 1).to_le_bytes());
        assert_eq!(prototype(heap), Err(Error::Unavailable));
    }

    #[test]
    fn tooltip_preserves_label_order_and_never_splits_a_utf8_line() {
        let mut text = String::new();
        append(&mut text, "Jump").unwrap();
        append(&mut text, "").unwrap();
        append(&mut text, "[ForceUpdate]").unwrap();
        append(&mut text, "3 m").unwrap();
        assert_eq!(text, "Jump\n3 m");
        text = "x".repeat(UI_TOOLTIP_BYTES - 2);
        assert_eq!(append(&mut text, "é"), Err(Error::Capacity));
        assert_eq!(text.len(), UI_TOOLTIP_BYTES - 2);
        append(&mut text, "1").unwrap();
        assert_eq!(text.len(), UI_TOOLTIP_BYTES);
    }
}
