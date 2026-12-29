use super::*;
#[path = "mixed.rs"]
mod mixed;
use gatekit_game::{digest, player::SDL_HASH, profile, validate_private_handle};
use std::{
    env,
    ffi::{CStr, c_char},
    fs::File,
    io,
    os::windows::fs::OpenOptionsExt,
    path::PathBuf,
};
use windows_sys::Win32::{
    Storage::FileSystem::{FILE_FLAG_OPEN_REPARSE_POINT, FILE_SHARE_READ},
    System::LibraryLoader::{GetModuleHandleW, GetProcAddress},
};

#[test]
#[ignore = "requires a detached copy of the verified stock SDL2.dll in GATEKIT_STOCK_SDL"]
fn stock_joystick_capability() -> io::Result<()> {
    stock(false)
}

#[test]
#[ignore = "requires a detached copy of the verified stock SDL2.dll in GATEKIT_STOCK_SDL"]
fn stock_mixed_controllers() -> io::Result<()> {
    stock(true)
}

fn stock(mixed: bool) -> io::Result<()> {
    // SDL and the dispatch table have process lifetimes. Keep them out of
    // parallel Host fixtures, which must see the uninitialized provider.
    let test = std::thread::current().name().unwrap().to_owned();
    if !env::args().any(|arg| arg == test) {
        let result = std::process::Command::new(env::current_exe()?)
            .args(["--ignored", "--exact", &test, "--nocapture"])
            .status()?;
        assert!(result.success(), "{result}");
        return Ok(());
    }
    let path = profile::resolve(&PathBuf::from(
        env::var_os("GATEKIT_STOCK_SDL").expect("Specify a stock SDL2.dll copy"),
    ))?;
    assert_eq!(path.file_name().unwrap(), "SDL2.dll");
    assert!(env::var_os("SDL_DYNAMIC_API").is_none());
    assert!(env::var_os("GATEKIT_PLAN").is_none());
    let pin = File::options()
        .read(true)
        .share_mode(FILE_SHARE_READ)
        .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT)
        .open(&path)?;
    validate_private_handle(&pin, &path)?;
    assert_eq!(digest(&path)?, SDL_HASH);
    assert!(unsafe { GetModuleHandleW(windows_sys::core::w!("SDL2.dll")) }.is_null());
    let library = crate::player::load_library(&path)?;
    macro_rules! api {
        ($name:literal, $ty:ty) => {
            std::mem::transmute::<unsafe extern "system" fn() -> isize, $ty>(
                GetProcAddress(library, $name.as_ptr().cast())
                    .ok_or_else(io::Error::last_os_error)?,
            )
        };
    }
    // The fixture owns the SDL subsystem in this standalone process.
    unsafe {
        let init = api!(c"SDL_Init", unsafe extern "C" fn(u32) -> i32);
        let quit = api!(c"SDL_Quit", unsafe extern "C" fn());
        let count = api!(c"SDL_NumJoysticks", unsafe extern "C" fn() -> i32);
        let attach = api!(
            c"SDL_JoystickAttachVirtual",
            unsafe extern "C" fn(i32, i32, i32, i32) -> i32
        );
        let detach = api!(
            c"SDL_JoystickDetachVirtual",
            unsafe extern "C" fn(i32) -> i32
        );
        let error = api!(c"SDL_GetError", unsafe extern "C" fn() -> *const c_char);
        let entry = api!(
            c"SDL_DYNAPI_entry",
            unsafe extern "C" fn(u32, *mut usize, u32) -> i32
        );
        assert_eq!(init(0x2000), 0);
        // The console can observe the game's text session without starting
        // or stopping one, even when the video subsystem is absent.
        let active = api!(c"SDL_IsTextInputActive", unsafe extern "C" fn() -> i32);
        let text_was_active = active();
        assert_eq!(
            crate::player::virtual_input::sdl::text_active(),
            text_was_active != 0
        );
        assert_eq!(active(), text_was_active);
        let before = count();
        let device = attach(1, 6, 21, 0);
        let message = CStr::from_ptr(error()).to_string_lossy().into_owned();
        if device >= 0 {
            assert_eq!(detach(device), 0);
        }
        let after = count();
        println!(
            "SDL {SDL_HASH}: count={before} attach={device} message={message:?} remaining={after}"
        );
        assert_eq!(device, -1);
        assert_eq!(message, "SDL not built with virtual-joystick support");
        assert_eq!(before, after);
        let mut table = [0usize; 844];
        let bytes = size_of_val(&table) as u32;
        assert_eq!(entry(1, table.as_mut_ptr(), bytes), 0);
        if mixed {
            mixed::provide(&mut table);
        }
        let original = table;
        assert!(install(table.as_mut_ptr(), bytes - 8).is_err());
        assert_eq!(table, original);
        install(table.as_mut_ptr(), bytes).unwrap();
        let covered: std::collections::BTreeSet<_> =
            dispatch::SIGNATURES.iter().map(|r| r.0).collect();
        for i in 0..844 {
            assert_eq!(table[i] != original[i], covered.contains(&i), "slot {i}");
        }
        assert_ne!(table[158], original[158]);
        if mixed {
            let peep = api!(
                c"SDL_PeepEvents",
                unsafe extern "C" fn(*mut u8, i32, i32, u32, u32) -> i32
            );
            mixed::exercise(&table, |event| {
                // SDL_ADDEVENT bypasses the physical driver and event
                // filters. Feed the dequeued record to Host's poll handler.
                let mut record = [0u64; 7];
                let data = record.as_mut_ptr().cast::<u8>();
                std::ptr::copy_nonoverlapping(event.0.as_ptr(), data, 56);
                assert_eq!(peep(data, 1, 0, 0, 0), 1);
                record.fill(0);
                let kind = word(event, 0) as u32;
                assert_eq!(peep(data, 1, 2, kind, kind), 1);
                std::ptr::copy_nonoverlapping(data, event.0.as_mut_ptr(), 56);
            });
        } else if before == 0 {
            run_devices(&table, &original);
        } else {
            super::attach(0).unwrap();
            super::detach(0).unwrap();
        }
        assert_eq!(count(), before);
        quit();
        assert!(super::attach(0).is_err());
    }
    Ok(())
}

fn word(e: &Event, at: usize) -> i32 {
    i32::from_ne_bytes(e.0[at..at + 4].try_into().unwrap())
}
fn events(stream: &mut Stream) -> Vec<(i32, i32)> {
    stream
        .events
        .drain(..)
        .map(|e| (word(&e, 0), word(&e, 8)))
        .collect()
}
fn dequeued(stream: &mut Stream) -> Vec<(i32, i32)> {
    std::iter::from_fn(|| pop(stream))
        .map(|e| (word(&e, 0), word(&e, 8)))
        .collect()
}

// Only the private copy of the public table carries the Host callbacks.
// Calls made inside SDL use its stock implementation throughout.
unsafe fn run_devices(table: &[usize; 844], stock: &[usize; 844]) {
    type Handle = *mut std::ffi::c_void;
    macro_rules! entry {
        ($slot:literal, ($($ty:ty),*) -> $ret:ty) => {
            std::mem::transmute::<usize,unsafe extern "C" fn($($ty),*) -> $ret>(table[$slot])
        };
    }
    unsafe {
        let count = entry!(158, () -> i32);
        let native_count = std::mem::transmute::<usize, unsafe extern "C" fn() -> i32>(stock[158]);
        let native_lookup =
            std::mem::transmute::<usize, unsafe extern "C" fn(i32) -> Handle>(stock[551]);
        let native_update = std::mem::transmute::<usize, unsafe extern "C" fn()>(stock[108]);
        let open = entry!(103, (i32) -> Handle);
        let joystick = entry!(106, (Handle) -> Handle);
        let player = entry!(653, (Handle) -> i32);
        let instance = entry!(167, (Handle) -> i32);
        let by_id = entry!(551, (i32) -> Handle);
        let index = entry!(583, (i32) -> i32);
        let attached = entry!(105, (Handle) -> i32);
        let close = entry!(117, (Handle) -> ());
        let axis = entry!(112, (Handle, i32) -> i16);
        let raw = entry!(174, (Handle, i32) -> i16);
        let button = entry!(116, (Handle, i32) -> u8);
        let rumble = entry!(632, (Handle, u16, u16, u32) -> i32);
        let haptic = entry!(130, (Handle) -> Handle);
        let mut stream = Stream::default();
        let mut frame = VirtualFrame::default();
        frame.buttons.insert(Button::Gamepad(6));
        frame.axes.insert(Axis::RightTrigger, 32767);
        assert_eq!(count(), 0);
        assert!(attach(2).is_err());
        attach(0).unwrap();
        assert!(attach(0).is_err());
        attach(1).unwrap();
        assert_eq!(count(), 0);
        drain(&mut stream, 10);
        assert_eq!(
            dequeued(&mut stream),
            [(0x653, 0), (0x605, 0), (0x653, 1), (0x605, 1)]
        );
        assert_eq!(count(), 2);
        assert!(publish(0, &frame).is_err());
        let a = open(0);
        let b = open(1);
        assert!(!a.is_null() && !b.is_null() && a != b);
        let aid = instance(joystick(a));
        let bid = instance(joystick(b));
        assert_eq!((index(0), index(1)), (aid, bid));
        assert_eq!((player(joystick(a)), player(joystick(b))), (0, 1));
        assert_eq!((by_id(aid), by_id(bid)), (a, b));
        native_update();
        assert_eq!(native_count(), 0);
        assert!(native_lookup(aid).is_null() && native_lookup(bid).is_null());
        assert_eq!((by_id(aid), by_id(bid)), (a, b));
        assert!(open(-1).is_null());
        assert_eq!(status(0)["opened"], true);
        assert_eq!(attached(joystick(a)), 0);
        assert!(haptic(joystick(b)).is_null());
        assert_eq!(rumble(a, 1, 1, 1), -1);
        assert_eq!(raw(joystick(b), 5), i16::MIN);
        assert_eq!(open(0), a);
        close(a);
        assert_eq!(attached(a), 1);
        publish(1, &frame).unwrap();
        assert_eq!(button(b, 6), 0);
        drain(&mut stream, 11);
        assert_eq!(button(b, 6), 1);
        assert_eq!(button(a, 6), 0);
        native_update();
        assert_eq!(button(b, 6), 1);
        assert_eq!((axis(b, 5), raw(joystick(b), 5)), (32767, 32767));
        assert_eq!(
            events(&mut stream),
            [(0x650, bid), (0x600, bid), (0x651, bid), (0x603, bid)]
        );
        drain(&mut stream, 12);
        assert!(stream.events.is_empty());
        detach(0).unwrap();
        drain(&mut stream, 13);
        assert_eq!(events(&mut stream), [(0x654, aid), (0x606, aid)]);
        assert_eq!(count(), 1);
        assert_eq!(index(0), bid);
        assert_eq!(attached(a), 0);
        assert!(joystick(a).is_null());
        attach(0).unwrap();
        drain(&mut stream, 14);
        let c = open(1);
        assert_ne!(c, a);
        assert_ne!(instance(joystick(c)), aid);
        close(a);
        assert_eq!(attached(c), 1);
        assert_eq!(button(b, 6), 1);
        // An add retired before dequeue cannot alias the next device.
        disconnect();
        drain(&mut stream, 15);
        let remaining = dequeued(&mut stream);
        assert!(!remaining.iter().any(|(kind, _)| *kind == 0x653));
        assert!(remaining.contains(&(0x652, bid)));
        assert!(remaining.contains(&(0x654, bid)));
        assert_eq!(button(b, 6), 0);
        close(c);
        close(b);
        assert_eq!(count(), 0);
        println!("Validated players 0,1, reindex, reattach, neutral state and handle retirement");
    }
}

#[test]
fn simulated_controllers_release_only_their_own_held_inputs() {
    let mut pads = Devices::default();
    let mut stream = Stream::default();
    let mut frame = VirtualFrame::default();
    frame.axes.insert(Axis::LeftY, -32767);
    frame.axes.insert(Axis::RightTrigger, 32767);
    frame.buttons.insert(Button::Gamepad(0));
    let mut ids = vec![];
    for player in 0..2 {
        pads.attach(player).unwrap();
        let pad = pads.live.last_mut().unwrap();
        pad.next = Sample::read(&frame).unwrap();
        ids.push(pad.instance());
    }
    pads.drain(&mut stream, 1);
    let events_down = events(&mut stream);
    for &id in &ids {
        assert!(events_down.contains(&(0x651, id)));
    }
    pads.drain(&mut stream, 2);
    assert!(stream.events.is_empty());
    pads.detach(0).unwrap();
    pads.drain(&mut stream, 3);
    let released = events(&mut stream);
    assert!(released.iter().all(|(_, id)| *id == ids[0]));
    assert!(released.contains(&(0x652, ids[0])));
    assert_eq!(released.last(), Some(&(0x606, ids[0])));
    let remaining = &pads.live[0];
    assert_eq!(remaining.instance(), ids[1]);
    assert_eq!(remaining.current.buttons[0], 1);
    assert_eq!(remaining.current.joystick_axis(1), -32767);
    pads.disconnect();
    pads.drain(&mut stream, 4);
    assert_eq!(
        events(&mut stream),
        released
            .iter()
            .map(|(kind, _)| (*kind, ids[1]))
            .collect::<Vec<_>>()
    );
    assert!(pads.live.is_empty() && pads.retiring.is_empty());
}

#[test]
fn coalesced_lifetimes_and_invalid_controls() {
    let mut pads = Devices::default();
    let mut stream = Stream::default();
    pads.attach(1).unwrap();
    pads.detach(1).unwrap();
    pads.drain(&mut stream, 0);
    assert!(stream.events.is_empty());
    pads.next_serial = HANDLES.len();
    assert!(pads.attach(0).is_err());
    let mut bad = VirtualFrame::default();
    bad.buttons.insert(Button::Gamepad(21));
    assert!(Sample::read(&bad).is_err());
    bad.buttons.clear();
    bad.axes.insert(Axis::RightTrigger, -1);
    assert!(Sample::read(&bad).is_err());
    let mut all = VirtualFrame::default();
    all.buttons.extend((0..21).map(Button::Gamepad));
    all.axes
        .extend(AXES.into_iter().zip([-32767, 32767, 1, -2, 0, 32767]));
    let sample = Sample::read(&all).unwrap();
    assert_eq!(sample.buttons, [1; BUTTONS]);
    assert_eq!(sample.axes, [-32767, 32767, 1, -2, 0, 32767]);
    assert_eq!(
        (sample.joystick_axis(4), sample.joystick_axis(5)),
        (i16::MIN, i16::MAX)
    );
}

fn abi_type(name: &str) -> &'static str {
    match name.trim() {
        "int"
        | "SDL_bool"
        | "SDL_JoystickID"
        | "SDL_GameControllerType"
        | "SDL_GameControllerAxis"
        | "SDL_GameControllerButton"
        | "SDL_JoystickType"
        | "SDL_JoystickPowerLevel"
        | "SDL_SensorType" => "i32",
        "SDL_GameControllerButtonBind" => "Binding",
        "SDL_JoystickGUID" => "Guid",
        "SDL_Joystick*"
        | "SDL_Joystick *"
        | "SDL_GameController*"
        | "SDL_GameController *"
        | "SDL_Haptic*" => "Handle",
        "const char*" => "Text",
        "char*" => "*mut c_char",
        "void" => "()",
        "float" => "f32",
        "float *" => "*mut f32",
        "Uint8 *" => "*mut u8",
        "Uint64 *" => "*mut u64",
        "Sint16 *" => "*mut i16",
        "int *" => "*mut i32",
        "const void *" => "*const c_void",
        "Uint64" => "u64",
        "Uint32" => "u32",
        "Uint16" => "u16",
        "Sint16" => "i16",
        "Uint8" => "u8",
        other => panic!("Unknown SDL ABI type {other}"),
    }
}

#[test]
#[ignore = "set GATEKIT_SDL_PROCS to the unmodified release-2.30.6 SDL_dynapi_procs.h"]
fn all_stock_handle_apis_have_matching_guards() -> io::Result<()> {
    use std::collections::BTreeSet;
    let path = PathBuf::from(env::var_os("GATEKIT_SDL_PROCS").expect("Specify SDL_dynapi_procs.h"));
    assert_eq!(
        digest(&path)?,
        "b62e701d15d3f26760ce27015a2a8aaa3cf38424b9235b4a23b742063710893c"
    );
    let header = std::fs::read_to_string(path)?;
    let mut visible = true;
    let mut taken = false;
    let mut rows = vec![];
    // The pinned header has no nested conditionals. Use Windows stdio
    // and the entire v1 table, including the leading varargs entries.
    for line in header.lines() {
        if line.starts_with("#if") {
            visible = line.contains("__WIN32__")
                || line.starts_with("#ifndef ")
                || line == "#ifdef HAVE_STDIO_H";
            taken = visible;
        } else if line.starts_with("#elif") {
            visible = false;
        } else if line == "#else" {
            visible = !taken;
        } else if line == "#endif" {
            visible = true;
        } else if visible && let Some(row) = line.strip_prefix("SDL_DYNAPI_PROC(") {
            rows.push(row);
        }
    }
    assert_eq!(rows.len(), 844);
    assert_eq!(rows[595], "void,SDL_LockJoysticks,(void),(),)");
    assert_eq!(rows[596], "void,SDL_UnlockJoysticks,(void),(),)");
    let mut covered = BTreeSet::new();
    for &(slot, name, result, args) in dispatch::SIGNATURES {
        assert!(covered.insert(slot), "Duplicate SDL slot {slot}");
        let (returns, decl) = rows[slot].split_once(",SDL_").unwrap();
        let (actual, params) = decl.split_once(",(").unwrap();
        let params = params.split_once("),(").unwrap().0;
        assert_eq!(actual, name, "SDL slot {slot}");
        assert_eq!(abi_type(returns), result, "{name}");
        let passed: Vec<_> = params
            .split(", ")
            .filter(|s| *s != "void")
            .map(|s| abi_type(&s[..s.len() - 1]))
            .collect();
        assert_eq!(passed, args, "{name}");
    }
    for (slot, line) in rows.iter().enumerate() {
        if line.contains("SDL_GameController *") || line.contains("SDL_Joystick *") {
            assert!(covered.contains(&slot), "Unprotected SDL method {line}");
        }
    }
    println!(
        "Verified {} controller dispatch slots against the Windows v1 header",
        covered.len()
    );
    Ok(())
}
