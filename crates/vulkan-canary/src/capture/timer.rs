//! Independent bottom-of-pipe timestamps on one graphics queue.
//! No application waits or signals are consumed by a diagnostic marker.
use super::{Graphics, Publisher, c_void};
use ash::vk::{self, Handle as _};
use gatekit_session::capture::transport::timing::{GpuPoint, Mark};
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};

const MAX: usize = 8;
static STREAM: AtomicU64 = AtomicU64::new(1);

#[derive(Default)]
pub(super) struct Timers {
    slots: Vec<Slot>,
    stream: u64,
    queue: vk::Queue,
    failed_lease: Option<u64>,
}

#[derive(Default)]
struct Slot {
    fence: vk::Fence,
    queries: vk::QueryPool,
    pool: vk::CommandPool,
    command: vk::CommandBuffer,
    family: u32,
    pending: Option<(Mark, GpuPoint)>,
}
impl Slot {
    unsafe fn build(
        &mut self,
        dev: &ash::Device,
        family: u32,
        init: impl FnOnce(vk::CommandBuffer) -> vk::Result,
    ) -> Result<(), vk::Result> {
        unsafe {
            self.family = family;
            self.fence = dev.create_fence(&vk::FenceCreateInfo::default(), None)?;
            self.queries = dev.create_query_pool(
                &vk::QueryPoolCreateInfo::default()
                    .query_type(vk::QueryType::TIMESTAMP)
                    .query_count(1),
                None,
            )?;
            self.pool = dev.create_command_pool(
                &vk::CommandPoolCreateInfo::default().queue_family_index(family),
                None,
            )?;
            self.command = dev.allocate_command_buffers(
                &vk::CommandBufferAllocateInfo::default()
                    .command_pool(self.pool)
                    .level(vk::CommandBufferLevel::PRIMARY)
                    .command_buffer_count(1),
            )?[0];
            init(self.command).result()?;
            dev.begin_command_buffer(self.command, &vk::CommandBufferBeginInfo::default())?;
            dev.cmd_reset_query_pool(self.command, self.queries, 0, 1);
            dev.cmd_write_timestamp(
                self.command,
                vk::PipelineStageFlags::BOTTOM_OF_PIPE,
                self.queries,
                0,
            );
            dev.end_command_buffer(self.command)
        }
    }
    unsafe fn submit(&self, dev: &ash::Device, queue: vk::Queue) -> Result<(), vk::Result> {
        let commands = [self.command];
        let info = vk::SubmitInfo::default().command_buffers(&commands);
        unsafe { dev.queue_submit(queue, &[info], self.fence) }
    }
    unsafe fn read(&self, api: &ash::Device) -> Result<u64, vk::Result> {
        let mut data = [0u64];
        unsafe {
            api.get_query_pool_results(self.queries, 0, &mut data, vk::QueryResultFlags::TYPE_64)?;
        }
        Ok(data[0])
    }

    unsafe fn release(self, api: &ash::Device) {
        unsafe {
            api.destroy_command_pool(self.pool, None);
            api.destroy_query_pool(self.queries, None);
            api.destroy_fence(self.fence, None);
        }
    }

    unsafe fn poll(
        &mut self,
        api: &ash::Device,
        publisher: &Publisher,
        frame: u64,
        active: bool,
    ) -> Result<(), vk::Result> {
        if self.pending.is_none() || !unsafe { api.get_fence_status(self.fence)? } {
            return Ok(());
        }
        // Only read a reused pool after its reset and timestamp commands
        // have completed, even if the old query was already available.
        if let Some((mark, mut point)) = self.pending.take()
            && active
        {
            point.ticks = unsafe { self.read(api)? };
            point.observed = frame;
            mark.ready(publisher, point);
        }
        Ok(())
    }
}

impl Timers {
    pub(super) fn empty(&self) -> bool {
        self.slots.is_empty()
    }
    pub(super) unsafe fn release(self, dev: &ash::Device) {
        for slot in self.slots {
            unsafe {
                slot.release(dev);
            }
        }
    }
    pub(super) unsafe fn sample(
        &mut self,
        g: &Graphics,
        publisher: &Publisher,
        marker: Option<Mark>,
        route: (vk::Queue, u32),
        point: GpuPoint,
    ) -> Result<(), vk::Result> {
        let (queue, family) = route;
        let mut point = point;
        let dev = &g.api;
        for slot in &mut self.slots {
            unsafe {
                slot.poll(dev, publisher, point.frame, marker.is_some())?;
            }
        }
        let armed = marker.filter(|m| {
            Some(m.lease()) != self.failed_lease
                && point.bits > 0
                && point.bits <= 64
                && point.period_ns.is_finite()
                && point.period_ns > 0.
        });
        for i in (0..self.slots.len()).rev() {
            let s = &self.slots[i];
            if s.pending.is_none() && (armed.is_none() || s.family != family) {
                unsafe {
                    self.slots.swap_remove(i).release(dev);
                }
            }
        }
        let Some(mark) = armed else { return Ok(()) };
        if self.queue != queue {
            self.queue = queue;
            self.stream = STREAM.fetch_add(1, Relaxed);
        }
        point.stream = self.stream;
        let slot = if let Some(s) = self.slots.iter_mut().find(|s| s.pending.is_none()) {
            unsafe {
                dev.reset_fences(&[s.fence])?;
            }
            s
        } else {
            if self.slots.len() >= MAX {
                return Ok(());
            }
            let mut s = Slot::default();
            if let Err(e) = unsafe {
                s.build(dev, family, |cmd| {
                    (g.init)(dev.handle(), cmd.as_raw() as *mut c_void)
                })
            } {
                unsafe {
                    s.release(dev);
                }
                return Err(e);
            }
            self.slots.push(s);
            self.slots.last_mut().unwrap()
        };
        let result = unsafe { slot.submit(dev, queue) };
        if result.is_ok() || result == Err(vk::Result::ERROR_DEVICE_LOST) {
            // A lost submission still owns every object until retirement.
            slot.pending = Some((mark, point));
        }
        result
    }
    pub(super) fn failed(&mut self, mark: Option<Mark>) {
        self.failed_lease = mark.map(Mark::lease);
    }
}

#[cfg(test)]
mod tests;
