//! Verify the retail SDL exports and their DYNAPI dispatch slots.
mod common;
use common::RetailImage;
use gatekit_candlekeep::{Result, Store};
use std::path::PathBuf;

fn main() -> Result<()> {
    let [database, sdl]: [PathBuf; 2] = std::env::args_os()
        .skip(1)
        .map(PathBuf::from)
        .collect::<Vec<_>>()
        .try_into()
        .map_err(|_| "usage: launch_window <database> <SDL2.dll>")?;
    let store = Store::open_read_only(&database)?;
    let mut image = RetailImage::open(&store, &sdl, "sdl")?;
    let exports = image.file.exports()?;
    let mut table = None;
    // Windows SDL 2.30.6 DYNAPI indices include the platform varargs entries.
    for (name, index) in [
        ("SDL_Quit", 21),
        ("SDL_PollEvent", 85),
        ("SDL_GetWindowWMInfo", 434),
        ("SDL_CreateWindow", 474),
        ("SDL_SetWindowPosition", 484),
        ("SDL_ShowWindow", 493),
        ("SDL_RaiseWindow", 495),
        ("SDL_SetWindowFullscreen", 499),
        ("SDL_DestroyWindow", 509),
    ] {
        let rva = image.rva(&format!("SDL2::{name}"), "function", Some(7))?;
        let slot = image.rva(&format!("SDL2::DynAPI::{name}"), "data", Some(8))?;
        let base = slot.checked_sub(index * 8).ok_or("Invalid slot")?;
        let code = image.file.read_rva(rva.into(), 7)?;
        let disp = i32::from_le_bytes(code[3..].try_into()?);
        if !exports
            .iter()
            .any(|e| e.forwarded.is_none() && e.rva == rva && e.names.iter().any(|s| s == name))
            || !code.starts_with(&[0x48, 0xff, 0x25])
            || (rva + 7).checked_add_signed(disp) != Some(slot)
            || *table.get_or_insert(base) != base
        {
            return Err(format!("Unexpected DYNAPI dispatch for {name}").into());
        }
        println!("{name} {rva:#x} -> {slot:#x} (slot {index} at {base:#x})");
    }
    Ok(())
}
