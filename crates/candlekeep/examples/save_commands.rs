//! Check which engine operations the UI commands and input actions share.
//! Reads local images only. Never issues a save or load.
mod common;
use common::RetailImage;
use gatekit_binary::pe::PeFile;
use gatekit_candlekeep::{Result, Store};
use std::{fs::File, io::BufReader, path::PathBuf};

fn expect(pe: &mut PeFile, at: u32, expected: &[u8]) -> Result<()> {
    if pe.read_rva(at.into(), expected.len())? != expected {
        return Err(format!("Unexpected bytes at RVA {at:#x}").into());
    }
    Ok(())
}

fn relative(pe: &mut PeFile, at: u32, opcode: &[u8]) -> Result<u32> {
    expect(pe, at, opcode)?;
    let operand = at + opcode.len() as u32;
    let bytes = pe.read_rva(operand.into(), 4)?;
    let displacement = i32::from_le_bytes(bytes.as_slice().try_into()?);
    (operand + 4)
        .checked_add_signed(displacement)
        .ok_or_else(|| format!("Invalid target at RVA {at:#x}").into())
}

fn verify(mut image: RetailImage<'_>) -> Result<()> {
    let manager = image.rva("ecl::SavegameManager::m_ptr", "global", None)?;
    let properties = image.rva("UI::QuickCommands::RegisterProperties", "function", None)?;
    let bindings = image.rva("UI::QuickCommands::BindHandlers", "function", None)?;
    let method = |name| image.rva(&format!("ecl::SavegameManager::{name}"), "function", None);
    let input = method("OnInputEvent")?;
    let save = method("QuickSave")?;
    let load = method("QuickLoad")?;
    let can_save = method("CanSave")?;
    let can_load = method("CanLoad")?;
    let request = method("SaveGame(name)")?;
    let try_load = method("TryLoad")?;
    let finish = method("ApplySaveResult")?;
    let protocol = image.rva("Client.SaveProtocol", "function", None)?;
    let submit = image.rva("UI::SaveGame::SubmitManualName", "function", None)?;
    let indexed = image.rva("UI::SaveGame::SubmitIndexedName", "function", None)?;
    let action = image.rva("UI::LoadGame::HandleDoLoad", "function", None)?;
    let check = image.rva("UI::LoadGame::CheckSelectedLoad", "function", None)?;
    let selected = image.rva("UI::LoadGame::TrySelectedSlot", "function", None)?;
    let pe = &mut image.file;
    for entry in [
        properties, bindings, input, save, load, can_save, can_load, request, try_load, finish,
        protocol, submit, indexed, action, check, selected,
    ] {
        if pe.function_at(entry.into())?.begin_rva != entry {
            return Err(format!("Missing entry at {entry:#x}").into());
        }
    }

    // The listener subtracts 0xb2, branches to load on zero and accepts
    // only a remainder of one for save. These are actions, not key codes.
    expect(
        pe,
        input + 0xf9,
        &[0x41, 0x8b, 0x12, 0x81, 0xea, 0xb2, 0, 0, 0],
    )?;
    if relative(pe, input + 0x102, &[0x0f, 0x84])? != input + 0x26d {
        return Err("Invalid quickload branch".into());
    }
    expect(pe, input + 0x108, &[0x83, 0xfa, 1, 0x0f, 0x85])?;
    for (i, name, branch, guard, action) in [
        (0, "QuickSaveCommand", 0x111, can_save, save),
        (1, "QuickLoadCommand", 0x26d, can_load, load),
    ] {
        let field = 0x580u32 + i * 8;
        let property = properties + 0xffa + i * 0x19;
        expect(pe, property, &[0x41, 0xb9])?;
        expect(pe, property + 2, &field.to_le_bytes())?;
        let label = relative(pe, property + 6, &[0x4c, 0x8d, 0x05])?;
        expect(pe, label, format!("{name}\0").as_bytes())?;

        // Trace the delegate to the same field as the named property.
        let bind = bindings + 0x252c + i * 0x5a;
        let handler = relative(pe, bind, &[0x48, 0x8d, 0x05])?;
        expect(pe, bind + 0x3a, &[0x48, 0x89, 0x83])?;
        expect(pe, bind + 0x3d, &field.to_le_bytes())?;
        let path = input + branch;
        expect(pe, path + 12, &[0x44, 0x38, 0x7d, 0xe4, 0x75])?;
        if pe.function_at(handler.into())?.begin_rva != handler
            || relative(pe, handler + 0x13, &[0x48, 0x8b, 0x0d])? != manager
            || relative(pe, handler + 0x1f, &[0xe8])? != action
            || relative(pe, path + 7, &[0xe8])? != guard
            || relative(pe, path + 0x19, &[0xe8])? != action
        {
            return Err(format!("Unconfirmed command path for {name}").into());
        }
    }
    let prefix = relative(pe, save + 0xff, &[0x48, 0x8d, 0x15])?;
    expect(pe, prefix, b"QuickSave_\0")?;
    expect(pe, save + 0x1a9, &[0x41, 0xb1, 1])?;
    // The TryLoad call is in a separate unwind range of QuickLoad.
    if relative(pe, save + 0x1b6, &[0xe8])? != request
        || relative(pe, request + 0x60, &[0xe8])? != can_save
        || relative(pe, load + 0x1fe, &[0xe8])? != try_load
    {
        return Err("Unexpected save or load destination".into());
    }
    // Both manual paths zero the type argument. A menu request alone
    // says nothing about acceptance or the identity of the resulting LSV.
    for (caller, clear, call) in [(submit, 0x24b, 0x259), (indexed, 0x2ad, 0x2ba)] {
        expect(pe, caller + clear, &[0x45, 0x33, 0xc9])?;
        if relative(pe, caller + call, &[0xe8])? != request {
            return Err("Unexpected manual save destination".into());
        }
    }
    // The PE splits the request builder after its guard. Follow R9B
    // through R14B into the outgoing message, separate from client 0x9d.
    expect(pe, request + 0x19, &[0x45, 0x0f, 0xb6, 0xf1])?;
    expect(pe, request + 0xc7, &[0xba, 0xb5, 0, 0, 0])?;
    expect(pe, request + 0x117, &[0xc7, 0x40, 0x28, 3, 0, 0, 0])?;
    expect(pe, request + 0x149, &[0x44, 0x88, 0x76, 0x60])?;
    for (caller, offset, target) in [
        (action, 0x2f5, check),
        (check, 0x48b, selected),
        (selected, 0x12f, try_load),
        (protocol, 0x102, finish),
    ] {
        if relative(pe, caller + offset, &[0xe8])? != target {
            return Err(format!("Unexpected call at {:#x}", caller + offset).into());
        }
    }
    // Load stage 3 sets a flag unconditionally. Save stage 3 copies
    // the result from the slot record instead. Neither implies Running.
    expect(pe, protocol + 0x5a, &[0x41, 0x80, 0x79, 0x28, 0])?;
    expect(
        pe,
        protocol + 0x68,
        &[0x41, 0x83, 0x79, 0x2c, 3, 0x74, 0x41],
    )?;
    for (at, field, value) in [
        (0x6f, 0xfd, 0),
        (0x76, 0xf8, 1),
        (0xb0, 0xfd, 1),
        (0xb7, 0xf8, 0),
    ] {
        expect(pe, protocol + at, &[0xc6, 0x80, field, 0, 0, 0, value])?;
    }
    expect(pe, finish + 0x13c, &[0x0f, 0xb6, 0xbd, 0x20, 1, 0, 0])?;
    expect(pe, finish + 0x1ca, &[0x41, 0x88, 0xbd, 0xfd, 0, 0, 0])?;
    expect(pe, finish + 0x1d1, &[0x41, 0xc6, 0x85, 0xf9, 0, 0, 0, 0])?;
    Ok(())
}

fn main() -> Result<()> {
    let [catalog, bin]: [PathBuf; 2] = std::env::args_os()
        .skip(1)
        .map(PathBuf::from)
        .collect::<Vec<_>>()
        .try_into()
        .map_err(|_| "usage: save_commands <portable catalog> <bin directory>")?;
    let store = Store::from_portable(BufReader::new(File::open(catalog)?))?;
    for (file, renderer) in [("bg3_dx11.exe", "dx11"), ("bg3.exe", "vulkan")] {
        verify(RetailImage::open(&store, &bin.join(file), renderer)?)?;
        println!("{renderer} verified manual and quick request paths and protocol instructions");
    }
    Ok(())
}
