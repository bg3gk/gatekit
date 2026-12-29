//! In-process requests share the renderer's staging ring and completion worker.
//! The Player DLL contains both the Host and the selected publisher. A second
//! DLL, a different process or a missing layer has no access to this channel.
use super::{Channel, MAX_BYTES, RESPONSE_LIMIT, Transfer, counter_time};
use serde_json::Value;
use std::{
    io,
    sync::{
        Arc, Mutex, OnceLock, Weak,
        atomic::{AtomicU64, Ordering::*},
        mpsc,
    },
    time::Instant,
};

static PLAYER: OnceLock<(Weak<Channel>, bool)> = OnceLock::new();
const MAX_RGB: u32 = 32 * 1024;

#[cfg(test)]
mod tests;

pub(super) fn attach(channel: &Arc<Channel>, vulkan: bool) {
    let _ = PLAYER.set((Arc::downgrade(channel), vulkan));
}

/// Width and height refer to the whole surface. Pixels are only the requested
/// rectangle, tightly packed as top-down sRGB8 triples.
#[derive(Debug)]
pub struct Frame {
    pub session: u128,
    pub generation: u64,
    pub frame: u64,
    pub width: u32,
    pub height: u32,
    pub format: u32,
    pub vulkan: bool,
    pub qpc_100ns: u64,
    pub submit_us: u64,
    pub readback_us: u64,
    pub copy_us: u64,
    pub pixels: Vec<u8>,
}

/// Dropping a ticket cancels an unclaimed request. An already submitted copy
/// still retires on the renderer's worker, without access to a successor.
pub struct Ticket {
    channel: Arc<Channel>,
    id: u64,
    generation: u64,
    started: Instant,
    result: mpsc::Receiver<Frame>,
}

impl Drop for Ticket {
    fn drop(&mut self) {
        let inbox = &self.channel.local;
        if inbox
            .id
            .compare_exchange(self.id, 0, AcqRel, Acquire)
            .is_ok()
            && let Ok(mut slot) = inbox.job.try_lock()
            && inbox.pending() == 0
        {
            slot.take();
        }
    }
}

impl Ticket {
    /// Expiry releases capacity even if the submitting owner never collects.
    pub fn expired(&self) -> bool {
        self.channel.header().generation.load(Acquire) != self.generation
            || self.started.elapsed() >= RESPONSE_LIMIT
    }

    pub fn try_take(&self) -> io::Result<Option<Frame>> {
        let result = self.result.try_recv();
        if self.expired() {
            return Err(io::Error::other("Renderer surface or capture expired"));
        }
        match result {
            Ok(frame) => Ok(Some(frame)),
            Err(mpsc::TryRecvError::Disconnected) => {
                Err(io::Error::other("Renderer declined the frame"))
            }
            Err(mpsc::TryRecvError::Empty) => Ok(None),
        }
    }
}

#[derive(Default)]
pub(super) struct Inbox {
    id: AtomicU64,
    next: AtomicU64,
    job: Mutex<Option<Job>>,
}

pub(super) struct Job {
    generation: u64,
    vulkan: bool,
    rect: [u32; 4],
    requested: i64,
    started: Instant,
    result: mpsc::Sender<Frame>,
}

fn unavailable() -> io::Error {
    io::Error::new(io::ErrorKind::Unsupported, "Player surface unavailable")
}

fn busy() -> io::Error {
    io::Error::new(io::ErrorKind::WouldBlock, "Local capture pending")
}

/// Queue one fresh region of the final game surface. No earlier preview,
/// shared CPU plane or window capture can satisfy a local ticket.
pub fn request(x: u32, y: u32, width: u32, height: u32) -> io::Result<Ticket> {
    let (channel, vulkan) = PLAYER.get().ok_or_else(unavailable)?;
    post(
        channel.upgrade().ok_or_else(unavailable)?,
        *vulkan,
        [x, y, width, height],
    )
}

fn post(channel: Arc<Channel>, vulkan: bool, rect: [u32; 4]) -> io::Result<Ticket> {
    let [x, y, w, h] = rect;
    if w == 0
        || h == 0
        || w.saturating_mul(h) > MAX_RGB / 3
        || x.saturating_add(w) > 8192
        || y.saturating_add(h) > 8192
    {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "Invalid capture region",
        ));
    }
    let generation = channel.header().generation.load(Acquire);
    if generation == 0 {
        return Err(unavailable());
    }
    let inbox = &channel.local;
    let mut slot = inbox.job.try_lock().map_err(|_| busy())?;
    if inbox.pending() != 0 {
        return Err(busy());
    }
    let id = inbox
        .next
        .try_update(AcqRel, Acquire, |n| n.checked_add(1))
        .map_err(|_| unavailable())?
        + 1;
    let (send, result) = mpsc::channel();
    let started = Instant::now();
    *slot = Some(Job {
        generation,
        vulkan,
        rect,
        requested: counter_time()?,
        started,
        result: send,
    });
    inbox.id.store(id, Release);
    drop(slot);
    Ok(Ticket {
        channel,
        id,
        generation,
        started,
        result,
    })
}

impl Inbox {
    #[inline]
    pub(super) fn pending(&self) -> u64 {
        self.id.load(Acquire)
    }

    pub(super) fn claim(&self, observed: u64, generation: u64, size: [u32; 2]) -> Option<Job> {
        // Never wait on a submitter. Compare the exact serial sampled at
        // presentation entry, even when a cancelled job has been replaced.
        let mut slot = self.job.try_lock().ok()?;
        self.id
            .compare_exchange(observed, 0, AcqRel, Acquire)
            .ok()?;
        let job = slot.take()?;
        (job.generation == generation && job.started.elapsed() < RESPONSE_LIMIT && job.fits(size))
            .then_some(job)
    }
}

impl Job {
    fn fits(&self, [width, height]: [u32; 2]) -> bool {
        let [x, y, w, h] = self.rect;
        width <= 8192
            && height <= 8192
            && width * height <= (MAX_BYTES / 4) as u32
            && x + w <= width
            && y + h <= height
    }

    pub(super) fn finish<'a>(
        &self,
        transfer: &Transfer,
        header: &Value,
        row: impl Fn(usize) -> &'a [u8],
    ) -> io::Result<()> {
        let channel = transfer.channel.as_ref().ok_or_else(unavailable)?;
        let source = channel.header();
        if source.generation.load(Acquire) != self.generation
            || transfer.generation != self.generation
            || !self.fits(transfer.size)
            || transfer.frame == 0
            || self.requested <= 0
            || transfer.qpc <= self.requested
            || header["space"] != 0
        {
            return Err(unavailable());
        }
        // Only the verified SDR layouts. DXGI 24 is also used for HDR10.
        let format = match (
            self.vulkan,
            header["source"].as_str(),
            header["format"].as_u64(),
        ) {
            (true, Some("Vulkan swapchain"), Some(44)) => 44,
            (false, Some("DXGI swapchain"), Some(24)) => 24,
            _ => return Err(unavailable()),
        };
        let submit_us = header["submit_us"].as_u64().ok_or_else(unavailable)?;
        let readback_us = transfer.start.elapsed().as_micros() as u64;
        let start = Instant::now();
        let [x, y, w, h] = self.rect.map(|n| n as usize);
        let mut pixels = Vec::with_capacity(w * h * 3);
        for index in y..y + h {
            let data = &row(index)[x * 4..(x + w) * 4];
            for &word in data.as_chunks::<4>().0 {
                let rgb = if self.vulkan {
                    [word[2], word[1], word[0]]
                } else {
                    let packed = u32::from_le_bytes(word);
                    [0, 10, 20]
                        .map(|shift| ((((packed >> shift) & 1023u32) * 255 + 511) / 1023) as u8)
                };
                pixels.extend_from_slice(&rgb);
            }
        }
        self.result
            .send(Frame {
                session: source.session,
                generation: self.generation,
                frame: transfer.frame,
                width: transfer.size[0],
                height: transfer.size[1],
                format,
                vulkan: self.vulkan,
                qpc_100ns: transfer.qpc as u64,
                submit_us,
                readback_us,
                copy_us: start.elapsed().as_micros() as u64,
                pixels,
            })
            .map_err(|_| io::Error::other("Local capture cancelled"))
    }
}
