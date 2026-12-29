//! Observe the primary Explorer taskbar. Query UI Automation off the
//! WinEvent thread so that an unresponsive provider cannot stall the hooks.
use super::log;
use serde::Serialize;
use serde_json::json;
use std::{
    thread,
    time::{Duration, Instant},
};
use windows::{
    Win32::{
        System::Com::*,
        UI::{Accessibility::*, WindowsAndMessaging::FindWindowW},
    },
    core::{Result, w},
};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    ALTTABINFO, GetAltTabInfoW, GetForegroundWindow,
};

#[derive(Serialize, Default, PartialEq)]
struct Taskbar {
    buttons: usize,
    game_pids: Vec<u32>,
    game_by_name_only: usize,
}

fn group_pid(id: &str) -> Option<u32> {
    let (_, suffix) = id.split_once("GateKit.BG3.Session")?;
    suffix
        .split(|c: char| !c.is_ascii_digit())
        .next()?
        .parse()
        .ok()
}

// A title is a lead only. It cannot distinguish profiles reliably.
fn game_name(name: &str) -> bool {
    let name = name.to_lowercase();
    name.contains("baldur") || name.contains("bg 3 * ")
}

// Query an already open switcher only. A closed or unsupported switcher
// must not look like an empty Alt+Tab list.
fn switcher() -> Option<serde_json::Value> {
    let mut info = ALTTABINFO {
        cbSize: size_of::<ALTTABINFO>() as u32,
        ..Default::default()
    };
    let hwnd = unsafe { GetForegroundWindow() };
    if hwnd.is_null()
        || unsafe { GetAltTabInfoW(hwnd, -1, &mut info, std::ptr::null_mut(), 0) } == 0
    {
        return None;
    }
    let count = info.cItems;
    let mut matched = 0;
    if !(1..=1024).contains(&count) {
        return None;
    }
    for i in 0..count {
        let mut title = [0u16; 1024];
        if unsafe { GetAltTabInfoW(hwnd, i, &mut info, title.as_mut_ptr(), title.len() as u32) }
            == 0
            || info.cItems != count
        {
            return None;
        }
        let end = title.iter().position(|n| *n == 0)?;
        matched += usize::from(game_name(&String::from_utf16_lossy(&title[..end])));
    }
    Some(json!({"items":count,"game_by_name_only":matched}))
}

fn snapshot(api: &IUIAutomation) -> Result<Taskbar> {
    unsafe {
        let hwnd = FindWindowW(w!("Shell_TrayWnd"), None)?;
        // On Windows 11 the tray's own automation tree may omit XAML buttons.
        let bridge = windows::Win32::UI::WindowsAndMessaging::FindWindowExW(
            Some(hwnd),
            None,
            w!("Windows.UI.Composition.DesktopWindowContentBridge"),
            None,
        )?;
        let tray = api.ElementFromHandle(bridge)?;
        let cache = api.CreateCacheRequest()?;
        for property in [
            UIA_ClassNamePropertyId,
            UIA_AutomationIdPropertyId,
            UIA_NamePropertyId,
        ] {
            cache.AddProperty(property)?;
        }
        let items =
            tray.FindAllBuildCache(TreeScope_Descendants, &api.CreateTrueCondition()?, &cache)?;
        let mut sample = Taskbar::default();
        for i in 0..items.Length()? {
            let elem = items.GetElement(i)?;
            let class = elem.CachedClassName()?.to_string();
            if class != "Taskbar.TaskListButtonAutomationPeer" {
                continue;
            }
            sample.buttons += 1;
            let id = elem.CachedAutomationId()?.to_string();
            if let Some(pid) = group_pid(&id) {
                sample.game_pids.push(pid);
            } else if game_name(&elem.CachedName()?.to_string()) {
                sample.game_by_name_only += 1;
            }
        }
        Ok(sample)
    }
}

pub(super) fn start() {
    thread::spawn(|| unsafe {
        let init = CoInitializeEx(None, COINIT_MULTITHREADED)
            .ok()
            .and_then(|_| {
                CoCreateInstance::<_, IUIAutomation>(&CUIAutomation8, None, CLSCTX_INPROC_SERVER)
            });
        let api = match init {
            Ok(api) => api,
            Err(err) => {
                log(json!({"taskbar_error":err.code().0}));
                return;
            }
        };
        let mut last = None;
        let mut last_switcher = None;
        let mut previous = Instant::now();
        let mut max_gap = 0;
        let mut samples = 0;
        loop {
            let sample = snapshot(&api).map_err(|e| e.code().0);
            let alt_tab = switcher();
            max_gap = max_gap.max(previous.elapsed().as_millis());
            previous = Instant::now();
            samples += 1;
            if last.as_ref() != Some(&sample) || last_switcher != alt_tab || samples % 20 == 0 {
                log(
                    json!({"taskbar":sample,"alt_tab":alt_tab,"samples":samples,"max_gap_ms":max_gap}),
                );
                last = Some(sample);
                last_switcher = alt_tab;
            }
            thread::sleep(Duration::from_millis(250));
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn window_group() {
        assert_eq!(group_pid("Appid: GateKit.BG3.Session123"), Some(123));
        assert_eq!(group_pid("GateKit.BG3.Session456"), Some(456));
        assert_eq!(group_pid("GateKit.BG3.Session"), None);
        assert_eq!(group_pid("GateKit.BG3"), None);
    }
    #[test]
    fn title_fallback() {
        assert!(game_name("Baldur’s Gate 3"));
        assert!(game_name("BG 3 * Sample * Vulkan"));
        assert!(!game_name("GateKit Manager"));
    }
}
