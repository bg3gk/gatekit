//! SDL media adapter for private BG3 views across volumes. No mod entry points.
//! Start at [`SDL_DYNAPI_entry`]. It reads the process-bound media plan
//! and delegates archive binding and startup configuration to gatekit_session::media.
use gatekit_session::{Plan, Ready, media, publication};
use std::{io, path::Path, sync::OnceLock};
use windows_sys::Win32::System::LibraryLoader::*;

unsafe fn bind(table: *mut usize, bytes: u32) -> io::Result<()> {
    let plan = Plan::read_media()?;
    let mut args = std::env::args_os();
    let media = args
        .find(|arg| arg == "-mediaPath")
        .and_then(|_| args.next())
        .ok_or_else(|| io::Error::other("Missing private media path"))?;
    // The plan is bound to this process and the controller pins the game files.
    let result = unsafe {
        media::bind_archives(&plan, Path::new(&media))
            .and_then(|_| media::configure_startup(&plan, table, bytes))
    };
    publication::write_json(
        &plan.report(),
        &Ready {
            achievements_status: "Controlled by BG3 and external loaders".into(),
            session: plan.session.clone(),
            pid: std::process::id(),
            loaded: vec![],
            sha256: vec![],
            errors: vec![],
            startup_error: result.as_ref().err().map(ToString::to_string),
            sdl_entry_unix_us: std::time::UNIX_EPOCH
                .elapsed()
                .unwrap_or_default()
                .as_micros() as u64,
            first_poll_unix_us: 0,
        },
    )?;
    result
}

/// Initialize the SDL dispatch table and bind the private view once.
/// Returns zero on success or -1 on invalid input, loader or binding failure.
///
/// # Safety
/// SDL 2.30.6 supplies its writable function table and its byte length.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn SDL_DYNAPI_entry(version: u32, table: *mut usize, bytes: u32) -> i32 {
    static BOUND: OnceLock<bool> = OnceLock::new();
    if version != 1 || table.is_null() || bytes == 0 {
        return -1;
    }
    unsafe {
        let lib = GetModuleHandleW(windows_sys::core::w!("SDL2.dll"));
        if lib.is_null() {
            return -1;
        }
        let Some(entry) = GetProcAddress(lib, c"SDL_DYNAPI_entry".as_ptr().cast()) else {
            return -1;
        };
        let init: unsafe extern "C" fn(u32, *mut usize, u32) -> i32 = std::mem::transmute(entry);
        if init(version, table, bytes) != 0 {
            return -1;
        }
    }
    if *BOUND.get_or_init(|| unsafe { bind(table, bytes).is_ok() }) {
        0
    } else {
        -1
    }
}
