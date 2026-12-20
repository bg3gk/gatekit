//! Managed freezes. Dropping the guard stops and joins the worker; no detached rewrite threads.
use crate::{Result, error, memory::Process};
use serde::Serialize;
use std::sync::{
    Arc, Mutex,
    atomic::{AtomicBool, AtomicU64, Ordering},
};
use std::time::{Duration, Instant};
pub struct Freeze {
    stop: Arc<AtomicBool>,
    writes: Arc<AtomicU64>,
    failure: Arc<Mutex<Option<String>>>,
    worker: Option<std::thread::JoinHandle<()>>,
    pub address: u64,
    pub bytes: Vec<u8>,
    started: Instant,
}
#[derive(Serialize)]
pub struct FreezeStatus {
    pub address: u64,
    pub bytes: Vec<u8>,
    pub writes: u64,
    pub elapsed_ms: u128,
    pub stopped: bool,
    pub failure: Option<String>,
}
impl Freeze {
    pub fn start(
        pid: u32,
        address: u64,
        bytes: Vec<u8>,
        interval_ms: u64,
        duration_ms: Option<u64>,
    ) -> Result<Self> {
        if bytes.is_empty()
            || bytes.len() > 4096
            || interval_ms == 0
            || interval_ms > 60000
            || duration_ms == Some(0)
        {
            return Err(error(
                "freeze requires 1..4096 bytes, interval 1..60000 ms, nonzero optional duration",
            ));
        }
        let p = Process::open(pid, true)?;
        p.read(address, bytes.len())?;
        let stop = Arc::new(AtomicBool::new(false));
        let writes = Arc::new(AtomicU64::new(0));
        let failure = Arc::new(Mutex::new(None));
        let (stop_worker, writes_worker, failure_worker) =
            (stop.clone(), writes.clone(), failure.clone());
        let value = bytes.clone();
        let started = Instant::now();
        let worker = std::thread::Builder::new()
            .name("tadpole-freeze".into())
            .spawn(move || {
                while !stop_worker.load(Ordering::Acquire)
                    && duration_ms.is_none_or(|n| started.elapsed() < Duration::from_millis(n))
                {
                    let result = p
                        .read(address, value.len())
                        .and_then(|expected| p.write(address, &expected, &value));
                    match result {
                        Ok(()) => {
                            writes_worker.fetch_add(1, Ordering::Relaxed);
                        }
                        Err(e) => {
                            if let Ok(mut failure) = failure_worker.lock() {
                                *failure = Some(e.to_string())
                            }
                            break;
                        }
                    }
                    std::thread::park_timeout(Duration::from_millis(interval_ms));
                }
                stop_worker.store(true, Ordering::Release);
            })?;
        Ok(Self {
            stop,
            writes,
            failure,
            worker: Some(worker),
            address,
            bytes,
            started,
        })
    }
    pub fn status(&self) -> FreezeStatus {
        FreezeStatus {
            address: self.address,
            bytes: self.bytes.clone(),
            writes: self.writes.load(Ordering::Relaxed),
            elapsed_ms: self.started.elapsed().as_millis(),
            stopped: self.stop.load(Ordering::Acquire),
            failure: self.failure.lock().ok().and_then(|v| v.clone()),
        }
    }
    pub fn stop(&mut self) {
        self.stop.store(true, Ordering::Release);
        if let Some(worker) = self.worker.take() {
            worker.thread().unpark();
            let _ = worker.join();
        }
    }
}
impl Drop for Freeze {
    fn drop(&mut self) {
        self.stop();
    }
}
