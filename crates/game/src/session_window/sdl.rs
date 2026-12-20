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

// These are the Windows x64 video entries supplied to SDL_DYNAPI_entry.
// The fake SDL returns a window created on the test desktop. The show
// callback records the point at which SDL would expose the surface.
fn create_renderer(hwnd: HWND) -> io::Result<()> {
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
    }
    unsafe extern "C" fn create(
        _: *const std::ffi::c_char,
        _: i32,
        _: i32,
        _: i32,
        _: i32,
        flags: u32,
    ) -> HWND {
        if flags == 8 {
            SURFACE.get()
        } else {
            null_mut()
        }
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
    SURFACE.set(hwnd);
    let mut table = [0usize; 510];
    table[434] = info as *const () as usize;
    table[474] = create as *const () as usize;
    table[493] = show as *const () as usize;
    table[495] = window_op as *const () as usize;
    table[499] = full as *const () as usize;
    table[509] = window_op as *const () as usize;
    let bytes = size_of_val(&table) as u32;
    unsafe {
        gatekit_session::conceal(table.as_mut_ptr(), bytes)?;
        let entry = std::mem::transmute::<usize, Create>(table[474]);
        assert_eq!(entry(std::ptr::null(), 100, 150, 400, 300, 4), hwnd);
    }
    assert_eq!(SHOW.get(), hwnd);
    Ok(())
}

#[test]
fn renderer_is_parked_before_first_show_and_stays_parked_until_restored() -> io::Result<()> {
    on_desktop(|class| unsafe {
        use windows_sys::Win32::UI::Input::KeyboardAndMouse::{
            GetActiveWindow, GetFocus, SetActiveWindow, SetFocus,
        };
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
        let hwnd = CreateWindowExW(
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
        );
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
        let (original, initial) = (style(), rect());
        assert!(!matches_renderer(editor, std::process::id()));
        assert!(request(editor, std::process::id(), Some(true)).is_err());
        assert!(request(hwnd, 0, Some(true)).is_err());
        assert_eq!(requested(hwnd), None);
        let concealed = (original & !WS_EX_APPWINDOW) | WS_EX_NOACTIVATE | WS_EX_TOOLWINDOW;
        create_renderer(hwnd)?;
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
        SetWindowLongW(hwnd, GWL_EXSTYLE, original as i32);
        assert_ne!(
            SetWindowPos(hwnd, null_mut(), 0, 0, 600, 450, SWP_NOZORDER),
            0
        );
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
        Ok(())
    })
}
