//! Mouse queries on the renderer's consuming poll thread. The game reads
//! global coordinates before the poll loop and mouse focus after each event.
//! Keep both in step with delivered events without changing SDL's own state.
use super::{WINDOW, Window};
use std::{
    cell::Cell,
    ptr::null_mut,
    sync::{
        OnceLock,
        atomic::{AtomicBool, Ordering},
    },
};

// Windows x64 DYNAPI v1 slots verified against the 2.30.6 export thunks.
const FOCUS: usize = 208;
const LOCAL: usize = 209;
const WARP: usize = 211;
const WINDOW_FROM_ID: usize = 477;
const POSITION: usize = 485;
const SIZE: usize = 487;
const RAISE: usize = 495;
const GRAB: usize = 503;
const GRABBED: usize = 504;
const GLOBAL: usize = 542;

type State = unsafe extern "C" fn(*mut i32, *mut i32) -> u32;
type Pair = unsafe extern "C" fn(Window, *mut i32, *mut i32);
struct Native {
    focus: unsafe extern "C" fn() -> Window,
    local: State,
    global: State,
    warp: unsafe extern "C" fn(Window, i32, i32),
    raise: unsafe extern "C" fn(Window),
    grab: unsafe extern "C" fn(Window, i32),
    grabbed: unsafe extern "C" fn(Window) -> i32,
    window: unsafe extern "C" fn(u32) -> Window,
    position: Pair,
    size: Pair,
}
static NATIVE: OnceLock<Native> = OnceLock::new();

// A warp, grab or activation can follow the last virtual edge or run
// on another thread. Clearing a pointer sample is not a handoff to the
// physical player. Only fresh foreground input can end isolation.
static ISOLATED: AtomicBool = AtomicBool::new(false);

/// # Safety
/// Called for a verified renderer during SDL startup. Pass the
/// populated writable dispatch table and its size in bytes.
pub(in crate::player) unsafe fn install(table: *mut usize, bytes: u32) -> bool {
    if table.is_null() || (bytes as usize) < (GLOBAL + 1) * size_of::<usize>() {
        return false;
    }
    let slots = unsafe { std::slice::from_raw_parts_mut(table, GLOBAL + 1) };
    if [
        FOCUS,
        LOCAL,
        WARP,
        WINDOW_FROM_ID,
        POSITION,
        SIZE,
        RAISE,
        GRAB,
        GRABBED,
        GLOBAL,
    ]
    .into_iter()
    .any(|i| slots[i] == 0)
    {
        return false;
    }
    // Never install a partial provider. No wrapper calls back through its
    // own public thunk, including physical ownership checks.
    let native = unsafe {
        Native {
            focus: std::mem::transmute::<usize, unsafe extern "C" fn() -> Window>(slots[FOCUS]),
            local: std::mem::transmute::<usize, State>(slots[LOCAL]),
            global: std::mem::transmute::<usize, State>(slots[GLOBAL]),
            warp: std::mem::transmute::<usize, unsafe extern "C" fn(Window, i32, i32)>(slots[WARP]),
            raise: std::mem::transmute::<usize, unsafe extern "C" fn(Window)>(slots[RAISE]),
            grab: std::mem::transmute::<usize, unsafe extern "C" fn(Window, i32)>(slots[GRAB]),
            grabbed: std::mem::transmute::<usize, unsafe extern "C" fn(Window) -> i32>(
                slots[GRABBED],
            ),
            window: std::mem::transmute::<usize, unsafe extern "C" fn(u32) -> Window>(
                slots[WINDOW_FROM_ID],
            ),
            position: std::mem::transmute::<usize, Pair>(slots[POSITION]),
            size: std::mem::transmute::<usize, Pair>(slots[SIZE]),
        }
    };
    if NATIVE.set(native).is_err() {
        return false;
    }
    slots[FOCUS] = focus as *const () as usize;
    slots[LOCAL] = local as *const () as usize;
    slots[GLOBAL] = global as *const () as usize;
    slots[WARP] = warp as *const () as usize;
    slots[RAISE] = raise as *const () as usize;
    slots[GRAB] = grab as *const () as usize;
    true
}

pub(in crate::player) fn ready() -> bool {
    NATIVE.get().is_some()
}

pub(super) fn available(window: Window) -> bool {
    NATIVE
        .get()
        .is_some_and(|api| unsafe { (api.grabbed)(window) == 0 })
}

pub(super) fn isolate() {
    ISOLATED.store(true, Ordering::Release);
}

pub(super) fn isolated() -> bool {
    ISOLATED.load(Ordering::Acquire)
}

pub(super) fn resume_physical() {
    clear();
    ISOLATED.store(false, Ordering::Release);
}

pub(in crate::player) fn physical() -> Option<u32> {
    Some(unsafe { (NATIVE.get()?.local)(null_mut(), null_mut()) })
}

#[derive(Clone, Copy)]
struct Sample {
    id: u32,
    window: usize,
    size: [i32; 2],
    position: [i32; 2],
    buttons: u32,
}
thread_local! {
    static CURRENT: Cell<Option<Sample>> = const { Cell::new(None) };
    static SAMPLED: Cell<bool> = const { Cell::new(false) };
}

// ck:1399 reads the global pair at the start of each dispatch loop.
// Require this actual consumer boundary before another gesture step.
pub(super) fn sampled() -> bool {
    CURRENT.get().is_some() && SAMPLED.get()
}

pub(in crate::player) fn clear() {
    CURRENT.set(None);
}

impl Native {
    fn resolve(&self, id: u32, window: usize) -> Option<(Window, [i32; 2])> {
        if id == 0 || id != WINDOW.get() || window == 0 {
            return None;
        }
        // Only use the live pointer returned by SDL on the window thread.
        let ptr = unsafe { (self.window)(id) };
        if ptr as usize != window {
            return None;
        }
        let (mut w, mut h) = (0, 0);
        unsafe { (self.size)(ptr, &mut w, &mut h) };
        Some((ptr, [w, h]))
    }

    fn current(&self) -> Option<(Sample, Window)> {
        let sample = CURRENT.get()?;
        if crate::player::CLOSED.load(Ordering::Acquire) {
            clear();
            return None;
        }
        if let Some((ptr, size)) = self.resolve(sample.id, sample.window)
            && size == sample.size
        {
            return Some((sample, ptr));
        }
        clear();
        None
    }
}

/// Commit one event's post-transition state on its consuming thread.
pub(in crate::player) fn publish(window: usize, position: [i32; 2], buttons: u32) -> bool {
    let Some(api) = NATIVE.get() else {
        return false;
    };
    let id = WINDOW.get();
    let Some((ptr, size)) = api.resolve(id, window) else {
        return false;
    };
    if !(0..size[0]).contains(&position[0])
        || !(0..size[1]).contains(&position[1])
        || buttons & !0x1f != 0
        || unsafe { (api.grabbed)(ptr) } != 0
    {
        return false;
    }
    isolate();
    SAMPLED.set(false);
    CURRENT.set(Some(Sample {
        id,
        window,
        size,
        position,
        buttons,
    }));
    true
}

impl Sample {
    unsafe fn write(self, x: *mut i32, y: *mut i32, origin: [i32; 2]) -> u32 {
        for ((out, at), offset) in [x, y].into_iter().zip(self.position).zip(origin) {
            if !out.is_null() {
                unsafe { out.write(at.saturating_add(offset)) };
            }
        }
        self.buttons
    }
}

unsafe extern "C" fn global(x: *mut i32, y: *mut i32) -> u32 {
    let api = NATIVE.get().unwrap();
    let Some((sample, ptr)) = api.current() else {
        return unsafe { (api.global)(x, y) };
    };
    // SDL reports the client origin in the same screen coordinates. The
    // window can move without changing its size or its logical pointer.
    let (mut left, mut top) = (0, 0);
    unsafe {
        (api.position)(ptr, &mut left, &mut top);
        if !x.is_null() && !y.is_null() {
            SAMPLED.set(true);
        }
        sample.write(x, y, [left, top])
    }
}

unsafe extern "C" fn local(x: *mut i32, y: *mut i32) -> u32 {
    let api = NATIVE.get().unwrap();
    match api.current() {
        Some((sample, _)) => unsafe { sample.write(x, y, [0, 0]) },
        None => unsafe { (api.local)(x, y) },
    }
}

unsafe extern "C" fn focus() -> Window {
    let api = NATIVE.get().unwrap();
    match api.current() {
        Some((_, ptr)) => ptr,
        None => unsafe { (api.focus)() },
    }
}

unsafe extern "C" fn warp(window: Window, x: i32, y: i32) {
    if !ISOLATED.load(Ordering::Acquire) {
        unsafe { (NATIVE.get().unwrap().warp)(window, x, y) };
    }
}

unsafe extern "C" fn raise(window: Window) {
    if !ISOLATED.load(Ordering::Acquire) {
        unsafe { (NATIVE.get().unwrap().raise)(window) };
    }
}

unsafe extern "C" fn grab(window: Window, enabled: i32) {
    if !ISOLATED.load(Ordering::Acquire) {
        unsafe { (NATIVE.get().unwrap().grab)(window, enabled) };
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicI32, AtomicUsize, Ordering::Relaxed};

    static WIDTH: AtomicI32 = AtomicI32::new(960);
    static LEFT: AtomicI32 = AtomicI32::new(-1200);
    static PTR: AtomicUsize = AtomicUsize::new(7);
    static GRABBED_NOW: AtomicI32 = AtomicI32::new(0);
    static FORWARDED: AtomicUsize = AtomicUsize::new(0);

    unsafe extern "C" fn window(_: u32) -> Window {
        std::ptr::without_provenance_mut(PTR.load(Relaxed))
    }
    unsafe extern "C" fn origin(_: Window, x: *mut i32, y: *mut i32) {
        unsafe {
            *x = LEFT.load(Relaxed);
            *y = 20;
        }
    }
    unsafe extern "C" fn dimensions(_: Window, w: *mut i32, h: *mut i32) {
        unsafe {
            *w = WIDTH.load(Relaxed);
            *h = 540;
        }
    }
    unsafe extern "C" fn original_focus() -> Window {
        null_mut()
    }
    unsafe extern "C" fn original_mask(_: *mut i32, _: *mut i32) -> u32 {
        4
    }
    unsafe extern "C" fn grabbed(_: Window) -> i32 {
        GRABBED_NOW.load(Relaxed)
    }
    unsafe extern "C" fn original_warp(_: Window, _: i32, _: i32) {
        FORWARDED.fetch_add(1, Relaxed);
    }
    unsafe extern "C" fn original_grab(_: Window, _: i32) {
        FORWARDED.fetch_add(1, Relaxed);
    }
    unsafe extern "C" fn original_raise(_: Window) {
        FORWARDED.fetch_add(1, Relaxed);
    }

    #[test]
    fn pointer_dispatch_tracks_only_the_live_renderer_and_never_replays_a_warp_or_grab() {
        let mut table = [0usize; GLOBAL + 1];
        table[WINDOW_FROM_ID] = window as *const () as usize;
        table[POSITION] = origin as *const () as usize;
        table[SIZE] = dimensions as *const () as usize;
        table[FOCUS] = original_focus as *const () as usize;
        table[LOCAL] = original_mask as *const () as usize;
        table[GLOBAL] = original_mask as *const () as usize;
        table[GRABBED] = grabbed as *const () as usize;
        table[WARP] = original_warp as *const () as usize;
        let bytes = std::mem::size_of_val(&table) as u32;
        let incomplete = table;
        assert!(!unsafe { install(table.as_mut_ptr(), bytes) });
        assert_eq!(table, incomplete);
        table[GRAB] = original_grab as *const () as usize;
        table[RAISE] = original_raise as *const () as usize;
        assert!(!unsafe { install(table.as_mut_ptr(), bytes - 1) });
        assert!(!ready());
        assert!(unsafe { install(table.as_mut_ptr(), bytes) });
        assert_eq!(table[LOCAL], local as *const () as usize);
        assert_eq!(table[GLOBAL], global as *const () as usize);
        assert_eq!(table[FOCUS], focus as *const () as usize);
        assert_eq!(table[WARP], warp as *const () as usize);
        assert_eq!(table[GRAB], grab as *const () as usize);
        assert_eq!(table[RAISE], raise as *const () as usize);

        WINDOW.set(9);
        for (xy, mask) in [([-1, 0], 0), ([960, 0], 0), ([0, 540], 0), ([0, 0], 32)] {
            assert!(!publish(7, xy, mask));
        }
        GRABBED_NOW.store(1, Relaxed);
        assert!(!publish(7, [0, 0], 1));
        GRABBED_NOW.store(0, Relaxed);
        unsafe {
            warp(null_mut(), 0, 0);
            grab(null_mut(), 1);
        }
        assert_eq!(FORWARDED.load(Relaxed), 2);

        assert!(publish(7, [959, 539], 17));
        let (mut x, mut y) = (0, 0);
        assert_eq!(unsafe { local(&mut x, &mut y) }, 17);
        assert_eq!([x, y], [959, 539]);
        assert_eq!(unsafe { focus() } as usize, 7);
        assert!(!sampled());
        assert_eq!(unsafe { global(&mut x, &mut y) }, 17);
        assert!(sampled());
        assert_eq!([x, y], [-241, 559]);
        LEFT.store(30, Relaxed);
        assert_eq!(unsafe { global(&mut x, null_mut()) }, 17);
        assert_eq!(x, 989);
        assert_eq!(physical(), Some(4));
        std::thread::spawn(|| unsafe {
            assert_eq!(local(null_mut(), null_mut()), 4);
            warp(null_mut(), 52, 20);
            grab(null_mut(), 1);
            raise(null_mut());
        })
        .join()
        .unwrap();
        assert_eq!(unsafe { global(null_mut(), null_mut()) }, 17);
        assert!(publish(7, [0, 0], 0));
        assert!(!sampled());
        WIDTH.store(640, Relaxed);
        assert_eq!(unsafe { local(null_mut(), null_mut()) }, 4);
        WIDTH.store(960, Relaxed);
        assert!(unsafe { focus() }.is_null());
        assert!(publish(7, [1, 2], 1));
        PTR.store(8, Relaxed);
        assert!(unsafe { focus() }.is_null());
        assert!(!publish(7, [1, 2], 1));
        assert!(publish(8, [1, 2], 2));
        WINDOW.set(10);
        assert_eq!(unsafe { global(null_mut(), null_mut()) }, 4);
        clear();
        unsafe {
            warp(null_mut(), 51, 6);
            grab(null_mut(), 0);
        }
        assert_eq!(FORWARDED.load(Relaxed), 2);
        resume_physical();
        unsafe { raise(null_mut()) };
        assert_eq!(FORWARDED.load(Relaxed), 3);
        isolate();
        unsafe {
            warp(null_mut(), 0, 0);
            grab(null_mut(), 1);
            raise(null_mut());
        }
        assert_eq!(FORWARDED.load(Relaxed), 3);
        WINDOW.set(0);
    }
}
