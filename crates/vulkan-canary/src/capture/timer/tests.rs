use super::*;
use windows_sys::{
    Win32::{
        Foundation::{FreeLibrary, HMODULE},
        System::LibraryLoader::*,
    },
    core::{s, w},
};

#[test]
fn a_marker_cannot_consume_the_present_waits() {
    unsafe extern "system" fn submit(
        _: vk::Queue,
        count: u32,
        ptr: *const vk::SubmitInfo<'_>,
        fence: vk::Fence,
    ) -> vk::Result {
        if count != 1 || fence.as_raw() != 2 {
            return vk::Result::ERROR_INITIALIZATION_FAILED;
        }
        let cmd = unsafe { &*ptr };
        if cmd.wait_semaphore_count != 0
            || cmd.signal_semaphore_count != 0
            || cmd.command_buffer_count != 1
            || unsafe { *cmd.p_command_buffers }.as_raw() != 7
        {
            return vk::Result::ERROR_INITIALIZATION_FAILED;
        }
        vk::Result::ERROR_DEVICE_LOST
    }
    let device = unsafe {
        ash::Device::load_with(
            |name| match name.to_bytes() {
                b"vkQueueSubmit" => submit as *const c_void,
                _ => std::ptr::null(),
            },
            vk::Device::null(),
        )
    };
    let slot = Slot {
        fence: vk::Fence::from_raw(2),
        command: vk::CommandBuffer::from_raw(7),
        ..Default::default()
    };
    assert_eq!(
        unsafe { slot.submit(&device, vk::Queue::null()) },
        Err(vk::Result::ERROR_DEVICE_LOST)
    );
}

struct Loader(HMODULE);
impl Drop for Loader {
    fn drop(&mut self) {
        unsafe {
            FreeLibrary(self.0);
        }
    }
}

#[test]
#[ignore = "requires a local Vulkan graphics queue with timestamp support"]
fn physical_queue_markers() -> Result<(), Box<dyn std::error::Error>> {
    for name in [
        "GATEKIT_CAPTURE_DIR",
        "VK_INSTANCE_LAYERS",
        "VK_LAYER_PATH",
        "VK_LOADER_LAYERS_ENABLE",
    ] {
        if std::env::var_os(name).is_some() {
            return Err("Use an isolated normal Vulkan loader environment".into());
        }
    }
    unsafe {
        let lib = LoadLibraryExW(
            w!("vulkan-1.dll"),
            std::ptr::null_mut(),
            LOAD_LIBRARY_SEARCH_SYSTEM32,
        );
        if lib.is_null() {
            return Err(std::io::Error::last_os_error().into());
        }
        let loader = Loader(lib);
        let address =
            GetProcAddress(loader.0, s!("vkGetInstanceProcAddr")).ok_or("Missing Vulkan entry")?;
        let entry = ash::Entry::from_static_fn(ash::StaticFn {
            get_instance_proc_addr: std::mem::transmute::<
                unsafe extern "system" fn() -> isize,
                vk::PFN_vkGetInstanceProcAddr,
            >(address),
        });
        let instance = entry.create_instance(&vk::InstanceCreateInfo::default(), None)?;
        let result = exercise(&instance);
        instance.destroy_instance(None);
        result
    }
}

unsafe fn exercise(instance: &ash::Instance) -> Result<(), Box<dyn std::error::Error>> {
    unsafe {
        let (physical, family, bits) = instance
            .enumerate_physical_devices()?
            .into_iter()
            .find_map(|dev| {
                let props = instance.get_physical_device_queue_family_properties(dev);
                props
                    .iter()
                    .enumerate()
                    .find(|(_, prop)| {
                        prop.queue_flags.contains(vk::QueueFlags::GRAPHICS)
                            && prop.timestamp_valid_bits >= 36
                    })
                    .map(|(i, p)| (dev, i as u32, p.timestamp_valid_bits))
            })
            .ok_or("Timestamped graphics queue unavailable")?;
        let physical_props = instance.get_physical_device_properties(physical);
        let period = physical_props.limits.timestamp_period;
        let queues = [vk::DeviceQueueCreateInfo::default()
            .queue_family_index(family)
            .queue_priorities(&[1.])];
        let api = instance.create_device(
            physical,
            &vk::DeviceCreateInfo::default().queue_create_infos(&queues),
            None,
        )?;
        let queue = api.get_device_queue(family, 0);
        let mut slot = Slot::default();
        let mut pair = super::super::transfer::CopyPair::default();
        let outcome = (|| -> Result<(), vk::Result> {
            // The ordinary loader initializes command buffers for an application.
            slot.build(&api, family, |_| vk::Result::SUCCESS)?;
            let mut readings = [0u64; 3];
            for value in &mut readings {
                slot.submit(&api, queue)?;
                // Only this offscreen test waits on its own command buffer.
                api.wait_for_fences(&[slot.fence], true, 2_000_000_000)?;
                *value = slot.read(&api)?;
                api.reset_fences(&[slot.fence])?;
            }
            eprintln!("Queue {family}, {bits} bits, {period} ns per tick, markers {readings:?}");
            if readings.windows(2).any(|pair| pair[0] == pair[1]) || period <= 0. {
                return Err(vk::Result::ERROR_INITIALIZATION_FAILED);
            }
            api.reset_command_pool(slot.pool, vk::CommandPoolResetFlags::empty())?;
            api.begin_command_buffer(slot.command, &vk::CommandBufferBeginInfo::default())?;
            pair.begin(&api, slot.command)?;
            // The empty bracket tests timestamp lifetime and availability.
            // This offscreen device has no presentation image to transfer.
            pair.end(&api, slot.command);
            api.end_command_buffer(slot.command)?;
            slot.submit(&api, queue)?;
            api.wait_for_fences(&[slot.fence], true, 2_000_000_000)?;
            eprintln!("Empty transfer bracket {:?}", pair.read(&api)?);
            Ok(())
        })();
        let idle = api.device_wait_idle();
        slot.release(&api);
        pair.release(&api);
        api.destroy_device(None);
        idle?;
        outcome?;
        Ok(())
    }
}
