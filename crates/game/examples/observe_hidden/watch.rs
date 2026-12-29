//! Passive pre-launch, show, hide and stop observations on the input desktop.
#[path = "shell.rs"]
mod shell;
use super::*;
use serde_json::{Value, json};
use std::{
    io::Write,
    sync::{
        OnceLock,
        atomic::{AtomicUsize, Ordering},
    },
};
use windows_sys::Win32::{
    Foundation::{CloseHandle, POINT},
    System::Threading::{
        OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION, QueryFullProcessImageNameW,
    },
    UI::Input::KeyboardAndMouse::{GetLastInputInfo, IsWindowEnabled, LASTINPUTINFO},
};

#[derive(Parser)]
#[command(name = "observe_hidden watch")]
struct Watch {
    /// Observe the interactive desktop for this many seconds without sending input.
    #[arg(value_parser=clap::value_parser!(u64).range(1..=7200))]
    seconds: u64,
}

static START: OnceLock<Instant> = OnceLock::new();
static RECORDS: AtomicUsize = AtomicUsize::new(0);
static CURSOR_EVENTS: AtomicUsize = AtomicUsize::new(0);
fn log(mut record: Value) {
    match RECORDS.fetch_add(1, Ordering::Relaxed) {
        0..10000 => {}
        10000 => record = json!({"truncated":true}),
        _ => return,
    }
    record["ms"] = json!(START.get().unwrap().elapsed().as_millis());
    // Correlate an independent InAPI log without assuming that the output
    // file was created at the instant the hooks started.
    record["unix_ms"] = json!(
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .ok()
            .map(|d| d.as_millis())
    );
    let _ = writeln!(io::stdout().lock(), "{record}");
}

fn game(pid: u32) -> Option<bool> {
    unsafe {
        let process = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid);
        if process.is_null() {
            return None;
        }
        let mut path = [0u16; 1024];
        let mut size = path.len() as u32;
        let success = QueryFullProcessImageNameW(process, 0, path.as_mut_ptr(), &mut size);
        CloseHandle(process);
        (success != 0).then(|| {
            matches!(
                String::from_utf16_lossy(&path[..size as usize])
                    .rsplit('\\')
                    .next()
                    .unwrap_or_default()
                    .to_ascii_lowercase()
                    .as_str(),
                "bg3.exe" | "bg3_dx11.exe"
            )
        })
    }
}

fn window(hwnd: HWND, kind: &str) {
    let mut pid = 0;
    unsafe {
        if hwnd.is_null()
            || GetWindowThreadProcessId(hwnd, &mut pid) == 0
            || GetAncestor(hwnd, GA_ROOT) != hwnd
            || game(pid) != Some(true)
        {
            return;
        }
        let mut class = [0u16; 128];
        let n = GetClassNameW(hwnd, class.as_mut_ptr(), class.len() as i32);
        let mut r = RECT::default();
        let rect = (GetWindowRect(hwnd, &mut r) != 0).then_some([r.left, r.top, r.right, r.bottom]);
        let mut area = RECT::default();
        let client = (GetClientRect(hwnd, &mut area) != 0).then_some([area.right, area.bottom]);
        let style = GetWindowLongW(hwnd, GWL_EXSTYLE) as u32;
        log(json!({
            "event":kind,"pid":pid,"hwnd":hwnd as usize,
            "class":String::from_utf16_lossy(&class[..n as usize]),
            "rect":rect,"client":client,"on_monitor":rect.is_some()&&!MonitorFromRect(&r,MONITOR_DEFAULTTONULL).is_null(),
            "visible":IsWindowVisible(hwnd)!=0,"enabled":IsWindowEnabled(hwnd)!=0,
            "tool":style&WS_EX_TOOLWINDOW!=0,"app":style&WS_EX_APPWINDOW!=0,
            "no_activate":style&WS_EX_NOACTIVATE!=0,
        }));
    }
}

unsafe extern "system" fn visit(hwnd: HWND, _: isize) -> i32 {
    window(hwnd, "snapshot");
    1
}

unsafe extern "system" fn callback(
    _: HWINEVENTHOOK,
    code: u32,
    hwnd: HWND,
    object: i32,
    _: i32,
    _: u32,
    tick: u32,
) {
    if matches!(code, EVENT_SYSTEM_FOREGROUND | EVENT_OBJECT_FOCUS) {
        let mut pid = 0;
        unsafe { GetWindowThreadProcessId(hwnd, &mut pid) };
        let target = game(pid);
        log(
            json!({"event":if code==EVENT_SYSTEM_FOREGROUND{"foreground"}else{"focus"},
            "foreground_hwnd":(code==EVENT_SYSTEM_FOREGROUND).then_some(hwnd as usize),
            "game_pid":(target==Some(true)).then_some(pid),"resolved":target.is_some(),"tick":tick}),
        );
    } else if matches!(code, EVENT_SYSTEM_SWITCHSTART | EVENT_SYSTEM_SWITCHEND) {
        log(
            json!({"event":if code==EVENT_SYSTEM_SWITCHSTART{"switch_start"}else{"switch_end"},"tick":tick}),
        );
    } else if code == EVENT_OBJECT_LOCATIONCHANGE && object == OBJID_CURSOR {
        CURSOR_EVENTS.fetch_add(1, Ordering::Relaxed);
    } else if code == EVENT_SYSTEM_DIALOGSTART
        || code == EVENT_SYSTEM_DIALOGEND
        || object == OBJID_WINDOW
    {
        let kind = match code {
            EVENT_OBJECT_CREATE => "create",
            EVENT_OBJECT_SHOW => "show",
            EVENT_OBJECT_HIDE => "hide",
            EVENT_OBJECT_LOCATIONCHANGE => "location",
            EVENT_SYSTEM_DIALOGSTART => "dialog_start",
            EVENT_SYSTEM_DIALOGEND => "dialog_end",
            _ => return,
        };
        window(hwnd, kind);
    }
}

#[derive(Clone, Copy)]
struct Desktop {
    cursor: Option<[i32; 2]>,
    input: Option<u32>,
    foreground: HWND,
    focus: HWND,
}

impl Desktop {
    fn read() -> Self {
        let mut p = POINT::default();
        let mut input = LASTINPUTINFO {
            cbSize: size_of::<LASTINPUTINFO>() as u32,
            ..Default::default()
        };
        let mut info = GUITHREADINFO {
            cbSize: size_of::<GUITHREADINFO>() as u32,
            ..Default::default()
        };
        unsafe {
            let cursor = (GetCursorPos(&mut p) != 0).then_some([p.x, p.y]);
            let foreground = GetForegroundWindow();
            GetGUIThreadInfo(0, &mut info);
            Self {
                cursor,
                input: (GetLastInputInfo(&mut input) != 0).then_some(input.dwTime),
                foreground,
                focus: info.hwndFocus,
            }
        }
    }
    fn report(&self, baseline: &Self) -> Value {
        json!({"cursor_ok":self.cursor.is_some(),"same_cursor":self.cursor==baseline.cursor,
            "foreground_hwnd":self.foreground as usize,
            "input_ok":self.input.is_some(),
            "foreground_ok":!self.foreground.is_null(),"same_foreground":self.foreground==baseline.foreground,
            "focus_ok":!self.focus.is_null(),"same_focus":self.focus==baseline.focus})
    }
}

pub(super) fn run() -> io::Result<()> {
    let watch = Watch::parse_from(std::env::args_os().skip(1));
    let start = *START.get_or_init(Instant::now);
    unsafe { SetThreadDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2) };
    let _hooks = Hooks::install(
        Some(callback),
        &[
            (EVENT_SYSTEM_DIALOGSTART, EVENT_SYSTEM_DIALOGEND),
            (EVENT_SYSTEM_SWITCHSTART, EVENT_SYSTEM_SWITCHEND),
        ],
    )?;
    let baseline = Desktop::read();
    log(json!({"ready":true,"baseline":baseline.report(&baseline)}));
    shell::start();
    let mut previous = baseline;
    let mut cursor_changes = 0u64;
    let mut input_changes = 0u64;
    let mut last_sample = start;
    let mut max_gap = 0;
    let mut next_report = start;
    let mut screens = Screens::default();
    loop {
        let mut msg = MSG::default();
        unsafe {
            while PeekMessageW(&mut msg, null_mut(), 0, 0, PM_REMOVE) != 0 {
                DispatchMessageW(&msg);
            }
        }
        let desktop = Desktop::read();
        cursor_changes += u64::from(desktop.cursor != previous.cursor);
        input_changes += u64::from(desktop.input != previous.input);
        max_gap = max_gap.max(last_sample.elapsed().as_millis());
        last_sample = Instant::now();
        let done = start.elapsed() >= Duration::from_secs(watch.seconds);
        if desktop.foreground != previous.foreground
            || desktop.focus != previous.focus
            || (desktop.cursor == baseline.cursor) != (previous.cursor == baseline.cursor)
            || last_sample >= next_report
            || done
        {
            log(
                json!({"desktop":desktop.report(&baseline),"cursor_events":CURSOR_EVENTS.load(Ordering::Relaxed),
                    "cursor_changes":cursor_changes,"input_changes":input_changes,
                    "max_gap_ms":max_gap,"screens":screens,"done":done}),
            );
        }
        previous = desktop;
        if last_sample >= next_report || done {
            if unsafe { EnumWindows(Some(visit), 0) } == 0 {
                return Err(io::Error::last_os_error());
            }
            next_report = last_sample + Duration::from_secs(5);
        }
        if done {
            break;
        }
        screens.longest_gap_ms = max_gap;
        screens.sample();
        if unsafe { MsgWaitForMultipleObjects(0, null(), 0, 20, QS_ALLINPUT) } == WAIT_FAILED {
            return Err(io::Error::last_os_error());
        }
    }
    Ok(())
}
