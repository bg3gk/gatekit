//! Steam 27290467 controller journals, under the owning UI predicate lock.
//! A tab transition replaces its page. Join each new page to the current
//! local model before observing either player's selection.
use super::{
    Error,
    container_ui::{Ui, copy},
    split_players::{self, Player},
    ui::{
        action::{self, Binding},
        identity,
    },
};
use gatekit_sdk::inapi::{JournalTab, LocalJournal, SplitScreen};
use std::mem::transmute;

type Result<T> = std::result::Result<T, Error>;

#[derive(Clone, PartialEq)]
pub(super) struct Snapshot {
    pub state: SplitScreen,
    routes: [Route; 2],
}

// Comparison tokens. The click receiver is resolved again inside dispatch.
#[derive(Clone, Copy, PartialEq)]
struct Route {
    key: u64,
    model: usize,
    context: usize,
    page: u64,
    button: u64,
}

fn require(ok: bool) -> Result<()> {
    ok.then_some(()).ok_or(Error::Unavailable)
}

fn unique(matches: [bool; 2]) -> Result<usize> {
    match matches {
        [true, false] => Ok(0),
        [false, true] => Ok(1),
        [true, true] => Err(Error::Ambiguous),
        [false, false] => Err(Error::NotControlled),
    }
}

fn owner(ui: &Ui, players: &[Player; 2], dc: usize) -> Result<usize> {
    let local = u16::from_le_bytes(copy(dc, 0x1c8)?);
    let slot = unique(players.each_ref().map(|p| p.local == local))?;
    let player = &players[slot];
    let game = ui.word(dc, 0x240)?;
    require(ui.word(game, 8)? != 0)?;
    // SAFETY: ck:515 on the journal's current DCWidget and its own PlayerId.
    let lookup: unsafe extern "C" fn(usize, usize) -> usize =
        unsafe { transmute(ui.peer(0x1301a60, 0x1300a00)) };
    let model = unsafe { lookup(game, dc + 0x1c8) };
    if model != player.model
        || u16::from_le_bytes(copy(model, 0x128)?) != local
        || u32::from_le_bytes(copy(model, 0x140)?) != player.player
    {
        return Err(Error::NotControlled);
    }
    Ok(slot)
}

fn direction(tab: JournalTab, selected: i32) -> Result<&'static [u8]> {
    match (tab, selected) {
        (JournalTab::Quests, 0) => Ok(b"NextTabBtn"),
        (JournalTab::Inspiration, 1) => Ok(b"PrevTabBtn"),
        // A Click changes the list before the state machine replaces the
        // widget. There is no actionable journal during this interval.
        _ => Err(Error::Unavailable),
    }
}

fn navigation(ui: &Ui, page: usize, dc: usize, tab: JournalTab) -> Result<usize> {
    let mut budget = 256;
    let mut child = |parent, name: &[u8], class| {
        let node = action::branch(ui, parent, &[name], &mut budget)?[0];
        require(node != 0)?;
        // SAFETY: branch visits framework descendants of a live page.
        unsafe {
            let actual = ui.class_name(node)?;
            require(actual == class && ui.data_context(node)? == dc)?;
        }
        Ok::<_, Error>(node)
    };
    let root = child(page, b"root", "Grid")?;
    let nav = child(root, b"Navigation", "Control")?;
    let list = child(nav, b"Root", "ListBox")?;
    // SAFETY: ck:836 is the selector's signed SelectedIndex property.
    let value = unsafe { ui.prop(list, ui.peer(0x6203ee8, 0x5f7abd8), 4)? };
    let index = i32::from_le_bytes(copy(value, 0)?);
    let button = child(nav, direction(tab, index)?, "ls.LSButton")?;
    // The controller template disables pointer hit testing even on active
    // shortcuts. Both observed pages route Click through the enabled button.
    for node in [page, root, nav, list, button] {
        // SAFETY: each framework element belongs to the locked traversal.
        unsafe {
            require(ui.framework(node)? == Some(node) && ui.visible(node) && ui.enabled(node))?;
        }
    }
    let table = ui.peer(0x56d6208, 0x56c16e0);
    require(
        ui.word(button, 0)? == table && ui.word(table, 0x478)? == ui.peer(0x2125d00, 0x2124d10),
    )?;
    // The Click trigger lives on the neighbouring list, not on the button.
    // An extra ICommand on the button could run a second, unrelated action.
    require(Binding::pair(ui, button + 0x278, ui.peer(0x56d66b8, 0x56c15f0))? == (0, 0))?;
    let command = ui
        .word(dc, 0x1d0)?
        .checked_add(16)
        .ok_or(Error::Unavailable)?;
    Binding::receiver(ui, command, dc)?;
    require(ui.word(command, 0x60)? == ui.peer(0x18857c4, 0x1884324))?;
    Ok(button)
}

fn observe(ui: &Ui) -> Result<(Snapshot, [usize; 2])> {
    require(identity::ready())?;
    action::gameplay_phase(ui)?;
    let mut rows = [None, None];
    // SAFETY: only visuals found in this locked traversal are inspected.
    unsafe {
        let pages = ui.children(ui.root())?;
        if pages.len() > 80 {
            return Err(Error::Capacity);
        }
        let mut journals = Vec::with_capacity(2);
        let mut panels = 0;
        let mut blocked = false;
        for child in pages {
            let page = ui.framework(child)?.ok_or(Error::Unavailable)?;
            if !ui.visible(page) {
                continue;
            }
            require(ui.class_name(page)? == "ls.UIWidget")?;
            let name = ui.name(page)?;
            if ui.flag(ui.prop(page, ui.peer(0x62274a8, 0x5f9e218), 1)?, 0)? {
                blocked = true;
                continue;
            }
            let modal = ui.flag(ui.prop(page, ui.peer(0x62274a0, 0x5f9e210), 1)?, 0)?;
            let tab = match name.as_str() {
                "JournalQuests_c" => JournalTab::Quests,
                "JournalInspiration_c" => JournalTab::Inspiration,
                // MainPanels itself is the player's modal host.
                "MainPanels_c" => {
                    panels += 1;
                    continue;
                }
                "Notification_c" | "ScreenFade" | "AlwaysOnTopOverlay" | "CrossplayOverlay"
                    if !modal =>
                {
                    continue;
                }
                _ => {
                    blocked = true;
                    continue;
                }
            };
            if journals.len() == 2 {
                return Err(Error::Ambiguous);
            }
            journals.push((page, tab));
        }
        if panels != 2 || journals.len() != 2 {
            return Err(Error::Unavailable);
        }
        let players = split_players::players()?;
        if blocked {
            return Err(Error::Unavailable);
        }
        for (page, tab) in journals {
            let dc = ui.data_context(page)?;
            let class = ui.class_name(dc)?;
            require(matches!(
                (tab, class.as_str()),
                (JournalTab::Quests, "ls.DCJournalQuests") | (JournalTab::Inspiration, "ls.Widget")
            ))?;
            let slot = owner(ui, &players, dc)?;
            if rows[slot].is_some() {
                return Err(Error::Ambiguous);
            }
            let button = navigation(ui, page, dc, tab)?;
            let player = &players[slot];
            let journal = LocalJournal {
                player: player.player,
                local: player.local,
                actor: player.actor,
                tab,
            };
            let route = Route {
                key: player.key,
                model: player.model,
                context: dc,
                page: identity::visual(ui, page, true)?,
                button: identity::visual(ui, button, true)?,
            };
            rows[slot] = Some((journal, route, button));
        }
    }
    let [
        Some((a, first, first_button)),
        Some((b, second, second_button)),
    ] = rows
    else {
        return Err(Error::Unavailable);
    };
    Ok((
        Snapshot {
            state: SplitScreen {
                revision: 0,
                players: [a, b],
            },
            routes: [first, second],
        },
        [first_button, second_button],
    ))
}

pub(super) fn sample(ui: &Ui) -> Result<Snapshot> {
    observe(ui).map(|(snapshot, _)| snapshot)
}

pub(super) fn dispatch(ui: &Ui, expected: &Snapshot, player: u32) -> Result<()> {
    let (fresh, buttons) = observe(ui)?;
    if fresh.routes != expected.routes || fresh.state.players != expected.state.players {
        return Err(Error::Stale);
    }
    let slot = unique(fresh.state.players.each_ref().map(|p| p.player == player))?;
    // SAFETY: ck:692. The current LSButton's OnClick raises the routed event
    // that selects the adjacent tag and invokes CustomEvent on this widget.
    // The page may be destroyed synchronously. No subsequent visual access.
    let click: unsafe extern "C" fn(usize) = unsafe { transmute(ui.peer(0x2125d00, 0x2124d10)) };
    unsafe { click(buttons[slot]) };
    Ok(())
}

#[cfg(test)]
pub(super) fn fixture(state: SplitScreen) -> Snapshot {
    Snapshot {
        state,
        routes: [1, 2].map(|i| Route {
            key: i,
            model: i as usize,
            context: i as usize,
            page: i,
            button: i + 2,
        }),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_page_and_its_selected_index_must_agree() {
        assert_eq!(
            direction(JournalTab::Quests, 0),
            Ok(b"NextTabBtn".as_slice())
        );
        assert_eq!(
            direction(JournalTab::Inspiration, 1),
            Ok(b"PrevTabBtn".as_slice())
        );
        for index in [-1, 1, 2, 3] {
            assert_eq!(
                direction(JournalTab::Quests, index),
                Err(Error::Unavailable)
            );
        }
        assert_eq!(
            direction(JournalTab::Inspiration, 0),
            Err(Error::Unavailable)
        );
    }

    #[test]
    fn match_exactly_one_owner() {
        assert_eq!(unique([true, true]), Err(Error::Ambiguous));
        assert_eq!(unique([false, false]), Err(Error::NotControlled));
        assert_eq!(unique([true, false]), Ok(0));
        assert_eq!(unique([false, true]), Ok(1));
    }
}
