//! Windows x64, SDL 2.30.6 dynamic API v1. Public slots and signatures
//! follow SDL_dynapi_procs.h. All handle-taking calls must be covered,
//! including unsupported functions, before exposing a private handle.
use super::{Device, Devices, FIRST_INSTANCE, HANDLES, devices};
use std::{
    ffi::{c_char, c_void},
    ptr::{null, null_mut},
    sync::OnceLock,
};

type Handle = *mut c_void;
type Text = *const c_char;
const SLOTS: usize = 844;
static ORIGINAL: OnceLock<[usize; SLOTS]> = OnceLock::new();

#[repr(C)]
#[derive(Default)]
struct Binding {
    kind: i32,
    value: i32,
    mask: i32,
}
#[repr(C)]
#[derive(Default)]
struct Guid([u8; 16]);

impl Device {
    fn handle(&self, controller: bool) -> Handle {
        std::ptr::from_ref(&HANDLES[self.serial][usize::from(controller)])
            .cast_mut()
            .cast()
    }
    pub(super) fn opened(&self, controller: bool) -> Handle {
        if self.controllers > 0 || (!controller && self.joysticks > 0) {
            self.handle(controller)
        } else {
            null_mut()
        }
    }
    fn open(&mut self, controller: bool) -> Handle {
        let refs = if controller {
            &mut self.controllers
        } else {
            &mut self.joysticks
        };
        let Some(next) = refs.checked_add(1) else {
            return null_mut();
        };
        *refs = next;
        self.handle(controller)
    }
    fn close(&mut self, controller: bool) {
        if controller {
            self.controllers = self.controllers.saturating_sub(1);
            if self.controllers == 0 {
                self.next = Default::default();
            }
        } else {
            self.joysticks = self.joysticks.saturating_sub(1);
        }
    }
    fn serial(&self) -> Text {
        if self.player == 0 {
            c"GateKit-0".as_ptr()
        } else {
            c"GateKit-1".as_ptr()
        }
    }
    fn guid(&self) -> Guid {
        let mut guid = *b"GateKitVirtual00";
        guid[15] += self.player as u8;
        Guid(guid)
    }
    fn button(&self, b: i32) -> u8 {
        self.current
            .buttons
            .get(b as usize)
            .copied()
            .unwrap_or_default()
    }
}

macro_rules! original {
    ($slot:literal, $ty:ty) => {{
        // Installation captures the complete native table before publishing
        // any wrapper. The declaration test checks slot, arguments and return.
        unsafe { std::mem::transmute::<usize, $ty>(ORIGINAL.get().unwrap()[$slot]) }
    }};
}

fn native_count() -> i32 {
    let count = original!(158, unsafe extern "C" fn() -> i32);
    unsafe { count() }
}

pub(super) fn installed() -> bool {
    ORIGINAL.get().is_some()
}

pub(super) fn available() -> Result<(), &'static str> {
    if !installed() {
        return Err("SDL virtual controller provider unavailable");
    }
    let initialized = original!(20, unsafe extern "C" fn(u32) -> u32);
    if unsafe { initialized(0x2000) } == 0 {
        return Err("SDL controller subsystem inactive");
    }
    Ok(())
}

#[derive(Default)]
pub(super) struct Native {
    pub(super) count: i32,
    // Only the reserved range can collide with Host identities.
    pub(super) ids: Vec<i32>,
    players: [bool; 2],
}

// Snapshot SDL's enumeration without opening, closing or changing a
// joystick. The SDL lock keeps the device indices stable across reads.
// Never call SDL while holding the Host devices lock.
pub(super) fn native() -> Result<Native, &'static str> {
    if !installed() {
        return Err("SDL controller table unavailable");
    }
    let lock = original!(595, unsafe extern "C" fn());
    let unlock = original!(596, unsafe extern "C" fn());
    let instance = original!(583, unsafe extern "C" fn(i32) -> i32);
    let player = original!(652, unsafe extern "C" fn(i32) -> i32);
    let mut native = Native::default();
    unsafe {
        lock();
        native.count = native_count();
        for i in 0..native.count {
            let id = instance(i);
            if id < 0 {
                native.count = -1;
                break;
            }
            if (FIRST_INSTANCE..FIRST_INSTANCE + HANDLES.len() as i32).contains(&id) {
                native.ids.push(id);
            }
            if let Some(taken) = native.players.get_mut(player(i) as usize) {
                *taken = true;
            }
        }
        unlock();
        if native.count < 0 {
            return Err("SDL joystick enumeration unavailable");
        }
    }
    // SDL owns its IDs, including a late collision during a virtual
    // batch. Retire that identity before exposing either list. A neutral
    // sample or removal addressed by that ID would hit the new native pad.
    if !native.ids.is_empty() {
        let mut state = devices();
        state.live.retain(|d| !native.ids.contains(&d.instance()));
        state
            .retiring
            .retain(|d| !native.ids.contains(&d.instance()));
    }
    Ok(native)
}

impl Devices {
    // BG3 can track unassigned joysticks by handle. Package pads keep
    // -1 to avoid conflating a private slot with a local user. Preserve
    // the inspector's preferred indices only where SDL has left room.
    fn assign_players(&mut self, mut taken: [bool; 2]) {
        for device in self.live.iter_mut().filter(|d| d.announced && !d.public) {
            let slot = device.player as usize;
            device.sdl_player = if taken[slot] { -1 } else { slot as i32 };
            taken[slot] = true;
        }
        for device in self
            .live
            .iter_mut()
            .filter(|d| d.announced && !d.public && d.sdl_player < 0)
        {
            if let Some(index) = taken.iter().position(|occupied| !occupied) {
                device.sdl_player = index as i32;
                taken[index] = true;
            }
        }
    }
}

enum Key {
    Index(i32),
    Player(i32),
    Instance(i32),
    Joystick(Handle),
    Controller(Handle),
}
impl Key {
    // A real pointer is always delegated untouched. Even an expired or
    // wrong-kind private token must never reach an SDL internal function.
    fn route<T>(self, slot: usize, stale: T, call: impl FnOnce(&mut Device) -> T) -> Option<T> {
        match self {
            Self::Joystick(p) | Self::Controller(p) => {
                let range = HANDLES.as_ptr_range();
                if !(range.start.addr()..range.end.addr()).contains(&p.addr()) {
                    return None;
                }
                let controller = matches!(self, Self::Controller(_));
                let players =
                    matches!(slot, 653 | 654).then(|| native().map_or([true; 2], |n| n.players));
                let mut state = devices();
                if let Some(players) = players {
                    state.assign_players(players);
                }
                let device = state.live.iter_mut().find(|d| d.opened(controller) == p);
                return Some(device.map_or(stale, call));
            }
            _ => {}
        }
        // Do not call into SDL with the Host state lock held. SDL can
        // re-enter a public thunk through application event callbacks.
        if devices().live.is_empty() {
            return None;
        }
        match self {
            Self::Instance(id)
                if !(FIRST_INSTANCE..FIRST_INSTANCE + HANDLES.len() as i32).contains(&id) =>
            {
                return None;
            }
            Self::Player(i) if !(0..=1).contains(&i) => return None,
            _ => {}
        }
        let native = native().ok()?;
        let mut state = devices();
        if matches!(slot, 652 | 686 | 688) {
            state.assign_players(native.players);
        }
        let mut visible = state.live.iter_mut().filter(|d| d.announced);
        match self {
            Self::Index(i) if i >= native.count => visible.nth((i - native.count) as usize),
            Self::Player(i) => visible.find(|d| d.sdl_player == i),
            Self::Instance(i) => visible.find(|d| d.instance() == i),
            _ => None,
        }
        .map(call)
    }
}

unsafe extern "C" fn count() -> i32 {
    if devices().live.is_empty() {
        return native_count();
    }
    let Ok(list) = native() else {
        return native_count();
    };
    list.count
        .saturating_add(devices().live.iter().filter(|d| d.announced).count() as i32)
}

macro_rules! methods {
    ($($kind:ident($key:ty) {
        $($slot:literal $name:ident ($($arg:ident: $ty:ty),*) -> $ret:ty, $stale:expr $(, |$device:ident| $value:expr)?;)*
    })*) => {
        $($(
            #[allow(non_snake_case)]
            unsafe extern "C" fn $name(key:$key, $($arg:$ty),*) -> $ret {
                if let Some(result) = Key::$kind(key).route($slot, $stale, methods!(@call $stale $(, |$device| $value)?)) {
                    return result;
                }
                let native = original!($slot, unsafe extern "C" fn($key, $($ty),*) -> $ret);
                unsafe { native(key, $($arg),*) }
            }
        )*)*
        fn register(table: &mut [usize]) {
            table[158] = count as *const () as usize;
            $($(table[$slot] = $name as *const () as usize;)*)*
        }
        #[cfg(test)]
        pub(super) const SIGNATURES: &[(usize, &str, &str, &[&str])] = &[
            (158, "NumJoysticks", "i32", &[]),
            $($(($slot, stringify!($name), stringify!($ret), &[stringify!($key), $(stringify!($ty)),*]),)*)*
        ];
    };
    (@call $default:expr, |$device:ident| $value:expr) => { |$device| $value };
    (@call $default:expr) => { |_| $default };
}

const NAME: Text = c"GateKit Virtual Controller".as_ptr();
const VIRTUAL: i32 = 6;
const GAME_CONTROLLER: i32 = 1;
methods! {
    Index(i32) {
        101 IsGameController() -> i32, 0, |_d| 1;
        102 GameControllerNameForIndex() -> Text, null(), |_d| NAME;
        103 GameControllerOpen() -> Handle, null_mut(), |d| d.open(true);
        159 JoystickNameForIndex() -> Text, null(), |_d| NAME;
        160 JoystickOpen() -> Handle, null_mut(), |d| d.open(false);
        162 JoystickGetDeviceGUID() -> Guid, Guid::default(), |d| d.guid();
        566 JoystickGetDeviceVendor() -> u16, 0;
        567 JoystickGetDeviceProduct() -> u16, 0;
        568 JoystickGetDeviceProductVersion() -> u16, 0;
        579 JoystickGetDeviceType() -> i32, 0, |_d| GAME_CONTROLLER;
        583 JoystickGetDeviceInstanceID() -> i32, -1, |d| d.instance();
        627 GameControllerMappingForDeviceIndex() -> *mut c_char, null_mut();
        652 JoystickGetDevicePlayerIndex() -> i32, -1, |d| d.sdl_player;
        684 GameControllerTypeForIndex() -> i32, 0, |_d| VIRTUAL;
        701 JoystickDetachVirtual() -> i32, -1;
        702 JoystickIsVirtual() -> i32, 0, |_d| 1;
        812 GameControllerPathForIndex() -> Text, null();
        814 JoystickPathForIndex() -> Text, null();
    }
    Instance(i32) {
        551 GameControllerFromInstanceID() -> Handle, null_mut(), |d| d.opened(true);
        552 JoystickFromInstanceID() -> Handle, null_mut(), |d| d.opened(false);
    }
    Player(i32) {
        686 GameControllerFromPlayerIndex() -> Handle, null_mut(), |d| d.opened(true);
        688 JoystickFromPlayerIndex() -> Handle, null_mut(), |d| d.opened(false);
    }
    Controller(Handle) {
        100 GameControllerMapping() -> *mut c_char, null_mut();
        104 GameControllerName() -> Text, null(), |_d| NAME;
        105 GameControllerGetAttached() -> i32, 0, |_d| 1;
        106 GameControllerGetJoystick() -> Handle, null_mut(), |d| d.handle(false);
        111 GameControllerGetBindForAxis(b:i32) -> Binding, Binding::default(), |_d| if (0..6).contains(&b) {Binding{kind:2,value:b,mask:0}} else {Binding::default()};
        112 GameControllerGetAxis(b:i32) -> i16, 0, |d| d.current.axes.get(b as usize).copied().unwrap_or_default();
        115 GameControllerGetBindForButton(b:i32) -> Binding, Binding::default(), |_d| if (0..21).contains(&b) {Binding{kind:1,value:b,mask:0}} else {Binding::default()};
        116 GameControllerGetButton(b:i32) -> u8, 0, |d| d.button(b);
        117 GameControllerClose() -> (), (), |d| d.close(true);
        572 GameControllerGetVendor() -> u16, 0;
        573 GameControllerGetProduct() -> u16, 0;
        574 GameControllerGetProductVersion() -> u16, 0;
        632 GameControllerRumble(b:u16,c:u16,d:u32) -> i32, -1;
        654 GameControllerGetPlayerIndex() -> i32, -1, |d| d.sdl_player;
        685 GameControllerGetType() -> i32, 0, |_d| VIRTUAL;
        687 GameControllerSetPlayerIndex(b:i32) -> (), ();
        717 GameControllerHasLED() -> i32, 0;
        718 GameControllerSetLED(b:u8,c:u8,d:u8) -> i32, -1;
        721 GameControllerRumbleTriggers(b:u16,c:u16,d:u32) -> i32, -1;
        723 GameControllerHasAxis(b:i32) -> i32, 0, |_d| i32::from((0..6).contains(&b));
        724 GameControllerHasButton(b:i32) -> i32, 0, |_d| i32::from((0..21).contains(&b));
        725 GameControllerGetNumTouchpads() -> i32, 0;
        726 GameControllerGetNumTouchpadFingers(b:i32) -> i32, -1;
        727 GameControllerGetTouchpadFinger(b:i32,c:i32,d:*mut u8,e:*mut f32,f:*mut f32,g:*mut f32) -> i32, -1;
        729 GameControllerGetSerial() -> Text, null(), |d| d.serial();
        731 GameControllerHasSensor(b:i32) -> i32, 0;
        732 GameControllerSetSensorEnabled(b:i32,c:i32) -> i32, -1;
        733 GameControllerIsSensorEnabled(b:i32) -> i32, 0;
        734 GameControllerGetSensorData(b:i32,c:*mut f32,d:i32) -> i32, -1;
        760 GameControllerSendEffect(b:*const c_void,c:i32) -> i32, -1;
        762 GameControllerGetSensorDataRate(b:i32) -> f32, 0.0;
        772 GameControllerGetAppleSFSymbolsNameForButton(b:i32) -> Text, null();
        773 GameControllerGetAppleSFSymbolsNameForAxis(b:i32) -> Text, null();
        798 GameControllerHasRumble() -> i32, 0;
        799 GameControllerHasRumbleTriggers() -> i32, 0;
        813 GameControllerPath() -> Text, null();
        817 GameControllerGetFirmwareVersion() -> u16, 0;
        837 GameControllerGetSensorDataWithTimestamp(b:i32,c:*mut u64,d:*mut f32,e:i32) -> i32, -1;
        843 GameControllerGetSteamHandle() -> u64, 0;
    }
    Joystick(Handle) {
        129 JoystickIsHaptic() -> i32, 0;
        130 HapticOpenFromJoystick() -> Handle, null_mut();
        161 JoystickName() -> Text, null(), |_d| NAME;
        163 JoystickGetGUID() -> Guid, Guid::default(), |d| d.guid();
        166 JoystickGetAttached() -> i32, 0, |_d| 1;
        167 JoystickInstanceID() -> i32, -1, |d| d.instance();
        168 JoystickNumAxes() -> i32, -1, |_d| 6;
        169 JoystickNumBalls() -> i32, -1, |_d| 0;
        170 JoystickNumHats() -> i32, -1, |_d| 0;
        171 JoystickNumButtons() -> i32, -1, |_d| 21;
        174 JoystickGetAxis(b:i32) -> i16, 0, |d| d.current.joystick_axis(b);
        175 JoystickGetHat(b:i32) -> u8, 0;
        176 JoystickGetBall(b:i32,c:*mut i32,d:*mut i32) -> i32, -1;
        177 JoystickGetButton(b:i32) -> u8, 0, |d| d.button(b);
        178 JoystickClose() -> (), (), |d| d.close(false);
        550 JoystickCurrentPowerLevel() -> i32, -1, |_d| 4;
        569 JoystickGetVendor() -> u16, 0;
        570 JoystickGetProduct() -> u16, 0;
        571 JoystickGetProductVersion() -> u16, 0;
        578 JoystickGetAxisInitialState(b:i32,c:*mut i16) -> i32, 0;
        580 JoystickGetType() -> i32, 0, |_d| GAME_CONTROLLER;
        633 JoystickRumble(b:u16,c:u16,d:u32) -> i32, -1;
        653 JoystickGetPlayerIndex() -> i32, -1, |d| d.sdl_player;
        689 JoystickSetPlayerIndex(b:i32) -> (), ();
        703 JoystickSetVirtualAxis(b:i32,c:i16) -> i32, -1;
        704 JoystickSetVirtualButton(b:i32,c:u8) -> i32, -1;
        705 JoystickSetVirtualHat(b:i32,c:u8) -> i32, -1;
        719 JoystickHasLED() -> i32, 0;
        720 JoystickSetLED(b:u8,c:u8,d:u8) -> i32, -1;
        722 JoystickRumbleTriggers(b:u16,c:u16,d:u32) -> i32, -1;
        730 JoystickGetSerial() -> Text, null(), |d| d.serial();
        761 JoystickSendEffect(b:*const c_void,c:i32) -> i32, -1;
        796 JoystickHasRumble() -> i32, 0;
        797 JoystickHasRumbleTriggers() -> i32, 0;
        815 JoystickPath() -> Text, null();
        818 JoystickGetFirmwareVersion() -> u16, 0;
    }
}

/// # Safety
/// Called once from the authenticated startup path with the stock
/// SDL Windows v1 table before the application can observe its contents.
pub(in crate::player) unsafe fn install(table: *mut usize, bytes: u32) -> Result<(), String> {
    if table.is_null() || !table.is_aligned() || bytes as usize != SLOTS * size_of::<usize>() {
        return Err("Unexpected SDL controller table size".into());
    }
    let table = unsafe { std::slice::from_raw_parts_mut(table, SLOTS) };
    if table.contains(&0) {
        return Err("Incomplete SDL controller table".into());
    }
    ORIGINAL
        .set(table.try_into().map_err(|_| "Invalid SDL table")?)
        .map_err(|_| "Repeated SDL controller installation")?;
    register(table);
    Ok(())
}
