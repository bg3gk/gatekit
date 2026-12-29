//! Steam 27290467 keyboard UI. Read state instances independently of the
//! visual tree. Limit support to the observed single-player HUD stack.
//! A different substate (including Options in a separate branch) is not
//! evidence of a usable pause menu or of a return to gameplay.
use super::*;

// Depth, layer, position within the layer, definition name, in traversal order.
type State = (u8, usize, usize, &'static str);
const BEFORE: &[State] = &[
    (0, 0, 0, "Root"),
    (1, 0, 0, "EditorRoot"),
    (1, 1, 0, "GameRoot"),
    (2, 0, 0, "Running"),
    (3, 0, 0, "PlayerUIs"),
    (4, 0, 0, "PlayerUIsHolder"),
    (5, 0, 0, "PlayerHUD"),
    (6, 0, 0, "PlayerPortraits"),
    (5, 1, 0, "PlayerWorldContext"),
    (5, 2, 0, "PlayerPanelsHolder"),
    (6, 0, 0, "PlayerPanels"),
];
const CHARACTER: State = (7, 0, 0, "CharacterPanel");
const RADIALS: State = (6, 1, 0, "PlayerRadials");

const PAUSED: State = (4, 0, 1, "Paused");
const AFTER: &[State] = &[
    (4, 1, 0, "PlayerNotifications"),
    (4, 2, 0, "ScreenFadePlayer"),
    (3, 1, 0, "ScreenFadeGlobal"),
    (1, 2, 0, "SystemUIs"),
    (1, 3, 0, "SystemRoot"),
    (1, 4, 0, "SystemOverlayRoot"),
];

fn pointers(at: usize, offset: usize, limit: usize) -> Result<Vec<usize>> {
    let header = copy::<16>(at, offset)?;
    let data = usize::from_le_bytes(header[..8].try_into().unwrap());
    let cap = u32::from_le_bytes(header[8..12].try_into().unwrap());
    let count = u32::from_le_bytes(header[12..].try_into().unwrap());
    require(count <= cap && count as usize <= limit)?;
    (0..count as usize)
        .map(|i| {
            let address = usize::from_le_bytes(copy(data, 8 * i)?);
            require(address != 0)?;
            Ok(address)
        })
        .collect()
}

// Generic keyboard delivery needs the live widget's owning instance, not
// the fixed HUD sequence used to authorize a semantic Resume command.
pub(in crate::player::inapi::ui) fn recipient(
    ui: &Ui,
    page: usize,
    local: Option<u16>,
) -> Result<usize> {
    let (manager, machine, root) = current(ui)?;
    require(ui.word(page, 0x2f0)? == manager)?;
    let table = ui.word(ui.word(root, 0x20)?, 0)?;
    require(table != 0)?;
    let mut pending = vec![(root, true)];
    let mut remaining = 96usize;
    let mut found = None;
    while let Some((instance, active)) = pending.pop() {
        remaining = remaining.checked_sub(1).ok_or(Error::Capacity)?;
        require(ui.word(ui.word(instance, 0x20)?, 0)? == table)?;
        for widget in pointers(instance, 0, 64)? {
            if widget == page {
                if found.replace(instance).is_some() {
                    return Err(Error::Ambiguous);
                }
                require(active)?;
                if let Some(player) = local {
                    require(u16::from_le_bytes(copy(instance, 0x28)?) == player)?;
                }
            }
        }
        for layer in pointers(instance, 16, 16)? {
            let stack = pointers(layer, 0, 16)?;
            for &state in &stack {
                pending.push((state, active && stack.last() == Some(&state)));
            }
            if pending.len() > remaining {
                return Err(Error::Capacity);
            }
        }
    }
    require(current(ui)? == (manager, machine, root))?;
    found.ok_or(Error::Unavailable)
}

fn current(ui: &Ui) -> Result<(usize, usize, usize)> {
    let resources = ui.word(ui.peer(0x62d20b0, 0x6048958), 0)?;
    let game_ui = ui.word(resources, 0x130)?;
    let manager = game_ui.checked_add(0x7c0).ok_or(Error::Unavailable)?;
    let machine = ui.word(manager, 0x50)?;
    Ok((manager, machine, ui.word(machine, 0x98)?))
}

struct Stack {
    player: u16,
    menu: Option<usize>,
    hotbar: usize,
    definition_table: usize,
}

impl Stack {
    fn visit(
        &self,
        instance: usize,
        position: (u8, usize, usize),
        expected: &mut impl Iterator<Item = State>,
    ) -> Result<()> {
        let (depth, layer, index, name) = expected.next().ok_or(Error::Unavailable)?;
        require(position == (depth, layer, index))?;
        let definition = usize::from_le_bytes(copy(instance, 0x20)?);
        require(
            usize::from_le_bytes(copy(definition, 0)?) == self.definition_table
                && inline(&copy(definition, 16)?, name),
        )?;
        if matches!(
            name,
            "PlayerUIs" | "PlayerUIsHolder" | "PlayerHUD" | "Paused" | "CharacterPanel"
        ) {
            require(u16::from_le_bytes(copy(instance, 0x28)?) == self.player)?;
        }
        let page = match name {
            "PlayerHUD" => Some(self.hotbar),
            "Paused" | "CharacterPanel" => self.menu,
            _ => None,
        };
        if let Some(page) = page {
            let widgets = pointers(instance, 0, 32)?;
            require(widgets.iter().filter(|&&p| p == page).count() == 1)?;
        }
        // The finite specification bounds the entire traversal, including
        // cycles. Inspect every layer, even when the desired state was found.
        for (i, layer) in pointers(instance, 16, 8)?.into_iter().enumerate() {
            for (j, child) in pointers(layer, 0, 2)?.into_iter().enumerate() {
                self.visit(child, (depth + 1, i, j), expected)?;
            }
        }
        Ok(())
    }
}

pub(super) fn verify(ui: &Ui, player: u16, hotbar: usize, menu: Option<usize>) -> Result<()> {
    check(ui, player, hotbar, menu, false)
}

pub(in crate::player::inapi::ui::action) fn character(
    ui: &Ui,
    player: u16,
    panel: usize,
) -> Result<()> {
    let hotbar = ui.page("HotBar")?.ok_or(Error::Unavailable)?;
    check(ui, player, hotbar, Some(panel), true)
}

fn check(ui: &Ui, player: u16, hotbar: usize, menu: Option<usize>, character: bool) -> Result<()> {
    let (manager, machine, root) = current(ui)?;
    require(ui.word(hotbar, 0x2f0)? == manager)?;
    if let Some(menu) = menu {
        require(ui.word(menu, 0x2f0)? == manager && ui.word(menu, 0)? == ui.word(hotbar, 0)?)?;
    }
    let definition_table = ui.word(ui.word(root, 0x20)?, 0)?;
    require(definition_table != 0)?;
    let mut expected = BEFORE
        .iter()
        .copied()
        .chain(character.then_some(CHARACTER))
        .chain([RADIALS])
        .chain(menu.filter(|_| !character).map(|_| PAUSED))
        .chain(AFTER.iter().copied());
    Stack {
        player,
        menu,
        hotbar,
        definition_table,
    }
    .visit(root, (0, 0, 0), &mut expected)?;
    require(
        expected.next().is_none()
            && ui.word(manager, 0x50)? == machine
            && ui.word(machine, 0x98)? == root,
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn owning_stack_must_match_player_widget_and_position_and_have_no_modal_child() {
        let mut definition = [0u8; 48];
        definition[..8].copy_from_slice(&42usize.to_le_bytes());
        definition[16] = 6;
        definition[23] = 1;
        definition[24..30].copy_from_slice(b"Paused");
        let pages = [11usize, 12, 13];
        let mut state = [0usize; 6];
        let three = 3usize | (3usize << 32);
        state[0] = pages.as_ptr() as usize;
        state[1] = three;
        state[4] = definition.as_ptr() as usize;
        state[5] = 1;
        let validate = |state: &[usize; 6], player, menu, position| {
            Stack {
                player,
                menu: Some(menu),
                hotbar: 17,
                definition_table: 42,
            }
            .visit(state.as_ptr() as usize, position, &mut [PAUSED].into_iter())
        };
        assert_eq!(validate(&state, 1, 12, (4, 0, 1)), Ok(()));
        assert!(validate(&state, 2, 12, (4, 0, 1)).is_err());
        assert!(validate(&state, 1, 14, (4, 0, 1)).is_err());
        assert!(validate(&state, 1, 12, (4, 0, 0)).is_err());
        let one = 1usize | (1usize << 32);
        let child = [state.as_ptr() as usize];
        let stack = [child.as_ptr() as usize, one];
        let layers = [stack.as_ptr() as usize];
        state[2] = layers.as_ptr() as usize;
        state[3] = one;
        assert!(validate(&state, 1, 12, (4, 0, 1)).is_err());
        std::hint::black_box((&definition, &pages, &layers, &stack, &child));
    }
}
