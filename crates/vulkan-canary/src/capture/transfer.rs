//! Presentation transfers belong to a single Vulkan device and session.
use super::{Graphics, State, c_void, overlay, ptr};
use ash::vk::{
    self, AccessFlags as Access, Handle as _, ImageLayout as Layout, PipelineStageFlags as Stage,
};
use gatekit_session::capture::transport::{Transfer, timing::Mark};
use gatekit_session::overlay::Bitmap;

pub(super) struct Plan<'a> {
    pub bitmap: Option<&'a Bitmap>,
    pub readback: bool,
    pub mark: Option<Mark>,
}

#[derive(Clone, Copy)]
pub(super) struct Target {
    image: vk::Image,
    pub signal: vk::Semaphore,
}

unsafe fn swapchain_image(
    get: vk::PFN_vkGetSwapchainImagesKHR,
    device: vk::Device,
    chain: vk::SwapchainKHR,
    index: u32,
) -> Result<vk::Image, vk::Result> {
    let mut images = [vk::Image::null(); 32];
    let mut count = images.len() as u32;
    unsafe { get(device, chain, &mut count, images.as_mut_ptr()) }.result()?;
    if index >= count
        || count as usize > images.len()
        || images[index as usize] == vk::Image::null()
    {
        return Err(vk::Result::ERROR_INITIALIZATION_FAILED);
    }
    Ok(images[index as usize])
}

#[derive(Default)]
struct Upload {
    buffer: vk::Buffer,
    memory: vk::DeviceMemory,
    size: u64,
    revision: Option<u64>,
}

impl Upload {
    unsafe fn release(self, dev: &ash::Device) {
        unsafe {
            dev.destroy_buffer(self.buffer, None);
            dev.free_memory(self.memory, None);
        }
    }

    // The caller exclusively owns a new or fence-complete slot. The packed
    // pixels are immutable and a revision identifies the complete bitmap.
    unsafe fn prepare(&mut self, g: &Graphics, bitmap: &Bitmap) -> Result<(), vk::Result> {
        let size = size_of_val(bitmap.pixels.as_ref()) as u64;
        unsafe {
            if self.size != size {
                std::mem::take(self).release(&g.api);
                g.buffer(
                    &mut self.buffer,
                    &mut self.memory,
                    size,
                    vk::BufferUsageFlags::TRANSFER_SRC,
                )?;
                self.size = size;
            }
            if self.revision != Some(bitmap.revision) {
                let dst = g
                    .api
                    .map_memory(self.memory, 0, size, vk::MemoryMapFlags::empty())?;
                ptr::copy_nonoverlapping(bitmap.pixels.as_ptr(), dst.cast(), bitmap.pixels.len());
                g.api.unmap_memory(self.memory);
                self.revision = Some(bitmap.revision);
            }
        }
        Ok(())
    }
}

#[derive(Default)]
pub(super) struct CopyPair(vk::QueryPool);

impl CopyPair {
    pub(super) unsafe fn begin(
        &mut self,
        dev: &ash::Device,
        cmd: vk::CommandBuffer,
    ) -> Result<(), vk::Result> {
        unsafe {
            if self.0 == vk::QueryPool::null() {
                self.0 = dev.create_query_pool(
                    &vk::QueryPoolCreateInfo::default()
                        .query_type(vk::QueryType::TIMESTAMP)
                        .query_count(2),
                    None,
                )?;
            }
            dev.cmd_reset_query_pool(cmd, self.0, 0, 2);
            dev.cmd_write_timestamp(cmd, Stage::TRANSFER, self.0, 0);
        }
        Ok(())
    }
    pub(super) unsafe fn end(&self, dev: &ash::Device, cmd: vk::CommandBuffer) {
        unsafe {
            dev.cmd_write_timestamp(cmd, Stage::TRANSFER, self.0, 1);
        }
    }
    pub(super) unsafe fn read(&self, dev: &ash::Device) -> Result<[u64; 2], vk::Result> {
        let mut ticks = [0; 2];
        unsafe {
            dev.get_query_pool_results(self.0, 0, &mut ticks, vk::QueryResultFlags::TYPE_64)?;
        }
        Ok(ticks)
    }
    pub(super) unsafe fn release(&mut self, dev: &ash::Device) {
        if self.0 != vk::QueryPool::null() {
            unsafe {
                dev.destroy_query_pool(std::mem::take(&mut self.0), None);
            }
        }
    }
}

#[derive(Default)]
pub(super) struct Slot {
    queries: CopyPair,
    marker: Option<(Mark, u8, f64)>,
    pool: vk::CommandPool,
    cmd: vk::CommandBuffer,
    staging: vk::Buffer,
    upload: Option<Upload>,
    pub(super) overlay_revision: Option<u64>,
    pub(super) overlay_skipped: u64,
    family: u32,
    pub(super) memory: vk::DeviceMemory,
    pub(super) fence: vk::Fence,
    pub(super) size: u64,
}

impl Slot {
    /// Both copies share the application's waits and the presentation signal.
    /// Capture reads the final image, including the region written above it.
    unsafe fn record(
        &mut self,
        dev: &ash::Device,
        image: vk::Image,
        [width, height]: [u32; 2],
        bitmap: Option<&Bitmap>,
        timing: Option<(Mark, u8, f64)>,
    ) -> Result<(), vk::Result> {
        let cmd = self.cmd;
        let range = vk::ImageSubresourceRange::default()
            .aspect_mask(vk::ImageAspectFlags::COLOR)
            .level_count(1)
            .layer_count(1);
        let bar = vk::ImageMemoryBarrier::default()
            .src_queue_family_index(vk::QUEUE_FAMILY_IGNORED)
            .dst_queue_family_index(vk::QUEUE_FAMILY_IGNORED)
            .image(image)
            .subresource_range(range);
        let sub = vk::ImageSubresourceLayers::default()
            .aspect_mask(vk::ImageAspectFlags::COLOR)
            .layer_count(1);
        let mut layout = Layout::PRESENT_SRC_KHR;
        let mut access = Access::MEMORY_WRITE;
        self.marker = None;
        self.overlay_revision = None;
        unsafe {
            if let Some(bitmap) = bitmap {
                let upload = self
                    .upload
                    .as_ref()
                    .ok_or(vk::Result::ERROR_INITIALIZATION_FAILED)?;
                dev.cmd_pipeline_barrier(
                    cmd,
                    Stage::ALL_COMMANDS,
                    Stage::TRANSFER,
                    vk::DependencyFlags::empty(),
                    &[],
                    &[],
                    &[bar
                        .old_layout(layout)
                        .new_layout(Layout::TRANSFER_DST_OPTIMAL)
                        .src_access_mask(access)
                        .dst_access_mask(Access::TRANSFER_WRITE)],
                );
                layout = Layout::TRANSFER_DST_OPTIMAL;
                access = Access::TRANSFER_WRITE;
                let region = vk::BufferImageCopy::default()
                    .image_subresource(sub)
                    .image_offset(vk::Offset3D {
                        x: bitmap.x as i32,
                        y: bitmap.y as i32,
                        z: 0,
                    })
                    .image_extent(vk::Extent3D {
                        width: bitmap.width,
                        height: bitmap.height,
                        depth: 1,
                    });
                dev.cmd_copy_buffer_to_image(cmd, upload.buffer, image, layout, &[region]);
                self.overlay_revision = Some(bitmap.revision);
            }
            let mut host = None;
            if self.size != 0 {
                dev.cmd_pipeline_barrier(
                    cmd,
                    Stage::ALL_COMMANDS,
                    Stage::TRANSFER,
                    vk::DependencyFlags::empty(),
                    &[],
                    &[],
                    &[bar
                        .old_layout(layout)
                        .new_layout(Layout::TRANSFER_SRC_OPTIMAL)
                        .src_access_mask(Access::MEMORY_WRITE)
                        .dst_access_mask(Access::TRANSFER_READ)],
                );
                layout = Layout::TRANSFER_SRC_OPTIMAL;
                access = Access::TRANSFER_READ;
                let region = vk::BufferImageCopy::default()
                    .image_subresource(sub)
                    .image_extent(vk::Extent3D {
                        width,
                        height,
                        depth: 1,
                    });
                if timing.is_some() {
                    match self.queries.begin(dev, cmd) {
                        Ok(()) => self.marker = timing,
                        Err(vk::Result::ERROR_DEVICE_LOST) => {
                            return Err(vk::Result::ERROR_DEVICE_LOST);
                        }
                        Err(_) => {}
                    }
                } else {
                    self.queries.release(dev);
                }
                dev.cmd_copy_image_to_buffer(cmd, image, layout, self.staging, &[region]);
                if self.marker.is_some() {
                    self.queries.end(dev, cmd);
                }
                host = Some(
                    vk::BufferMemoryBarrier::default()
                        .src_queue_family_index(vk::QUEUE_FAMILY_IGNORED)
                        .dst_queue_family_index(vk::QUEUE_FAMILY_IGNORED)
                        .buffer(self.staging)
                        .size(self.size)
                        .src_access_mask(Access::TRANSFER_WRITE)
                        .dst_access_mask(Access::HOST_READ),
                );
            }
            dev.cmd_pipeline_barrier(
                cmd,
                Stage::TRANSFER,
                Stage::HOST | Stage::BOTTOM_OF_PIPE,
                vk::DependencyFlags::empty(),
                &[],
                host.as_slice(),
                &[bar
                    .old_layout(layout)
                    .new_layout(Layout::PRESENT_SRC_KHR)
                    .src_access_mask(access)],
            );
        }
        Ok(())
    }

    /// Only the readback worker calls this after the transfer fence.
    pub(super) unsafe fn report(
        &self,
        dev: &ash::Device,
        transfer: &Transfer,
    ) -> Result<(), vk::Result> {
        if let Some((mark, bits, period)) = self.marker {
            match unsafe { self.queries.read(dev) } {
                Ok(ticks) => mark.copy_ready(transfer, ticks, bits, period),
                Err(vk::Result::ERROR_DEVICE_LOST) => return Err(vk::Result::ERROR_DEVICE_LOST),
                Err(_) => {}
            }
        }
        Ok(())
    }
    unsafe fn submission(
        self,
        dev: &ash::Device,
        state: &mut State,
        result: Result<vk::Semaphore, vk::Result>,
    ) -> Result<(Self, vk::Semaphore), vk::Result> {
        match result {
            Ok(sem) => Ok((self, sem)),
            Err(vk::Result::ERROR_DEVICE_LOST) => {
                // A lost submit can still own its command buffer and
                // original waits. Retain the allocation until teardown.
                state.lost_submission = Some(self);
                Err(vk::Result::ERROR_DEVICE_LOST)
            }
            Err(error) => {
                unsafe { self.release(dev) };
                Err(error)
            }
        }
    }

    pub(super) unsafe fn release(mut self, dev: &ash::Device) {
        // Null Vulkan handles are valid for these destruction commands.
        unsafe {
            dev.destroy_fence(self.fence, None);
            dev.destroy_command_pool(self.pool, None);
            self.queries.release(dev);
            if let Some(upload) = self.upload {
                upload.release(dev);
            }
            dev.destroy_buffer(self.staging, None);
            dev.free_memory(self.memory, None);
        }
    }
}

impl Graphics {
    // Record handles in the slot immediately so every failure path can retire
    // a partially constructed buffer together with its command pool.
    unsafe fn buffer(
        &self,
        buffer: &mut vk::Buffer,
        memory: &mut vk::DeviceMemory,
        size: u64,
        usage: vk::BufferUsageFlags,
    ) -> Result<(), vk::Result> {
        let dev = &self.api;
        unsafe {
            *buffer = dev.create_buffer(
                &vk::BufferCreateInfo::default()
                    .size(size)
                    .usage(usage)
                    .sharing_mode(vk::SharingMode::EXCLUSIVE),
                None,
            )?;
            let req = dev.get_buffer_memory_requirements(*buffer);
            if usage == vk::BufferUsageFlags::TRANSFER_SRC && req.size > overlay::MAX_BYTES {
                return Err(vk::Result::ERROR_OUT_OF_DEVICE_MEMORY);
            }
            let mt = (0..self.props.memory_type_count)
                .filter(|i| req.memory_type_bits & (1 << i) != 0)
                .filter(|i| {
                    self.props.memory_types[*i as usize]
                        .property_flags
                        .contains(
                            vk::MemoryPropertyFlags::HOST_VISIBLE
                                | vk::MemoryPropertyFlags::HOST_COHERENT,
                        )
                })
                .max_by_key(|i| {
                    self.props.memory_types[*i as usize]
                        .property_flags
                        .contains(vk::MemoryPropertyFlags::HOST_CACHED)
                })
                .ok_or(vk::Result::ERROR_FEATURE_NOT_PRESENT)?;
            *memory = dev.allocate_memory(
                &vk::MemoryAllocateInfo::default()
                    .allocation_size(req.size)
                    .memory_type_index(mt),
                None,
            )?;
            dev.bind_buffer_memory(*buffer, *memory, 0)
        }
    }

    pub(super) unsafe fn copy(
        &self,
        state: &mut State,
        (q, family): (vk::Queue, u32),
        (chain, index): (vk::SwapchainKHR, u32),
        info: &vk::PresentInfoKHR<'_>,
        available: Option<Slot>,
        plan: Plan<'_>,
    ) -> Result<(Slot, vk::Semaphore), vk::Result> {
        let g = self;
        let c = state.chains[&chain];
        let dev = &self.api;
        let [width, height] = c.size;
        let size = if plan.readback {
            u64::from(width) * u64::from(height) * 4
        } else {
            0
        };
        let mut slot = match available {
            Some(s) if s.size == size && s.family == family => s,
            other => {
                if let Some(old) = other {
                    unsafe { old.release(dev) };
                }
                Slot {
                    size,
                    family,
                    ..Default::default()
                }
            }
        };
        unsafe {
            let result = (|| -> Result<vk::Semaphore, vk::Result> {
                // A presentation signal is reusable when this exact image
                // is reacquired. Transfer fences govern staging independently.
                let Target { image, signal } = match state.targets.entry((chain, index)) {
                    std::collections::hash_map::Entry::Occupied(e) => *e.get(),
                    std::collections::hash_map::Entry::Vacant(e) => {
                        let image = swapchain_image(g.images, dev.handle(), chain, index)?;
                        let signal =
                            dev.create_semaphore(&vk::SemaphoreCreateInfo::default(), None)?;
                        *e.insert(Target { image, signal })
                    }
                };
                if slot.pool == vk::CommandPool::null() {
                    slot.pool = dev.create_command_pool(
                        &vk::CommandPoolCreateInfo::default()
                            .queue_family_index(family)
                            .flags(vk::CommandPoolCreateFlags::TRANSIENT),
                        None,
                    )?;
                    slot.cmd = dev.allocate_command_buffers(
                        &vk::CommandBufferAllocateInfo::default()
                            .command_pool(slot.pool)
                            .level(vk::CommandBufferLevel::PRIMARY)
                            .command_buffer_count(1),
                    )?[0];
                    (g.init)(dev.handle(), slot.cmd.as_raw() as *mut c_void).result()?;
                    if plan.readback {
                        g.buffer(
                            &mut slot.staging,
                            &mut slot.memory,
                            size,
                            vk::BufferUsageFlags::TRANSFER_DST,
                        )?;
                    }
                    slot.fence = dev.create_fence(&vk::FenceCreateInfo::default(), None)?;
                } else {
                    dev.reset_fences(&[slot.fence])?;
                    dev.reset_command_pool(slot.pool, vk::CommandPoolResetFlags::empty())?;
                }
                let mut bitmap = plan.bitmap;
                if let Some(panel) = bitmap
                    && let Err(error) = slot.upload.get_or_insert_default().prepare(g, panel)
                {
                    if error == vk::Result::ERROR_DEVICE_LOST || !plan.readback {
                        return Err(error);
                    }
                    // A failed upload must not suppress an independent capture.
                    slot.upload.take().unwrap().release(dev);
                    bitmap = None;
                    state.uploads.skipped = state.uploads.skipped.saturating_add(1);
                }
                slot.overlay_skipped = state.uploads.skipped;
                let cmd = slot.cmd;
                dev.begin_command_buffer(
                    cmd,
                    &vk::CommandBufferBeginInfo::default()
                        .flags(vk::CommandBufferUsageFlags::ONE_TIME_SUBMIT),
                )?;
                let bits = g.families[family as usize].timestamp_valid_bits;
                let period = g.timestamp_period_ns;
                let timing = plan
                    .mark
                    .filter(|_| (1..=64).contains(&bits) && period.is_finite() && period > 0.)
                    .map(|mark| (mark, bits as u8, period));
                slot.record(dev, image, c.size, bitmap, timing)?;
                dev.end_command_buffer(cmd)?;
                let waits = if info.wait_semaphore_count == 0 {
                    &[][..]
                } else {
                    std::slice::from_raw_parts(
                        info.p_wait_semaphores,
                        info.wait_semaphore_count as usize,
                    )
                };
                let stages = [Stage::ALL_COMMANDS; 64];
                let submit = vk::SubmitInfo::default()
                    .wait_semaphores(waits)
                    .wait_dst_stage_mask(&stages[..waits.len()])
                    .command_buffers(std::slice::from_ref(&cmd))
                    .signal_semaphores(std::slice::from_ref(&signal));
                dev.queue_submit(q, &[submit], slot.fence)?;
                Ok(signal)
            })();
            slot.submission(dev, state, result)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering::Relaxed};

    #[test]
    fn image_lookup_preserves_device_loss_and_rejects_partial_lists() {
        unsafe extern "system" fn get(
            _: vk::Device,
            chain: vk::SwapchainKHR,
            count: *mut u32,
            images: *mut vk::Image,
        ) -> vk::Result {
            if chain.as_raw() == 1 {
                return vk::Result::ERROR_DEVICE_LOST;
            }
            unsafe {
                *count = 1;
                *images = vk::Image::from_raw(31);
            }
            if chain.as_raw() == 2 {
                vk::Result::INCOMPLETE
            } else {
                vk::Result::SUCCESS
            }
        }
        let lookup = |chain, index| unsafe {
            swapchain_image(
                get,
                vk::Device::null(),
                vk::SwapchainKHR::from_raw(chain),
                index,
            )
        };
        assert!(matches!(lookup(1, 0), Err(vk::Result::ERROR_DEVICE_LOST)));
        assert!(matches!(lookup(2, 0), Err(vk::Result::INCOMPLETE)));
        assert!(matches!(
            lookup(3, 1),
            Err(vk::Result::ERROR_INITIALIZATION_FAILED)
        ));
        assert_eq!(lookup(3, 0).unwrap().as_raw(), 31);
    }

    #[test]
    fn presentation_orders_the_region_before_optional_full_readback() {
        #[derive(Debug, PartialEq, Eq)]
        enum Step {
            Transition(i32, i32, u32),
            Region(i32, i32, i32, u32, u32),
            Read(i32, u32, u32),
        }
        thread_local! {
            static STEPS: std::cell::RefCell<Vec<Step>> = const {std::cell::RefCell::new(Vec::new())};
        }
        unsafe extern "system" fn barrier(
            _: vk::CommandBuffer,
            _: Stage,
            _: Stage,
            _: vk::DependencyFlags,
            _: u32,
            _: *const vk::MemoryBarrier<'_>,
            buffers: u32,
            _: *const vk::BufferMemoryBarrier<'_>,
            _: u32,
            image: *const vk::ImageMemoryBarrier<'_>,
        ) {
            let bar = unsafe { &*image };
            STEPS.with_borrow_mut(|v| {
                v.push(Step::Transition(
                    bar.old_layout.as_raw(),
                    bar.new_layout.as_raw(),
                    buffers,
                ))
            });
        }
        unsafe extern "system" fn upload(
            _: vk::CommandBuffer,
            _: vk::Buffer,
            _: vk::Image,
            layout: Layout,
            _: u32,
            region: *const vk::BufferImageCopy,
        ) {
            let region = unsafe { &*region };
            let p = region.image_offset;
            let s = region.image_extent;
            STEPS.with_borrow_mut(|v| {
                v.push(Step::Region(layout.as_raw(), p.x, p.y, s.width, s.height))
            });
        }
        unsafe extern "system" fn read(
            _: vk::CommandBuffer,
            _: vk::Image,
            layout: Layout,
            _: vk::Buffer,
            _: u32,
            region: *const vk::BufferImageCopy,
        ) {
            let s = unsafe { (*region).image_extent };
            STEPS.with_borrow_mut(|v| v.push(Step::Read(layout.as_raw(), s.width, s.height)));
        }
        let dev = unsafe {
            ash::Device::load_with(
                |name| match name.to_bytes() {
                    b"vkCmdPipelineBarrier" => barrier as *const c_void,
                    b"vkCmdCopyBufferToImage" => upload as *const c_void,
                    b"vkCmdCopyImageToBuffer" => read as *const c_void,
                    _ => ptr::null(),
                },
                vk::Device::null(),
            )
        };
        let panel = Bitmap {
            revision: 17,
            x: 4,
            y: 5,
            width: 2,
            height: 1,
            pixels: Box::new([1, 2]),
        };
        let mut slot = Slot {
            upload: Some(Upload::default()),
            ..Default::default()
        };
        let mut record = |bitmap: Option<&Bitmap>, capture: bool| {
            slot.size = if capture { 64 * 48 * 4 } else { 0 };
            unsafe { slot.record(&dev, vk::Image::null(), [64, 48], bitmap, None) }.unwrap();
            assert_eq!(slot.overlay_revision, bitmap.map(|b| b.revision));
            STEPS.take()
        };
        use Step::*;
        let present = Layout::PRESENT_SRC_KHR.as_raw();
        let dst = Layout::TRANSFER_DST_OPTIMAL.as_raw();
        let src = Layout::TRANSFER_SRC_OPTIMAL.as_raw();
        assert_eq!(
            record(Some(&panel), true),
            [
                Transition(present, dst, 0),
                Region(dst, 4, 5, 2, 1),
                Transition(dst, src, 0),
                Read(src, 64, 48),
                Transition(src, present, 1),
            ]
        );
        assert_eq!(
            record(Some(&panel), false),
            [
                Transition(present, dst, 0),
                Region(dst, 4, 5, 2, 1),
                Transition(dst, present, 0),
            ]
        );
        assert_eq!(
            record(None, true),
            [
                Transition(present, src, 0),
                Read(src, 64, 48),
                Transition(src, present, 1),
            ]
        );
    }

    #[test]
    fn lost_submit_keeps_resources_until_device_teardown() {
        static RETIRED: AtomicUsize = AtomicUsize::new(0);
        unsafe extern "system" fn submit(
            _: vk::Queue,
            _: u32,
            _: *const vk::SubmitInfo<'_>,
            _: vk::Fence,
        ) -> vk::Result {
            vk::Result::ERROR_DEVICE_LOST
        }
        unsafe extern "system" fn fence(
            _: vk::Device,
            _: vk::Fence,
            _: *const vk::AllocationCallbacks<'_>,
        ) {
            RETIRED.fetch_add(1, Relaxed);
        }
        unsafe extern "system" fn pool(
            _: vk::Device,
            _: vk::CommandPool,
            _: *const vk::AllocationCallbacks<'_>,
        ) {
            RETIRED.fetch_add(1, Relaxed);
        }
        unsafe extern "system" fn buffer(
            _: vk::Device,
            _: vk::Buffer,
            _: *const vk::AllocationCallbacks<'_>,
        ) {
            RETIRED.fetch_add(1, Relaxed);
        }
        unsafe extern "system" fn memory(
            _: vk::Device,
            _: vk::DeviceMemory,
            _: *const vk::AllocationCallbacks<'_>,
        ) {
            RETIRED.fetch_add(1, Relaxed);
        }
        let dev = unsafe {
            ash::Device::load_with(
                |name| match name.to_bytes() {
                    b"vkQueueSubmit" => submit as *const c_void,
                    b"vkDestroyFence" => fence as *const c_void,
                    b"vkDestroyCommandPool" => pool as *const c_void,
                    b"vkDestroyBuffer" => buffer as *const c_void,
                    b"vkFreeMemory" => memory as *const c_void,
                    _ => ptr::null(),
                },
                vk::Device::null(),
            )
        };
        let mut state = State::default();
        let slot = Slot {
            fence: vk::Fence::from_raw(9),
            upload: Some(Upload::default()),
            ..Default::default()
        };
        let lost = unsafe { dev.queue_submit(vk::Queue::null(), &[], slot.fence) }
            .map(|_| vk::Semaphore::null());
        assert!(matches!(
            unsafe { slot.submission(&dev, &mut state, lost) },
            Err(vk::Result::ERROR_DEVICE_LOST)
        ));
        assert_eq!(RETIRED.load(Relaxed), 0);
        state.disable();
        let retained = state.lost_submission.take().unwrap();
        assert_eq!(retained.fence.as_raw(), 9);
        unsafe { retained.release(&dev) };
        assert_eq!(RETIRED.load(Relaxed), 6);
        let rejected = Err(vk::Result::ERROR_OUT_OF_HOST_MEMORY);
        assert!(unsafe { Slot::default().submission(&dev, &mut state, rejected) }.is_err());
        assert!(state.lost_submission.is_none());
        assert_eq!(RETIRED.load(Relaxed), 10);
    }
}
