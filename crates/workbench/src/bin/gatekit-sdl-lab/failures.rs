//! Exercise SDL's real fallback and warning on an inactive desktop. All
//! windows and DLLs in these cases belong to a fresh inert fixture child.
use super::*;
use std::{
    ffi::{OsStr, OsString},
    io::Write,
    os::windows::{ffi::OsStringExt, io::AsRawHandle},
    ptr::null_mut,
    sync::atomic::{AtomicBool, Ordering},
};
use windows_sys::Win32::{
    Foundation::{HWND, WAIT_OBJECT_0},
    System::{StationsAndDesktops::*, Threading::*},
    UI::{Input::KeyboardAndMouse::GetActiveWindow, WindowsAndMessaging::*},
};

static WARNED: AtomicBool = AtomicBool::new(false);

// This timer only runs during the modal message loop of the calling thread.
unsafe extern "system" fn dismiss(_: HWND, _: u32, _: usize, _: u32) {
    unsafe {
        let window = GetActiveWindow();
        let mut owner = 0;
        if window.is_null()
            || GetWindowThreadProcessId(window, &mut owner) != GetCurrentThreadId()
            || owner != std::process::id()
        {
            return;
        }
        let mut title = [0u16; 64];
        let length = GetWindowTextW(window, title.as_mut_ptr(), 64);
        if title[..length as usize]
            .iter()
            .copied()
            .eq("SDL Dynamic API Failure!".encode_utf16())
            && PostMessageW(window, WM_CLOSE, 0, 0) != 0
        {
            WARNED.store(true, Ordering::Release);
        }
    }
}

pub(super) fn observe(sdl: &Path, case: &OsStr) -> io::Result<()> {
    struct Desktop(HDESK, HDESK);
    impl Drop for Desktop {
        fn drop(&mut self) {
            unsafe {
                SetThreadDesktop(self.0);
                CloseDesktop(self.1);
            }
        }
    }
    let name: Vec<_> = format!("GateKit-SDL-{}\0", std::process::id())
        .encode_utf16()
        .collect();
    unsafe {
        let old = GetThreadDesktop(GetCurrentThreadId());
        let desktop = CreateDesktopW(
            name.as_ptr(),
            null_mut(),
            null_mut(),
            0,
            DESKTOP_CREATEWINDOW | DESKTOP_READOBJECTS | DESKTOP_WRITEOBJECTS,
            null_mut(),
        );
        if desktop.is_null() {
            return Err(io::Error::last_os_error());
        }
        let _restore = Desktop(old, desktop);
        let mut input = 1i32;
        if SetThreadDesktop(desktop) == 0
            || GetUserObjectInformationW(desktop, UOI_IO, (&raw mut input).cast(), 4, null_mut())
                == 0
            || input != 0
        {
            return Err(io::Error::other("An inactive fixture desktop is required"));
        }
        let timer = SetTimer(null_mut(), 0, USER_TIMER_MINIMUM, Some(dismiss));
        if timer == 0 {
            return Err(io::Error::last_os_error());
        }
        let result = child(sdl);
        KillTimer(null_mut(), timer);
        result?;
        if !WARNED.load(Ordering::Acquire) {
            return Err(io::Error::other("Expected an SDL fallback warning"));
        }
        if case == "incompatible" {
            let module = GetModuleHandleW(windows_sys::core::w!("reject.dll"));
            if module.is_null() {
                return Err(io::Error::other("Rejecting provider was not loaded"));
            }
            let symbol = GetProcAddress(module, c"observed_version".as_ptr().cast())
                .ok_or_else(io::Error::last_os_error)?;
            let version = std::mem::transmute::<
                unsafe extern "system" fn() -> isize,
                unsafe extern "C" fn() -> u32,
            >(symbol);
            if version() != 1 {
                return Err(io::Error::other(
                    "SDL did not call the incompatible provider",
                ));
            }
        }
    }
    Ok(())
}

fn unsupported_api(runtime: &Path, sdl: &Path) -> io::Result<()> {
    let _sdl = load_sdl(sdl)?;
    let path: Vec<_> = runtime.as_os_str().encode_wide().chain([0]).collect();
    unsafe {
        let module = LoadLibraryExW(path.as_ptr(), null_mut(), LOAD_LIBRARY_SEARCH_SYSTEM32);
        if module.is_null() {
            return Err(io::Error::last_os_error());
        }
        let addr = GetProcAddress(module, c"SDL_DYNAPI_entry".as_ptr().cast())
            .ok_or_else(io::Error::last_os_error)?;
        let entry = std::mem::transmute::<
            unsafe extern "system" fn() -> isize,
            unsafe extern "C" fn(u32, *mut usize, u32) -> i32,
        >(addr);
        // The smallest supported prefix extends through SDL_PollEvent (#85).
        let mut table = [usize::MAX; 86];
        if entry(2, table.as_mut_ptr(), size_of_val(&table) as u32) >= 0
            || entry(1, table.as_mut_ptr(), 8) >= 0
            || table.iter().any(|v| *v != usize::MAX)
        {
            return Err(io::Error::other(
                "GateKit accepted or changed an incompatible table",
            ));
        }
        if entry(1, table.as_mut_ptr(), size_of_val(&table) as u32) != 0
            || table.iter().any(|slot| *slot == 0 || *slot == usize::MAX)
        {
            return Err(io::Error::other("GateKit refused the matched SDL table"));
        }
    }
    println!("GateKit rejected an unsupported SDL major and a short table");
    Ok(())
}

pub(super) fn check_local_child(sdl: &Path) -> io::Result<()> {
    child(sdl)?;
    let mut path = vec![0u16; 32768];
    let len = unsafe {
        let module = GetModuleHandleW(windows_sys::core::w!("GateKit.dll"));
        if module.is_null() {
            return Err(io::Error::last_os_error());
        }
        GetModuleFileNameW(module, path.as_mut_ptr(), path.len() as u32) as usize
    };
    if len == 0 || len >= path.len() {
        return Err(io::Error::other("Missing or truncated runtime path"));
    }
    let actual = PathBuf::from(OsString::from_wide(&path[..len])).canonicalize()?;
    if actual != env::current_dir()?.join("GateKit.dll").canonicalize()? {
        return Err(io::Error::other(
            "SDL selected an unexpected GateKit runtime",
        ));
    }
    println!(
        "Local GateKit.dll loaded. SDL poll preserved controller add, down, up and removal payloads."
    );
    Ok(())
}

fn run(exe: &Path, sdl: &Path, plan: &Plan, dir: &Path, runtime: &Path) -> io::Result<()> {
    let mut bad = fs::File::create_new(dir.join("corrupt.dll"))?;
    bad.write_all(b"invalid SDL library")?;
    drop(bad);
    let source = Path::new(env!("CARGO_MANIFEST_DIR")).join("src/bin/gatekit-sdl-lab/reject.rs");
    if !Command::new("rustc")
        .current_dir(env!("CARGO_MANIFEST_DIR"))
        .args(["--edition=2024", "--crate-type=cdylib", "--out-dir"])
        .arg(dir)
        .arg(source)
        .status()?
        .success()
    {
        return Err(io::Error::other("Cannot compile the rejecting provider"));
    }
    for (case, name) in [
        ("missing", "missing.dll"),
        ("corrupt", "corrupt.dll"),
        ("incompatible", "reject.dll"),
    ] {
        let mut process = Command::new(exe)
            .current_dir(dir)
            .arg("--failure")
            .arg(sdl)
            .arg(case)
            .env_remove("GATEKIT_PROFILE")
            .env("GATEKIT_SESSION", &plan.session)
            .env("GATEKIT_PLAN", plan.file())
            // Relative to our exclusive directory, even on non-ASCII paths.
            .env("SDL_DYNAMIC_API", format!(".\\{name}"))
            .spawn()?;
        if unsafe { WaitForSingleObject(process.as_raw_handle(), 15000) } != WAIT_OBJECT_0 {
            // Only this inert fixture can be the child of this command.
            let _ = process.kill();
            process.wait()?;
            return Err(io::Error::other(format!("SDL {case} fallback timed out")));
        }
        if !process.wait()?.success()
            || plan.report().try_exists()?
            || plan.confirmed(process.id()).is_ok()
        {
            return Err(io::Error::other(format!("Unexpected SDL {case} result")));
        }
        println!("{case}: SDL warned, processed its event, no GateKit readiness");
    }
    // This is the same relative override route Player uses when an ANSI
    // loader or SDL's comma-separated search would lose the absolute path.
    let local = dir.join("GateKit.dll");
    if !gatekit_game::launch::needs_local_runtime(&local) {
        return Err(io::Error::other("Expected a non-ANSI fixture path"));
    }
    io::copy(
        &mut fs::File::open(runtime)?,
        &mut fs::File::create_new(&local)?,
    )?;
    if digest(runtime)? != digest(&local)? {
        return Err(io::Error::other("Staged test runtime changed"));
    }
    let mut process = Command::new(exe)
        .current_dir(dir)
        .arg("--local")
        .arg(sdl)
        .env_remove("GATEKIT_PROFILE")
        .env("GATEKIT_SESSION", &plan.session)
        .env("GATEKIT_PLAN", plan.file())
        .env("SDL_DYNAMIC_API", r".\GateKit.dll")
        .spawn()?;
    let status = process.wait()?;
    if !status.success() {
        return Err(io::Error::other(format!(
            "Local SDL fixture exited with {status}"
        )));
    }
    let errors = plan.confirmed(process.id())?.errors;
    if !errors.is_empty() {
        return Err(io::Error::other(format!(
            "Local GateKit activation errors {errors:?}"
        )));
    }
    println!(
        "GateKit confirmed the selected PID under a path with spaces, Unicode, comma and ampersand"
    );
    Ok(())
}

pub(super) fn check(
    exe: &Path,
    sdl: &Path,
    runtime: &Path,
    state: &Path,
    mods: &Path,
) -> io::Result<()> {
    unsupported_api(runtime, sdl)?;
    let plan =
        gatekit_game::player::prepare(exe.to_owned(), state.to_owned(), mods.to_owned(), &[])?;
    let dir = state.join(format!("SDL Ω, & [{}]", plan.session));
    fs::create_dir(&dir)?;
    let result = run(exe, sdl, &plan, &dir, runtime);
    gatekit_game::validate_tree(&dir, true)?;
    fs::remove_dir_all(dir)?;
    if plan.report().try_exists()? {
        fs::remove_file(plan.report())?;
    }
    fs::remove_file(plan.file())?;
    result
}
