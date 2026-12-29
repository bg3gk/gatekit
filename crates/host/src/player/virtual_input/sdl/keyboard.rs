//! Return events to the game's consuming poll. Keep the release on the
//! same thread and window without writing global keyboard or cursor state.
use super::{Button, LAUNCH, SURFACE, Sdl, WINDOW, mouse, pointer};
use crate::player::inapi::ui::keyboard as source;
use crate::player::virtual_input::pad::public as pads;
use crate::player::{
    developer, equipment,
    inapi::ui::focus,
    virtual_input::events::{Event, modifier},
};
use gatekit_sdk::inapi::{Error, Key, UiDispatch};
use gatekit_session::window;
use std::{
    cell::Cell,
    sync::atomic::{AtomicU64, Ordering::*},
};
use windows_sys::Win32::{
    System::Threading::GetCurrentThreadId,
    UI::WindowsAndMessaging::{GetForegroundWindow, GetWindowThreadProcessId, IsIconic},
};

const ESCAPE: u16 = Key::Escape as u16;
static NEXT: AtomicU64 = AtomicU64::new(1);
static DEVICE: AtomicU64 = AtomicU64::new(0);
static INPUT: AtomicU64 = AtomicU64::new(0);

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) struct Route {
    pub(super) id: u32,
    pub(super) window: usize,
    pub(super) hwnd: usize,
    pub(super) size: [i32; 2],
    mode: WindowMode,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum WindowMode {
    Hidden,
    Isolated,
    Visible { foreground: bool, input_focus: bool },
}

fn visible_mode(flags: u32, foreground: bool) -> Option<WindowMode> {
    const SHOWN: u32 = 4;
    const HIDDEN: u32 = 8;
    const MINIMIZED: u32 = 0x40;
    const MOUSE_CAPTURE: u32 = 0x4000;
    const INPUT_FOCUS: u32 = 0x200;
    if flags & (SHOWN | HIDDEN | MINIMIZED | MOUSE_CAPTURE) != SHOWN {
        return None;
    }
    // Windows activation and SDL focus can change on different polls.
    // Neither chooses the player, Noesis keyboard focus or SDL window.
    Some(WindowMode::Visible {
        foreground,
        input_focus: flags & INPUT_FOCUS != 0,
    })
}

struct KeyUp {
    key: Option<std::sync::Arc<source::Press>>,
    // Freeze every code before sending the first edge. Zero means a
    // physical key has taken over and its release belongs to the user.
    codes: [i32; 9],
    held: usize,
    releasing: bool,
    changes: u64,
    target: Route,
    ticks: u32,
    receipt: focus::Receipt,
}

impl KeyUp {
    fn keys(&self) -> &[Key] {
        self.key.as_ref().map_or(&[Key::Escape], |p| &p.keys)
    }
}

impl Drop for KeyUp {
    fn drop(&mut self) {
        if let Some(key) = &self.key {
            key.finish()
        }
        // Window replacement or thread exit after key-down. OnceLock keeps
        // a successful release intact and prevents a late overwrite.
        let _ = self.receipt.set(UiDispatch::Unknown);
    }
}

thread_local! {
    static CURRENT: Cell<Option<Route>> = const { Cell::new(None) };
    static UP: Cell<Option<KeyUp>> = const { Cell::new(None) };
}

pub(in crate::player) fn keyboard() -> Option<u64> {
    let device = DEVICE.load(Acquire);
    (device != 0).then_some(device)
}

pub(in crate::player) fn input_epoch() -> u64 {
    INPUT.load(Acquire)
}

pub(in crate::player) fn occupied() -> bool {
    let up = UP.take();
    let busy = up.is_some();
    UP.set(up);
    busy
}

pub(super) fn lost() {
    CURRENT.set(None);
    DEVICE.store(0, Release);
}

// A single SDL pump can queue both edges and leave the polled key array
// neutral. The original edge still transfers the matching release.
pub(super) fn takeover(id: u32, scan: u16) {
    let Some(mut up) = UP.take() else { return };
    if up.target.id == id
        && let Some(index) = up.keys()[..up.held].iter().position(|k| *k as u16 == scan)
    {
        up.codes[index] = 0;
        up.releasing = true;
        let _ = up.receipt.set(UiDispatch::Unknown);
    }
    UP.set(Some(up));
}

pub(super) fn observe(kind: u32) {
    if kind == 0x200 {
        lost();
    }
    if matches!(kind, 0x200 | 0x300..=0x303 | 0x401..=0x403 | 0x600..=0x606 | 0x650..=0x656) {
        INPUT.fetch_add(1, Release);
    }
}

fn route(api: &Sdl) -> Option<Route> {
    let plan = LAUNCH.get()?.as_ref()?;
    let id = WINDOW.get();
    if id == 0 || developer::panel::is_open() || equipment::panel_open() {
        return None;
    }
    // SAFETY: called only during a poll on the renderer thread. Resolve
    // this window again rather than dereferencing an earlier observation.
    unsafe {
        let ptr = (api.window)(id);
        if ptr.is_null() {
            return None;
        }
        let hwnd = window::sdl_renderer(ptr)?;
        if GetWindowThreadProcessId(hwnd, std::ptr::null_mut()) != GetCurrentThreadId() {
            return None;
        }
        if !pointer::available(ptr) {
            return None;
        }
        // A controller can park an ordinary launch or reveal a hidden one.
        // Reject the interval between the request and the matching placement.
        let mode = if window::requested(hwnd).unwrap_or(plan.startup.hidden) {
            if !window::visible_as(hwnd, true) {
                return None;
            }
            WindowMode::Hidden
        } else if plan.startup.inactive {
            WindowMode::Isolated
        } else {
            if !window::visible_as(hwnd, false) || IsIconic(hwnd) != 0 {
                return None;
            }
            visible_mode((api.flags)(ptr), GetForegroundWindow() == hwnd)?
        };
        let (mut w, mut h) = (0, 0);
        (api.size)(ptr, &mut w, &mut h);
        (w > 0 && h > 0).then_some(Route {
            id,
            window: ptr as usize,
            hwnd: hwnd as usize,
            size: [w, h],
            mode,
        })
    }
}

pub(super) fn foreground(id: u32) -> bool {
    id != 0
        && id == WINDOW.get()
        && Sdl::get().and_then(route).is_some_and(|r| {
            matches!(
                r.mode,
                WindowMode::Visible {
                    foreground: true,
                    input_focus: true
                }
            )
        })
}

fn clear(keys: &[u8], modifiers: i32, mouse: u32, code: i32) -> bool {
    keys.iter().all(|&b| b == 0) && modifiers & 0x4fc3 == 0 && mouse == 0 && code == 27
}

fn available(api: &Sdl) -> bool {
    // Exclude simultaneous inspector holds and real keys or modifiers.
    let idle = SURFACE.with(|slot| {
        slot.try_borrow().is_ok_and(|s| {
            s.as_ref().is_none_or(|players| {
                players
                    .iter()
                    .all(|p| p.held.is_empty() && p.pulses.is_empty() && p.stream.events.is_empty())
            })
        })
    });
    let mut count = 0;
    // SAFETY: read SDL's keyboard array within its reported size.
    unsafe {
        let keys = (api.keys)(&mut count);
        idle && !keys.is_null()
            && (232..=512).contains(&count)
            && clear(
                std::slice::from_raw_parts(keys, count as usize),
                (api.mods)(),
                api.physical_buttons(),
                (api.code)(i32::from(ESCAPE)),
            )
    }
}

unsafe fn emit(event: *mut u8, record: Event) {
    // Also covers releases returned before the next native poll.
    pointer::isolate();
    unsafe { std::ptr::copy_nonoverlapping(record.0.as_ptr(), event, record.0.len()) };
}

fn press(target: Route, ticks: u32, receipt: focus::Receipt) -> Event {
    UP.set(Some(KeyUp {
        key: None,
        codes: [27; 9],
        held: 1,
        releasing: true,
        changes: source::changes(),
        target,
        ticks,
        receipt,
    }));
    Event::key(target.id, ticks, ESCAPE, 27, 0, true)
}

#[cfg(test)]
fn finish(resolve: impl FnOnce(Route) -> bool, send: impl FnOnce(Event)) -> bool {
    let Some(up) = UP.take() else { return false };
    if !resolve(up.target) {
        return false;
    }
    advance(up, true, &[0; 512], 0, send)
}

// Resolve the entire chord before publishing any down. Guard both the
// physical shortcut and its translated meaning on another layout.
fn resolve(keys: &[Key], code: impl Fn(Key) -> i32) -> Result<[i32; 9], Error> {
    let (&main, modifiers) = keys.split_last().ok_or(Error::Invalid)?;
    let mut codes = [0; 9];
    let slots = codes.get_mut(..keys.len()).ok_or(Error::Invalid)?;
    for (slot, &key) in slots.iter_mut().zip(keys) {
        *slot = code(key);
        if *slot == 0 {
            return Err(Error::Unavailable);
        }
    }
    let sym = codes[modifiers.len()];
    let ctrl = modifiers.iter().any(|k| {
        matches!(
            k,
            Key::LeftCtrl | Key::RightCtrl | Key::LeftGui | Key::RightGui
        )
    });
    let shift = modifiers
        .iter()
        .any(|k| matches!(k, Key::LeftShift | Key::RightShift));
    let insert = main == Key::Insert || sym == ((1 << 30) | Key::Insert as i32);
    let clipboard = matches!(main, Key::C | Key::V | Key::X)
        || u8::try_from(sym).is_ok_and(|c| matches!(c.to_ascii_lowercase(), b'c' | b'v' | b'x'));
    if ctrl && (insert || clipboard) || shift && (insert || main == Key::Delete || sym == 127) {
        return Err(Error::Unavailable);
    }
    Ok(codes)
}

// Each consuming poll advances at most one edge. Only the pressed prefix
// can be released. Cancellation during that prefix must never press the rest.
fn advance(
    mut up: KeyUp,
    current: bool,
    physical: &[u8],
    mods: u16,
    send: impl FnOnce(Event),
) -> bool {
    let count = up.keys().len();
    let mut conflict = mods & 0x4fc3 != 0 || physical.iter().any(|&b| b != 0);
    for i in 0..up.held {
        let scan = up.keys()[i] as u16;
        if physical.get(scan as usize) != Some(&0) || mods & modifier(Button::Key(scan)) != 0 {
            up.codes[i] = 0;
            conflict = true;
            let _ = up.receipt.set(UiDispatch::Unknown);
        }
    }

    if !up.releasing {
        let Some(key) = &up.key else { return false };
        if up.held < count {
            let last = up.held + 1 == count;
            if current && !conflict && key.pending() && (!last || key.down()) {
                up.held += 1;
            } else if up.held == 0 {
                let _ = up.receipt.set(UiDispatch::Rejected(if conflict {
                    Error::Busy
                } else {
                    Error::Stale
                }));
                return false;
            } else {
                let _ = up.receipt.set(UiDispatch::Unknown);
                up.releasing = true;
            }
        } else if current && !conflict && !key.release() {
            UP.set(Some(up));
            return false;
        } else {
            up.releasing = true;
        }
    }

    let index = if up.releasing {
        loop {
            if up.held == 0 {
                return false;
            }
            up.held -= 1;
            if up.codes[up.held] != 0 {
                break up.held;
            }
        }
    } else {
        up.held - 1
    };
    let scan = up.keys()[index] as u16;
    let active = up.keys()[..up.held]
        .iter()
        .enumerate()
        .filter(|&(i, _)| up.codes[i] != 0)
        .fold(mods, |m, (_, &key)| m | modifier(Button::Key(key as u16)));
    send(Event::key(
        up.target.id,
        up.ticks,
        scan,
        up.codes[index],
        active,
        !up.releasing,
    ));
    if up.held == 0 {
        let _ = up.receipt.set(UiDispatch::Dispatched);
    } else {
        UP.set(Some(up))
    }
    true
}

pub(super) unsafe fn drain(event: *mut u8) -> i32 {
    if occupied()
        || !focus::requested() && !source::requested() && !mouse::requested() && !pads::requested()
    {
        return 0;
    }
    let Some((api, target)) = Sdl::get().and_then(|api| route(api).map(|r| (api, r))) else {
        lost();
        if pads::requested()
            && let Some(record) = pads::poll(None, 0)
        {
            unsafe { emit(event, record) };
            return 1;
        }
        if let Some(record) = mouse::lost(Sdl::get()) {
            unsafe { emit(event, record) };
            return 1;
        }
        focus::deliver(None, false, |_, _| {});
        let _ = source::take(None, |_| Err(Error::Stale));
        return 0;
    };
    if CURRENT.replace(Some(target)) != Some(target) {
        let generation = NEXT
            .try_update(Relaxed, Relaxed, |n| n.checked_add(1))
            .unwrap_or(0);
        DEVICE.store(generation, Release);
    }
    if pads::requested()
        && let Some(record) = pads::poll(keyboard(), unsafe { (api.ticks)() })
    {
        unsafe { emit(event, record) };
        INPUT.fetch_add(1, Release);
        return 1;
    }
    if mouse::requested() {
        let result = mouse::drain(api, target, keyboard(), || available(api));
        if let Some(record) = result {
            unsafe { emit(event, record) };
            INPUT.fetch_add(1, Release);
            return 1;
        }
        if mouse::occupied() {
            return 0;
        }
    }
    let mut delivered = 0;
    let mut codes = [0; 9];
    let changes = source::changes();
    if let Some((key, receipt)) = source::take(keyboard(), |keys| {
        if !available(api) {
            return Err(Error::Busy);
        }
        codes = resolve(keys, |k| unsafe { (api.code)(k as i32) })?;
        Ok(())
    }) {
        let up = KeyUp {
            target,
            ticks: unsafe { (api.ticks)() },
            receipt,
            key: Some(key),
            codes,
            held: 0,
            releasing: false,
            changes,
        };
        if unsafe { deliver(api, up, changes == source::changes(), event) } {
            INPUT.fetch_add(1, Release);
            return 1;
        }
        return 0;
    }
    focus::deliver(keyboard(), available(api), |action, receipt| {
        let ticks = unsafe { (api.ticks)() };
        match action {
            focus::Action::Escape => unsafe { emit(event, press(target, ticks, receipt)) },
            focus::Action::Text(text) => {
                let Some(record) = Event::text(target.id, ticks, &text) else {
                    let _ = receipt.set(UiDispatch::Unknown);
                    return;
                };
                unsafe { emit(event, record) };
                let _ = receipt.set(UiDispatch::Dispatched);
            }
        }
        delivered = 1;
    });
    delivered
}

/// Advance the active keyboard action before the next physical event.
/// Peeks must not consume an edge. Never follow a replacement window.
pub(in crate::player) unsafe fn release(event: *mut u8) -> bool {
    if event.is_null() {
        return false;
    }
    let Some(mut up) = UP.take() else {
        return false;
    };
    let Some(api) = Sdl::get() else { return false };
    let ptr = unsafe { (api.window)(up.target.id) };
    if ptr as usize != up.target.window
        || unsafe { window::sdl_renderer(ptr) }.map(|h| h as usize) != Some(up.target.hwnd)
    {
        return false;
    }
    let current = up.key.as_ref().is_none_or(|key| {
        keyboard() == Some(key.state.device)
            && route(api) == Some(up.target)
            && (up.held == key.keys.len() || up.changes == source::changes())
            && crate::player::LIVE.get().is_some_and(|live| {
                live.owns_world(key.state.world) && live.extension_world() == key.state.world
            })
    });
    up.ticks = unsafe { (api.ticks)() };
    unsafe { deliver(api, up, current, event) }
}

unsafe fn deliver(api: &Sdl, up: KeyUp, current: bool, event: *mut u8) -> bool {
    let mut count = 0;
    let keys = unsafe { (api.keys)(&mut count) };
    if keys.is_null() || !(232..=512).contains(&count) {
        return false;
    }
    let keys = unsafe { std::slice::from_raw_parts(keys, count as usize) };
    advance(
        up,
        current && api.physical_buttons() == 0,
        keys,
        unsafe { (api.mods)() as u16 },
        |record| unsafe { emit(event, record) },
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    const TARGET: Route = Route {
        id: 42,
        window: 913,
        hwnd: 45,
        size: [960, 540],
        mode: WindowMode::Hidden,
    };

    #[test]
    fn visible_window_remains_addressable_but_activation_changes_the_route() {
        for foreground in [false, true] {
            for (flags, input_focus) in [(4, false), (0x204, true)] {
                assert_eq!(
                    visible_mode(flags, foreground),
                    Some(WindowMode::Visible {
                        foreground,
                        input_focus
                    })
                );
            }
        }
        for flags in [0, 8, 0x44, 0x20c, 0x244, 0x4004] {
            assert_eq!(visible_mode(flags, false), None);
            assert_eq!(visible_mode(flags, true), None);
        }
    }

    #[test]
    fn a_tap_has_exactly_one_press_and_one_release_on_the_original_window() {
        let receipt = focus::Receipt::default();
        let down = press(TARGET, 91, receipt.clone());
        // SDL_PollEvent(NULL) is a peek and must not consume the key-up.
        assert!(!unsafe { release(std::ptr::null_mut()) });
        assert_eq!(receipt.get(), None);
        let mut up = None;
        assert!(finish(
            |route| route == TARGET,
            |e| {
                assert_eq!(receipt.get(), None);
                up = Some(e);
            }
        ));
        let up = up.unwrap();
        assert_eq!(receipt.get(), Some(&UiDispatch::Dispatched));
        assert!(!finish(|_| panic!(), |_| panic!()));
        for (event, kind, state) in [(down, 0x300, 1), (up, 0x301, 0)] {
            let word = |i: usize| u32::from_ne_bytes(event.0[i..i + 4].try_into().unwrap());
            assert_eq!([word(0), word(4), word(8)], [kind, 91, 42]);
            assert_eq!([word(12), word(16), word(20)], [state, 41, 27]);
            assert_eq!(event.0[24..], [0; 32]);
        }
    }

    #[test]
    fn loss_between_edges_is_unknown_and_never_retargets_the_release() {
        let receipt = focus::Receipt::default();
        press(TARGET, 95, receipt.clone());
        assert!(!finish(|r| r.window == TARGET.window + 1, |_| panic!()));
        assert_eq!(receipt.get(), Some(&UiDispatch::Unknown));
        assert!(!finish(|_| panic!(), |_| panic!()));

        let receipt = focus::Receipt::default();
        let worker = receipt.clone();
        std::thread::spawn(move || press(TARGET, 101, worker))
            .join()
            .unwrap();
        assert_eq!(receipt.get(), Some(&UiDispatch::Unknown));
    }

    fn chord(keys: &[Key], hold: bool) -> KeyUp {
        KeyUp {
            key: Some(source::Press::fixture(keys, hold)),
            codes: resolve(keys, |k| k as i32 + 1024).unwrap(),
            held: 0,
            releasing: false,
            changes: 1,
            target: TARGET,
            ticks: 3,
            receipt: focus::Receipt::default(),
        }
    }

    fn edge(up: KeyUp, current: bool, real: &[Key]) -> Option<(u8, u8, u16)> {
        let mut keys = [0; 512];
        let mut mods = 0;
        for &key in real {
            keys[key as usize] = 1;
            mods |= modifier(Button::Key(key as u16));
        }
        let mut result = None;
        assert_eq!(
            advance(up, current, &keys, mods, |e| {
                let code = i32::from_ne_bytes(e.0[20..24].try_into().unwrap());
                assert_eq!(code, i32::from(e.0[16]) + 1024);
                result = Some((e.0[12], e.0[16], u16::from_ne_bytes([e.0[24], e.0[25]])));
            }),
            result.is_some()
        );
        result
    }

    #[test]
    fn chord_preserves_modifier_order_and_releases_in_reverse() {
        let mut up = Some(chord(
            &[Key::RightAlt, Key::LeftCtrl, Key::RightShift, Key::K],
            false,
        ));
        let receipt = up.as_ref().unwrap().receipt.clone();
        for expected in [
            (1, 230, 0x200),
            (1, 224, 0x240),
            (1, 229, 0x242),
            (1, 14, 0x242),
            (0, 14, 0x242),
            (0, 229, 0x240),
            (0, 224, 0x200),
            (0, 230, 0),
        ] {
            assert!(receipt.get().is_none());
            assert_eq!(edge(up.take().unwrap(), true, &[]), Some(expected));
            up = UP.take();
        }
        assert!(up.is_none());
        assert_eq!(receipt.get(), Some(&UiDispatch::Dispatched));
    }

    #[test]
    fn interrupted_prefix_releases_only_pressed_modifiers() {
        for (current, real) in [
            (false, &[][..]),
            (true, &[Key::Space][..]),
            (true, &[Key::A][..]),
        ] {
            let up = chord(
                &[Key::LeftShift, Key::LeftCtrl, Key::RightAlt, Key::Space],
                false,
            );
            let receipt = up.receipt.clone();
            assert_eq!(edge(up, true, &[]), Some((1, 225, 1)));
            assert_eq!(edge(UP.take().unwrap(), true, &[]), Some((1, 224, 65)));
            assert_eq!(edge(UP.take().unwrap(), current, real), Some((0, 224, 1)));
            assert_eq!(edge(UP.take().unwrap(), true, &[]), Some((0, 225, 0)));
            assert!(!occupied());
            assert_eq!(receipt.get(), Some(&UiDispatch::Unknown));
        }
    }

    #[test]
    fn physical_takeover_never_sends_an_up_for_the_real_key() {
        for real in [Key::Space, Key::LeftShift, Key::RightAlt] {
            let up = chord(&[Key::LeftShift, Key::RightAlt, Key::Space], true);
            let receipt = up.receipt.clone();
            assert_eq!(edge(up, true, &[]), Some((1, 225, 1)));
            assert_eq!(edge(UP.take().unwrap(), true, &[]), Some((1, 230, 513)));
            assert_eq!(edge(UP.take().unwrap(), true, &[]), Some((1, 44, 513)));
            assert_eq!(edge(UP.take().unwrap(), true, &[]), None);
            assert!(receipt.get().is_none());
            let mut released = Vec::new();
            while let Some(up) = UP.take() {
                // Physical ownership must survive even a brief overlap.
                let keys = if released.is_empty() {
                    std::slice::from_ref(&real)
                } else {
                    &[]
                };
                if let Some((down, scan, _)) = edge(up, true, keys) {
                    assert_eq!(down, 0);
                    released.push(scan);
                }
                assert!(released.len() <= 2);
            }
            let expected: Vec<_> = [44, 230, 225]
                .into_iter()
                .filter(|&scan| scan != real as u8)
                .collect();
            assert_eq!(released, expected);
            assert_eq!(receipt.get(), Some(&UiDispatch::Unknown));
        }
    }

    #[test]
    fn short_physical_tap_between_samples_owns_its_release() {
        let up = chord(&[Key::RightCtrl, Key::F10], true);
        let receipt = up.receipt.clone();
        assert_eq!(edge(up, true, &[]), Some((1, 228, 128)));
        assert_eq!(edge(UP.take().unwrap(), true, &[]), Some((1, 67, 128)));
        takeover(TARGET.id + 1, 67);
        assert_eq!(receipt.get(), None);
        takeover(TARGET.id, 67);
        assert_eq!(receipt.get(), Some(&UiDispatch::Unknown));
        assert_eq!(edge(UP.take().unwrap(), true, &[]), Some((0, 228, 0)));
        assert!(!occupied());
    }

    #[test]
    fn hold_waits_until_release_and_never_repeats_down() {
        let up = chord(&[Key::RightCtrl, Key::F10], true);
        let receipt = up.receipt.clone();
        assert_eq!(edge(up, true, &[]), Some((1, 228, 128)));
        assert_eq!(edge(UP.take().unwrap(), true, &[]), Some((1, 67, 128)));
        for _ in 0..3 {
            assert_eq!(edge(UP.take().unwrap(), true, &[]), None);
            assert!(receipt.get().is_none());
        }
        assert_eq!(edge(UP.take().unwrap(), false, &[]), Some((0, 67, 128)));
        assert_eq!(edge(UP.take().unwrap(), true, &[]), Some((0, 228, 0)));
        assert!(!occupied());
        assert_eq!(receipt.get(), Some(&UiDispatch::Dispatched));
    }

    #[test]
    fn reject_unmapped_positions_and_clipboard_shortcuts_before_any_edge() {
        for keys in [
            [Key::LeftCtrl, Key::C],
            [Key::RightCtrl, Key::V],
            [Key::LeftGui, Key::X],
            [Key::RightShift, Key::Delete],
            [Key::LeftShift, Key::Insert],
            [Key::RightCtrl, Key::Insert],
        ] {
            assert_eq!(resolve(&keys, |_| 1), Err(Error::Unavailable));
        }
        assert_eq!(
            resolve(&[Key::LeftCtrl, Key::Y], |_| b'x'.into()),
            Err(Error::Unavailable)
        );
        assert_eq!(
            resolve(&[Key::RightShift, Key::Y], |k| if k == Key::Y {
                0
            } else {
                1
            }),
            Err(Error::Unavailable)
        );
        assert!(resolve(&[Key::LeftShift, Key::Space], |k| k as i32).is_ok());
    }

    #[test]
    fn physical_input_and_unexpected_key_mapping_prevent_a_tap() {
        let mut keys = [0; 512];
        assert!(clear(&keys, 0, 0, 27));
        assert!(!clear(&keys, 0x40, 0, 27));
        assert!(!clear(&keys, 0, 1, 27));
        assert!(!clear(&keys, 0, 0, 41));
        keys[41] = 1;
        assert!(!clear(&keys, 0, 0, 27));
    }
}
