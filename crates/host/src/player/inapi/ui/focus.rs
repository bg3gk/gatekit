//! Keyboard focus on the active player's text box.
//! No visual or keyboard is borrowed beyond the post-predicate callback.
use super::{
    super::{
        frame, reaction,
        ui_watch::{Book, Page, Source},
    },
    Error, Result, TREE, Ui, action, identity, scope,
};
use crate::player::virtual_input::sdl;
use gatekit_sdk::inapi::{UiDispatch, UiFocus, UiKey};
use std::sync::atomic::{AtomicU64, Ordering};
static TEXT_SERIAL: AtomicU64 = AtomicU64::new(0);

pub(in crate::player) enum Action {
    Escape,
    Text(String),
}
use std::mem::transmute;

#[derive(Default)]
pub(in crate::player::inapi) struct Policy {
    pub(in crate::player::inapi) frame: Option<frame::Pending>,
}
pub(in crate::player::inapi) static SOURCE: Source<Policy> = Source::new();

#[derive(Clone, PartialEq)]
pub(in crate::player::inapi) struct Snapshot {
    row: UiFocus,
    instance: u64,
    keyboard: usize,
    page_instance: usize,
    text_serial: u64,
}

pub(in crate::player::inapi) fn select(book: &mut Book<Policy>, key: UiKey) -> Result<()> {
    if !key.valid() || key.player != 0 {
        return Err(Error::Invalid);
    }
    book.bind(Some(key))
}

pub(in crate::player::inapi) fn read(owner: &str, key: UiKey) -> Result<UiFocus> {
    SOURCE.access(owner, |book| {
        select(book, key)?;
        book.read(owner)?.as_deref().copied().ok_or(Error::Stale)
    })
}

pub(in crate::player::inapi) fn watch(owner: &str, key: UiKey) -> Result<u64> {
    SOURCE.access(owner, |book| {
        select(book, key)?;
        book.watch(owner)
    })
}

fn exact(field: usize, owner: usize, focused: bool) -> Result<bool> {
    match (owner, focused) {
        (0, false) => Ok(false),
        (target, true) if target == field => Ok(true),
        _ => Err(Error::Unavailable),
    }
}

fn sample(ui: &Ui, key: UiKey) -> Result<Snapshot> {
    if !identity::ready() {
        return Err(Error::Unavailable);
    }
    let device = sdl::keyboard().ok_or(Error::Busy)?;
    let start = scope()?;
    let changes = identity::changes();
    action::gameplay_phase(ui)?;
    let path = TREE
        .try_lock()
        .map_err(|_| Error::Busy)?
        .action_path(ui, start, key)?;
    let panel = *path.first().ok_or(Error::Stale)?;
    let field = *path.last().ok_or(Error::Stale)?;
    if !action::interactive(ui, &path)? {
        return Err(Error::Unavailable);
    }
    // SAFETY: interactive verified each framework element of the current
    // visual route. Compare the borrowed focus pointer without using it.
    let (keyboard, focused) = unsafe {
        if !super::tree::field::is_text_box(&ui.class_name(field)?) {
            return Err(Error::Unavailable);
        }
        // ck:395–397. A view-specific keyboard can be absent. Neither
        // IsFocused nor an ancestor's FocusWithin identifies the recipient.
        let get: unsafe extern "C" fn(usize) -> usize = transmute(ui.peer(0x45f7170, 0x45dcd50));
        let owner: unsafe extern "C" fn(usize) -> usize = transmute(ui.peer(0x46bc120, 0x46a1d00));
        let own: unsafe extern "C" fn(usize) -> u8 = transmute(ui.peer(0x45f61e0, 0x45dbdc0));
        let keyboard = get(field);
        if keyboard == 0 || get(panel) != keyboard {
            return Err(Error::Unavailable);
        }
        (keyboard, exact(field, owner(keyboard), own(field) != 0)?)
    };
    // Keep the selected-character proof for inventory. Other text boxes
    // use the active local player's state and the exact visual route.
    // SAFETY: interactive checked every element in the locked path.
    let actor = if unsafe { ui.name(panel)? } == "CharacterPanel" {
        let (actor, selected, _) = action::tabs::character_focus(ui, panel, focused)?;
        if unsafe { ui.data_context(field)? } != selected {
            return Err(Error::NotControlled);
        }
        actor
    } else {
        super::super::controlled()?
    };
    let page_instance =
        super::keyboard::text_target(ui, panel, field, focused, keyboard, actor.instance)?;
    if scope()? != start || identity::changes() != changes || sdl::keyboard() != Some(device) {
        return Err(Error::Changed);
    }
    Ok(Snapshot {
        row: UiFocus {
            session: reaction::session()?,
            world: actor.world,
            player: actor.player,
            actor: actor.uuid,
            key,
            device,
            revision: 0,
            focused,
        },
        instance: actor.instance,
        keyboard,
        page_instance,
        text_serial: TEXT_SERIAL.load(Ordering::Acquire),
    })
}

impl Page for Policy {
    type Target = Option<UiKey>;
    type Snapshot = Snapshot;
    type State = UiFocus;
    type Action = (UiFocus, Action);
    type Status = UiDispatch;
    const NEEDS_WORLD: bool = true;
    const PENDING: UiDispatch = UiDispatch::Pending;
    const UNKNOWN: UiDispatch = UiDispatch::Unknown;
    const DISPATCHED: UiDispatch = UiDispatch::Dispatched;

    fn rejected(error: Error) -> UiDispatch {
        UiDispatch::Rejected(error)
    }
    fn sample(ui: &Ui, target: Self::Target) -> Result<Option<Snapshot>> {
        sample(ui, target.ok_or(Error::Stale)?).map(Some)
    }
    fn state(snapshot: &Snapshot, world: u64, revision: u64) -> Result<UiFocus> {
        if snapshot.row.world != world {
            return Err(Error::Stale);
        }
        Ok(UiFocus {
            revision,
            ..snapshot.row
        })
    }
    fn revision(row: &UiFocus) -> u64 {
        row.revision
    }
    fn requested(action: &Self::Action) -> u64 {
        action.0.revision
    }
    fn check(&self, row: &UiFocus, (expected, _): &Self::Action) -> Result<()> {
        if row != expected {
            return Err(Error::Stale);
        }
        row.focused.then_some(()).ok_or(Error::Unavailable)
    }
    fn split((row, action): &mut Self::Action) -> Option<Self::Action> {
        let Action::Text(text) = action else {
            return None;
        };
        if text.len() <= 31 {
            return None;
        }
        let rest = text.split_off(text.floor_char_boundary(31));
        Some((*row, Action::Text(rest)))
    }
    fn consume(&mut self, _: &UiFocus, (_, action): &Self::Action, _: &str, _: u64) {
        if matches!(action, Action::Text(_)) {
            TEXT_SERIAL.fetch_add(1, Ordering::Release);
        }
    }
    fn input_epochs() -> Option<[u64; 2]> {
        Some([identity::changes(), sdl::input_epoch()])
    }
    fn dispatch(_: &Ui, _: &Snapshot, _: Self::Action) -> Result<()> {
        // The UI thread may authorize a tap but cannot deliver it.
        Err(Error::Unavailable)
    }
    fn reset(&mut self, _: bool) {
        self.frame = None;
    }
    fn retire(&mut self, owner: &str) {
        self.frame.take_if(|p| p.owner.as_ref() == owner);
    }
}

pub(in crate::player) fn requested() -> bool {
    SOURCE.requested()
}

pub(in crate::player) type Receipt = std::sync::Arc<std::sync::OnceLock<UiDispatch>>;

pub(in crate::player) fn deliver(
    device: Option<u64>,
    ready: bool,
    emit: impl FnOnce(Action, Receipt),
) {
    if let Some(work) = SOURCE.input(|(row, action)| {
        if device != Some(row.device) {
            return Err(Error::Stale);
        }
        if matches!(action, Action::Text(_)) && !sdl::text_active() {
            return Err(Error::Unavailable);
        }
        ready.then_some(()).ok_or(Error::Busy)
    }) {
        emit(work.action.1, work.receipt);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use Action::Escape;

    const A: &str = "native:example/a:1";
    const B: &str = "native:example/b:1";
    const KEY: UiKey = UiKey {
        generation: 7,
        id: 29,
        player: 0,
    };
    const FIELD: UiFocus = UiFocus {
        key: KEY,
        world: 12,
        session: 31,
        device: 8,
        player: 1,
        actor: [4; 16],
        revision: 0,
        focused: true,
    };

    fn observation(row: UiFocus) -> Result<Option<Snapshot>> {
        Ok(Some(Snapshot {
            row,
            instance: 93,
            keyboard: 19,
            page_instance: 21,
            text_serial: 0,
        }))
    }

    fn watched() -> (Book<Policy>, u64, UiFocus) {
        let mut book = Book::default();
        book.clear(FIELD.world);
        select(&mut book, KEY).unwrap();
        let watch = book.watch(A).unwrap();
        book.publish(&observation(FIELD));
        let row = *book.next(A, watch).unwrap().unwrap();
        (book, watch, row)
    }

    #[test]
    fn parked_reads_follow_their_field_but_input_still_requires_exact_focus() {
        let (mut book, first, focused) = watched();
        let other = UiFocus {
            key: UiKey { id: 30, ..KEY },
            focused: false,
            ..FIELD
        };
        let encode = |row| gatekit_sdk::inapi::encode_focus(Ok(row));
        let mut waiting = book.wait(A, Some(first), None, encode).unwrap();
        select(&mut book, other.key).unwrap();
        let second = book.watch(A).unwrap();
        let mut read = book.wait(B, None, None, encode).unwrap();
        book.publish(&observation(other));
        let unfocused = *book.next(A, second).unwrap().unwrap();
        assert_eq!(read.take(), Some(Ok(encode(unfocused))));
        assert!(waiting.take().is_none());
        assert_eq!(book.submit(B, (unfocused, Escape)), Err(Error::Unavailable));
        assert_eq!(book.validate(A, &focused), Ok(()));
        assert_eq!(book.validate(A, &unfocused), Ok(()));
        let ticket = book.submit(A, (focused, Escape)).unwrap();
        select(&mut book, KEY).unwrap();
        book.publish(&Err(Error::Stale));
        assert_eq!(waiting.take(), Some(Err(Error::Stale)));
        assert!(book.commit(|_, _| panic!()).is_none());
        assert_eq!(
            book.status(A, ticket),
            Ok(UiDispatch::Rejected(Error::Stale))
        );
        book.stop(A, first).unwrap();
        let mut next = book.wait(A, Some(second), None, encode).unwrap();
        select(&mut book, other.key).unwrap();
        book.publish(&observation(UiFocus {
            focused: true,
            ..other
        }));
        assert!(next.take().unwrap().is_ok());
        assert_eq!(book.validate(A, &focused), Err(Error::Stale));
    }

    #[test]
    fn pending_input_reads_bind_the_delivered_revision_and_retire_independently() {
        let (mut book, id, _) = watched();
        let encode = |row| gatekit_sdk::inapi::encode_focus(Ok(row));
        let mut next = book.wait(A, Some(id), None, encode).unwrap();
        let mut read = book.wait(B, None, None, encode).unwrap();
        assert!(matches!(book.wait(A, None, None, encode), Err(Error::Busy)));
        book.publish(&observation(FIELD));
        assert!(read.take().unwrap().is_ok());
        assert!(next.take().is_none());
        book.retire(B);
        book.publish(&observation(UiFocus {
            focused: false,
            ..FIELD
        }));
        assert!(next.take().unwrap().is_ok());
        assert!(matches!(book.next(A, id), Err(Error::Busy)));
        let mut waiting = book.wait(A, Some(id), None, encode).unwrap();
        book.clear(FIELD.world + 1);
        assert_eq!(waiting.take(), Some(Err(Error::Stale)));
    }

    #[test]
    fn a_dropped_wait_leaves_the_next_change_in_the_reader() {
        let (mut book, id, _) = watched();
        let encode = |row| gatekit_sdk::inapi::encode_focus(Ok(row));
        drop(book.wait(A, Some(id), None, encode).unwrap());
        book.publish(&Err(Error::Busy));
        let mut queued = book.wait(A, Some(id), None, encode).unwrap();
        assert_eq!(queued.take(), Some(Err(Error::Busy)));
        let mut next = book.wait(A, Some(id), None, encode).unwrap();
        assert!(next.take().is_none());
        book.retire(A);
        assert_eq!(next.take(), Some(Err(Error::Stale)));
    }

    #[test]
    fn keyboard_must_agree_with_the_exact_element() {
        assert_eq!(exact(5, 5, true), Ok(true));
        assert_eq!(exact(5, 0, false), Ok(false));
        for (owner, flag) in [(6, false), (6, true), (5, false), (0, true)] {
            assert_eq!(exact(5, owner, flag), Err(Error::Unavailable));
        }
    }

    #[test]
    fn cancelled_tap_never_consumes_a_revision_or_another_owners_request() {
        let (mut book, _, row) = watched();
        let ticket = book.submit(A, (row, Escape)).unwrap();
        assert_eq!(book.cancel(B, ticket), Err(Error::Stale));
        assert_eq!(book.status(A, ticket), Ok(UiDispatch::Pending));
        assert_eq!(book.submit(A, (row, Escape)), Err(Error::Busy));
        assert_eq!(book.cancel(A, ticket), Ok(ticket));
        assert_eq!(
            book.status(A, ticket),
            Ok(UiDispatch::Rejected(Error::Stale))
        );
        assert!(book.commit(|_, _| panic!()).is_none());
        let second = book.submit(A, (row, Escape)).unwrap();
        assert_eq!(book.cancel(A, ticket), Err(Error::Stale));
        assert!(book.commit(|_, _| Ok(())).is_some());
        assert_eq!(book.cancel(A, second), Err(Error::Stale));
        assert_eq!(book.submit(A, (row, Escape)), Err(Error::Stale));
        assert!(book.commit(|_, _| panic!()).is_none());
    }

    #[test]
    fn retired_stale_and_mismatched_input_cannot_reach_dispatch() {
        let (mut book, _, row) = watched();
        for other in [
            UiFocus { session: 32, ..row },
            UiFocus { device: 9, ..row },
            UiFocus {
                key: UiKey { id: 30, ..KEY },
                ..row
            },
            UiFocus { player: 2, ..row },
            UiFocus {
                actor: [5; 16],
                ..row
            },
            UiFocus { world: 13, ..row },
        ] {
            assert_eq!(book.validate(A, &other), Err(Error::Stale));
            assert_eq!(book.submit(A, (other, Escape)), Err(Error::Stale));
        }
        book.submit(A, (row, Escape)).unwrap();
        book.retire(A);
        assert!(book.commit(|_, _| panic!()).is_none());
        let (mut book, watch, row) = watched();
        let ticket = book.submit(A, (row, Escape)).unwrap();
        book.publish(&observation(UiFocus {
            focused: false,
            ..FIELD
        }));
        assert!(book.commit(|_, _| panic!()).is_none());
        assert_eq!(
            book.status(A, ticket),
            Ok(UiDispatch::Rejected(Error::Stale))
        );
        let next = *book.next(A, watch).unwrap().unwrap();
        assert_eq!(book.submit(A, (next, Escape)), Err(Error::Unavailable));
    }

    #[test]
    fn acquired_frames_require_active_continuous_observation_and_delivery() {
        let (mut book, watch, row) = watched();
        assert_eq!(book.validate(A, &row), Ok(()));
        assert_eq!(book.validate(B, &row), Err(Error::Stale));
        book.publish(&observation(FIELD));
        assert_eq!(book.next(A, watch), Err(Error::Busy));
        book.publish(&observation(UiFocus {
            focused: false,
            ..FIELD
        }));
        book.publish(&observation(FIELD));
        assert_eq!(book.validate(A, &row), Err(Error::Stale));
        let middle = *book.next(A, watch).unwrap().unwrap();
        assert!(!middle.focused);
        assert_eq!(book.validate(A, &middle), Err(Error::Stale));
        let latest = *book.next(A, watch).unwrap().unwrap();
        assert_ne!(latest.revision, row.revision);
        assert_eq!(book.validate(A, &latest), Ok(()));
        book.stop(A, watch).unwrap();
        assert_eq!(book.validate(A, &latest), Err(Error::Stale));
        book.watch(A).unwrap();
        assert_eq!(book.validate(A, &latest), Err(Error::Stale));
    }

    #[test]
    fn a_fresh_read_cannot_hide_a_gap_in_the_frame_watch() {
        let (mut book, watch, _) = watched();
        for i in 0..=crate::player::inapi::ui_watch::HISTORY {
            book.publish(&observation(UiFocus {
                focused: i % 2 != 0,
                ..FIELD
            }));
        }
        assert_eq!(book.next(A, watch), Err(Error::Changed));
        assert_eq!(book.read(A), Err(Error::Busy));
        book.publish(&observation(FIELD));
        let fresh = *book.read(A).unwrap().unwrap();
        assert_eq!(book.validate(A, &fresh), Err(Error::Stale));
    }
}
