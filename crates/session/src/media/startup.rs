//! Early client choices on Steam 27290467. Only the initial EocClient::Load
//! call sites change. Menu returns, new games and in-session movies stay stock.
use crate::{Plan, fail};
use std::io;
use std::{
    ffi::{CString, c_void},
    ptr,
    sync::OnceLock,
};
use windows_sys::Win32::System::{
    Diagnostics::Debug::FlushInstructionCache,
    LibraryLoader::GetModuleHandleW,
    Memory::{PAGE_EXECUTE_READWRITE, VirtualProtect},
    Threading::GetCurrentProcess,
};

struct Client {
    movie: usize,
    splash: usize,
    empty: usize,
    choice: usize,
    resume: usize,
    save_slot: usize,
    start_game: usize,
}

fn client(name: &str) -> io::Result<Client> {
    match name {
        "bg3_dx11.exe" => Ok(Client {
            movie: 0x5e7c7b,
            splash: 0x5eee3b0,
            empty: 0x529f6c0,
            choice: 0x5e7ceb,
            resume: 0x5e7f27,
            save_slot: 0x54a47b0,
            start_game: 0x5cd610,
        }),
        "bg3.exe" => Ok(Client {
            movie: 0x5e8beb,
            splash: 0x6177630,
            empty: 0x52b3b60,
            choice: 0x5e8c5b,
            resume: 0x5e8ef2,
            save_slot: 0x54b93f0,
            start_game: 0x5ce580,
        }),
        _ => Err(fail("Unsupported startup image")),
    }
}

static SLOT: OnceLock<CString> = OnceLock::new();

// Win64 passes the two 16-byte StringViews indirectly. The slot's backing
// storage lives until process exit, including the async server handshake.
#[repr(C, align(16))]
struct View {
    data: *const u8,
    len: u32,
    reserved: u32,
}

unsafe extern "system" fn start_save(client: *const u8) {
    let Some(slot) = SLOT.get() else { return };
    // Same Eoc receiver as the test-level start. Use the overload, action
    // and null settings from SavegameManager's local-server save path.
    type Start =
        unsafe extern "system" fn(*mut c_void, bool, u8, &View, *const c_void, &View) -> bool;
    unsafe {
        let eoc = client.add(0x88).cast::<*mut c_void>().read();
        let table = eoc.cast::<*const u8>().read();
        let start = table.add(0x98).cast::<Start>().read();
        let name = View {
            data: slot.as_ptr().cast(),
            len: slot.as_bytes().len() as u32,
            reserved: 0,
        };
        let empty = View {
            data: ptr::null(),
            len: 0,
            reserved: 0,
        };
        start(eoc, false, 3, &name, ptr::null(), &empty);
    }
}

// At the command-line choice RSI holds the client, the test-level vector
// is empty and the caller already reserved ABI shadow space. Rejoin at the
// common vector cleanup, after both the level and menu branches.
fn direct(site: &Client) -> [u8; 20] {
    let mut bytes = [0u8; 20];
    bytes[..5].copy_from_slice(&[0x48, 0x89, 0xf1, 0x48, 0xb8]);
    bytes[5..13].copy_from_slice(&(start_save as *const () as usize).to_le_bytes());
    bytes[13..16].copy_from_slice(&[0xff, 0xd0, 0xe9]);
    bytes[16..].copy_from_slice(&((site.resume - site.choice - 20) as i32).to_le_bytes());
    bytes
}

const CHOICE: [u8; 20] = [
    0x48, 0x85, 0xdb, 0x0f, 0x84, 0x09, 0x01, 0, 0, 0x0f, 0x57, 0xc0, 0x0f, 0x11, 0x45, 0xa8, 0x44,
    0x89, 0x6d, 0xb8,
];

fn playlist(at: usize, name: usize) -> [u8; 7] {
    let mut bytes = [0x48, 0x8d, 0x15, 0, 0, 0, 0];
    bytes[3..].copy_from_slice(&((name - at - 7) as i32).to_le_bytes());
    bytes
}

/// # Safety
/// Call once from SDL initialization after Plan::read verified this process,
/// before BG3 starts its client. The table must be the writable SDL v1
/// table supplied to SDL_DYNAPI_entry, with its original byte count.
pub unsafe fn configure_startup(plan: &Plan, table: *mut usize, bytes: u32) -> io::Result<()> {
    let request = &plan.startup;
    // Never touch reference-only engine offsets or an unknown SDL table.
    if plan.runtime_build().is_none() {
        if request.skip_intro || request.save.is_some() {
            return Err(fail("Startup patches require a verified BG3 renderer"));
        }
        if crate::digest(&plan.exe.with_file_name("SDL2.dll"))? != crate::SDL_HASH {
            if request.hidden || request.inactive {
                return Err(fail("Concealment requires a verified SDL library"));
            }
            return Ok(());
        }
    }
    #[cfg(feature = "private-sdl-pointer")]
    if request.inactive {
        unsafe { crate::window::inactive_pointer(table, bytes)? };
    }
    if !request.inactive {
        unsafe {
            crate::conceal(table, bytes, request.hidden)?;
        }
    }
    if !request.skip_intro && request.save.is_none() {
        return Ok(());
    }
    let site = client(
        plan.exe
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or_default(),
    )?;
    let image = unsafe { GetModuleHandleW(ptr::null()) }.cast::<u8>();
    if image.is_null() {
        return Err(io::Error::last_os_error());
    }
    unsafe {
        let movie = image.add(site.movie);
        let choice = image.add(site.choice);
        if request.skip_intro
            && (movie.cast::<[u8; 7]>().read() != playlist(site.movie, site.splash)
                || image.add(site.empty).cast::<u32>().read() != u32::MAX)
        {
            return Err(fail("Unexpected BG3 startup playlist"));
        }
        if let Some(name) = &request.save {
            gatekit_packages::path::component(name)?;
            if choice.cast::<[u8; 20]>().read() != CHOICE
                || image.add(site.save_slot).cast::<*mut u8>().read() != image.add(site.start_game)
            {
                return Err(fail("BG3 startup selection changed"));
            }
            SLOT.set(CString::new(name.as_bytes()).map_err(io::Error::other)?)
                .map_err(|_| fail("Save already selected"))?;
        }
        let len = site.choice + CHOICE.len() - site.movie;
        let mut previous = 0;
        if VirtualProtect(movie.cast(), len, PAGE_EXECUTE_READWRITE, &mut previous) == 0 {
            return Err(io::Error::last_os_error());
        }
        if request.skip_intro {
            // MakeSimple takes an invalid FixedString as an empty playlist.
            movie
                .cast::<[u8; 7]>()
                .write(playlist(site.movie, site.empty));
        }
        if request.save.is_some() {
            choice.cast::<[u8; 20]>().write(direct(&site));
        }
        let mut old = 0;
        if VirtualProtect(movie.cast(), len, previous, &mut old) == 0
            || FlushInstructionCache(GetCurrentProcess(), movie.cast(), len) == 0
        {
            return Err(io::Error::last_os_error());
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn verified_startup_choices_rejoin_cleanup_and_only_change_the_first_playlist() {
        assert!(client("unknown.exe").is_err());
        for exe in ["bg3.exe", "bg3_dx11.exe"] {
            let site = client(exe).unwrap();
            let branch = direct(&site);
            let rel = i32::from_le_bytes(branch[16..].try_into().unwrap());
            assert_eq!(site.choice + CHOICE.len() + rel as usize, site.resume);
            assert_eq!(site.movie >> 12, (site.choice + CHOICE.len() - 1) >> 12);
            for name in [site.splash, site.empty] {
                let load = playlist(site.movie, name);
                let rel = i32::from_le_bytes(load[3..].try_into().unwrap());
                assert_eq!(site.movie + load.len() + rel as usize, name);
            }
        }
    }
}
