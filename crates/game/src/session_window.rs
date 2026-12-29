//! The launch worker owns the icons and observes SDL window replacement.
//! The controller may outlive any number of desktop UI or CLI invocations.
use crate::{Target, fail};
#[cfg(test)]
pub(crate) mod sdl;
pub(crate) use gatekit_session::window::Pixels;
use gatekit_session::window::{
    change, hidden, matches_dialog, matches_renderer, request, requested, visible_as,
};
use serde_json::{Value, json};
use std::{
    cell::Cell,
    io,
    os::windows::ffi::OsStrExt,
    path::Path,
    ptr::null_mut,
    time::{Duration, Instant},
};
use windows::Win32::{
    Foundation::HWND as ShellWindow,
    Storage::EnhancedStorage::PKEY_AppUserModel_ID,
    System::{
        Com::StructuredStorage::{PROPVARIANT, PVCHF_DEFAULT, PropVariantChangeType},
        Variant::VT_LPWSTR,
    },
    UI::Shell::PropertiesSystem::{IPropertyStore, SHGetPropertyStoreForWindow},
};
use windows_sys::Win32::{
    Foundation::{HANDLE, HWND, RECT, WAIT_OBJECT_0, WAIT_TIMEOUT},
    UI::{Accessibility::*, WindowsAndMessaging::*},
};

/// Find the main rendering surface on the calling thread's desktop. Callers
/// hold the matching process object and recheck ownership before sending input.
pub fn renderer(pid: u32) -> io::Result<HWND> {
    struct Search {
        pid: u32,
        surface: HWND,
        area: i64,
    }
    unsafe extern "system" fn visit(hwnd: HWND, data: isize) -> i32 {
        // EnumWindows runs synchronously. Search is live for the full call.
        let search = unsafe { &mut *(data as *mut Search) };
        let mut rect = RECT::default();
        if matches_renderer(hwnd, search.pid) && unsafe { GetClientRect(hwnd, &mut rect) } != 0 {
            let area = i64::from(rect.right) * i64::from(rect.bottom);
            // Windows may report an empty client while the minimized renderer
            // is still presenting. Prefer a positive-area surface when present.
            if area > search.area
                || (area == 0 && search.surface.is_null() && unsafe { IsIconic(hwnd) } != 0)
            {
                search.area = area;
                search.surface = hwnd;
            }
        }
        1
    }
    let mut search = Search {
        pid,
        surface: null_mut(),
        area: 0,
    };
    if unsafe { EnumWindows(Some(visit), (&raw mut search) as isize) } == 0 {
        return Err(io::Error::last_os_error());
    }
    if search.surface.is_null() || !matches_renderer(search.surface, pid) {
        return Err(fail("No BG3 renderer window on this desktop"));
    }
    Ok(search.surface)
}

pub(crate) fn caption(hwnd: HWND) -> String {
    let mut buffer = [0u16; 1024];
    let n = unsafe { GetWindowTextW(hwnd, buffer.as_mut_ptr(), buffer.len() as i32) };
    String::from_utf16_lossy(&buffer[..n as usize])
}

/// Include dialogs even if a native error blocked startup before SDL created
/// its renderer. Report unrelated threads' dialogs without claiming control.
pub(crate) fn dialogs(pid: u32) -> io::Result<Vec<HWND>> {
    unsafe extern "system" fn visit(hwnd: HWND, data: isize) -> i32 {
        let (pid, dialogs) = unsafe { &mut *(data as *mut (u32, Vec<HWND>)) };
        if matches_dialog(hwnd, *pid) && unsafe { IsWindowVisible(hwnd) } != 0 {
            dialogs.push(hwnd);
        }
        1
    }
    let mut found = (pid, Vec::<HWND>::new());
    if unsafe { EnumWindows(Some(visit), (&raw mut found) as isize) } == 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(found.1)
}

fn dialog_status(pid: u32) -> io::Result<Vec<Value>> {
    use windows_sys::Win32::UI::Input::KeyboardAndMouse::IsWindowEnabled;
    Ok(dialogs(pid)?
        .into_iter()
        .filter(|&hwnd| matches_dialog(hwnd, pid))
        .map(|hwnd| {
            let owner = unsafe { GetWindow(hwnd, GW_OWNER) };
            let disabled = !owner.is_null() && unsafe { IsWindowEnabled(owner) } == 0;
            json!({"window":hwnd as usize, "title":caption(hwnd), "hidden":hidden(hwnd),
                "managed":requested(hwnd).is_some(), "owner_disabled":disabled})
        })
        .collect())
}

// Refuse a partial Hide before moving the renderer. A dialog that predated
// SDL or belongs to a different thread can already be visible and active.
fn dialog_targets(pid: u32, hide: bool) -> io::Result<Vec<HWND>> {
    let popups = dialogs(pid)?;
    if hide && popups.iter().any(|&hwnd| requested(hwnd).is_none()) {
        return Err(fail(
            "A native game dialog is outside GateKit's visibility controls. Respond to it before hiding the game.",
        ));
    }
    Ok(popups)
}

/// Live HWND state, independent of the launch preference in the profile.
pub fn status(pid: u32, inactive: bool) -> Value {
    let dialogs = if inactive {
        Vec::new()
    } else {
        match dialog_status(pid) {
            Ok(dialogs) => dialogs,
            Err(error) => {
                return json!({"inactive":false,"hidden":null,"dialogs":null,
                "dialog_error":error.to_string(),"title":null,"window":null});
            }
        }
    };
    let dialogs_hidden = dialogs.iter().all(|d| d["hidden"] == true);
    if !inactive && let Ok(hwnd) = renderer(pid) {
        let group = unsafe {
            SHGetPropertyStoreForWindow::<IPropertyStore>(ShellWindow(hwnd))
                .and_then(|props| props.GetValue(&PKEY_AppUserModel_ID))
        }
        .ok()
        .filter(|id| !id.is_empty())
        .map(|id| id.to_string());
        let renderer_hidden = hidden(hwnd);
        return json!({"hidden":renderer_hidden && dialogs_hidden,
            "renderer_hidden":renderer_hidden,"dialogs":dialogs,
            "inactive":false, "title":caption(hwnd),"window":hwnd as usize,"app_id":group});
    }
    json!({"inactive":inactive,"hidden":inactive || (!dialogs.is_empty() && dialogs_hidden),
        "dialogs":dialogs,"title":null,"window":null})
}

pub fn set_hidden(view: &Path, hidden: bool) -> io::Result<Value> {
    let (session, pid) = crate::launch::current(view)?;
    let target = Target::open(pid, view)?;
    if target.capture_desktop(&session)?.is_some() {
        return Err(fail(
            "The game is on a private test desktop. Relaunch it on the interactive desktop to change visibility.",
        ));
    }
    let surface = renderer(pid);
    let popups = dialog_targets(pid, hidden)?;
    let hwnd = match surface {
        Ok(hwnd) => {
            set_visibility(&target, pid, hwnd, hidden)?;
            hwnd
        }
        Err(error) => *popups.first().ok_or(error)?,
    };
    for popup in popups {
        target.check_window(popup)?;
        if !matches_dialog(popup, pid) {
            return Err(fail("Game dialog changed"));
        }
        if requested(popup).is_some() {
            set_visibility(&target, pid, popup, hidden)?;
        } else if !visible_as(popup, hidden) {
            return Err(fail("Cannot change visibility of an unmanaged game dialog"));
        }
    }
    let dialogs = dialog_status(pid)?;
    target.check_window(hwnd)?;
    if !visible_as(hwnd, hidden) || dialogs.iter().any(|d| d["hidden"] != hidden) {
        return Err(fail("Game visibility changed during the request"));
    }
    Ok(
        json!({"session":session,"pid":pid,"hidden":hidden,"dialogs":dialogs,
        "inactive":false,"title":caption(hwnd),"window":hwnd as usize}),
    )
}

fn set_visibility(target: &Target, pid: u32, hwnd: HWND, hidden: bool) -> io::Result<()> {
    target.check_window(hwnd)?;
    let changes = VisibilityChanges::watch(hwnd, pid)?;
    // The worker reads the new intent on SHOW/HIDE. It must never undo an
    // explicit show command just because the game originally started hidden.
    let old = requested(hwnd);
    request(hwnd, pid, Some(hidden))?;
    let apply = || {
        if !visible_as(hwnd, hidden) {
            change(hwnd, pid, hidden)?;
        }
        let deadline = Instant::now() + Duration::from_secs(2);
        loop {
            target.check_window(hwnd)?;
            if !(matches_renderer(hwnd, pid) || matches_dialog(hwnd, pid))
                || requested(hwnd) != Some(hidden)
            {
                return Err(fail("Game window or visibility request changed"));
            }
            if visible_as(hwnd, hidden) {
                return Ok(());
            }
            changes.wait(deadline)?;
        }
    };
    let result = apply();
    if result.is_err() && target.check_window(hwnd).is_ok() && requested(hwnd) == Some(hidden) {
        let _ = request(hwnd, pid, old);
    }
    result
}

// Out-of-context WinEvent callbacks run on the installing thread. A notification
// prompts an authoritative placement check. It does not acknowledge the change.
thread_local! {
    static VISIBILITY: Cell<Option<(HWINEVENTHOOK, HWND, u32)>> = const { Cell::new(None) };
}

unsafe extern "system" fn visibility_changed(
    hook: HWINEVENTHOOK,
    event: u32,
    hwnd: HWND,
    object: i32,
    _: i32,
    _: u32,
    _: u32,
) {
    if object == OBJID_WINDOW
        && matches!(
            event,
            EVENT_OBJECT_SHOW
                | EVENT_OBJECT_HIDE
                | EVENT_OBJECT_LOCATIONCHANGE
                | EVENT_OBJECT_DESTROY
        )
        && let Some((active, target, previous)) = VISIBILITY.get()
        && hook == active
        && hwnd == target
        && previous != EVENT_OBJECT_DESTROY
    {
        VISIBILITY.set(Some((hook, hwnd, event)));
    }
}

struct VisibilityChanges(HWINEVENTHOOK);

impl VisibilityChanges {
    fn watch(hwnd: HWND, pid: u32) -> io::Result<Self> {
        if VISIBILITY.get().is_some() {
            return Err(fail(
                "A visibility request is already active on this thread",
            ));
        }
        let mut owner = 0;
        let thread = unsafe { GetWindowThreadProcessId(hwnd, &mut owner) };
        if thread == 0
            || owner != pid
            || !(matches_renderer(hwnd, pid) || matches_dialog(hwnd, pid))
        {
            return Err(fail("Game window changed"));
        }
        let hook = unsafe {
            SetWinEventHook(
                EVENT_OBJECT_DESTROY,
                EVENT_OBJECT_LOCATIONCHANGE,
                null_mut(),
                Some(visibility_changed),
                pid,
                thread,
                WINEVENT_OUTOFCONTEXT,
            )
        };
        if hook.is_null() {
            return Err(io::Error::last_os_error());
        }
        VISIBILITY.set(Some((hook, hwnd, 0)));
        Ok(Self(hook))
    }

    fn wait(&self, deadline: Instant) -> io::Result<()> {
        let timeout = || {
            io::Error::new(
                io::ErrorKind::TimedOut,
                "The game did not acknowledge the visibility change",
            )
        };
        loop {
            // Dispatch pending out-of-context events without consuming CLI
            // or desktop messages. Wait for new queue activity after that.
            let mut msg = MSG::default();
            unsafe { PeekMessageW(&mut msg, null_mut(), 0, 0, PM_NOREMOVE) };
            let Some((hook, hwnd, event)) = VISIBILITY.get().filter(|(h, _, _)| *h == self.0)
            else {
                return Err(fail("Visibility observer closed"));
            };
            if event == EVENT_OBJECT_DESTROY {
                return Err(fail("Game window closed during visibility change"));
            }
            let ms = deadline
                .saturating_duration_since(Instant::now())
                .as_nanos()
                .div_ceil(1_000_000);
            if ms == 0 {
                return Err(timeout());
            }
            if event != 0 {
                VISIBILITY.set(Some((hook, hwnd, 0)));
                return Ok(());
            }
            match unsafe {
                MsgWaitForMultipleObjects(0, std::ptr::null(), 0, ms as u32, QS_ALLINPUT)
            } {
                WAIT_OBJECT_0 => {}
                WAIT_TIMEOUT => return Err(timeout()),
                _ => return Err(io::Error::last_os_error()),
            }
        }
    }
}

impl Drop for VisibilityChanges {
    fn drop(&mut self) {
        VISIBILITY.set(None);
        unsafe { UnhookWinEvent(self.0) };
    }
}

struct Icon(HICON);
impl Icon {
    fn load(path: &Path, size: i32) -> io::Result<Self> {
        let path: Vec<_> = path.as_os_str().encode_wide().chain([0]).collect();
        let icon = unsafe {
            LoadImageW(
                null_mut(),
                path.as_ptr(),
                IMAGE_ICON,
                size,
                size,
                LR_LOADFROMFILE,
            )
        };
        if icon.is_null() {
            return Err(io::Error::last_os_error());
        }
        Ok(Self(icon))
    }
}
impl Drop for Icon {
    fn drop(&mut self) {
        // This is our LoadImage handle, never the previous icon returned by SDL.
        unsafe { DestroyIcon(self.0) };
    }
}

thread_local! {
    static CHANGED: Cell<bool> = const { Cell::new(true) };
}
unsafe extern "system" fn changed(
    _: HWINEVENTHOOK,
    _: u32,
    _: HWND,
    object: i32,
    _: i32,
    _: u32,
    _: u32,
) {
    if object == OBJID_WINDOW {
        CHANGED.set(true);
    }
}

pub(crate) struct Controller {
    pid: u32,
    hwnd: HWND,
    title: String,
    group: String,
    icons: Option<[Icon; 2]>,
    hidden: bool,
    hooks: [HWINEVENTHOOK; 2],
}

impl Controller {
    pub(crate) fn new(
        pid: u32,
        name: &str,
        backend: &str,
        icon: Option<&Path>,
        hidden: bool,
    ) -> Self {
        let backend = if backend == "vulkan" {
            "Vulkan"
        } else {
            "DX11"
        };
        let icons = icon.and_then(|path| {
            let load = || -> io::Result<_> {
                let big = unsafe { GetSystemMetrics(SM_CXICON) };
                let small = unsafe { GetSystemMetrics(SM_CXSMICON) };
                Ok([Icon::load(path, big)?, Icon::load(path, small)?])
            };
            load()
                .map_err(|e| eprintln!("Cannot load the profile window icon: {e}"))
                .ok()
        });
        let hooks = [
            (EVENT_OBJECT_CREATE, EVENT_OBJECT_HIDE),
            (EVENT_OBJECT_LOCATIONCHANGE, EVENT_OBJECT_NAMECHANGE),
        ]
        .map(|(first, last)| unsafe {
            SetWinEventHook(
                first,
                last,
                null_mut(),
                Some(changed),
                pid,
                0,
                WINEVENT_OUTOFCONTEXT,
            )
        });
        CHANGED.set(true);
        Self {
            pid,
            hwnd: null_mut(),
            title: format!("BG 3 * {name} * {backend}"),
            group: format!("GateKit.BG3.Session{pid}"),
            icons,
            hidden,
            hooks,
        }
    }

    fn app_id(&self) -> windows::core::Result<()> {
        // A window-specific AppID separates coexisting profiles on the shell.
        let shell = ShellWindow(self.hwnd);
        let props: IPropertyStore = unsafe { SHGetPropertyStoreForWindow(shell)? };
        let mut value = PROPVARIANT::default();
        unsafe {
            PropVariantChangeType(
                &mut value,
                &PROPVARIANT::from(self.group.as_str()),
                PVCHF_DEFAULT,
                VT_LPWSTR,
            )?;
            props.SetValue(&PKEY_AppUserModel_ID, &value)
        }
    }

    pub(crate) fn update(&mut self) {
        // WinEvent out-of-context callbacks are delivered during message retrieval.
        let mut msg = MSG::default();
        unsafe {
            while PeekMessageW(&mut msg, null_mut(), 0, 0, PM_REMOVE) != 0 {
                DispatchMessageW(&msg);
            }
        }
        if !CHANGED.replace(false)
            && !self.hwnd.is_null()
            && !self.hooks.iter().any(|h| h.is_null())
        {
            return;
        }
        let Ok(hwnd) = renderer(self.pid) else {
            self.hwnd = null_mut();
            return;
        };
        let fresh = self.hwnd != hwnd;
        self.hwnd = hwnd;
        if let Some(hide) = requested(hwnd) {
            self.hidden = hide;
        }
        if self.hidden
            && !hidden(hwnd)
            && let Err(e) = change(hwnd, self.pid, true)
        {
            eprintln!("Cannot hide the renderer: {e}");
        }
        if fresh && let Err(e) = self.app_id() {
            eprintln!("Cannot separate the taskbar group: {e}");
        }
        let mut send = |msg, param, value| {
            if matches_renderer(hwnd, self.pid)
                && unsafe {
                    SendMessageTimeoutW(
                        hwnd,
                        msg,
                        param,
                        value,
                        SMTO_ABORTIFHUNG | SMTO_ERRORONEXIT,
                        250,
                        null_mut(),
                    )
                } == 0
            {
                // The title may have succeeded even if an icon timed out.
                // Retry both icon sizes when SDL responds again.
                self.hwnd = null_mut();
                CHANGED.set(true);
            }
        };
        let retitle = caption(hwnd) != self.title;
        if retitle {
            let text: Vec<_> = self.title.encode_utf16().chain([0]).collect();
            send(WM_SETTEXT, 0, text.as_ptr() as isize);
        }
        if (fresh || retitle)
            && let Some([big, small]) = &self.icons
        {
            send(WM_SETICON, ICON_BIG as usize, big.0 as isize);
            send(WM_SETICON, ICON_SMALL as usize, small.0 as isize);
        }
    }

    pub(crate) fn wait(&self, handles: &[HANDLE], deadline: Instant) -> io::Result<()> {
        let ms = deadline
            .saturating_duration_since(Instant::now())
            .as_nanos()
            .div_ceil(1_000_000) as u32;
        let count = handles.len() as u32;
        match unsafe { MsgWaitForMultipleObjects(count, handles.as_ptr(), 0, ms, QS_ALLINPUT) } {
            WAIT_TIMEOUT => Ok(()),
            value if value <= WAIT_OBJECT_0 + count => Ok(()),
            _ => Err(io::Error::last_os_error()),
        }
    }
}

impl Drop for Controller {
    fn drop(&mut self) {
        for hook in self.hooks {
            if !hook.is_null() {
                unsafe { UnhookWinEvent(hook) };
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use windows_sys::Win32::UI::Input::KeyboardAndMouse::GetActiveWindow;

    fn bitmap(icon: HICON) -> io::Result<Vec<u8>> {
        use windows_sys::Win32::Graphics::Gdi::*;
        let mut info = ICONINFO::default();
        if unsafe { GetIconInfo(icon, &mut info) } == 0 {
            return Err(io::Error::last_os_error());
        }
        let result = (|| {
            let mut desc = BITMAP::default();
            if unsafe {
                GetObjectW(
                    info.hbmColor,
                    size_of_val(&desc) as i32,
                    (&raw mut desc).cast(),
                )
            } == 0
            {
                return Err(io::Error::last_os_error());
            }
            let length = desc.bmHeight * desc.bmWidthBytes;
            assert!((1..=1 << 22).contains(&length));
            let mut pixels = vec![0u8; length as usize];
            if unsafe { GetBitmapBits(info.hbmColor, length, pixels.as_mut_ptr().cast()) } != length
            {
                return Err(io::Error::last_os_error());
            }
            Ok(pixels)
        })();
        unsafe {
            DeleteObject(info.hbmColor);
            DeleteObject(info.hbmMask);
        }
        result
    }

    fn check_icons(hwnd: HWND, path: &Path) -> io::Result<()> {
        for (which, metric) in [(ICON_SMALL, SM_CXSMICON), (ICON_BIG, SM_CXICON)] {
            let mut icon = 0;
            if unsafe {
                SendMessageTimeoutW(
                    hwnd,
                    WM_GETICON,
                    which as usize,
                    0,
                    SMTO_ABORTIFHUNG | SMTO_ERRORONEXIT,
                    2000,
                    &mut icon,
                )
            } == 0
            {
                return Err(io::Error::last_os_error());
            }
            let actual = bitmap(icon as HICON)?;
            let expected = bitmap(Icon::load(path, unsafe { GetSystemMetrics(metric) })?.0)?;
            eprintln!(
                "WM_GETICON {which}: {icon:#x}, {} bytes, matches profile: {}",
                actual.len(),
                actual == expected
            );
            assert!(actual == expected);
        }
        Ok(())
    }

    #[test]
    #[ignore = "Check repeated readback of a live, hidden interactive renderer"]
    fn live_hidden_readback() -> io::Result<()> {
        let _pixels = Pixels::enter();
        let view = std::path::PathBuf::from(std::env::var_os("GATEKIT_TEST_VIEW").unwrap());
        let (session, pid) = crate::launch::current(&view)?;
        let target = Target::open(pid, &view)?;
        assert!(target.capture_desktop(&session)?.is_none());
        let hwnd = renderer(pid)?;
        target.check_window(hwnd)?;
        assert_eq!(status(pid, false)["hidden"], true);
        // Closing one free-threaded WinRT frame pool must leave subsequent
        // captures operational, including on an advanced-color display.
        for _ in 0..3 {
            let shot = crate::capture::shot(
                &view,
                &session,
                pid,
                &crate::capture::Options {
                    width: Some(480),
                    ..Default::default()
                },
            )?;
            eprintln!("Frame {}", serde_json::to_value(shot)?);
            target.check_window(hwnd)?;
            assert_eq!(status(pid, false)["hidden"], true);
        }
        Ok(())
    }

    #[test]
    #[ignore = "Read-only check of a live profile's verified interactive renderer and profile.ico"]
    fn live_profile_icons() -> io::Result<()> {
        let _apartment = crate::launch::audio::Audio::init()?;
        let view = std::path::PathBuf::from(std::env::var_os("GATEKIT_TEST_VIEW").unwrap());
        let icon = std::path::PathBuf::from(std::env::var_os("GATEKIT_TEST_ICON").unwrap());
        let (session, pid) = crate::launch::current(&view)?;
        let target = Target::open(pid, &view)?;
        assert!(target.capture_desktop(&session)?.is_none());
        let hwnd = renderer(pid)?;
        target.check_window(hwnd)?;
        let state = status(pid, false);
        eprintln!("Session {session}, PID {pid}, {state}");
        assert!(state["title"].as_str().unwrap().starts_with("BG 3 * "));
        assert_eq!(state["app_id"], format!("GateKit.BG3.Session{pid}"));
        check_icons(hwnd, &icon)?;
        target.check_window(hwnd)
    }

    #[test]
    fn hidden_renderer_keeps_placement_title_icon_and_group() -> io::Result<()> {
        sdl::on_desktop(|class| {
            let _apartment = crate::launch::audio::Audio::init()?;
            let pid = std::process::id();
            let window = unsafe {
                CreateWindowExW(
                    WS_EX_NOACTIVATE,
                    class.lpszClassName,
                    windows_sys::core::w!("Transient title"),
                    WS_POPUP | WS_VISIBLE,
                    100,
                    150,
                    400,
                    300,
                    null_mut(),
                    null_mut(),
                    class.hInstance,
                    std::ptr::null(),
                )
            };
            if window.is_null() {
                return Err(io::Error::last_os_error());
            }
            let bounds = || {
                let mut r = RECT::default();
                assert_ne!(unsafe { GetWindowRect(window, &mut r) }, 0);
                [r.left, r.top, r.right, r.bottom]
            };
            let initial = bounds();
            let icon = Path::new(env!("CARGO_MANIFEST_DIR")).join("../manager/assets/logo.ico");
            let mut controller = Controller::new(pid, "Ω Совок", "vulkan", Some(&icon), true);
            let active = unsafe { GetActiveWindow() };
            controller.update();
            let state = status(pid, false);
            assert_eq!(state["title"], "BG 3 * Ω Совок * Vulkan");
            assert_eq!(state["hidden"], true);
            assert_eq!(state["app_id"], controller.group);
            assert_eq!(renderer(pid)?, window);
            assert!(renderer(0).is_err());
            check_icons(window, &icon)?;
            request(window, pid, Some(false))?;
            change(window, pid, false)?;
            controller.update();
            assert_eq!(status(pid, false)["hidden"], false);
            assert_eq!(bounds(), initial);
            assert_eq!(active, unsafe { GetActiveWindow() });
            unsafe { ShowWindow(window, SW_SHOWMINNOACTIVE) };
            assert_ne!(unsafe { IsIconic(window) }, 0);
            assert_eq!(renderer(pid)?, window);
            assert_eq!(active, unsafe { GetActiveWindow() });
            assert_ne!(unsafe { DestroyWindow(window) }, 0);
            Ok(())
        })
    }
}
