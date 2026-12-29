//! Vulkan loader layer for private Player capture and independent developer sessions.
//! See [`process_image`] for image checks and [`client`] for session access.
//!
//! Types below mirror the Microsoft x64 ABI and the public Khronos loader header.
#![cfg(all(windows, target_arch = "x86_64"))]
use std::{
    collections::HashMap,
    ffi::{CStr, c_char, c_void},
    ptr,
    sync::{Arc, Mutex, OnceLock},
};

mod cell;
mod endpoint;
#[path = "present_stack.rs"]
pub mod process_image;

type Handle = *mut c_void;
type Procedure = unsafe extern "system" fn();
type Lookup = unsafe extern "system" fn(Handle, *const c_char) -> Option<Procedure>;
type CreateInstance = unsafe extern "system" fn(*const Header, *const c_void, *mut Handle) -> i32;
type CreateDevice =
    unsafe extern "system" fn(Handle, *const Header, *const c_void, *mut Handle) -> i32;
type Destroy = unsafe extern "system" fn(Handle, *const c_void);
type Present = unsafe extern "system" fn(Handle, *const c_void) -> i32;

const INITIALIZATION_FAILED: i32 = -3;
const LAYER_INSTANCE: i32 = 47;
const LAYER_DEVICE: i32 = 48;

#[repr(C)]
struct Negotiation {
    kind: i32,
    next: *mut c_void,
    version: u32,
    instance_lookup: Option<Lookup>,
    device_lookup: Option<Lookup>,
    physical_lookup: Option<Lookup>,
}

#[repr(C)]
struct Header {
    kind: i32,
    next: *mut Header,
}

#[repr(C)]
struct Link {
    next: *mut Link,
    instance_lookup: Option<Lookup>,
    physical_or_device_lookup: Option<Lookup>,
}

// Prefix through the pointer-sized LINK_INFO union member. We leave the
// remaining instance union storage untouched.
#[repr(C)]
struct LinkInfo {
    header: Header,
    function: i32,
    link: *mut Link,
}

#[derive(Clone, Copy)]
struct Instance {
    handle: usize,
    lookup: Lookup,
    physical: Option<Lookup>,
}

#[derive(Clone)]
struct Device {
    lookup: Lookup,
    present: Option<Present>,
    graphics: Option<Arc<capture::Graphics>>,
}

static INSTANCES: OnceLock<Mutex<HashMap<usize, Instance>>> = OnceLock::new();
static DEVICES: OnceLock<Mutex<HashMap<usize, Device>>> = OnceLock::new();

// Safety: Vulkan's loader chain representation puts the dispatch pointer
// first in every dispatchable object, with one key shared by instance/physical devices.
unsafe fn key(handle: Handle) -> usize {
    unsafe { handle.cast::<usize>().read() }
}

// Safety: Vulkan supplies a valid create-info chain. Only the loader-owned
// LINK_INFO node is mutable and only its link is advanced.
unsafe fn link_info(create: *const Header, kind: i32, function: i32) -> Option<*mut LinkInfo> {
    let mut cursor = unsafe { create.as_ref()? }.next;
    for _ in 0..256 {
        let header = unsafe { cursor.as_ref()? };
        if header.kind == kind {
            let info = cursor.cast::<LinkInfo>();
            if unsafe { (*info).function == function && !(*info).link.is_null() } {
                return Some(info);
            }
        }
        cursor = header.next;
    }
    None
}

fn instance(key: usize) -> Option<Instance> {
    INSTANCES.get()?.lock().ok()?.get(&key).copied()
}
fn device(key: usize) -> Option<Device> {
    DEVICES.get()?.lock().ok()?.get(&key).cloned()
}

// Vulkan declares PFN_vkVoidFunction as an erased function pointer. Each
// cast below restores the exact signature for the documented command name.
macro_rules! erase {
    ($function:expr, $kind:ty) => {
        Some(unsafe { std::mem::transmute::<$kind, Procedure>($function) })
    };
}

mod capture;

unsafe extern "system" fn create_instance(
    create: *const Header,
    allocator: *const c_void,
    out: *mut Handle,
) -> i32 {
    let Some(info) = (unsafe { link_info(create, LAYER_INSTANCE, 0) }) else {
        return INITIALIZATION_FAILED;
    };
    let link = unsafe { &*(*info).link };
    let Some(lookup) = link.instance_lookup else {
        return INITIALIZATION_FAILED;
    };
    let Some(next) = (unsafe { lookup(ptr::null_mut(), c"vkCreateInstance".as_ptr()) }) else {
        return INITIALIZATION_FAILED;
    };
    let next: CreateInstance = unsafe { std::mem::transmute(next) };
    let physical = link.physical_or_device_lookup;
    unsafe { (*info).link = link.next };
    let result = unsafe { next(create, allocator, out) };
    if result == 0 {
        let handle = unsafe { *out };
        if let Ok(mut map) = INSTANCES.get_or_init(Default::default).lock() {
            map.insert(
                unsafe { key(handle) },
                Instance {
                    handle: handle as usize,
                    lookup,
                    physical,
                },
            );
        }
        if !capture::start() {
            endpoint::start();
        }
    }
    result
}

unsafe extern "system" fn destroy_instance(handle: Handle, allocator: *const c_void) {
    let dispatch = unsafe { key(handle) };
    let Some(state) = instance(dispatch) else {
        return;
    };
    if let Some(next) = unsafe { (state.lookup)(handle, c"vkDestroyInstance".as_ptr()) } {
        let next: Destroy = unsafe { std::mem::transmute(next) };
        unsafe { next(handle, allocator) };
    }
    if let Ok(mut map) = INSTANCES.get_or_init(Default::default).lock() {
        map.remove(&dispatch);
    }
}

unsafe extern "system" fn create_device(
    physical: Handle,
    create: *const Header,
    allocator: *const c_void,
    out: *mut Handle,
) -> i32 {
    let Some(state) = instance(unsafe { key(physical) }) else {
        return INITIALIZATION_FAILED;
    };
    let Some(info) = (unsafe { link_info(create, LAYER_DEVICE, 0) }) else {
        return INITIALIZATION_FAILED;
    };
    let link = unsafe { &*(*info).link };
    let (Some(lookup), Some(device_lookup)) =
        (link.instance_lookup, link.physical_or_device_lookup)
    else {
        return INITIALIZATION_FAILED;
    };
    let Some(next) = (unsafe { lookup(state.handle as Handle, c"vkCreateDevice".as_ptr()) }) else {
        return INITIALIZATION_FAILED;
    };
    let next: CreateDevice = unsafe { std::mem::transmute(next) };
    let init = unsafe { capture::initializer(create) };
    unsafe { (*info).link = link.next };
    let result = unsafe { next(physical, create, allocator, out) };
    if result == 0 {
        let handle = unsafe { *out };
        let present = unsafe { device_lookup(handle, c"vkQueuePresentKHR".as_ptr()) }
            .map(|function| unsafe { std::mem::transmute::<Procedure, Present>(function) });
        let graphics = init.and_then(|init| unsafe {
            present?;
            capture::Graphics::load(state, physical, handle, device_lookup, init)
        });
        if let Ok(mut map) = DEVICES.get_or_init(Default::default).lock() {
            map.insert(
                unsafe { key(handle) },
                Device {
                    lookup: device_lookup,
                    present,
                    graphics,
                },
            );
        }
    }
    result
}

unsafe extern "system" fn destroy_device(handle: Handle, allocator: *const c_void) {
    let dispatch = unsafe { key(handle) };
    let Some(state) = device(dispatch) else {
        return;
    };
    if let Some(graphics) = state.graphics {
        unsafe { graphics.retire() };
    }
    if let Some(next) = unsafe { (state.lookup)(handle, c"vkDestroyDevice".as_ptr()) } {
        let next: Destroy = unsafe { std::mem::transmute(next) };
        unsafe { next(handle, allocator) };
    }
    if let Ok(mut map) = DEVICES.get_or_init(Default::default).lock() {
        map.remove(&dispatch);
    }
}

unsafe extern "system" fn queue_present(queue: Handle, info: *const c_void) -> i32 {
    // The queue and device share a dispatch key under the loader ABI. The
    // caller owns the info arrays through the downstream Vulkan call.
    let Some(state) = device(unsafe { key(queue) }) else {
        return INITIALIZATION_FAILED;
    };
    let Some(next) = state.present else {
        return INITIALIZATION_FAILED;
    };
    if let Some(graphics) = state.graphics {
        return unsafe {
            graphics
                .present(queue, info, next)
                .unwrap_or_else(|| next(queue, info))
        };
    }
    let result = unsafe { next(queue, info) };
    endpoint::trace_present_result(result);
    if matches!(result, 0 | 1000001003) {
        endpoint::presented();
    }
    result
}

unsafe extern "system" fn instance_lookup(
    handle: Handle,
    name: *const c_char,
) -> Option<Procedure> {
    if name.is_null() {
        return None;
    }
    match unsafe { CStr::from_ptr(name) }.to_bytes() {
        b"vkCreateInstance" => erase!(create_instance, CreateInstance),
        b"vkGetInstanceProcAddr" => erase!(instance_lookup, Lookup),
        _ if handle.is_null() => None,
        b"vkDestroyInstance" => erase!(destroy_instance, Destroy),
        b"vkCreateDevice" => erase!(create_device, CreateDevice),
        b"vkGetDeviceProcAddr" => erase!(device_lookup, Lookup),
        b"vkQueuePresentKHR" => {
            unsafe {
                (instance(key(handle))?.lookup)(handle, name)?;
            }
            erase!(queue_present, Present)
        }
        bytes => {
            let downstream = unsafe { (instance(key(handle))?.lookup)(handle, name)? };
            capture::lookup(bytes).or(Some(downstream))
        }
    }
}

unsafe extern "system" fn physical_lookup(
    handle: Handle,
    name: *const c_char,
) -> Option<Procedure> {
    if handle.is_null() || name.is_null() {
        return None;
    }
    unsafe { (instance(key(handle))?.physical?)(handle, name) }
}

unsafe extern "system" fn device_lookup(handle: Handle, name: *const c_char) -> Option<Procedure> {
    if handle.is_null() || name.is_null() {
        return None;
    }
    match unsafe { CStr::from_ptr(name) }.to_bytes() {
        b"vkGetDeviceProcAddr" => erase!(device_lookup, Lookup),
        b"vkDestroyDevice" => erase!(destroy_device, Destroy),
        b"vkQueuePresentKHR" => {
            unsafe {
                device(key(handle))?.present?;
            }
            erase!(queue_present, Present)
        }
        bytes => {
            let downstream = unsafe { (device(key(handle))?.lookup)(handle, name)? };
            capture::lookup(bytes).or(Some(downstream))
        }
    }
}

/// Negotiate the public Vulkan layer interface with the loader.
///
/// # Safety
/// The Vulkan loader passes a writable interface structure of version 2 or later.
#[unsafe(no_mangle)]
pub unsafe extern "system" fn vkNegotiateLoaderLayerInterfaceVersion(
    interface: *mut c_void,
) -> i32 {
    let Some(interface) = (unsafe { interface.cast::<Negotiation>().as_mut() }) else {
        return INITIALIZATION_FAILED;
    };
    if interface.kind != 1 || interface.version < 2 {
        return INITIALIZATION_FAILED;
    }
    interface.version = 2;
    interface.instance_lookup = Some(instance_lookup);
    interface.device_lookup = Some(device_lookup);
    interface.physical_lookup = Some(physical_lookup);
    0
}

pub mod client;
