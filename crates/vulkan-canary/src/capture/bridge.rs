//! One device-local readback worker. It never calls a queue operation.
//! Device shutdown joins the worker before releasing any Vulkan objects.
use super::{Chain, transfer::Slot};
use ash::vk;
use gatekit_session::capture::transport::Transfer;
use serde_json::json;
use std::{
    io,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering::*},
        mpsc,
    },
    thread,
    time::Instant,
};

const CAPACITY: usize = 2;

struct Work {
    slot: Slot,
    transfer: Transfer,
    surface: Chain,
    submit_us: u64,
    presented: bool,
}

struct Completion {
    slot: Slot,
    reusable: bool,
}

pub(super) struct Dispatch {
    tx: mpsc::SyncSender<Work>,
    orphans: Arc<Mutex<Vec<Slot>>>,
    work: Work,
}
impl Dispatch {
    pub(super) fn presented(mut self, status: i32) {
        self.work.presented = matches!(status, 0 | 1000001003);
        if let Err(e) = self.tx.try_send(self.work) {
            // Never recycle an already submitted slot after worker loss.
            let (mpsc::TrySendError::Full(job) | mpsc::TrySendError::Disconnected(job)) = e;
            self.orphans
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .push(job.slot);
        }
    }
}

pub(super) struct Ring {
    tx: mpsc::SyncSender<Work>,
    rx: mpsc::Receiver<Completion>,
    remaining: usize,
    orphans: Arc<Mutex<Vec<Slot>>>,
    running: Arc<AtomicBool>,
    worker: thread::JoinHandle<()>,
}

impl Ring {
    pub(super) fn new(api: ash::Device, lost: impl Fn() + Send + 'static) -> io::Result<Self> {
        let (tx, inbox) = mpsc::sync_channel::<Work>(CAPACITY);
        let (out, rx) = mpsc::channel();
        let running = Arc::new(AtomicBool::new(true));
        let alive = running.clone();
        let worker=thread::Builder::new().name("vulkan-readback".into()).spawn(move||{
            while let Ok(job)=inbox.recv(){
                // The worker exclusively owns this fence and buffer from
                // submission until it returns the slot to the render thread.
                let mut reusable=unsafe {complete(&api,&job.slot,&alive,&lost)};
                let Work{slot,transfer,surface,submit_us,presented}=job;
                if reusable && presented && alive.load(Acquire) && unsafe { slot.report(&api,&transfer) }.is_err(){
                    reusable=false;
                    if alive.swap(false, AcqRel){lost();}
                }
                if reusable && presented && alive.load(Acquire){
                    let start=Instant::now();
                    unsafe {
                        if let Ok(data)=api.map_memory(slot.memory,0,slot.size,vk::MemoryMapFlags::empty()) {
                            let pixels=std::slice::from_raw_parts(data.cast::<u8>(),slot.size as usize);
                            let header=json!({"source":"Vulkan swapchain","format":surface.format,"space":surface.space,
                                "overlay":{"writable":surface.writable,"revision":slot.overlay_revision,"skipped":slot.overlay_skipped},
                                "submit_us":submit_us,"map_us":start.elapsed().as_micros()});
                            let _=transfer.finish(header,pixels);
                            api.unmap_memory(slot.memory);
                        }
                    }
                }
                if out.send(Completion{slot,reusable}).is_err(){break;}
            }
        })?;
        Ok(Self {
            tx,
            rx,
            remaining: CAPACITY,
            orphans: Default::default(),
            running,
            worker,
        })
    }

    pub(super) fn reserve(&mut self) -> Result<Option<Slot>, String> {
        if !self.running.load(Acquire) {
            return Err("Vulkan readback retired".into());
        }
        if let Ok(done) = self.rx.try_recv() {
            if done.reusable {
                return Ok(Some(done.slot));
            }
            self.orphans
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .push(done.slot);
            return Err("Vulkan device lost during readback".into());
        }
        self.remaining = self
            .remaining
            .checked_sub(1)
            .ok_or("All Vulkan staging slots busy")?;
        Ok(None)
    }

    pub(super) fn cancel(&mut self) {
        self.remaining += 1;
    }

    pub(super) fn dispatch(
        &self,
        slot: Slot,
        transfer: Transfer,
        surface: Chain,
        submit_us: u64,
    ) -> Dispatch {
        Dispatch {
            tx: self.tx.clone(),
            orphans: self.orphans.clone(),
            work: Work {
                slot,
                transfer,
                surface,
                submit_us,
                presented: false,
            },
        }
    }

    pub(super) fn stop(&self) {
        self.running.store(false, Release);
    }

    pub(super) unsafe fn retire(self, api: &ash::Device) {
        self.stop();
        drop(self.tx);
        let _ = self.worker.join();
        for done in self.rx {
            unsafe {
                done.slot.release(api);
            }
        }
        for slot in self
            .orphans
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .drain(..)
        {
            unsafe {
                slot.release(api);
            }
        }
    }
}

unsafe fn complete(api: &ash::Device, slot: &Slot, running: &AtomicBool, lost: &impl Fn()) -> bool {
    while running.load(Acquire) {
        match unsafe { api.wait_for_fences(&[slot.fence], true, 50_000_000) } {
            Ok(()) => return true,
            // A timeout only permits another shutdown check. The slot
            // remains owned by the GPU until signal or device teardown.
            Err(vk::Result::TIMEOUT) => continue,
            Err(vk::Result::ERROR_DEVICE_LOST) => {
                if running.swap(false, AcqRel) {
                    lost();
                }
                break;
            }
            Err(_) => break,
        }
    }
    false
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn timeout_is_not_retirement_or_reuse() {
        use std::sync::atomic::AtomicUsize;
        static WAITS: AtomicUsize = AtomicUsize::new(0);
        unsafe extern "system" fn wait(
            _: vk::Device,
            _: u32,
            _: *const vk::Fence,
            _: vk::Bool32,
            _: u64,
        ) -> vk::Result {
            match WAITS.fetch_add(1, Relaxed) {
                0 => vk::Result::TIMEOUT,
                1 => vk::Result::SUCCESS,
                _ => vk::Result::ERROR_DEVICE_LOST,
            }
        }
        let api = unsafe {
            ash::Device::load_with(
                |name| {
                    if name == c"vkWaitForFences" {
                        wait as *const std::ffi::c_void
                    } else {
                        std::ptr::null()
                    }
                },
                vk::Device::null(),
            )
        };
        let running = AtomicBool::new(true);
        let slot = Slot::default();
        let notifications = AtomicUsize::new(0);
        let lost = || {
            notifications.fetch_add(1, Relaxed);
        };
        assert!(unsafe { complete(&api, &slot, &running, &lost) });
        assert_eq!(WAITS.load(Relaxed), 2);
        assert_eq!(notifications.load(Relaxed), 0);
        assert!(!unsafe { complete(&api, &slot, &running, &lost) });
        assert!(!running.load(Acquire));
        assert_eq!(notifications.load(Relaxed), 1);
        assert!(!unsafe { complete(&api, &slot, &running, &lost) });
        assert_eq!(WAITS.load(Relaxed), 3);
        assert_eq!(notifications.load(Relaxed), 1);
    }
}
