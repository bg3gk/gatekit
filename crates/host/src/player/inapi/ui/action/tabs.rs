//! Steam 27290467, keyboard CharacterPanel. The supported options are the
//! four realized CustomEvent bindings. This header has no ItemsSource.
use super::*;
use crate::player::inapi::controlled;
use gatekit_sdk::inapi::UiTab;
use std::ffi::CStr;

#[derive(Clone, PartialEq)]
pub(in crate::player::inapi::ui) struct OptionRow {
    pub node: usize,
    pub path: Vec<u32>,
    pub tab: UiTab,
    pub binding: Binding,
    pub player: u32,
    pub owner: usize,
    pub instance: u64,
    pub current: Option<&'static str>,
}

const COMMANDS: [&str; 4] = [
    "ToggleInventory",
    "ToggleSpells",
    "ToggleAlchemy",
    "ToggleIllithid",
];

pub(in crate::player::inapi) fn hud(name: &str) -> bool {
    matches!(
        name,
        "HudIndicator"
            | "OverheadInfo"
            | "Minimap"
            | "TargetInfo"
            | "TurnModeInfo"
            | "CombatLog"
            | "CombatantsOverlay"
            | "WorldTooltips"
            | "HotBar"
            | "PlayerPortraits"
            | "CursorText"
            | "PassiveRoll"
            | "AlwaysOnTopOverlay"
            | "Overlay"
            | "WorldContextMenu"
            | "NotificationWidget"
            | "DragAndDropPreview"
            | "ScreenFade"
            | "CrossplayOverlay"
    )
}

static OTHER_PAGE: AtomicU64 = AtomicU64::new(0);
static FOCUS: AtomicU64 = AtomicU64::new(0);
static MODAL: AtomicU64 = AtomicU64::new(0);
static CLOSING: AtomicU64 = AtomicU64::new(0);

pub(in crate::player::inapi::ui) fn busy_counts() -> [u64; 4] {
    [&OTHER_PAGE, &FOCUS, &MODAL, &CLOSING].map(|n| n.load(Relaxed))
}

fn busy(reason: &AtomicU64) -> Result<()> {
    reason.fetch_add(1, Relaxed);
    Err(Error::Busy)
}

// The search suggestions belong to the keyboard owner. Its widget may
// report IsModal while the underlying CharacterPanel state is nonmodal.
// This exception never applies to a tab click or to another widget.
fn blocks_input(modal: bool, page: usize, panel: usize, field_focused: bool) -> bool {
    modal && !(page == panel && field_focused)
}

fn pages(ui: &Ui, panel: usize, focused: bool) -> Result<()> {
    // SAFETY: only direct visual children of the locked content root.
    unsafe {
        let children = ui.children(ui.root())?;
        require(children.len() <= 80)?;
        let mut seen = false;
        let focus: unsafe extern "C" fn(usize) -> u8 = transmute(ui.peer(0x45f6240, 0x45dbe20));
        for child in children {
            let page = ui.framework(child)?.ok_or(Error::Unavailable)?;
            let name = ui.name(page)?;
            if name == "CharacterPanel" {
                require(!seen && page == panel && ui.visible(page) && ui.enabled(page))?;
                seen = true;
            } else if !ui.visible(page) {
                continue;
            } else if !hud(&name) {
                return busy(&OTHER_PAGE);
            }
            require(ui.class_name(page)? == "ls.UIWidget")?;
            if (focus(page) != 0) != (page == panel && focused) {
                return busy(&FOCUS);
            }
            let modal = ui.flag(ui.prop(page, ui.peer(0x62274a0, 0x5f9e210), 1)?, 0)?;
            if blocks_input(modal, page, panel, focused) {
                return busy(&MODAL);
            }
            if ui.flag(ui.prop(page, ui.peer(0x62274a8, 0x5f9e218), 1)?, 0)? {
                return busy(&CLOSING);
            }
        }
        require(seen)
    }
}

fn slot(children: &[usize], child: usize) -> Result<u32> {
    let mut slots = children.iter().enumerate().filter(|(_, p)| **p == child);
    let (index, _) = slots.next().ok_or(Error::Stale)?;
    if slots.next().is_some() {
        return Err(Error::Ambiguous);
    }
    Ok(index as u32)
}

// FindName can keep returning an element after it leaves the visual tree.
// Read the GetVisualParent links (ck:751) as hints only. Verify each edge
// from the live anchor before calling methods on the candidate.
pub(in crate::player::inapi::ui) fn member(
    ui: &Ui,
    anchor: usize,
    candidate: usize,
) -> Result<Vec<u32>> {
    let mut path = Vec::new();
    let mut node = candidate;
    while node != anchor {
        if path.len() == 32 {
            return Err(Error::Capacity);
        }
        path.push(node);
        node = ui.word(node, 0xa8)?;
        require(node != 0)?;
    }
    require(!path.is_empty())?;
    let mut indices = Vec::with_capacity(path.len());
    for child in path.into_iter().rev() {
        // SAFETY: anchor is current, and each following node was just
        // verified as a child by the visual owner under the same lock.
        let children = unsafe { ui.children(node)? };
        indices.push(slot(&children, child)?);
        node = child;
    }
    Ok(indices)
}

struct Template<'a> {
    ui: &'a Ui,
    root: usize,
}

impl Template<'_> {
    fn get(&self, anchor: usize, key: &CStr, class: &str) -> Result<usize> {
        self.resolve(anchor, key, class).map(|(node, _)| node)
    }

    fn resolve(&self, anchor: usize, key: &CStr, class: &str) -> Result<(usize, Vec<u32>)> {
        let ui = self.ui;
        // SAFETY: root is the live template. Require a current member
        // below the expected anchor before querying the element.
        unsafe {
            let node = ui.find(self.root, key)?;
            let path = member(ui, anchor, node)?;
            require(
                ui.framework(node)? == Some(node)
                    && ui.class_name(node)? == class
                    && ui.name(node)?.as_bytes() == key.to_bytes(),
            )?;
            Ok((node, path))
        }
    }
}

fn button(ui: &Ui, node: usize, dc: usize, command: &str) -> Result<(Binding, bool, bool)> {
    let binding = Binding::radio(ui, node, dc)?;
    let p = binding.parameter;
    require(inline(&copy(p, 16)?, command))?;
    // SAFETY: the current radio and its ICommandSource were authenticated
    // above. IsChecked returns a nullable Boolean. Null cannot prove false.
    unsafe {
        require(ui.data_context(node)? == dc)?;
        let value = checked(ui, node)?;
        let actionable = ui.visible(node)
            && ui.enabled(node)
            && ui.flag(ui.prop(node, ui.peer(0x62034f8, 0x5f7a1e8), 1)?, 0)?;
        Ok((binding, value, actionable))
    }
}

#[derive(Clone, Copy)]
struct State {
    selected: [bool; 4],
    content: [bool; 4],
}

impl State {
    fn observe(metadata: &[u8; 32], checked: [bool; 4], visible: [bool; 9]) -> Self {
        // ToggleInterrupts shares the spellbook radio. ToggleEqView can
        // hide the inventory column independently of CharacterSheetPage.
        let [
            sheet,
            column,
            inventory,
            book,
            spells,
            alchemy,
            recipes,
            illithid,
            powers,
        ] = visible;
        let groups = [
            (sheet && column && inventory, sheet || column || inventory),
            (book && spells, book || spells),
            (alchemy && recipes, alchemy || recipes),
            (illithid && powers, illithid || powers),
        ];
        let one = checked.iter().filter(|&&c| c).count() == 1;
        let unique = groups.iter().filter(|(_, any)| *any).count() == 1;
        Self {
            selected: std::array::from_fn(|i| one && checked[i] && inline(metadata, COMMANDS[i])),
            content: groups.map(|(all, _)| unique && all),
        }
    }

    fn available(self, i: usize, actionable: bool) -> bool {
        // Observe the progression-gated powers control without granting
        // authority to dispatch its command.
        actionable && i < 3 && (0..3).any(|j| j != i && self.selected[j] && self.content[j])
    }
}

pub(in crate::player::inapi::ui) fn character(
    ui: &Ui,
    panel: usize,
) -> Result<(gatekit_sdk::inapi::Controlled, usize, usize)> {
    character_focus(ui, panel, false)
}

pub(in crate::player::inapi::ui) fn character_focus(
    ui: &Ui,
    panel: usize,
    focused: bool,
) -> Result<(gatekit_sdk::inapi::Controlled, usize, usize)> {
    pages(ui, panel, focused)?;
    let actor = controlled()?;
    // Checks the exact local model, full selected handle, UIData access,
    // dialogue and the visible HotBar for this world and user.
    let owner = ui.owner(actor.target(), actor.player)?;
    resume::stack::character(ui, owner.id, panel)?;
    require(ui.word(owner.ui, 0x708)? == 0 && ui.byte(ui.peer(0x63da3e8, 0x6150c08), 0)? == 0)?;
    // SAFETY: pages authenticated the exact UIWidget.
    unsafe {
        let dc = ui.data_context(panel)?;
        let table = ui.word(dc, 0)?;
        require(
            table == ui.peer(0x55f7050, 0x55e23f0)
                && ui.word(table, 0x60)? == ui.peer(0x20f8b30, 0x20f7c50)
                && ui.word(dc, 0x240)? == owner.game
                && u16::from_le_bytes(copy(dc, 0x1c8)?) == owner.id,
        )?;
        Ok((actor, owner.selected, dc))
    }
}

pub(in crate::player::inapi::ui) fn read(ui: &Ui, panel: usize) -> Result<[OptionRow; 4]> {
    let (actor, selected, dc) = character(ui, panel)?;
    // SAFETY: character authenticated the panel and its current context.
    let (root, metadata) = unsafe {
        let children = ui.children(panel)?;
        let &[root] = children.as_slice() else {
            return Err(Error::Unavailable);
        };
        require(ui.framework(root)? == Some(root))?;
        let property = ui.prop(panel, ui.peer(0x629a600, 0x6010d10), 32)?;
        (root, copy(property, 0)?)
    };
    let template = Template { ui, root };
    let (header, header_path) = template.resolve(root, c"HeaderContents", "Grid")?;
    let name = template.get(header, c"NameStack", "StackPanel")?;
    let inventory = template.resolve(header, c"InventoryToggleButton", "ls.LSRadioButton")?;
    let spells = template.resolve(header, c"SpellbookToggleButton", "ls.LSRadioButton")?;
    let alchemy = template.resolve(header, c"AlchemyToggleButton", "ls.LSRadioButton")?;
    let illithid = template.resolve(header, c"IllithidToggleButton", "ls.LSRadioButton")?;
    let sheet = template.get(root, c"CharacterSheetPage", "Grid")?;
    let column = template.get(sheet, c"InventoryColumn", "Grid")?;
    let items = template.get(column, c"PanelTemplateHolder", "Control")?;
    let book = template.get(root, c"SpellBookPanel", "Grid")?;
    let actions = template.get(book, c"SpellbookAndActionsHolder", "Control")?;
    let craft = template.get(root, c"AlchemyPanel", "Grid")?;
    let recipes = template.get(craft, c"AlchemyHolder", "Control")?;
    let powers = template.get(root, c"IllithidPanel", "Grid")?;
    let tree = template.get(powers, c"IllithidHolder", "Control")?;
    // SAFETY: get verified visual membership and type in this template.
    let visible = unsafe {
        for element in [name, items, actions, tree] {
            if ui.data_context(element)? != selected {
                return Err(Error::NotControlled);
            }
        }
        require(ui.data_context(header)? == dc && ui.visible(header))?;
        require(ui.data_context(recipes)? == dc)?;
        [
            sheet, column, items, book, actions, craft, recipes, powers, tree,
        ]
        .map(|node| ui.visible(node))
    };
    let buttons = [inventory, spells, alchemy, illithid];
    let mut checked = [false; 4];
    let mut ready = [false; 4];
    let mut bindings = Vec::with_capacity(4);
    for (i, (node, _)) in buttons.iter().enumerate() {
        let (binding, selected, actionable) = button(ui, *node, dc, COMMANDS[i])?;
        require(bindings.iter().all(|other: &Binding| {
            other.command == binding.command && other.parameter != binding.parameter
        }))?;
        checked[i] = selected;
        ready[i] = actionable;
        bindings.push(binding);
    }
    let state = State::observe(&metadata, checked, visible);
    let row = |i: usize, (node, path): (usize, Vec<u32>), binding, actionable| OptionRow {
        node,
        path: std::iter::once(0)
            .chain(header_path.iter().copied())
            .chain(path)
            .collect(),
        binding,
        player: actor.player,
        owner: selected,
        instance: actor.instance,
        current: state.selected.iter().position(|&v| v).map(|j| COMMANDS[j]),
        tab: UiTab {
            actor: actor.uuid,
            command: COMMANDS[i].into(),
            selected: state.selected[i],
            content_visible: state.content[i],
            available: state.available(i, actionable),
        },
    };
    buttons
        .into_iter()
        .zip(bindings)
        .enumerate()
        .map(|(i, (button, binding))| row(i, button, binding, ready[i]))
        .collect::<Vec<_>>()
        .try_into()
        .map_err(|_| Error::Internal)
}

#[cfg(test)]
mod tests {
    use super::*;

    const INVENTORY: [bool; 9] = [true, true, true, false, false, false, false, false, false];
    const SPELLS: [bool; 9] = [false, false, false, true, true, false, false, false, false];
    const ALCHEMY: [bool; 9] = [false, false, false, false, false, true, true, false, false];

    fn metadata(text: &str) -> [u8; 32] {
        let mut value = [0; 32];
        value[0] = text.len() as u8;
        value[7] = 1;
        value[8..8 + text.len()].copy_from_slice(text.as_bytes());
        value
    }

    #[test]
    fn only_the_other_actionable_option_can_be_selected() {
        for (i, content) in [INVENTORY, SPELLS, ALCHEMY].into_iter().enumerate() {
            let active = std::array::from_fn(|j| i == j);
            let state = State::observe(&metadata(COMMANDS[i]), active, content);
            assert_eq!(state.selected, active);
            assert_eq!(state.content, active);
            for j in 0..4 {
                assert!(!state.available(j, false));
                assert_eq!(state.available(j, true), j != i && j != 3);
            }
        }
    }

    #[test]
    fn competing_selection_and_delayed_content_are_not_confirmation() {
        let spells = metadata("ToggleSpells");
        let checked = [false, true, false, false];
        let interrupts = State::observe(&metadata("ToggleInterrupts"), checked, SPELLS);
        assert!(interrupts.content[1]);
        assert!(!interrupts.selected[1]);
        assert!(!interrupts.available(0, true));
        for radios in [
            [true, true, false, false],
            [false; 4],
            [true, false, false, false],
            [false, true, true, false],
        ] {
            assert_eq!(State::observe(&spells, radios, SPELLS).selected, [false; 4]);
        }
        for content in [
            INVENTORY,
            [false; 9],
            [true; 9],
            [false, false, false, true, false, false, false, false, false],
            ALCHEMY,
        ] {
            let state = State::observe(&spells, checked, content);
            assert!(state.selected[1]);
            assert!(!state.content[1]);
            assert!(!state.available(0, true));
        }
        let mut hidden_column = INVENTORY;
        hidden_column[1] = false;
        let state = State::observe(
            &metadata("ToggleInventory"),
            [true, false, false, false],
            hidden_column,
        );
        assert!(state.selected[0]);
        assert!(!state.content[0]);
        assert!(!state.available(1, true));
    }

    #[test]
    fn a_modal_widget_allows_only_its_own_focused_search_field() {
        assert!(!blocks_input(true, 17, 17, true));
        assert!(blocks_input(true, 17, 17, false));
        assert!(blocks_input(true, 18, 17, true));
        assert!(blocks_input(true, 18, 17, false));
        assert!(!blocks_input(false, 18, 17, false));
    }

    #[test]
    fn reject_detached_and_ambiguous_namescope_targets_and_overlays() {
        assert_eq!(slot(&[17, 18, 19], 18), Ok(1));
        assert_eq!(slot(&[18, 17, 19], 18), Ok(0));
        assert_eq!(slot(&[17, 21, 19], 18), Err(Error::Stale));
        assert_eq!(slot(&[18, 17, 18], 18), Err(Error::Ambiguous));
        for page in [
            "PartyPanel",
            "GameMenu",
            "LearnSpells",
            "MessageBox",
            "Trade",
            "",
        ] {
            assert!(!hud(page));
        }
    }
}
