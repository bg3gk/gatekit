//! Embedded Windows x64 observer for Tadpole's local BG3 diagnostics.
#![cfg(feature = "gum")]
#[path = "../../src/dbi/channel.rs"]
mod channel;
mod coverage;
#[path = "../../src/native_sink.rs"]
mod native_sink;
#[path = "../../src/dbi/request.rs"]
mod request;
mod stalker;
use channel::Channel;
use request::DbiRequest;
use serde_json::{Value, json};
use std::{
    ffi::{CStr, c_char, c_void},
    ptr::null_mut,
    time::{Duration, Instant},
};
use windows_sys::Win32::{
    Foundation::*,
    System::{Diagnostics::Debug::FlushInstructionCache, Memory::*, Threading::*},
};
type Result<T> = std::result::Result<T, Box<dyn std::error::Error + Send + Sync>>;
fn error(s: impl Into<String>) -> Box<dyn std::error::Error + Send + Sync> {
    std::io::Error::other(s.into()).into()
}

#[link(name = "frida-gum", kind = "static")]
#[link(name = "advapi32")]
#[link(name = "ole32")]
#[link(name = "user32")]
#[link(name = "shell32")]
#[link(name = "dnsapi")]
#[link(name = "iphlpapi")]
#[link(name = "psapi")]
#[link(name = "shlwapi")]
#[link(name = "winmm")]
#[link(name = "ws2_32")]
unsafe extern "C" {
    fn gum_init_embedded();
    fn gum_deinit_embedded();
}

struct Code(*mut c_void);
impl Code {
    fn new(bytes: &[u8]) -> std::result::Result<Self, String> {
        unsafe {
            let p = VirtualAlloc(
                null_mut(),
                bytes.len(),
                MEM_COMMIT | MEM_RESERVE,
                PAGE_READWRITE,
            );
            if p.is_null() {
                return Err(std::io::Error::last_os_error().to_string());
            }
            let code = Self(p);
            std::ptr::copy_nonoverlapping(bytes.as_ptr(), p.cast(), bytes.len());
            let mut old = 0;
            if VirtualProtect(p, bytes.len(), PAGE_EXECUTE_READ, &mut old) == 0
                || FlushInstructionCache(GetCurrentProcess(), p, bytes.len()) == 0
            {
                return Err(std::io::Error::last_os_error().to_string());
            }
            Ok(code)
        }
    }
    fn ptr(&self) -> *mut c_void {
        self.0
    }
}
impl Drop for Code {
    fn drop(&mut self) {
        unsafe {
            VirtualFree(self.0, 0, MEM_RELEASE);
        }
    }
}
struct Output {
    channel: Channel,
    retained: bool,
}
impl Output {
    fn stopped(&self) -> bool {
        self.channel.stopped()
    }
    fn retain(&mut self) {
        self.retained = true
    }
    fn send(&mut self, payload: Value, bytes: &[u8]) -> std::result::Result<(), String> {
        let json = serde_json::to_vec(&payload).map_err(|e| e.to_string())?;
        let start = Instant::now();
        while !self.channel.push(&json, bytes).map_err(|e| e.to_string())? {
            if !bytes.is_empty() {
                self.channel.drop_batch();
                break;
            }
            if start.elapsed() > Duration::from_secs(2) {
                return Err("DBI host stopped reading".into());
            }
            std::thread::sleep(Duration::from_millis(1));
        }
        Ok(())
    }
}
fn observe(out: &mut Output) -> Result<()> {
    let (bytes, _) = out.channel.pop()?.ok_or("missing request")?;
    out.channel.ready(true);
    let (pid, created, r, scope): (u32, u64, DbiRequest, (u64, u64)) =
        serde_json::from_slice(&bytes)?;
    r.validate()?;
    unsafe {
        let mut start: FILETIME = std::mem::zeroed();
        let (mut exit, mut kernel, mut user) = (start, start, start);
        if pid != GetCurrentProcessId()
            || GetProcessTimes(
                GetCurrentProcess(),
                &mut start,
                &mut exit,
                &mut kernel,
                &mut user,
            ) == 0
            || created != ((start.dwHighDateTime as u64) << 32 | start.dwLowDateTime as u64)
        {
            return Err(error("DBI target changed"));
        }
    }
    // Different copies of the embedded DLL may be loaded at different bases.
    // The kernel object also excludes a second run after unsafe teardown.
    let name = std::ffi::CString::new(format!("Local\\Tadpole-observing-{pid}-{created}"))?;
    let lease = unsafe {
        use std::os::windows::io::{FromRawHandle, OwnedHandle};
        let handle = CreateMutexA(std::ptr::null(), 0, name.as_ptr().cast());
        if handle.is_null() {
            return Err(std::io::Error::last_os_error().into());
        }
        let existing = GetLastError() == ERROR_ALREADY_EXISTS;
        let lease = OwnedHandle::from_raw_handle(handle);
        if existing {
            return Err(error("DBI observation active or retained"));
        }
        lease
    };
    if out.stopped() {
        return Err(error("DBI cancelled before setup"));
    }
    if r.mode != "coverage"
        && let Some(name) = &r.module
    {
        out.send(json!({"kind":"scope","module":name,"base":format!("0x{:x}",scope.0),"size":scope.1-scope.0}),&[])?;
    }
    let lease = std::mem::ManuallyDrop::new(lease);
    unsafe { gum_init_embedded() }
    let result = if r.mode == "coverage" {
        coverage::run(&r, scope, out)
    } else {
        stalker::run(&r, scope, out)
    };
    if !out.retained {
        unsafe { gum_deinit_embedded() }
        drop(std::mem::ManuallyDrop::into_inner(lease));
    }
    result.map_err(error)
}

// Frida calls the entry on its worker and owns the library until return.
// Leave the library resident if Gum still owns a callback.
#[unsafe(no_mangle)]
unsafe extern "C" fn tadpole_observe(data: *const c_char, resident: *mut u32, _state: *mut c_void) {
    if data.is_null() || resident.is_null() {
        return;
    }
    let Some(raw) = unsafe { CStr::from_ptr(data) }
        .to_str()
        .ok()
        .and_then(|s| s.strip_prefix("Tadpole:"))
        .and_then(|s| s.parse::<u32>().ok())
    else {
        return;
    };
    let Ok(channel) = (unsafe { Channel::map(raw as usize as HANDLE) }) else {
        return;
    };
    let mut out = Output {
        channel,
        retained: false,
    };
    let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| observe(&mut out)));
    let failure = match result {
        Ok(Ok(())) => None,
        Ok(Err(e)) => Some(e.to_string()),
        Err(_) => {
            out.retain();
            Some("observer panic".into())
        }
    };
    if let Some(e) = failure {
        let _ = out.send(json!({"kind":"failure","error":e}), &[]);
    }
    if out.retained {
        unsafe { *resident = 1 }
    }
    out.channel.finish(out.retained);
}
