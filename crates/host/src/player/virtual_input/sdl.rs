use super::{
    Button, Context, LAUNCH, Router, SURFACE, Surface, events::Boundary, next_generation, pad,
};
use std::{cell::Cell, ffi::c_void, sync::OnceLock};
use windows_sys::Win32::System::LibraryLoader::{GetModuleHandleW, GetProcAddress};
mod keyboard;
pub(in crate::player) mod mouse;
pub(in crate::player) mod pointer;
pub(in crate::player) use keyboard::{input_epoch, keyboard, release};

pub(in crate::player) fn occupied() -> bool {
    keyboard::occupied() || mouse::occupied()
}

type Window = *mut c_void;
struct Sdl {
    window: unsafe extern "C" fn(u32) -> Window,
    size: unsafe extern "C" fn(Window, *mut i32, *mut i32),
    flags: unsafe extern "C" fn(Window) -> u32,
    ticks: unsafe extern "C" fn() -> u32,
    text_active: Option<unsafe extern "C" fn() -> i32>,
    code: unsafe extern "C" fn(i32) -> i32,
    keys: unsafe extern "C" fn(*mut i32) -> *const u8,
    mods: unsafe extern "C" fn() -> i32,
    mouse: unsafe extern "C" fn(*mut i32, *mut i32) -> u32,
}
impl Sdl {
    fn physical_buttons(&self) -> u32 {
        pointer::physical()
            .unwrap_or_else(|| unsafe { (self.mouse)(std::ptr::null_mut(), std::ptr::null_mut()) })
    }
    fn get() -> Option<&'static Self> {
        static API: OnceLock<Option<Sdl>> = OnceLock::new();
        API.get_or_init(|| unsafe {
            let module = GetModuleHandleW(windows_sys::core::w!("SDL2.dll"));
            if module.is_null() {
                return None;
            }
            // These are SDL's public exports in the pinned player image.
            macro_rules! bind {
                ($name:literal,$ty:ty) => {
                    std::mem::transmute::<unsafe extern "system" fn() -> isize, $ty>(
                        GetProcAddress(module, $name.as_ptr().cast())?,
                    )
                };
            }
            Some(Sdl {
                window: bind!(c"SDL_GetWindowFromID", unsafe extern "C" fn(u32) -> Window),
                size: bind!(
                    c"SDL_GetWindowSize",
                    unsafe extern "C" fn(Window, *mut i32, *mut i32)
                ),
                flags: bind!(c"SDL_GetWindowFlags", unsafe extern "C" fn(Window) -> u32),
                ticks: bind!(c"SDL_GetTicks", unsafe extern "C" fn() -> u32),
                text_active: GetProcAddress(module, c"SDL_IsTextInputActive".as_ptr().cast()).map(
                    |f| {
                        std::mem::transmute::<
                            unsafe extern "system" fn() -> isize,
                            unsafe extern "C" fn() -> i32,
                        >(f)
                    },
                ),
                code: bind!(c"SDL_GetKeyFromScancode", unsafe extern "C" fn(i32) -> i32),
                keys: bind!(
                    c"SDL_GetKeyboardState",
                    unsafe extern "C" fn(*mut i32) -> *const u8
                ),
                mods: bind!(c"SDL_GetModState", unsafe extern "C" fn() -> i32),
                mouse: bind!(
                    c"SDL_GetMouseState",
                    unsafe extern "C" fn(*mut i32, *mut i32) -> u32
                ),
            })
        })
        .as_ref()
    }
}

/// Respect the game's existing text session. Never change input routing,
/// keyboard visibility or IME state on behalf of an inspector.
pub(in crate::player) fn text_active() -> bool {
    Sdl::get()
        .and_then(|api| api.text_active)
        .is_some_and(|read| unsafe { read() != 0 })
}

/// SDL mouse positions are in logical window coordinates. Only the window
/// that owns input focus can route a pointer event to the foreground panel.
pub(in crate::player) fn pointer_window(id: u32) -> Option<[i32; 2]> {
    let api = Sdl::get()?;
    if id == 0 || WINDOW.get() != id {
        return None;
    }
    let window = unsafe { (api.window)(id) };
    if window.is_null() || unsafe { (api.flags)(window) } & 0x200 == 0 {
        return None;
    }
    let (mut width, mut height) = (0, 0);
    unsafe { (api.size)(window, &mut width, &mut height) };
    (width > 0 && height > 0).then_some([width, height])
}

thread_local! {
    static WINDOW: Cell<u32> = const { Cell::new(0) };
}

fn update(slot: &mut Option<[Surface; 2]>, api: &Sdl) -> Option<()> {
    let plan = LAUNCH.get()?.as_ref()?;
    let window = WINDOW.get();
    if window == 0 {
        return None;
    }
    let pointer = unsafe { (api.window)(window) };
    if pointer.is_null() {
        pad::disconnect();
        *slot = None;
        return None;
    }
    let (mut w, mut h) = (0, 0);
    unsafe {
        (api.size)(pointer, &mut w, &mut h);
    }
    if w <= 0 || h <= 0 {
        pad::disconnect();
        *slot = None;
        return None;
    }
    let pixels = [w, h];
    let active = plan.startup.inactive || unsafe { (api.flags)(pointer) } & 0x200 != 0;
    if slot
        .as_ref()
        .is_none_or(|v| v[0].identity != pointer as usize || v[0].window != window)
    {
        if slot.is_some() {
            pad::disconnect();
        }
        let create = |player| {
            let context = Context {
                profile: plan.startup.profile_id.clone(),
                session: plan.session.clone(),
                player,
                surface: "sdl-window".into(),
                generation: next_generation().ok()?,
            };
            Some(Surface {
                router: Router::new(context.clone()).ok()?,
                context,
                frame: 0,
                held: Default::default(),
                pulses: Vec::new(),
                pixels,
                stream: Default::default(),
                window,
                identity: pointer as usize,
                active,
            })
        };
        *slot = Some([create(0)?, create(1)?]);
    }
    let players = slot.as_mut()?;
    let mut count = 0;
    let keys = unsafe { (api.keys)(&mut count) };
    let buttons = api.physical_buttons();
    let physical = |button| match button {
        Button::Key(key) if !keys.is_null() && i32::from(key) < count => unsafe {
            *keys.add(key as usize) != 0
        },
        Button::Mouse(index @ 1..=5) => buttons & (1 << (index - 1)) != 0,
        _ => false,
    };
    let ticks = unsafe { (api.ticks)() };
    for surface in players.iter_mut() {
        if surface.active != active || surface.pixels != pixels {
            surface.renew().ok()?;
            surface.active = active;
            surface.pixels = pixels;
        }
        surface.frame = surface.frame.checked_add(1)?;
        let mut boundary = Boundary {
            context: &surface.context,
            number: surface.frame,
            window,
            size: pixels,
            ticks,
            stream: &mut surface.stream,
            keycode: &|scan| unsafe { (api.code)(i32::from(scan)) },
            modifiers: unsafe { (api.mods)() as u16 },
            physical: &physical,
        };
        let report = surface.router.dispatch(&mut boundary).ok()?;
        for lease in surface.pulses.drain(..) {
            surface.router.cancel(lease);
        }
        surface.held.retain(|_, (_, end)| *end > surface.frame);
        if report.publication.is_err() {
            surface.release();
        }
    }
    pad::drain(&mut players[0].stream, ticks);
    Some(())
}

/// The caller passes SDL's output buffer and its original poll result. A
/// native queue drain opens one virtual batch. Return a single empty result
/// after that batch so a poll loop cannot advance a hold within one frame.
pub(in crate::player) unsafe fn event(event: *mut u8, original: i32) -> i32 {
    if original != 0 {
        if original == 1 && !event.is_null() {
            let kind = unsafe { event.cast::<u32>().read_unaligned() };
            keyboard::observe(kind);
            let button = match kind {
                0x300 | 0x301 => {
                    u16::try_from(unsafe { event.add(16).cast::<u32>().read_unaligned() })
                        .ok()
                        .map(Button::Key)
                }
                0x401 | 0x402 => Some(Button::Mouse(unsafe { *event.add(16) })),
                _ => None,
            };
            mouse::observe(
                kind,
                match button {
                    Some(Button::Mouse(index)) => index,
                    _ => 0,
                },
            );
            if matches!(kind,0x200 | 0x300..=0x303 | 0x400..=0x403) {
                let id = unsafe { event.add(8).cast::<u32>().read_unaligned() };
                if let Some(Button::Key(scan)) = button {
                    keyboard::takeover(id, scan);
                }
                if pointer::isolated()
                    && matches!(kind, 0x300 | 0x400 | 0x401 | 0x403)
                    && keyboard::foreground(id)
                {
                    pointer::resume_physical();
                }
                if let Some(button) = button {
                    SURFACE.with(|slot| {
                        if let Ok(mut players) = slot.try_borrow_mut()
                            && let Some([s, _]) = players.as_mut()
                            && id == s.window
                        {
                            s.stream.takeover(button, matches!(kind, 0x300 | 0x401));
                        }
                    });
                }
                if id != 0 && WINDOW.replace(id) != id {
                    keyboard::lost();
                }
            }
        }
        return original;
    }
    if event.is_null() {
        return 0;
    }
    if !mouse::occupied()
        && LAUNCH
            .get()
            .and_then(Option::as_ref)
            .is_some_and(|p| p.startup.developer)
        && unsafe { inspector(event) } == 1
    {
        let kind = unsafe { event.cast::<u32>().read_unaligned() };
        keyboard::observe(kind);
        mouse::observe(kind, 0);
        return 1;
    }
    unsafe { keyboard::drain(event) }
}

unsafe fn inspector(event: *mut u8) -> i32 {
    SURFACE.with(|state| {
        let Ok(mut slot) = state.try_borrow_mut() else {
            return 0;
        };
        if let Some([s, _]) = slot.as_mut()
            && s.stream.delivered
            && s.stream.events.is_empty()
        {
            s.stream.delivered = false;
            return 0;
        }
        if slot.as_ref().is_none_or(|s| s[0].stream.events.is_empty())
            && Sdl::get().and_then(|api| update(&mut slot, api)).is_none()
        {
            return 0;
        }
        let Some([s, _]) = slot.as_mut() else {
            return 0;
        };
        let Some(next) = pad::pop(&mut s.stream) else {
            return 0;
        };
        s.stream.delivered = true;
        unsafe {
            std::ptr::copy_nonoverlapping(next.0.as_ptr(), event, next.0.len());
        }
        1
    })
}
