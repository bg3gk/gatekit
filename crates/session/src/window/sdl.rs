//! Run inside the verified renderer. An out-of-process WinEvent callback can
//! see a window only after Windows has committed the change, too late to
//! prevent a single visible frame. Prepare the HWND before SDL first shows it.
use super::*;
use std::{
    ffi::{c_char, c_void},
    sync::{
        OnceLock,
        atomic::{AtomicBool, Ordering},
    },
};
use windows_sys::Win32::UI::Input::KeyboardAndMouse::{GetFocus, SetFocus};
use windows_sys::Win32::UI::Shell::{DefSubclassProc, RemoveWindowSubclass, SetWindowSubclass};

type Window = *mut c_void;
type Create = unsafe extern "C" fn(*const c_char, i32, i32, i32, i32, u32) -> Window;
type WindowOp = unsafe extern "C" fn(Window);
type Fullscreen = unsafe extern "C" fn(Window, u32) -> i32;
type Info = unsafe extern "C" fn(Window, *mut SysWMInfo) -> i32;

// SDL_syswm.h, Windows x64. The union begins with the Win32 window handle.
#[repr(C)]
struct SysWMInfo {
    version: [u8; 3],
    subsystem: i32,
    info: [usize; 8],
}

struct Video {
    create: Create,
    show: WindowOp,
    destroy: WindowOp,
    raise: WindowOp,
    fullscreen: Fullscreen,
    info: Info,
}

static VIDEO: OnceLock<Video> = OnceLock::new();
#[cfg(feature = "private-sdl-pointer")]
static INACTIVE: OnceLock<(Create, Info)> = OnceLock::new();

#[cfg(feature = "private-sdl-pointer")]
pub(crate) unsafe fn inactive_pointer(table: *mut usize, bytes: u32) -> io::Result<()> {
    if table.is_null() || (bytes as usize) < (CREATE + 1) * size_of::<usize>() {
        return Err(fail("Incomplete SDL table"));
    }
    let entries = unsafe { std::slice::from_raw_parts_mut(table, CREATE + 1) };
    if entries[CREATE] == 0 || entries[INFO] == 0 {
        return Err(fail("Missing SDL window functions"));
    }
    INACTIVE
        .set(unsafe {
            (
                std::mem::transmute::<usize, Create>(entries[CREATE]),
                std::mem::transmute::<usize, Info>(entries[INFO]),
            )
        })
        .map_err(|_| fail("Duplicate SDL input registration"))?;
    entries[CREATE] = inactive_create as *const () as usize;
    Ok(())
}

#[cfg(feature = "private-sdl-pointer")]
unsafe extern "C" fn inactive_create(
    title: *const c_char,
    x: i32,
    y: i32,
    w: i32,
    h: i32,
    flags: u32,
) -> Window {
    let Some((create, info)) = INACTIVE.get() else {
        return null_mut();
    };
    let window = unsafe { create(title, x, y, w, h, flags) };
    if let Some(hwnd) = renderer(window, *info) {
        unsafe {
            SetWindowSubclass(hwnd, Some(inactive_proc), 1, window as usize);
        }
    }
    window
}

#[cfg(feature = "private-sdl-pointer")]
unsafe extern "system" fn inactive_proc(
    hwnd: HWND,
    message: u32,
    w: usize,
    l: isize,
    id: usize,
    window: usize,
) -> isize {
    if matches!(message, WM_MOUSEMOVE | WM_LBUTTONDOWN | WM_LBUTTONUP)
        && test_pointer(window as Window, message, l)
    {
        return 0;
    }
    unsafe {
        if message == WM_NCDESTROY {
            RemoveWindowSubclass(hwnd, Some(inactive_proc), id);
        }
        DefSubclassProc(hwnd, message, w, l)
    }
}
// The worker writes its current intent on the HWND. Carry it across renderer
// window replacement, including replacement after an explicit Show.
static PARKED: AtomicBool = AtomicBool::new(true);
const EXCLUSIVE: *const u16 = windows_sys::core::w!("GateKit.DeferredExclusive");
const FULLSCREEN: u32 = 1;
const DESKTOP: u32 = 0x1001;
const SDL_SHOWN: u32 = 4;
const SDL_HIDDEN: u32 = 8;

// SDL 2.30.6 v1 Windows table, verified against each exported thunk in the
// pinned SDL image. The original video entries remain owned by SDL.
const INFO: usize = 434;
const CREATE: usize = 474;
const SHOW: usize = 493;
const RAISE: usize = 495;
const FULL: usize = 499;
const DESTROY: usize = 509;

/// Prepare renderer windows before SDL first shows them.
///
/// # Safety
/// SDL 2.30.6 must supply its writable Windows x64 dispatch table and its
/// byte length during startup. The calling module stays loaded for the
/// lifetime of all windows and table entries.
pub unsafe fn conceal(table: *mut usize, bytes: u32, initially_hidden: bool) -> io::Result<()> {
    if table.is_null() || (bytes as usize) < (DESTROY + 1) * size_of::<usize>() {
        return Err(fail("Incomplete SDL video table"));
    }
    let entries = unsafe { std::slice::from_raw_parts_mut(table, DESTROY + 1) };
    if [CREATE, SHOW, DESTROY, RAISE, FULL, INFO]
        .iter()
        .any(|i| entries[*i] == 0)
    {
        return Err(fail("Missing SDL video function"));
    }
    let video = unsafe {
        Video {
            create: std::mem::transmute::<usize, Create>(entries[CREATE]),
            show: std::mem::transmute::<usize, WindowOp>(entries[SHOW]),
            destroy: std::mem::transmute::<usize, WindowOp>(entries[DESTROY]),
            raise: std::mem::transmute::<usize, WindowOp>(entries[RAISE]),
            fullscreen: std::mem::transmute::<usize, Fullscreen>(entries[FULL]),
            info: std::mem::transmute::<usize, Info>(entries[INFO]),
        }
    };
    if placement::message() == 0 {
        return Err(io::Error::last_os_error());
    }
    guard_thread()?;
    VIDEO
        .set(video)
        .map_err(|_| fail("SDL video already initialized"))?;
    PARKED.store(initially_hidden, Ordering::Release);
    entries[CREATE] = create as *const () as usize;
    entries[RAISE] = raise as *const () as usize;
    entries[FULL] = fullscreen as *const () as usize;
    Ok(())
}

impl Video {
    fn hwnd(&self, window: Window) -> Option<HWND> {
        renderer(window, self.info)
    }
}

/// Resolve only the current process's renderer window.
///
/// # Safety
/// Pass a live SDL 2.30.6 window on its SDL owner thread.
pub unsafe fn sdl_renderer(window: *mut c_void) -> Option<HWND> {
    use windows_sys::Win32::System::LibraryLoader::{GetModuleHandleW, GetProcAddress};
    static INFO_FN: OnceLock<Option<Info>> = OnceLock::new();
    let info = INFO_FN.get_or_init(|| unsafe {
        let module = GetModuleHandleW(windows_sys::core::w!("SDL2.dll"));
        if module.is_null() {
            return None;
        }
        let addr = GetProcAddress(module, c"SDL_GetWindowWMInfo".as_ptr().cast())?;
        Some(std::mem::transmute::<
            unsafe extern "system" fn() -> isize,
            Info,
        >(addr))
    });
    renderer(window, (*info)?)
}

fn renderer(window: Window, get_info: Info) -> Option<HWND> {
    let mut info = SysWMInfo {
        version: [2, 30, 6],
        subsystem: 0,
        info: [0; 8],
    };
    if window.is_null() || unsafe { get_info(window, &mut info) } == 0 || info.subsystem != 1 {
        return None;
    }
    let hwnd = info.info[0] as HWND;
    matches_renderer(hwnd, std::process::id()).then_some(hwnd)
}

fn parked(hwnd: HWND) -> bool {
    requested(hwnd) == Some(true)
}

fn exclusive(flags: u32) -> bool {
    flags & DESKTOP == FULLSCREEN
}

unsafe extern "C" fn create(
    title: *const c_char,
    x: i32,
    y: i32,
    w: i32,
    h: i32,
    flags: u32,
) -> Window {
    let Some(api) = VIDEO.get() else {
        return null_mut();
    };
    if guard_thread().is_err() {
        return null_mut();
    }
    let hide = PARKED.load(Ordering::Acquire);
    let mut initial = flags;
    if hide {
        initial = (flags | SDL_HIDDEN) & !SDL_SHOWN;
        if exclusive(flags) {
            initial |= DESKTOP;
        }
    }
    let window = unsafe { (api.create)(title, x, y, w, h, initial) };
    if window.is_null() {
        return window;
    }
    let prepared = match api.hwnd(window) {
        Some(hwnd) => install(hwnd, window, hide, flags),
        None => !hide,
    };
    if !prepared {
        unsafe { (api.destroy)(window) };
        return null_mut();
    }
    if hide && flags & SDL_HIDDEN == 0 {
        unsafe { (api.show)(window) };
    }
    window
}

fn install(hwnd: HWND, window: Window, hide: bool, flags: u32) -> bool {
    unsafe {
        if request(hwnd, std::process::id(), Some(hide)).is_err()
            || (hide && exclusive(flags) && SetPropW(hwnd, EXCLUSIVE, HIDDEN as HANDLE) == 0)
        {
            return false;
        }
        if SetWindowSubclass(hwnd, Some(window_proc), 0, window as usize) == 0 {
            return false;
        }
        !hide || window.is_null() || placement::before_show(hwnd).is_ok()
    }
}

// SDL initialization and video creation need not run on the same thread.
// Protect only those threads, including gaps between renderer windows.
// Windows drops each thread hook on exit. The SDL adapter is process-long.
fn guard_thread() -> io::Result<()> {
    thread_local! {
        static GUARDED: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
    }
    if !GUARDED.get() {
        let owner = unsafe { windows_sys::Win32::System::Threading::GetCurrentThreadId() };
        if unsafe { SetWindowsHookExW(WH_CBT, Some(activation), null_mut(), owner) }.is_null() {
            return Err(io::Error::last_os_error());
        }
        GUARDED.set(true);
    }
    Ok(())
}

// WS_EX_NOACTIVATE prevents activation by the shell, but not explicit focus
// requests. Decline those synchronously on the renderer's own thread, only
// while this window is parked. Never reactivate some other window.
unsafe extern "system" fn activation(code: i32, w: usize, l: isize) -> isize {
    let hwnd = w as HWND;
    match code as u32 {
        HCBT_ACTIVATE | HCBT_SETFOCUS if !hwnd.is_null() => {
            if parked(unsafe { GetAncestor(hwnd, GA_ROOT) }) {
                return 1;
            }
        }
        HCBT_CREATEWND if matches_dialog(hwnd, std::process::id()) => {
            // A zero SDL handle marks a native dialog. Its final initial
            // bounds are supplied separately by the dialog manager.
            install(hwnd, null_mut(), PARKED.load(Ordering::Acquire), 0);
        }
        _ => {}
    }
    unsafe { CallNextHookEx(null_mut(), code, w, l) }
}

unsafe extern "C" fn raise(window: Window) {
    if let Some(api) = VIDEO.get()
        && !api.hwnd(window).is_some_and(parked)
    {
        unsafe { (api.raise)(window) }
    }
}

unsafe extern "C" fn fullscreen(window: Window, flags: u32) -> i32 {
    let Some(api) = VIDEO.get() else { return -1 };
    if let Some(hwnd) = api.hwnd(window) {
        unsafe {
            RemovePropW(hwnd, EXCLUSIVE);
            // Exclusive mode can switch a monitor even for an off-screen HWND.
            // Defer that switch until Show and keep BG3's saved settings intact.
            if parked(hwnd) && exclusive(flags) {
                if SetPropW(hwnd, EXCLUSIVE, HIDDEN as HANDLE) == 0 {
                    return -1;
                }
                return (api.fullscreen)(window, DESKTOP);
            }
        }
    }
    unsafe { (api.fullscreen)(window, flags) }
}

unsafe extern "system" fn window_proc(
    hwnd: HWND,
    message: u32,
    w: usize,
    l: isize,
    id: usize,
    window: usize,
) -> isize {
    unsafe {
        match message {
            msg if msg == placement::message() => {
                let hide = w != 0;
                return isize::from(
                    requested(hwnd) == Some(hide) && placement::apply(hwnd, hide).is_ok(),
                );
            }
            #[cfg(feature = "private-sdl-pointer")]
            WM_MOUSEMOVE | WM_LBUTTONDOWN | WM_LBUTTONUP if window != 0 && parked(hwnd) => {
                if test_pointer(window as Window, message, l) {
                    return 0;
                }
            }
            WM_WINDOWPOSCHANGING if l != 0 && parked(hwnd) => {
                // Clamp a resize, SDL re-center or borderless transition before
                // the compositor sees it. Never alter the requested client size.
                let pos = &mut *(l as *mut WINDOWPOS);
                pos.flags |= SWP_NOACTIVATE;
                if window != 0 {
                    placement::initial_position(hwnd, pos);
                }
                if window == 0 && pos.flags & SWP_SHOWWINDOW != 0 {
                    let _ = placement::prepare_dialog(hwnd, pos);
                    if pos.flags & SWP_NOMOVE != 0 {
                        let mut r = RECT::default();
                        GetWindowRect(hwnd, &mut r);
                        pos.x = r.left;
                        pos.flags &= !SWP_NOMOVE;
                    }
                }
                if pos.flags & SWP_NOMOVE == 0
                    && (window != 0
                        || pos.flags & SWP_SHOWWINDOW != 0
                        || IsWindowVisible(hwnd) != 0)
                {
                    pos.y = placement::parked_top();
                }
            }
            WM_STYLECHANGING
                if w as i32 == GWL_EXSTYLE
                    && l != 0
                    && parked(hwnd)
                    && (window != 0 || IsWindowVisible(hwnd) != 0) =>
            {
                let style = &mut *(l as *mut STYLESTRUCT);
                style.styleNew = placement::concealed_style(style.styleNew);
            }
            WM_WINDOWPOSCHANGED | WM_NCDESTROY => {
                let hidden = parked(hwnd);
                if window != 0 {
                    PARKED.store(hidden, Ordering::Release);
                }
                if message == WM_NCDESTROY {
                    RemoveWindowSubclass(hwnd, Some(window_proc), id);
                } else if hidden && GetAncestor(GetFocus(), GA_ROOT) == hwnd {
                    // Only relinquish this thread's own game focus. Do not
                    // select an application or bring a window to foreground.
                    SetFocus(null_mut());
                } else if window != 0
                    && !hidden
                    && IsWindowVisible(hwnd) != 0
                    && !RemovePropW(hwnd, EXCLUSIVE).is_null()
                    && let Some(api) = VIDEO.get()
                {
                    (api.fullscreen)(window as Window, FULLSCREEN);
                }
            }
            _ => {}
        }
        DefSubclassProc(hwnd, message, w, l)
    }
}

// An off-screen renderer cannot sample desktop coordinates. Only the private
// qualification build forwards test-pointer's client messages to SDL.
#[cfg(feature = "private-sdl-pointer")]
fn test_pointer(window: Window, message: u32, position: isize) -> bool {
    use windows_sys::Win32::System::LibraryLoader::{GetModuleHandleW, GetProcAddress};
    #[repr(C, align(8))]
    struct Event([u32; 14]);
    type Id = unsafe extern "C" fn(Window) -> u32;
    type Push = unsafe extern "C" fn(*mut Event) -> i32;
    thread_local! {
        static LAST: std::cell::Cell<Option<(u32,u32)>> = const {std::cell::Cell::new(None)};
    }
    let x = position as u32 & 0xffff;
    let y = (position as u32 >> 16) & 0xffff;
    // The subclass runs on the SDL owner thread for the lifetime of window.
    let (id, push) = unsafe {
        let module = GetModuleHandleW(windows_sys::core::w!("SDL2.dll"));
        if module.is_null() {
            return false;
        }
        let Some(id) = GetProcAddress(module, c"SDL_GetWindowID".as_ptr().cast()) else {
            return false;
        };
        let Some(push) = GetProcAddress(module, c"SDL_PushEvent".as_ptr().cast()) else {
            return false;
        };
        (
            std::mem::transmute::<unsafe extern "system" fn() -> isize, Id>(id)(window),
            std::mem::transmute::<unsafe extern "system" fn() -> isize, Push>(push),
        )
    };
    if id == 0 {
        return false;
    }
    let mut event = Event([0; 14]);
    event.0[2] = id;
    event.0[5] = x;
    event.0[6] = y;
    if message == WM_MOUSEMOVE {
        let (px, py) = LAST.replace(Some((x, y))).unwrap_or((x, y));
        event.0[0] = 0x400;
        event.0[7] = x.wrapping_sub(px);
        event.0[8] = y.wrapping_sub(py);
    } else {
        let down = message == WM_LBUTTONDOWN;
        event.0[0] = if down { 0x401 } else { 0x402 };
        event.0[4] = u32::from_le_bytes([1, u8::from(down), 1, 0]);
    }
    unsafe { push(&mut event) == 1 }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rejects_missing_or_truncated_video_tables() {
        let mut table = [0usize; DESTROY + 1];
        let bytes = size_of_val(&table) as u32;
        unsafe {
            assert!(conceal(null_mut(), bytes, false).is_err());
            assert!(conceal(table.as_mut_ptr(), bytes - 1, false).is_err());
            assert!(conceal(table.as_mut_ptr(), bytes, true).is_err());
        }
        assert!(exclusive(FULLSCREEN | SDL_SHOWN));
        assert!(!exclusive(DESKTOP | SDL_HIDDEN));
        assert!(!exclusive(SDL_SHOWN));
    }
}
