//! Paste an opaque panel into a supported presentation image. The UI worker
//! supplies packed pixels. Neither a shader nor a second swapchain is needed.
use super::{Chain, Handle, Lookup, Procedure, transfer::Slot};
use ash::vk::{self, Handle as _};
use gatekit_session::overlay::{self, Bitmap, Format};
use std::sync::{
    Arc, Mutex,
    atomic::{AtomicU64, Ordering::AcqRel, Ordering::Release},
};

const MAX_UPLOADS: usize = 4;
pub(super) const MAX_BYTES: u64 = 16 << 20;

// A surface is tied to one native window for its lifetime. Only surface and
// swapchain creation need this map. Presentation uses the admitted generation.
static SURFACES: Mutex<Vec<(usize, vk::SurfaceKHR)>> = Mutex::new(Vec::new());
static CURRENT: AtomicU64 = AtomicU64::new(0);

unsafe fn downstream(instance: vk::Instance, name: &std::ffi::CStr) -> Option<Procedure> {
    let handle = instance.as_raw() as Handle;
    let owner = super::super::instance(unsafe { super::key(handle) })?;
    unsafe { (owner.lookup)(handle, name.as_ptr()) }
}

pub(super) unsafe extern "system" fn create_surface(
    instance: vk::Instance,
    cfg: *const vk::Win32SurfaceCreateInfoKHR<'_>,
    allocator: *const vk::AllocationCallbacks<'_>,
    out: *mut vk::SurfaceKHR,
) -> vk::Result {
    let Some(next) = (unsafe { downstream(instance, c"vkCreateWin32SurfaceKHR") }) else {
        return vk::Result::ERROR_INITIALIZATION_FAILED;
    };
    let result = unsafe {
        std::mem::transmute::<Procedure, vk::PFN_vkCreateWin32SurfaceKHR>(next)(
            instance, cfg, allocator, out,
        )
    };
    if result == vk::Result::SUCCESS
        && let Some(cfg) = unsafe { cfg.as_ref() }
        && let Some(surface) = unsafe { out.as_ref() }
        && gatekit_session::window::matches_renderer(cfg.hwnd as Handle, std::process::id())
        && let Ok(mut surfaces) = SURFACES.lock()
    {
        surfaces.push((instance.as_raw() as usize, *surface));
    }
    result
}

pub(super) unsafe extern "system" fn destroy_surface(
    instance: vk::Instance,
    surface: vk::SurfaceKHR,
    allocator: *const vk::AllocationCallbacks<'_>,
) {
    if let Ok(mut surfaces) = SURFACES.lock() {
        surfaces.retain(|pair| *pair != (instance.as_raw() as usize, surface));
    }
    if let Some(next) = unsafe { downstream(instance, c"vkDestroySurfaceKHR") } {
        unsafe {
            std::mem::transmute::<Procedure, vk::PFN_vkDestroySurfaceKHR>(next)(
                instance, surface, allocator,
            )
        };
    }
}

pub(super) fn enabled(instance: usize, surface: vk::SurfaceKHR) -> bool {
    overlay::enabled()
        && SURFACES
            .lock()
            .is_ok_and(|s| s.contains(&(instance, surface)))
}

pub(super) fn withdraw(generation: u64) {
    if CURRENT
        .compare_exchange(generation, 0, AcqRel, std::sync::atomic::Ordering::Relaxed)
        .is_ok()
    {
        overlay::unavailable();
    }
}

fn format(format: vk::Format, space: vk::ColorSpaceKHR) -> Option<Format> {
    if space == vk::ColorSpaceKHR::HDR10_ST2084_EXT {
        return match format {
            vk::Format::A2B10G10R10_UNORM_PACK32 => Some(Format::Rgb10Pq),
            vk::Format::A2R10G10B10_UNORM_PACK32 => Some(Format::Bgr10Pq),
            _ => None,
        };
    }
    if space != vk::ColorSpaceKHR::SRGB_NONLINEAR {
        return None;
    }
    match format {
        vk::Format::R8G8B8A8_UNORM | vk::Format::R8G8B8A8_SRGB => Some(Format::Rgba8),
        vk::Format::B8G8R8A8_UNORM | vk::Format::B8G8R8A8_SRGB => Some(Format::Bgra8),
        vk::Format::A2B10G10R10_UNORM_PACK32 => Some(Format::Rgb10A2),
        vk::Format::A2R10G10B10_UNORM_PACK32 => Some(Format::Bgr10A2),
        _ => None,
    }
}

pub(super) fn eligible(cfg: &vk::SwapchainCreateInfoKHR<'_>) -> bool {
    cfg.p_next.is_null()
        && cfg.flags.is_empty()
        && cfg.pre_transform == vk::SurfaceTransformFlagsKHR::IDENTITY
        && cfg.image_sharing_mode == vk::SharingMode::EXCLUSIVE
        && cfg.composite_alpha == vk::CompositeAlphaFlagsKHR::OPAQUE
        && cfg.image_array_layers == 1
        && (1..=i32::MAX as u32).contains(&cfg.image_extent.width)
        && (1..=i32::MAX as u32).contains(&cfg.image_extent.height)
        && matches!(
            cfg.present_mode,
            vk::PresentModeKHR::FIFO
                | vk::PresentModeKHR::FIFO_RELAXED
                | vk::PresentModeKHR::IMMEDIATE
                | vk::PresentModeKHR::MAILBOX
        )
        && format(cfg.image_format, cfg.image_color_space).is_some()
}

pub(super) struct Support {
    physical: vk::PhysicalDevice,
    surface: vk::PFN_vkGetPhysicalDeviceSurfaceCapabilitiesKHR,
    image: vk::PFN_vkGetPhysicalDeviceImageFormatProperties,
}

impl Support {
    pub(super) unsafe fn load(
        lookup: Lookup,
        instance: Handle,
        physical: vk::PhysicalDevice,
    ) -> Option<Self> {
        unsafe {
            Some(Self {
                physical,
                surface: std::mem::transmute::<
                    Procedure,
                    vk::PFN_vkGetPhysicalDeviceSurfaceCapabilitiesKHR,
                >(lookup(
                    instance,
                    c"vkGetPhysicalDeviceSurfaceCapabilitiesKHR".as_ptr(),
                )?),
                image: std::mem::transmute::<
                    Procedure,
                    vk::PFN_vkGetPhysicalDeviceImageFormatProperties,
                >(lookup(
                    instance,
                    c"vkGetPhysicalDeviceImageFormatProperties".as_ptr(),
                )?),
            })
        }
    }

    /// Make one downstream creation call. In particular a failed replacement
    /// can already have retired oldSwapchain, so retrying would be unsafe.
    pub(super) unsafe fn writable<'a>(
        &self,
        cfg: &vk::SwapchainCreateInfoKHR<'a>,
        enabled: bool,
    ) -> Option<vk::SwapchainCreateInfoKHR<'a>> {
        if !enabled
            || !eligible(cfg)
            || cfg.image_usage.intersects(
                vk::ImageUsageFlags::TRANSFER_DST | vk::ImageUsageFlags::TRANSIENT_ATTACHMENT,
            )
        {
            return None;
        }
        let usage = cfg.image_usage | vk::ImageUsageFlags::TRANSFER_DST;
        let mut surface = vk::SurfaceCapabilitiesKHR::default();
        let mut image = vk::ImageFormatProperties::default();
        unsafe {
            if (self.surface)(self.physical, cfg.surface, &mut surface) != vk::Result::SUCCESS
                || !surface.supported_usage_flags.contains(usage)
                || (self.image)(
                    self.physical,
                    cfg.image_format,
                    vk::ImageType::TYPE_2D,
                    vk::ImageTiling::OPTIMAL,
                    usage,
                    vk::ImageCreateFlags::empty(),
                    &mut image,
                ) != vk::Result::SUCCESS
            {
                return None;
            }
        }
        let extent = cfg.image_extent;
        (extent.width <= image.max_extent.width
            && extent.height <= image.max_extent.height
            && image.sample_counts.contains(vk::SampleCountFlags::TYPE_1)
            && u64::from(extent.width) * u64::from(extent.height) * 4 <= image.max_resource_size)
            .then(|| (*cfg).image_usage(usage))
    }
}

fn fits([width, height]: [u32; 2], bitmap: &Bitmap) -> bool {
    bitmap.width > 0
        && bitmap.height > 0
        && bitmap
            .x
            .checked_add(bitmap.width)
            .is_some_and(|x| x <= width)
        && bitmap
            .y
            .checked_add(bitmap.height)
            .is_some_and(|y| y <= height)
        && u64::from(bitmap.width) * u64::from(bitmap.height) == bitmap.pixels.len() as u64
        && bitmap.pixels.len() as u64 <= MAX_BYTES / 4
}

pub(super) fn frame(chain: Chain) -> Option<Arc<Bitmap>> {
    if !chain.writable {
        return None;
    }
    let layout = format(
        vk::Format::from_raw(chain.format),
        vk::ColorSpaceKHR::from_raw(chain.space),
    )?;
    CURRENT.store(chain.generation, Release);
    overlay::frame(chain.size[0], chain.size[1], layout).filter(|bitmap| fits(chain.size, bitmap))
}

/// Only readbacks go through the CPU worker. A panel-only submission never
/// occupies either readback slot or waits for a fence in the present callback.
#[derive(Default)]
pub(super) struct Uploads {
    pub slots: Vec<Slot>,
    pub skipped: u64,
}

impl Uploads {
    pub(super) unsafe fn reserve(&mut self, dev: &ash::Device) -> Result<Option<Slot>, vk::Result> {
        for index in 0..self.slots.len() {
            if unsafe { dev.get_fence_status(self.slots[index].fence)? } {
                return Ok(Some(self.slots.swap_remove(index)));
            }
        }
        if self.slots.len() < MAX_UPLOADS {
            Ok(None)
        } else {
            Err(vk::Result::NOT_READY)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use vk::ImageUsageFlags as Usage;

    fn cfg() -> vk::SwapchainCreateInfoKHR<'static> {
        vk::SwapchainCreateInfoKHR::default()
            .surface(vk::SurfaceKHR::from_raw(1))
            .image_extent(vk::Extent2D {
                width: 1920,
                height: 1080,
            })
            .image_format(vk::Format::B8G8R8A8_UNORM)
            .image_color_space(vk::ColorSpaceKHR::SRGB_NONLINEAR)
            .pre_transform(vk::SurfaceTransformFlagsKHR::IDENTITY)
            .composite_alpha(vk::CompositeAlphaFlagsKHR::OPAQUE)
            .image_usage(Usage::COLOR_ATTACHMENT | Usage::TRANSFER_SRC)
            .image_array_layers(1)
    }

    #[test]
    fn adds_only_supported_destination_usage_for_an_enabled_view() {
        unsafe extern "system" fn surface(
            _: vk::PhysicalDevice,
            surface: vk::SurfaceKHR,
            out: *mut vk::SurfaceCapabilitiesKHR,
        ) -> vk::Result {
            let usage = match surface.as_raw() {
                1 => cfg().image_usage | Usage::TRANSFER_DST,
                2 => cfg().image_usage,
                _ => return vk::Result::ERROR_SURFACE_LOST_KHR,
            };
            unsafe { (*out).supported_usage_flags = usage };
            vk::Result::SUCCESS
        }
        unsafe extern "system" fn image(
            _: vk::PhysicalDevice,
            format: vk::Format,
            _: vk::ImageType,
            _: vk::ImageTiling,
            usage: Usage,
            _: vk::ImageCreateFlags,
            out: *mut vk::ImageFormatProperties,
        ) -> vk::Result {
            if usage != (cfg().image_usage | Usage::TRANSFER_DST) || format != cfg().image_format {
                return vk::Result::ERROR_FORMAT_NOT_SUPPORTED;
            }
            unsafe {
                (*out).max_extent = vk::Extent3D {
                    width: 3840,
                    height: 2160,
                    depth: 1,
                };
                (*out).sample_counts = vk::SampleCountFlags::TYPE_1;
                (*out).max_resource_size = 3840 * 2160 * 4;
            }
            vk::Result::SUCCESS
        }
        let support = Support {
            physical: vk::PhysicalDevice::null(),
            surface,
            image,
        };
        let original = cfg().old_swapchain(vk::SwapchainKHR::from_raw(7));
        assert!(unsafe { support.writable(&original, false) }.is_none());
        let next = unsafe { support.writable(&original, true) }.unwrap();
        assert!(next.image_usage == original.image_usage | Usage::TRANSFER_DST);
        assert!(original.image_usage == cfg().image_usage);
        assert_eq!(next.old_swapchain.as_raw(), 7);
        let chain = Chain::from_config(&next).unwrap();
        assert!(chain.readable && chain.writable);
        for rejected in [
            next,
            original.surface(vk::SurfaceKHR::from_raw(2)),
            original.surface(vk::SurfaceKHR::from_raw(3)),
            original.image_format(vk::Format::R8G8B8A8_UNORM),
            original.image_extent(vk::Extent2D {
                width: 7680,
                height: 4320,
            }),
            original.pre_transform(vk::SurfaceTransformFlagsKHR::ROTATE_90),
            original.flags(vk::SwapchainCreateFlagsKHR::PROTECTED),
            original
                .image_format(vk::Format::R8G8B8A8_UNORM)
                .image_color_space(vk::ColorSpaceKHR::HDR10_ST2084_EXT),
            original.present_mode(vk::PresentModeKHR::SHARED_CONTINUOUS_REFRESH),
        ] {
            assert!(unsafe { support.writable(&rejected, true) }.is_none());
        }
    }

    #[test]
    fn sdr_layouts_and_panel_capacity_are_independent_of_capture_size() {
        for (raw, expected) in [
            (37, Format::Rgba8),
            (43, Format::Rgba8),
            (44, Format::Bgra8),
            (50, Format::Bgra8),
            (64, Format::Rgb10A2),
            (58, Format::Bgr10A2),
        ] {
            let f = vk::Format::from_raw(raw);
            assert_eq!(format(f, vk::ColorSpaceKHR::SRGB_NONLINEAR), Some(expected));
            assert_eq!(
                format(f, vk::ColorSpaceKHR::HDR10_ST2084_EXT),
                match raw {
                    64 => Some(Format::Rgb10Pq),
                    58 => Some(Format::Bgr10Pq),
                    _ => None,
                }
            );
        }
        let chain = Chain::from_config(
            &cfg()
                .image_extent(vk::Extent2D {
                    width: 7680,
                    height: 4320,
                })
                .image_usage(Usage::TRANSFER_DST | Usage::COLOR_ATTACHMENT),
        )
        .unwrap();
        assert!(!chain.readable && chain.writable);
        let mut panel = Bitmap {
            revision: 1,
            x: 7678,
            y: 4319,
            width: 2,
            height: 1,
            pixels: Box::new([1, 2]),
        };
        assert!(fits(chain.size, &panel));
        panel.x = u32::MAX;
        assert!(!fits(chain.size, &panel));
        panel.x = 0;
        panel.width = 1;
        assert!(!fits(chain.size, &panel));
    }

    #[test]
    fn pending_uploads_remain_owned_until_their_fence_completes() {
        unsafe extern "system" fn status(_: vk::Device, fence: vk::Fence) -> vk::Result {
            match fence.as_raw() {
                1 => vk::Result::SUCCESS,
                2 => vk::Result::ERROR_DEVICE_LOST,
                _ => vk::Result::NOT_READY,
            }
        }
        let dev = unsafe {
            ash::Device::load_with(
                |name| {
                    if name == c"vkGetFenceStatus" {
                        status as *const std::ffi::c_void
                    } else {
                        std::ptr::null()
                    }
                },
                vk::Device::null(),
            )
        };
        let mut uploads = Uploads::default();
        assert!(matches!(unsafe { uploads.reserve(&dev) }, Ok(None)));
        uploads.slots.resize_with(MAX_UPLOADS, Slot::default);
        assert!(matches!(
            unsafe { uploads.reserve(&dev) },
            Err(vk::Result::NOT_READY)
        ));
        uploads.slots[1].fence = vk::Fence::from_raw(1);
        let done = unsafe { uploads.reserve(&dev) }.unwrap().unwrap();
        assert_eq!(done.fence.as_raw(), 1);
        uploads.slots[0].fence = vk::Fence::from_raw(2);
        assert!(matches!(
            unsafe { uploads.reserve(&dev) },
            Err(vk::Result::ERROR_DEVICE_LOST)
        ));
        assert_eq!(uploads.slots.len(), MAX_UPLOADS - 1);
    }
}
