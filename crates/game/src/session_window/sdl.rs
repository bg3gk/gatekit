//! Exercise the real video entry points with two windows on a private desktop.
use super::*;
use std::sync::Mutex;
use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;

struct Window(HWND);
impl Drop for Window {
    fn drop(&mut self) {
        unsafe { DestroyWindow(self.0) };
    }
}

pub(crate) fn on_desktop(test: impl FnOnce(&WNDCLASSW) -> io::Result<()> + Send) -> io::Result<()> {
    let desk = crate::inactive::Desktop::create()?;
    let name = desk.name().to_owned();
    desk.on_thread(move || on_current_desktop(&name, test))
}

pub(crate) fn on_current_desktop(
    name: &str,
    test: impl FnOnce(&WNDCLASSW) -> io::Result<()>,
) -> io::Result<()> {
    crate::inactive::Desktop::verify_thread(name)?;
    // SDL's class registration is process-wide even across test desktops.
    static CLASS: Mutex<()> = Mutex::new(());
    let _registration = CLASS.lock().unwrap_or_else(|e| e.into_inner());
    let class = WNDCLASSW {
        lpfnWndProc: Some(DefWindowProcW),
        hInstance: unsafe { GetModuleHandleW(std::ptr::null()) },
        lpszClassName: windows_sys::core::w!("SDL_app"),
        ..Default::default()
    };
    if unsafe { RegisterClassW(&class) } == 0 {
        return Err(io::Error::last_os_error());
    }
    let result = test(&class);
    if unsafe { UnregisterClassW(class.lpszClassName, class.hInstance) } == 0 {
        result?;
        return Err(io::Error::last_os_error());
    }
    result
}

fn early_dialog() -> io::Result<()> {
    unsafe {
        let pid = std::process::id();
        let dialog = CreateWindowExW(
            WS_EX_APPWINDOW,
            windows_sys::core::w!("#32770"),
            windows_sys::core::w!("Startup error"),
            WS_POPUP | WS_CAPTION,
            10,
            20,
            300,
            200,
            null_mut(),
            null_mut(),
            null_mut(),
            std::ptr::null(),
        );
        if dialog.is_null() {
            return Err(io::Error::last_os_error());
        }
        let _dialog = Window(dialog);
        assert_eq!(requested(dialog), Some(true));
        assert!(!matches_renderer(dialog, pid));
        assert!(matches_dialog(dialog, pid));
        assert!(!matches_dialog(dialog, 0));
        let mut original = RECT::default();
        assert_ne!(GetWindowRect(dialog, &mut original), 0);
        ShowWindow(dialog, SW_SHOW);
        assert!(visible_as(dialog, true));
        let state = status(pid, false);
        assert_eq!(state["dialogs"][0]["title"], "Startup error");
        assert_eq!(state["dialogs"][0]["managed"], true);
        assert_eq!(state["dialogs"][0]["hidden"], true);
        assert_ne!(
            GetWindowLongW(dialog, GWL_EXSTYLE) as u32 & WS_EX_TOOLWINDOW,
            0
        );
        request(dialog, pid, Some(false))?;
        change(dialog, pid, false)?;
        assert!(visible_as(dialog, false));
        let mut restored = RECT::default();
        assert_ne!(GetWindowRect(dialog, &mut restored), 0);
        assert_eq!((restored.left, restored.top), (original.left, original.top));
        assert_ne!(
            GetWindowLongW(dialog, GWL_EXSTYLE) as u32 & WS_EX_APPWINDOW,
            0
        );
        request(dialog, pid, Some(true))?;
        change(dialog, pid, true)?;
        assert!(visible_as(dialog, true));
        modal_error(dialog, DialogCase::Guarded)?;
    }
    Ok(())
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum DialogCase {
    BeforeAdapter,
    Guarded,
    OtherThread,
}

// Only the SDL thread has the CBT guard. Run a real modal loop both on
// that thread and on an independent thread on the same private desktop.
fn modal_error(owner: HWND, case: DialogCase) -> io::Result<()> {
    use windows_sys::Win32::System::{StationsAndDesktops::*, Threading::GetCurrentThreadId};
    let thread = unsafe { GetCurrentThreadId() };
    let desk = unsafe { GetThreadDesktop(thread) } as usize;
    let (armed, ready) = std::sync::mpsc::channel();
    let show = move |owner| unsafe {
        if ready.recv().is_ok() {
            assert_eq!(
                MessageBoxW(
                    owner,
                    windows_sys::core::w!("Test"),
                    windows_sys::core::w!("Fixture error"),
                    MB_OK
                ),
                IDOK
            );
        }
    };
    std::thread::scope(|scope| unsafe {
        if case == DialogCase::OtherThread {
            // Let the renderer thread perform the checks so it can answer
            // synchronous queries about its own HWND while the dialog runs.
            let (send, receive) = std::sync::mpsc::channel();
            let actor = scope.spawn(move || -> io::Result<()> {
                if SetThreadDesktop(desk as _) == 0 {
                    return Err(io::Error::last_os_error());
                }
                send.send(GetCurrentThreadId()).unwrap();
                show(null_mut());
                Ok(())
            });
            let result = match receive.recv() {
                Ok(thread) => observe_modal(thread, armed, case),
                Err(_) => Err(fail("Dialog thread could not attach")),
            };
            actor.join().unwrap()?;
            return result;
        }
        let controller = scope.spawn(move || -> io::Result<()> {
            if SetThreadDesktop(desk as _) == 0 {
                return Err(io::Error::last_os_error());
            }
            observe_modal(thread, armed, case)
        });
        show(owner);
        controller.join().unwrap()
    })
}

fn observe_modal(
    thread: u32,
    armed: std::sync::mpsc::Sender<()>,
    case: DialogCase,
) -> io::Result<()> {
    let pid = std::process::id();
    unsafe {
        let hook = SetWinEventHook(
            EVENT_OBJECT_SHOW,
            EVENT_OBJECT_SHOW,
            null_mut(),
            Some(changed),
            pid,
            thread,
            WINEVENT_OUTOFCONTEXT,
        );
        if hook.is_null() {
            return Err(io::Error::last_os_error());
        }
        CHANGED.set(false);
        armed.send(()).unwrap();
        let deadline = Instant::now() + Duration::from_secs(4);
        while !CHANGED.get() {
            let ms = deadline
                .saturating_duration_since(Instant::now())
                .as_millis();
            if ms == 0
                || MsgWaitForMultipleObjectsEx(
                    0,
                    std::ptr::null(),
                    ms as u32,
                    QS_ALLINPUT,
                    MWMO_INPUTAVAILABLE,
                ) != WAIT_OBJECT_0
            {
                break;
            }
            let mut msg = MSG::default();
            if PeekMessageW(&mut msg, null_mut(), 0, 0, PM_REMOVE) != 0 {
                DispatchMessageW(&msg);
            }
        }
        UnhookWinEvent(hook);
        let hwnd = FindWindowW(
            windows_sys::core::w!("#32770"),
            windows_sys::core::w!("Fixture error"),
        );
        if !matches_dialog(hwnd, pid) {
            return Err(fail("Missing native modal dialog"));
        }
        struct Close(HWND);
        impl Drop for Close {
            fn drop(&mut self) {
                unsafe {
                    PostMessageW(self.0, WM_CLOSE, 0, 0);
                }
            }
        }
        let _close = Close(hwnd);
        assert!(CHANGED.get());
        let state = status(pid, false);
        let mut info = GUITHREADINFO {
            cbSize: size_of::<GUITHREADINFO>() as u32,
            ..Default::default()
        };
        assert_ne!(GetGUIThreadInfo(thread, &mut info), 0);
        let active = info.hwndActive == hwnd;
        let focused = GetAncestor(info.hwndFocus, GA_ROOT) == hwnd;
        use windows_sys::Win32::Graphics::Gdi::{MONITOR_DEFAULTTONULL, MonitorFromWindow};
        let on_monitor = !MonitorFromWindow(hwnd, MONITOR_DEFAULTTONULL).is_null();
        eprintln!(
            "Modal error {case:?} on_monitor={on_monitor} active={active} focus={focused} {state}"
        );
        if case != DialogCase::Guarded {
            assert_eq!(state["window"].is_number(), case == DialogCase::OtherThread);
            if case == DialogCase::OtherThread {
                assert_eq!(state["renderer_hidden"], true);
            }
            assert_eq!(state["dialogs"][0]["window"], hwnd as usize);
            assert_eq!(state["dialogs"][0]["hidden"], false);
            assert_eq!(state["dialogs"][0]["managed"], false);
            assert!(visible_as(hwnd, false));
            assert!(on_monitor);
            assert_eq!(state["hidden"], false);
            assert!(dialog_targets(pid, true).is_err());
            assert_eq!(dialog_targets(pid, false)?, [hwnd]);
            assert_eq!(requested(hwnd), None);
            return Ok(());
        }
        assert!(!on_monitor && !active && !focused);
        assert!(state["window"].is_null());
        assert!(
            state["dialogs"]
                .as_array()
                .unwrap()
                .iter()
                .any(|d| d["window"] == hwnd as usize
                    && d["owner_disabled"] == true
                    && d["hidden"] == true)
        );
        assert!(visible_as(hwnd, true));
        assert_eq!(state["hidden"], true);
        assert!(dialog_targets(pid, true)?.contains(&hwnd));
        request(hwnd, pid, Some(false))?;
        change(hwnd, pid, false)?;
        assert!(visible_as(hwnd, false));
        assert_eq!(status(pid, false)["hidden"], false);
        request(hwnd, pid, Some(true))?;
        change(hwnd, pid, true)?;
        assert!(visible_as(hwnd, true));
        assert_eq!(status(pid, false)["hidden"], true);
        Ok(())
    }
}

// These are the Windows x64 video entries supplied to SDL_DYNAPI_entry.
// The fake SDL returns a window created on the test desktop. The show
// callback records the point at which SDL would expose the surface.
fn install_renderer() -> io::Result<impl Fn(HWND, bool)> {
    type Create = unsafe extern "C" fn(*const std::ffi::c_char, i32, i32, i32, i32, u32) -> HWND;
    #[repr(C)]
    struct Info {
        version: [u8; 3],
        subsystem: i32,
        data: [usize; 8],
    }
    thread_local! {
        static SURFACE: Cell<HWND> = const { Cell::new(null_mut()) };
        static SHOW: Cell<HWND> = const { Cell::new(null_mut()) };
        static FLAGS: Cell<u32> = const { Cell::new(0) };
    }
    unsafe extern "C" fn create(
        _: *const std::ffi::c_char,
        _: i32,
        _: i32,
        _: i32,
        _: i32,
        flags: u32,
    ) -> HWND {
        FLAGS.set(flags);
        SURFACE.get()
    }
    unsafe extern "C" fn info(window: HWND, out: *mut Info) -> i32 {
        let out = unsafe { &mut *out };
        if out.version != [2, 30, 6] {
            return 0;
        }
        out.subsystem = 1;
        out.data[0] = window as usize;
        1
    }
    unsafe extern "C" fn show(window: HWND) {
        SHOW.set(window);
    }
    unsafe extern "C" fn window_op(_: HWND) {}
    unsafe extern "C" fn full(_: HWND, _: u32) -> i32 {
        0
    }
    let mut table = [0usize; 510];
    table[434] = info as *const () as usize;
    table[474] = create as *const () as usize;
    table[493] = show as *const () as usize;
    table[495] = window_op as *const () as usize;
    table[499] = full as *const () as usize;
    table[509] = window_op as *const () as usize;
    let bytes = size_of_val(&table) as u32;
    unsafe {
        gatekit_session::conceal(table.as_mut_ptr(), bytes, true)?;
        early_dialog()?;
        let entry = std::mem::transmute::<usize, Create>(table[474]);
        Ok(move |hwnd, hide| {
            SURFACE.set(hwnd);
            SHOW.set(null_mut());
            assert_eq!(entry(std::ptr::null(), 100, 150, 400, 300, 4), hwnd);
            assert_eq!(FLAGS.get(), if hide { 8 } else { 4 });
            assert_eq!(SHOW.get(), if hide { hwnd } else { null_mut() });
        })
    }
}

#[test]
fn renderer_is_parked_before_first_show_and_stays_parked_until_restored() -> io::Result<()> {
    on_desktop(|class| unsafe {
        use windows_sys::Win32::UI::Input::KeyboardAndMouse::{
            GetActiveWindow, GetFocus, SetActiveWindow, SetFocus,
        };
        modal_error(null_mut(), DialogCase::BeforeAdapter)?;
        // Stand in for the user's editor on this otherwise empty desktop.
        let editor = CreateWindowExW(
            0,
            windows_sys::core::w!("Static"),
            std::ptr::null(),
            WS_POPUP | WS_VISIBLE,
            5,
            5,
            40,
            40,
            null_mut(),
            null_mut(),
            null_mut(),
            std::ptr::null(),
        );
        assert!(!editor.is_null());
        let _editor = Window(editor);
        SetActiveWindow(editor);
        SetFocus(editor);
        assert_eq!(GetFocus(), editor);
        let create_renderer = install_renderer()?;
        let surface = || {
            CreateWindowExW(
                WS_EX_APPWINDOW,
                class.lpszClassName,
                std::ptr::null(),
                WS_POPUP,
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
        let hwnd = surface();
        if hwnd.is_null() {
            return Err(io::Error::last_os_error());
        }
        let _window = Window(hwnd);
        let style = || GetWindowLongW(hwnd, GWL_EXSTYLE) as u32;
        let rect = || {
            let mut r = RECT::default();
            assert_ne!(GetWindowRect(hwnd, &mut r), 0);
            [r.left, r.top, r.right, r.bottom]
        };
        let original = style();
        assert!(!matches_renderer(editor, std::process::id()));
        assert!(request(editor, std::process::id(), Some(true)).is_err());
        assert!(request(hwnd, 0, Some(true)).is_err());
        assert_eq!(requested(hwnd), None);
        let concealed = (original & !WS_EX_APPWINDOW) | WS_EX_NOACTIVATE | WS_EX_TOOLWINDOW;
        create_renderer(hwnd, true);
        assert_eq!(requested(hwnd), Some(true));
        assert_eq!(IsWindowVisible(hwnd), 0);
        assert_eq!(style(), concealed);
        assert!(
            rect()[1] >= GetSystemMetrics(SM_YVIRTUALSCREEN) + GetSystemMetrics(SM_CYVIRTUALSCREEN)
        );
        assert!(hidden(hwnd));
        ShowWindow(hwnd, SW_SHOWNA);
        assert_ne!(IsWindowVisible(hwnd), 0);
        let record = |stage: &str| {
            eprintln!(
                "{stage} HWND={hwnd:?} rect={:?} style={:#x} active={:?} keyboard={:?}",
                rect(),
                style(),
                GetActiveWindow(),
                GetFocus()
            );
        };
        SetActiveWindow(hwnd);
        SetFocus(hwnd);
        assert_eq!(GetActiveWindow(), editor);
        assert_eq!(GetFocus(), editor);
        record("first show");
        modal_error(null_mut(), DialogCase::OtherThread)?;
        assert_eq!(status(std::process::id(), false)["hidden"], true);
        SetWindowLongW(hwnd, GWL_EXSTYLE, original as i32);
        assert_ne!(
            SetWindowPos(hwnd, null_mut(), 20, 30, 600, 450, SWP_NOZORDER),
            0
        );
        let initial = [20, 30, 620, 480];
        assert_eq!(style(), concealed);
        assert!(visible_as(hwnd, true));
        assert!(VisibilityChanges::watch(editor, std::process::id()).is_err());
        std::thread::scope(|scope| -> io::Result<()> {
            use windows_sys::Win32::System::{
                StationsAndDesktops::*, Threading::GetCurrentThreadId,
            };
            let desktop = GetThreadDesktop(GetCurrentThreadId()) as usize;
            let handle = hwnd as usize;
            let other = editor as usize;
            let (armed, ready) = std::sync::mpsc::channel();
            let observer = scope.spawn(move || -> io::Result<()> {
                if SetThreadDesktop(desktop as _) == 0 {
                    return Err(io::Error::last_os_error());
                }
                assert_eq!(GetThreadDesktop(GetCurrentThreadId()) as usize, desktop);
                let hwnd = handle as HWND;
                let changes = VisibilityChanges::watch(hwnd, std::process::id())?;
                assert!(VisibilityChanges::watch(hwnd, std::process::id()).is_err());
                visibility_changed(
                    changes.0,
                    EVENT_OBJECT_LOCATIONCHANGE,
                    other as HWND,
                    OBJID_WINDOW,
                    0,
                    0,
                    0,
                );
                assert_eq!(VISIBILITY.get(), Some((changes.0, hwnd, 0)));
                assert_eq!(
                    changes.wait(Instant::now()).unwrap_err().kind(),
                    io::ErrorKind::TimedOut
                );
                armed.send(()).unwrap();
                changes.wait(Instant::now() + Duration::from_secs(2))?;
                drop(changes);
                assert!(VISIBILITY.get().is_none());
                Ok(())
            });
            if ready.recv().is_ok() {
                request(hwnd, std::process::id(), Some(false))?;
                change(hwnd, std::process::id(), false)?;
            }
            observer.join().unwrap()
        })?;
        assert!(visible_as(hwnd, false));
        assert_eq!(style(), original);
        assert_eq!(rect(), initial);
        SetActiveWindow(hwnd);
        SetFocus(hwnd);
        assert_eq!(GetFocus(), hwnd);
        record("explicit show");
        request(hwnd, std::process::id(), Some(true))?;
        change(hwnd, std::process::id(), true)?;
        record("hide again");
        // Once a real placement has been shown, a parked resize must
        // leave it intact for the next reveal.
        assert_ne!(
            SetWindowPos(hwnd, null_mut(), 50, 60, 700, 500, SWP_NOZORDER),
            0
        );
        assert!(visible_as(hwnd, true));
        assert_eq!(style(), concealed);
        assert_ne!(GetFocus(), hwnd);
        SetActiveWindow(editor);
        SetFocus(editor);
        SetActiveWindow(hwnd);
        SetFocus(hwnd);
        assert_eq!(GetActiveWindow(), editor);
        assert_eq!(GetFocus(), editor);
        request(hwnd, std::process::id(), Some(false))?;
        change(hwnd, std::process::id(), false)?;
        SetActiveWindow(hwnd);
        SetFocus(hwnd);
        record("restore");
        assert_eq!(GetFocus(), hwnd);
        assert_eq!(style(), original);
        assert_eq!(rect(), initial);
        // An SDL replacement after Show follows ordinary visible creation,
        // then accepts Hide with the same activation and placement guard.
        drop(_window);
        let replacement = Window(surface());
        let hwnd = replacement.0;
        assert!(!hwnd.is_null());
        create_renderer(hwnd, false);
        assert_eq!(requested(hwnd), Some(false));
        ShowWindow(hwnd, SW_SHOWNA);
        for hide in [true, false] {
            request(hwnd, std::process::id(), Some(hide))?;
            change(hwnd, std::process::id(), hide)?;
            assert!(visible_as(hwnd, hide));
        }
        assert_eq!(GetWindowLongW(hwnd, GWL_EXSTYLE) as u32, original);
        Ok(())
    })
}
