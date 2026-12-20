use super::*;
use anyhow::Result;
use crossbeam_queue::ArrayQueue;
use std::sync::{Arc, mpsc};

/// One pending scene per view. Repaint requests supersede pending work.
pub struct Surface<T> {
    pending: Arc<ArrayQueue<(Frame, T)>>,
    wake: mpsc::SyncSender<()>,
    worker: std::thread::JoinHandle<()>,
}
impl<T: Send + 'static> Surface<T> {
    pub fn new(publish: fn(T, &[u8])) -> Result<Self> {
        let pending = Arc::new(ArrayQueue::<(Frame, T)>::new(1));
        let queue = pending.clone();
        let (wake, rx) = mpsc::sync_channel(1);
        let worker = std::thread::Builder::new()
            .name("GateKit GPUI".into())
            .spawn(move || {
                while rx.recv().is_ok() {
                    let Some((frame, target)) = queue.pop() else {
                        continue;
                    };
                    match frame.rgba() {
                        Ok(pixels) => publish(target, &pixels),
                        Err(error) => {
                            eprintln!("GateKit GPUI: {error:#}");
                            break;
                        }
                    }
                }
            })?;
        Ok(Self {
            pending,
            wake,
            worker,
        })
    }
    pub fn connected(&self) -> bool {
        !self.worker.is_finished()
    }
    pub fn draw(&self, frame: Frame, target: T) -> bool {
        if !valid(frame.width, frame.height) || !self.connected() {
            return false;
        }
        drop(self.pending.force_push((frame, target)));
        !matches!(
            self.wake.try_send(()),
            Err(mpsc::TrySendError::Disconnected(_))
        )
    }
}
#[cfg(feature = "visual-tests")]
impl Frame {
    pub fn rasterize(self) -> Result<image::RgbaImage> {
        let (w, h) = (self.width, self.height);
        image::RgbaImage::from_raw(w, h, self.rgba()?)
            .ok_or_else(|| anyhow::anyhow!("Invalid paint bounds"))
    }
}
