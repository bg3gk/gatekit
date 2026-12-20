//! Swapchain readback and optional in-frame developer UI in a private Player session.
use super::{
    Arc, Handle, HashMap, Header, Instance, LAYER_DEVICE, Lookup, Mutex, OnceLock, Present,
    Procedure, c_void, device, key, link_info, ptr,
};
use ash::vk::{self, Handle as _};
use std::time::Instant;

mod bridge;
mod overlay;
mod timer;
mod transfer;

use gatekit_session::capture::transport::{Publisher, timing};
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
static BRIDGE: OnceLock<Option<Publisher>> = OnceLock::new();
static NEXT: AtomicU64 = AtomicU64::new(1);

pub(super) fn start() -> bool {
    if std::env::var_os("GATEKIT_CAPTURE_DIR").is_none() {
        return false;
    }
    BRIDGE.get_or_init(|| Publisher::open("vulkan").ok());
    true
}

pub(super) type Init = unsafe extern "system" fn(vk::Device, *mut c_void) -> vk::Result;

pub(super) unsafe fn initializer(create: *const Header) -> Option<Init> {
    BRIDGE.get()?.as_ref()?;
    // VK_LOADER_DATA_CALLBACK in VkLayerDeviceCreateInfo has the same union
    // offset as LINK_INFO. Capture it before advancing the chain.
    let entry = unsafe { link_info(create, LAYER_DEVICE, 1)? };
    Some(unsafe { std::mem::transmute::<*mut super::Link, Init>((*entry).link) })
}

#[derive(Clone, Copy, PartialEq, Eq)]
struct Chain {
    size: [u32; 2],
    format: i32,
    space: i32,
    generation: u64,
    readable: bool,
    writable: bool,
}

impl Chain {
    fn from_config(cfg: &vk::SwapchainCreateInfoKHR<'_>) -> Option<Self> {
        let size = [cfg.image_extent.width, cfg.image_extent.height];
        let format = cfg.image_format.as_raw();
        let space = cfg.image_color_space.as_raw();
        let readable = cfg.image_array_layers == 1
            && size.iter().all(|v| (1..=8192).contains(v))
            && size[0] * size[1] <= 4096 * 2160
            && cfg.image_usage.contains(vk::ImageUsageFlags::TRANSFER_SRC)
            && cfg.image_sharing_mode == vk::SharingMode::EXCLUSIVE
            && cfg.composite_alpha == vk::CompositeAlphaFlagsKHR::OPAQUE
            && cfg.flags.is_empty()
            && matches!(
                (format, space),
                (64 | 58, 1000104008 | 0) | (37 | 43 | 44 | 50, 0)
            );
        let writable =
            cfg.image_usage.contains(vk::ImageUsageFlags::TRANSFER_DST) && overlay::eligible(cfg);
        (readable || writable).then(|| Self {
            size,
            format,
            space,
            generation: NEXT.fetch_add(1, Relaxed),
            readable,
            writable,
        })
    }
}

pub(super) struct Graphics {
    instance: usize,
    api: ash::Device,
    images: vk::PFN_vkGetSwapchainImagesKHR,
    props: vk::PhysicalDeviceMemoryProperties,
    support: Option<overlay::Support>,
    init: Init,
    families: Vec<vk::QueueFamilyProperties>,
    timestamp_period_ns: f64,
    state: Mutex<State>,
}

#[derive(Default)]
struct State {
    queues: HashMap<vk::Queue, u32>,
    chains: HashMap<vk::SwapchainKHR, Chain>,
    targets: HashMap<(vk::SwapchainKHR, u32), transfer::Target>,
    ring: Option<bridge::Ring>,
    uploads: overlay::Uploads,
    lost_submission: Option<transfer::Slot>,
    timer: Option<timer::Timers>,
    frame: u64,
    disabled: bool,
}

impl State {
    fn disable(&mut self) {
        self.disabled = true;
        if let Some(ring) = &self.ring {
            ring.stop();
        }
        if let Some(Some(publisher)) = BRIDGE.get() {
            for surface in self.chains.values() {
                publisher.withdraw(surface.generation);
                overlay::withdraw(surface.generation);
            }
        }
    }
}

// A failed submit with DEVICE_LOST has indeterminate side effects. Never
// forward its original wait semaphores again or report a successful frame.
unsafe fn lost_present(info: &vk::PresentInfoKHR<'_>) -> i32 {
    if !info.p_results.is_null() {
        // Capture accepts precisely one swapchain.
        unsafe { info.p_results.write(vk::Result::ERROR_DEVICE_LOST) };
    }
    vk::Result::ERROR_DEVICE_LOST.as_raw()
}

impl Graphics {
    pub(super) unsafe fn load(
        owner: Instance,
        physical: Handle,
        handle: Handle,
        lookup: Lookup,
        init: Init,
    ) -> Option<Arc<Self>> {
        let physical = vk::PhysicalDevice::from_raw(physical as u64);
        let instance = owner.handle as Handle;
        // Use only downstream commands from this loader chain and device.
        unsafe {
            let memory: vk::PFN_vkGetPhysicalDeviceMemoryProperties = std::mem::transmute((owner
                .lookup)(
                instance,
                c"vkGetPhysicalDeviceMemoryProperties".as_ptr(),
            )?);
            let queues: vk::PFN_vkGetPhysicalDeviceQueueFamilyProperties =
                std::mem::transmute((owner.lookup)(
                    instance,
                    c"vkGetPhysicalDeviceQueueFamilyProperties".as_ptr(),
                )?);
            let images = std::mem::transmute::<Procedure, vk::PFN_vkGetSwapchainImagesKHR>(lookup(
                handle,
                c"vkGetSwapchainImagesKHR".as_ptr(),
            )?);
            let mut props = vk::PhysicalDeviceMemoryProperties::default();
            memory(physical, &mut props);
            let mut count = 0;
            queues(physical, &mut count, ptr::null_mut());
            let mut families = vec![vk::QueueFamilyProperties::default(); count as usize];
            queues(physical, &mut count, families.as_mut_ptr());
            families.truncate(count as usize);
            let timestamp_period_ns = if BRIDGE.get()?.as_ref()?.timings_enabled()
                && let Some(lookup) =
                    (owner.lookup)(instance, c"vkGetPhysicalDeviceProperties".as_ptr())
            {
                let get =
                    std::mem::transmute::<Procedure, vk::PFN_vkGetPhysicalDeviceProperties>(lookup);
                let mut properties = vk::PhysicalDeviceProperties::default();
                get(physical, &mut properties);
                f64::from(properties.limits.timestamp_period)
            } else {
                0.
            };
            let api = ash::Device::load_with(
                |name| lookup(handle, name.as_ptr()).map_or(ptr::null(), |f| f as *const c_void),
                vk::Device::from_raw(handle as u64),
            );
            Some(Arc::new(Self {
                instance: owner.handle,
                api,
                images,
                props,
                support: overlay::Support::load(owner.lookup, instance, physical),
                init,
                families,
                timestamp_period_ns,
                state: Mutex::default(),
            }))
        }
    }

    fn register_queue(&self, family: u32, q: vk::Queue) {
        if q != vk::Queue::null()
            && self
                .families
                .get(family as usize)
                .is_some_and(|f| f.queue_flags.contains(vk::QueueFlags::GRAPHICS))
            && let Ok(mut state) = self.state.lock()
        {
            state.queues.insert(q, family);
        }
    }

    pub(super) unsafe fn present(
        &self,
        queue: Handle,
        info: *const c_void,
        next: Present,
    ) -> Option<i32> {
        let q = vk::Queue::from_raw(queue as u64);
        let info = unsafe { info.cast::<vk::PresentInfoKHR>().as_ref()? };
        if info.swapchain_count != 1
            || !info.p_next.is_null()
            || info.p_swapchains.is_null()
            || info.p_image_indices.is_null()
            || info.wait_semaphore_count > 64
            || (info.wait_semaphore_count != 0 && info.p_wait_semaphores.is_null())
        {
            return None;
        }
        let chain = unsafe { *info.p_swapchains };
        let index = unsafe { *info.p_image_indices };
        let mut state = self.state.try_lock().ok()?;
        if state.disabled {
            return None;
        }
        let family = *state.queues.get(&q)?;
        let config = *state.chains.get(&chain)?;
        let publisher = BRIDGE.get()?.as_ref()?;
        state.frame = state.frame.wrapping_add(1);
        let mark = publisher.timing();
        let entry = config.readable.then(|| publisher.presentation());
        let bitmap = overlay::frame(config);
        let frame = state.frame;
        if mark.is_some() || state.timer.is_some() {
            let point = timing::GpuPoint {
                generation: config.generation,
                frame,
                ticks: 0,
                bits: self.families[family as usize].timestamp_valid_bits as u8,
                period_ns: self.timestamp_period_ns,
                observed: 0,
                stream: 0,
            };
            let timer = state.timer.get_or_insert_default();
            if let Err(error) = unsafe { timer.sample(self, publisher, mark, (q, family), point) } {
                if error == vk::Result::ERROR_DEVICE_LOST {
                    state.disable();
                    if let Some(m) = mark {
                        m.finish(
                            publisher,
                            config.generation,
                            frame,
                            timing::stamp(),
                            false,
                            false,
                        );
                    }
                    return Some(unsafe { lost_present(info) });
                }
                timer.failed(mark);
            }
            if mark.is_none() && timer.empty() {
                state.timer = None;
            }
        }
        let transfer = entry
            .and_then(|entry| entry.claim(config.generation, frame))
            .filter(|transfer| transfer.size == config.size);
        let mut signal = None;
        let mut dispatch = None;
        let mut lost = false;
        if transfer.is_some() || bitmap.is_some() {
            let start = Instant::now();
            let reserved = transfer
                .as_ref()
                .and_then(|_| state.ring.as_mut()?.reserve().ok());
            let readback = reserved.is_some();
            let available = match reserved {
                Some(slot) => Ok(slot),
                None if bitmap.is_some() => unsafe { state.uploads.reserve(&self.api) },
                None => Err(vk::Result::NOT_READY),
            };
            let result = available.and_then(|slot| unsafe {
                self.copy(
                    &mut state,
                    (q, family),
                    (chain, index),
                    info,
                    slot,
                    transfer::Plan {
                        bitmap: bitmap.as_deref(),
                        readback,
                        mark,
                    },
                )
            });
            match result {
                Ok((slot, ready)) => {
                    signal = Some(ready);
                    if readback {
                        dispatch = Some(state.ring.as_ref().unwrap().dispatch(
                            slot,
                            transfer.unwrap(),
                            config,
                            start.elapsed().as_micros() as u64,
                        ));
                    } else {
                        state.uploads.slots.push(slot);
                    }
                }
                Err(error) => {
                    lost = error == vk::Result::ERROR_DEVICE_LOST;
                    if readback && !lost {
                        state.ring.as_mut().unwrap().cancel();
                    }
                    if bitmap.is_some() {
                        state.uploads.skipped = state.uploads.skipped.saturating_add(1);
                    }
                }
            }
        }
        if lost {
            state.disable();
            if let Some(m) = mark {
                m.finish(
                    publisher,
                    config.generation,
                    frame,
                    timing::stamp(),
                    false,
                    false,
                );
            }
            return Some(unsafe { lost_present(info) });
        }
        drop(state);

        // Submission consumes every original wait exactly once. Forward a
        // single per-image signal even when the consumer has cancelled.
        // Observe errors on non-sampled presents too, so a failed swapchain
        // cannot remain advertised between user requests.
        let copied = dispatch.is_some();
        let called = mark.map(|_| timing::stamp());
        let status = match signal {
            Some(signal) => {
                let forwarded = redirected(info, &signal);
                let result = unsafe { next(queue, (&raw const forwarded).cast()) };
                if let Some(dispatch) = dispatch {
                    dispatch.presented(result);
                }
                result
            }
            None => unsafe { next(queue, std::ptr::from_ref(info).cast()) },
        };
        if let (Some(m), Some(called)) = (mark, called) {
            m.finish(
                publisher,
                config.generation,
                frame,
                called,
                copied,
                matches!(status, 0 | 1000001003),
            );
        }
        if !matches!(status, 0 | 1000001003) {
            // Failed presentation may leave its signal unconsumed.
            publisher.withdraw(config.generation);
            overlay::withdraw(config.generation);
            if let Ok(mut state) = self.state.lock() {
                state.chains.remove(&chain);
                if status == vk::Result::ERROR_DEVICE_LOST.as_raw() {
                    state.disable();
                }
            }
        }
        Some(status)
    }

    // The application has retired the device and synchronized all its uses.
    pub(super) unsafe fn retire(&self) {
        // A worker reporting device loss can be taking the same lock.
        // Stop publication, then join without the device state guard.
        let (ring, uploads, lost, targets, timer) = {
            let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
            state.disable();
            (
                state.ring.take(),
                std::mem::take(&mut state.uploads.slots),
                state.lost_submission.take(),
                std::mem::take(&mut state.targets),
                state.timer.take(),
            )
        };
        if let Some(ring) = ring {
            unsafe { ring.retire(&self.api) };
        }
        for slot in uploads {
            unsafe { slot.release(&self.api) };
        }
        if let Some(slot) = lost {
            unsafe { slot.release(&self.api) };
        }
        if let Some(timer) = timer {
            unsafe {
                timer.release(&self.api);
            }
        }
        for target in targets.into_values() {
            unsafe { self.api.destroy_semaphore(target.signal, None) };
        }
    }
}

fn redirected<'a>(
    info: &vk::PresentInfoKHR<'a>,
    signal: &'a vk::Semaphore,
) -> vk::PresentInfoKHR<'a> {
    let mut forwarded = *info;
    forwarded.wait_semaphore_count = 1;
    forwarded.p_wait_semaphores = signal;
    forwarded
}

pub(super) fn lookup(name: &[u8]) -> Option<Procedure> {
    BRIDGE.get()?.as_ref()?;
    match name {
        b"vkCreateWin32SurfaceKHR" => {
            erase!(overlay::create_surface, vk::PFN_vkCreateWin32SurfaceKHR)
        }
        b"vkDestroySurfaceKHR" => erase!(overlay::destroy_surface, vk::PFN_vkDestroySurfaceKHR),
        b"vkGetDeviceQueue" => erase!(get_queue, vk::PFN_vkGetDeviceQueue),
        b"vkGetDeviceQueue2" => erase!(get_queue2, vk::PFN_vkGetDeviceQueue2),
        b"vkCreateSwapchainKHR" => erase!(create, vk::PFN_vkCreateSwapchainKHR),
        b"vkDestroySwapchainKHR" => erase!(destroy, vk::PFN_vkDestroySwapchainKHR),
        _ => None,
    }
}

// An instance-level lookup can return these wrappers even for a device that
// has no capture support. In that case the original command still runs.
unsafe fn downstream(
    d: vk::Device,
    name: &std::ffi::CStr,
) -> Option<(Procedure, Option<Arc<Graphics>>)> {
    let handle = d.as_raw() as Handle;
    let state = device(unsafe { key(handle) })?;
    Some((
        unsafe { (state.lookup)(handle, name.as_ptr())? },
        state.graphics,
    ))
}

unsafe extern "system" fn get_queue(d: vk::Device, f: u32, i: u32, out: *mut vk::Queue) {
    if let Some((next, graphics)) = unsafe { downstream(d, c"vkGetDeviceQueue") } {
        unsafe { std::mem::transmute::<Procedure, vk::PFN_vkGetDeviceQueue>(next)(d, f, i, out) };
        if let Some(g) = graphics
            && let Some(q) = unsafe { out.as_ref() }
        {
            g.register_queue(f, *q);
        }
    }
}

unsafe extern "system" fn get_queue2(
    d: vk::Device,
    cfg: *const vk::DeviceQueueInfo2,
    out: *mut vk::Queue,
) {
    if let Some((next, graphics)) = unsafe { downstream(d, c"vkGetDeviceQueue2") } {
        unsafe { std::mem::transmute::<Procedure, vk::PFN_vkGetDeviceQueue2>(next)(d, cfg, out) };
        if let Some(g) = graphics
            && let Some(q) = unsafe { out.as_ref() }
            && let Some(cfg) = unsafe { cfg.as_ref() }
            && cfg.flags.is_empty()
        {
            g.register_queue(cfg.queue_family_index, *q);
        }
    }
}

unsafe extern "system" fn create(
    d: vk::Device,
    cfg: *const vk::SwapchainCreateInfoKHR,
    a: *const vk::AllocationCallbacks,
    out: *mut vk::SwapchainKHR,
) -> vk::Result {
    let Some((next, graphics)) = (unsafe { downstream(d, c"vkCreateSwapchainKHR") }) else {
        return vk::Result::ERROR_INITIALIZATION_FAILED;
    };
    let enabled = graphics
        .as_ref()
        .zip(unsafe { cfg.as_ref() })
        .is_some_and(|(g, cfg)| overlay::enabled(g.instance, cfg.surface));
    let adjusted = graphics
        .as_ref()
        .and_then(|g| unsafe { g.support.as_ref()?.writable(cfg.as_ref()?, enabled) });
    let cfg = adjusted.as_ref().map_or(cfg, std::ptr::from_ref);
    let result = unsafe {
        std::mem::transmute::<Procedure, vk::PFN_vkCreateSwapchainKHR>(next)(d, cfg, a, out)
    };
    if result == vk::Result::SUCCESS
        && let Some(g) = graphics
        && let Some(mut c) = unsafe { cfg.as_ref() }.and_then(Chain::from_config)
        && let Some(chain) = unsafe { out.as_ref() }
        && let Ok(mut state) = g.state.lock()
        && !state.disabled
    {
        c.writable &= enabled;
        if c.readable && state.ring.is_none() {
            let weak = Arc::downgrade(&g);
            state.ring = bridge::Ring::new(g.api.clone(), move || {
                if let Some(g) = weak.upgrade() {
                    g.state.lock().unwrap_or_else(|e| e.into_inner()).disable();
                }
            })
            .ok();
        }
        c.readable &= state.ring.is_some();
        if c.readable || c.writable {
            state.chains.insert(*chain, c);
        }
    }
    result
}

unsafe extern "system" fn destroy(
    d: vk::Device,
    chain: vk::SwapchainKHR,
    a: *const vk::AllocationCallbacks,
) {
    if let Some((next, graphics)) = unsafe { downstream(d, c"vkDestroySwapchainKHR") } {
        if let Some(g) = graphics
            && let Ok(mut state) = g.state.lock()
        {
            if let Some(surface) = state.chains.remove(&chain)
                && let Some(Some(publisher)) = BRIDGE.get()
            {
                publisher.withdraw(surface.generation);
                overlay::withdraw(surface.generation);
            }
            state.targets.retain(|(k, _), target| {
                if *k != chain {
                    return true;
                }
                unsafe {
                    g.api.destroy_semaphore(target.signal, None);
                }
                false
            });
        }
        unsafe {
            std::mem::transmute::<Procedure, vk::PFN_vkDestroySwapchainKHR>(next)(d, chain, a)
        };
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lost_submission_propagates_the_per_chain_result() {
        let chains = [vk::SwapchainKHR::from_raw(42)];
        let original = vk::PresentInfoKHR::default().swapchains(&chains);
        assert_eq!(
            unsafe { lost_present(&original) },
            vk::Result::ERROR_DEVICE_LOST.as_raw()
        );
        let mut results = [vk::Result::SUCCESS];
        let info = original.results(&mut results);
        assert_eq!(
            unsafe { lost_present(&info) },
            vk::Result::ERROR_DEVICE_LOST.as_raw()
        );
        assert!(results[0] == vk::Result::ERROR_DEVICE_LOST);
    }

    #[test]
    fn supported_hdr_and_sdr_require_transfer_usage_on_a_single_unprotected_layer() {
        let mut cfg = vk::SwapchainCreateInfoKHR::default()
            .image_extent(vk::Extent2D {
                width: 3840,
                height: 2160,
            })
            .image_array_layers(1)
            .composite_alpha(vk::CompositeAlphaFlagsKHR::OPAQUE)
            .image_usage(vk::ImageUsageFlags::TRANSFER_SRC);
        for (format, space) in [
            (58, 1000104008),
            (64, 1000104008),
            (58, 0),
            (64, 0),
            (37, 0),
            (43, 0),
            (44, 0),
            (50, 0),
        ] {
            cfg.image_format = vk::Format::from_raw(format);
            cfg.image_color_space = vk::ColorSpaceKHR::from_raw(space);
            let c = Chain::from_config(&cfg).unwrap();
            assert_eq!((c.size, c.format, c.space), ([3840, 2160], format, space));
        }
        assert!(Chain::from_config(&cfg.image_array_layers(2)).is_none());
        assert!(
            Chain::from_config(&cfg.image_usage(vk::ImageUsageFlags::COLOR_ATTACHMENT)).is_none()
        );
        assert!(Chain::from_config(&cfg.flags(vk::SwapchainCreateFlagsKHR::PROTECTED)).is_none());
        assert!(
            Chain::from_config(&cfg.image_color_space(vk::ColorSpaceKHR::HDR10_ST2084_EXT))
                .is_none()
        );
        cfg.image_extent.width = 8193;
        assert!(Chain::from_config(&cfg).is_none());
    }

    #[test]
    fn redirected_present_preserves_caller_owned_fields_and_original_waits() {
        let indices = [3];
        let chains = [vk::SwapchainKHR::from_raw(9)];
        let waits = [vk::Semaphore::from_raw(8), vk::Semaphore::from_raw(10)];
        let mut result = [vk::Result::SUCCESS];
        let mut next = vk::PresentIdKHR::default();
        let info = vk::PresentInfoKHR::default()
            .push_next(&mut next)
            .swapchains(&chains)
            .image_indices(&indices)
            .results(&mut result)
            .wait_semaphores(&waits);
        let signal = vk::Semaphore::from_raw(12);
        let after = redirected(&info, &signal);
        assert_eq!(after.wait_semaphore_count, 1);
        assert_eq!(after.p_wait_semaphores, &raw const signal);
        assert_eq!(after.p_next, info.p_next);
        assert_eq!(after.p_results, info.p_results);
        assert_eq!(after.p_image_indices, info.p_image_indices);
        assert_eq!(after.p_swapchains, info.p_swapchains);
        assert_eq!(info.p_wait_semaphores, waits.as_ptr());
        assert_eq!(info.wait_semaphore_count, 2);
    }
}
