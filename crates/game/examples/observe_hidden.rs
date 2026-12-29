//! Register before gatekit.exe starts, measure through the ready response and
//! by default leave the verified game running for shot, status and stop. No desktop images,
//! window titles or unrelated process names are recorded. Passive watch mode
//! also reports foreground window handles for independent checks.
#[path = "observe_hidden/watch.rs"]
mod watch;
use clap::Parser;
use gatekit_game::{launch::Session, session_window::renderer};
use serde::Serialize;
use std::{
    cell::RefCell,
    collections::HashMap,
    io::{self, Read},
    os::windows::{io::AsRawHandle, process::CommandExt},
    path::PathBuf,
    process::{Command, Stdio},
    ptr::{null, null_mut},
    time::{Duration, Instant},
};
use windows_sys::Win32::{
    Foundation::{HWND, RECT, WAIT_FAILED, WAIT_OBJECT_0},
    Graphics::Gdi::*,
    System::Threading::CREATE_NO_WINDOW,
    UI::{Accessibility::*, HiDpi::*, WindowsAndMessaging::*},
};

#[derive(Parser)]
#[command(after_help = "To observe without launching, use observe_hidden watch SECONDS.")]
struct Options {
    gatekit: PathBuf,
    profile: PathBuf,
    #[arg(value_parser = ["dx11","vulkan"])]
    renderer: String,
    #[arg(value_parser = ["menu","continue"], required_unless_present = "save")]
    destination: Option<String>,
    /// Pin the exact test slot even if a newer save exists in this profile.
    #[arg(long, conflicts_with = "destination")]
    save: Option<String>,
    /// Run this many trials, stopping each returned session before the next.
    #[arg(long)]
    trials: Option<std::num::NonZeroU8>,
}

#[derive(Default, Serialize)]
struct Observations {
    created: usize,
    shown: usize,
    moved: usize,
    foreground: usize,
    focused: usize,
    sdl_focus: usize,
    sdl_foreground: usize,
    on_screen: usize,
    activatable: usize,
    taskbar_eligible: usize,
    first_show: Option<[i32; 4]>,
    last: Option<[i32; 4]>,
}

thread_local! {
    static EVENTS: RefCell<HashMap<u32, Observations>> = RefCell::default();
}

fn observe(event: u32, hwnd: HWND) {
    let mut pid = 0;
    if hwnd.is_null() || unsafe { GetWindowThreadProcessId(hwnd, &mut pid) } == 0 {
        return;
    }
    // Check focus on *any* window of the renderer process, even a brief dialog.
    let mut name = [0u16; 32];
    let n = unsafe { GetClassNameW(hwnd, name.as_mut_ptr(), name.len() as i32) };
    let sdl = name[..n as usize]
        .iter()
        .copied()
        .eq("SDL_app".encode_utf16());
    if !sdl && !matches!(event, EVENT_SYSTEM_FOREGROUND | EVENT_OBJECT_FOCUS) {
        return;
    }
    let mut r = RECT::default();
    let visible = sdl && unsafe { IsWindowVisible(hwnd) != 0 && GetWindowRect(hwnd, &mut r) != 0 };
    let style = unsafe { GetWindowLongW(hwnd, GWL_EXSTYLE) as u32 };
    let foreground = event == EVENT_SYSTEM_FOREGROUND || unsafe { GetForegroundWindow() == hwnd };
    let on_screen = visible && !unsafe { MonitorFromRect(&r, MONITOR_DEFAULTTONULL) }.is_null();
    EVENTS.with_borrow_mut(|all| {
        let e = all.entry(pid).or_default();
        e.foreground += usize::from(foreground);
        e.focused += usize::from(event == EVENT_OBJECT_FOCUS);
        e.sdl_foreground += usize::from(sdl && foreground);
        e.sdl_focus += usize::from(sdl && event == EVENT_OBJECT_FOCUS);
        e.created += usize::from(event == EVENT_OBJECT_CREATE);
        e.shown += usize::from(event == EVENT_OBJECT_SHOW);
        e.moved += usize::from(event == EVENT_OBJECT_LOCATIONCHANGE);
        if visible {
            let rect = [r.left, r.top, r.right, r.bottom];
            if event == EVENT_OBJECT_SHOW && e.first_show.is_none() {
                e.first_show = Some(rect);
            }
            e.last = Some(rect);
            e.on_screen += usize::from(on_screen);
            e.activatable += usize::from(style & WS_EX_NOACTIVATE == 0);
            e.taskbar_eligible +=
                usize::from(style & WS_EX_TOOLWINDOW == 0 || style & WS_EX_APPWINDOW != 0);
        }
    });
}

unsafe extern "system" fn event(
    _: HWINEVENTHOOK,
    event: u32,
    hwnd: HWND,
    object: i32,
    _: i32,
    _: u32,
    _: u32,
) {
    if object == OBJID_WINDOW || matches!(event, EVENT_SYSTEM_FOREGROUND | EVENT_OBJECT_FOCUS) {
        observe(event, hwnd);
    }
}

#[derive(Default, Serialize)]
struct Screens {
    samples: usize,
    black: usize,
    failed: usize,
    longest_gap_ms: u128,
}

// Report only whether all nine distributed pixels on one output are near
// black. A positive hit merits inspection, it cannot identify the producer.
unsafe extern "system" fn display(_: HMONITOR, dc: HDC, rect: *mut RECT, data: isize) -> i32 {
    let samples = unsafe { &mut *(data as *mut Screens) };
    let r = unsafe { &*rect };
    samples.samples += 1;
    for (x, y) in [
        (3, 3),
        (1, 1),
        (1, 5),
        (5, 1),
        (5, 5),
        (1, 3),
        (3, 1),
        (3, 5),
        (5, 3),
    ] {
        let color = unsafe {
            GetPixel(
                dc,
                r.left + (r.right - r.left) * x / 6,
                r.top + (r.bottom - r.top) * y / 6,
            )
        };
        if color == CLR_INVALID {
            samples.failed += 1;
            return 1;
        }
        if color & 0xf8f8f8 != 0 {
            return 1;
        }
    }
    samples.black += 1;
    1
}

impl Screens {
    fn sample(&mut self) {
        unsafe {
            let dc = GetDC(null_mut());
            if dc.is_null() {
                self.failed += 1;
                return;
            }
            if EnumDisplayMonitors(dc, null(), Some(display), self as *mut Self as isize) == 0 {
                self.failed += 1;
            }
            ReleaseDC(null_mut(), dc);
        }
    }
}

struct Hooks(Vec<HWINEVENTHOOK>);

impl Hooks {
    fn install(callback: WINEVENTPROC, extra: &[(u32, u32)]) -> io::Result<Self> {
        let mut hooks = Self(Vec::new());
        for (lo, hi) in [
            (EVENT_OBJECT_CREATE, EVENT_OBJECT_HIDE),
            (EVENT_OBJECT_LOCATIONCHANGE, EVENT_OBJECT_LOCATIONCHANGE),
            (EVENT_SYSTEM_FOREGROUND, EVENT_SYSTEM_FOREGROUND),
            (EVENT_OBJECT_FOCUS, EVENT_OBJECT_FOCUS),
        ]
        .into_iter()
        .chain(extra.iter().copied())
        {
            let hook = unsafe {
                SetWinEventHook(
                    lo,
                    hi,
                    null_mut(),
                    callback,
                    0,
                    0,
                    WINEVENT_OUTOFCONTEXT | WINEVENT_SKIPOWNPROCESS,
                )
            };
            if hook.is_null() {
                return Err(io::Error::last_os_error());
            }
            hooks.0.push(hook);
        }
        Ok(hooks)
    }
}

impl Drop for Hooks {
    fn drop(&mut self) {
        for &hook in &self.0 {
            unsafe { UnhookWinEvent(hook) };
        }
    }
}

fn main() -> io::Result<()> {
    if std::env::args_os().nth(1).as_deref() == Some(std::ffi::OsStr::new("watch")) {
        return watch::run();
    }
    let args = Options::parse();
    for _ in 0..args.trials.map_or(1, |n| n.get()) {
        // Another reader may be reconciling the previous exit. Retry only
        // explicit benchmark runs that were refused before admission.
        let deadline = Instant::now() + Duration::from_secs(3);
        loop {
            match trial(&args) {
                Err(e)
                    if args.trials.is_some()
                        && e.kind() == io::ErrorKind::WouldBlock
                        && Instant::now() < deadline =>
                {
                    eprintln!("Retrying after another profile operation: {e}");
                    std::thread::sleep(Duration::from_millis(100));
                }
                result => break result?,
            }
        }
    }
    Ok(())
}

fn trial(args: &Options) -> io::Result<()> {
    EVENTS.with_borrow_mut(|all| all.clear());
    let mut cmd = Command::new(args.gatekit.canonicalize()?);
    cmd.arg("-p")
        .arg(args.profile.canonicalize()?)
        .args([
            "run",
            "--json",
            "--hidden",
            "--mute",
            "--renderer",
            &args.renderer,
        ])
        .stdout(Stdio::piped())
        .creation_flags(CREATE_NO_WINDOW);
    if let Some(slot) = &args.save {
        cmd.arg("--save").arg(slot);
    } else if let Some(destination) = &args.destination {
        cmd.arg(format!("--{destination}"));
    }
    unsafe { SetThreadDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2) };
    let hooks = Hooks::install(Some(event), &[])?;
    let mut screens = Screens::default();
    screens.sample();
    let start = Instant::now();
    let mut child = cmd.spawn()?;
    // A large package list must not block the CLI on a full stdout pipe.
    let mut pipe = child.stdout.take().unwrap();
    let reader = std::thread::spawn(move || {
        let mut bytes = Vec::new();
        pipe.read_to_end(&mut bytes).map(|_| bytes)
    });
    let handle = child.as_raw_handle();
    let mut last = start;
    loop {
        let reason = unsafe { MsgWaitForMultipleObjects(1, &handle, 0, 25, QS_ALLINPUT) };
        if reason == WAIT_FAILED {
            return Err(io::Error::last_os_error());
        }
        unsafe {
            let mut msg = MSG::default();
            while PeekMessageW(&mut msg, null_mut(), 0, 0, PM_REMOVE) != 0 {
                DispatchMessageW(&msg);
            }
        }
        if last.elapsed() >= Duration::from_millis(20) || reason == WAIT_OBJECT_0 {
            screens.longest_gap_ms = screens.longest_gap_ms.max(last.elapsed().as_millis());
            last = Instant::now();
            screens.sample();
        }
        if reason == WAIT_OBJECT_0 {
            break;
        }
    }
    let elapsed = start.elapsed().as_millis();
    drop(hooks);
    let status = child.wait()?;
    let output = reader
        .join()
        .map_err(|_| io::Error::other("Reader failed"))??;
    if !status.success() {
        let kind = if serde_json::from_slice::<serde_json::Value>(&output)
            .is_ok_and(|v| v["kind"] == "WouldBlock")
        {
            io::ErrorKind::WouldBlock
        } else {
            io::ErrorKind::Other
        };
        return Err(io::Error::new(
            kind,
            String::from_utf8_lossy(&output).into_owned(),
        ));
    }
    let session: Session = serde_json::from_slice(&output)?;
    observe(0, renderer(session.pid)?);
    let events = EVENTS
        .with_borrow_mut(|all| all.remove(&session.pid))
        .unwrap_or_default();
    println!(
        "{}",
        serde_json::json!({"session":session,"elapsed_ms":elapsed,"events":events,"screens":screens})
    );
    if args.trials.is_some() {
        let control = |action: &str| -> io::Result<()> {
            let result = Command::new(args.gatekit.canonicalize()?)
                .arg("-p")
                .arg(args.profile.canonicalize()?)
                .args([action, "--json"])
                .creation_flags(CREATE_NO_WINDOW)
                .output()?;
            let response: serde_json::Value = serde_json::from_slice(&result.stdout)?;
            if !result.status.success()
                || response["session"] != session.session
                || response["pid"] != session.pid
            {
                return Err(io::Error::other(format!("Session changed at {action}")));
            }
            Ok(())
        };
        control("status")?;
        control("stop")?;
    }
    if !session.hidden
        || events.first_show.is_none()
        || events.on_screen
            + events.foreground
            + events.focused
            + events.activatable
            + events.taskbar_eligible
            > 0
        || screens.samples == 0
        || screens.failed + screens.black > 0
    {
        return Err(io::Error::other("Hidden launch requires review"));
    }
    Ok(())
}
