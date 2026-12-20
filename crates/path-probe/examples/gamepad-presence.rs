//! Qualification only. Count exposed endpoints without registering for, sending or publishing input.
use std::{
    io, ptr,
    time::{SystemTime, UNIX_EPOCH},
};
use windows_sys::Win32::{
    Foundation::{ERROR_DEVICE_NOT_CONNECTED, ERROR_INSUFFICIENT_BUFFER},
    UI::Input::{self, XboxController::*},
};

fn raw_devices() -> io::Result<Vec<Input::RAWINPUTDEVICELIST>> {
    let stride = size_of::<Input::RAWINPUTDEVICELIST>() as u32;
    for _ in 0..3 {
        let mut count = 0;
        // A null pointer asks only for the array size. A subsequent hotplug
        // can grow the array between calls, so retry a bounded number of times.
        if unsafe { Input::GetRawInputDeviceList(ptr::null_mut(), &mut count, stride) } == u32::MAX
        {
            return Err(io::Error::last_os_error());
        }
        let mut devices = vec![Input::RAWINPUTDEVICELIST::default(); count as usize];
        if count == 0 {
            return Ok(devices);
        }
        // The buffer contains count initialized entries and remains live for the call.
        let actual =
            unsafe { Input::GetRawInputDeviceList(devices.as_mut_ptr(), &mut count, stride) };
        if actual != u32::MAX {
            devices.truncate(actual as usize);
            return Ok(devices);
        }
        let err = io::Error::last_os_error();
        if err.raw_os_error() != Some(ERROR_INSUFFICIENT_BUFFER as i32) {
            return Err(err);
        }
    }
    Err(io::Error::other("Device list changed on all three reads"))
}

fn main() -> io::Result<()> {
    println!(
        "UTC epoch milliseconds {}",
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_err(io::Error::other)?
            .as_millis()
    );
    for slot in 0..XUSER_MAX_COUNT {
        let mut state = XINPUT_STATE::default();
        // XInput writes one initialized structure. No button or axis values are retained.
        let result = unsafe { XInputGetState(slot, &mut state) };
        let presence = match result {
            0 => "connected",
            ERROR_DEVICE_NOT_CONNECTED => "disconnected",
            _ => return Err(io::Error::from_raw_os_error(result as i32)),
        };
        println!("XInput slot {slot}: {presence}");
    }
    let mut joysticks = 0;
    let mut gamepads = 0;
    let mut game_controls = 0;
    for raw in raw_devices()?
        .into_iter()
        .filter(|raw| raw.dwType == Input::RIM_TYPEHID)
    {
        let mut size = size_of::<Input::RID_DEVICE_INFO>() as u32;
        let mut info = Input::RID_DEVICE_INFO {
            cbSize: size,
            ..Default::default()
        };
        // The enumerated raw handle is borrowed. Device removal can fail
        // this query; only access the union after checking the returned tag.
        if unsafe {
            Input::GetRawInputDeviceInfoW(
                raw.hDevice,
                Input::RIDI_DEVICEINFO,
                (&raw mut info).cast(),
                &mut size,
            )
        } == u32::MAX
        {
            return Err(io::Error::last_os_error());
        }
        if info.dwType != Input::RIM_TYPEHID {
            return Err(io::Error::other("Raw device kind changed during query"));
        }
        let hid = unsafe { info.Anonymous.hid };
        match (hid.usUsagePage, hid.usUsage) {
            (1, 4) => joysticks += 1,
            (1, 5) => gamepads += 1,
            (5, _) => game_controls += 1,
            _ => (),
        }
    }
    println!(
        "Raw Input HID collections: generic joystick {joysticks}, generic gamepad {gamepads}, game-controls page {game_controls}"
    );
    Ok(())
}
