//! Explicit function-entry counters for Windows x64 Gum 17.9.5.
use crate::{DbiRequest, Output};
use serde_json::json;
use std::{
    collections::HashSet,
    ffi::c_void,
    ptr::null_mut,
    sync::{
        Arc,
        atomic::{AtomicU64, Ordering::Relaxed},
    },
    time::{Duration, Instant},
};
use windows_sys::Win32::System::Memory::*;

type Ptr = *mut c_void;
unsafe extern "C" {
    fn gum_interceptor_obtain() -> Ptr;
    fn gum_make_probe_listener(
        hit: unsafe extern "C" fn(Ptr, *const AtomicU64),
        data: *const AtomicU64,
        destroy: Option<unsafe extern "C" fn(Ptr)>,
    ) -> Ptr;
    fn gum_interceptor_attach(
        interceptor: Ptr,
        address: Ptr,
        listener: Ptr,
        data: Ptr,
        flags: u32,
    ) -> i32;
    fn gum_interceptor_detach(interceptor: Ptr, listener: Ptr);
    fn gum_interceptor_flush(interceptor: Ptr) -> i32;
    fn g_object_unref(obj: Ptr);
}

unsafe extern "C" fn hit(_: Ptr, counter: *const AtomicU64) {
    // The capture owns this allocation until Gum confirms reclamation.
    unsafe { &*counter }.fetch_add(1, Relaxed);
}

fn executable(address: u64) -> bool {
    // Reject unreadable entries before asking Gum to decode the prologue.
    let mut info = MEMORY_BASIC_INFORMATION::default();
    let size = size_of::<MEMORY_BASIC_INFORMATION>();
    let read = unsafe { VirtualQuery(address as _, &mut info, size) };
    read == size
        && info.State == MEM_COMMIT
        && info.Protect & PAGE_GUARD == 0
        && info.Protect & (PAGE_EXECUTE_READ | PAGE_EXECUTE_READWRITE | PAGE_EXECUTE_WRITECOPY) != 0
        && (info.BaseAddress as u64 + info.RegionSize as u64).saturating_sub(address) >= 32
}

struct Probe {
    address: String,
    listener: Ptr,
    count: Arc<AtomicU64>,
    hot: bool,
}

struct Capture<'a> {
    interceptor: Ptr,
    probes: Vec<Probe>,
    out: &'a mut Output,
    flushed: Option<bool>,
}

impl Capture<'_> {
    fn attach(&mut self, address: u64, scope: (u64, u64)) -> Result<(), String> {
        if scope != (0, 0) && !(scope.0..scope.1).contains(&address) {
            return Err(format!("outside module: {address:#x}"));
        }
        if !executable(address) {
            return Err(format!("{address:#x}: no readable executable prologue"));
        }
        let count = Arc::new(AtomicU64::new(0));
        let listener = unsafe { gum_make_probe_listener(hit, Arc::as_ptr(&count), None) };
        if listener.is_null() {
            return Err(format!("{address:#x}: probe allocation failed"));
        }
        let status = unsafe {
            gum_interceptor_attach(self.interceptor, address as Ptr, listener, null_mut(), 0)
        };
        if status != 0 {
            unsafe {
                g_object_unref(listener);
            }
            return Err(format!("{address:#x}: Gum attach failed ({status})"));
        }
        self.probes.push(Probe {
            address: format!("{address:#x}"),
            listener,
            count,
            hot: false,
        });
        Ok(())
    }

    fn observe(&mut self, r: &DbiRequest) -> &'static str {
        let deadline = Instant::now() + Duration::from_millis(r.duration_ms);
        let interval = Duration::from_millis(250);
        let mut next_check = Instant::now() + interval;
        loop {
            if self.out.stopped() {
                return "host_stop";
            }
            let now = Instant::now();
            if now >= deadline {
                return "deadline";
            }
            if r.hot_limit != 0 && now >= next_check {
                let mut changed = false;
                for probe in &mut self.probes {
                    if !probe.hot && probe.count.load(Relaxed) > r.hot_limit {
                        unsafe {
                            gum_interceptor_detach(self.interceptor, probe.listener);
                        }
                        probe.hot = true;
                        changed = true;
                    }
                }
                if changed {
                    unsafe {
                        gum_interceptor_flush(self.interceptor);
                    }
                }
                next_check = now + interval;
            }
            std::thread::sleep((deadline - now).min(Duration::from_millis(5)));
        }
    }

    fn stop(&mut self) -> bool {
        if let Some(ok) = self.flushed {
            return ok;
        }
        for probe in &self.probes {
            if !probe.hot {
                unsafe {
                    gum_interceptor_detach(self.interceptor, probe.listener);
                }
            }
        }
        let deadline = Instant::now() + Duration::from_secs(1);
        while unsafe { gum_interceptor_flush(self.interceptor) } == 0 {
            if Instant::now() >= deadline {
                self.out.retain();
                self.flushed = Some(false);
                return false;
            }
            std::thread::sleep(Duration::from_millis(2));
        }
        self.flushed = Some(true);
        true
    }
}

impl Drop for Capture<'_> {
    fn drop(&mut self) {
        if !self.stop() {
            // Keep listeners, counter storage and the interceptor alive for suspended callbacks.
            std::mem::forget(std::mem::take(&mut self.probes));
            return;
        }
        unsafe {
            for probe in &self.probes {
                g_object_unref(probe.listener);
            }
            g_object_unref(self.interceptor);
        }
    }
}

pub(super) fn run(r: &DbiRequest, scope: (u64, u64), out: &mut Output) -> Result<(), String> {
    let interceptor = unsafe { gum_interceptor_obtain() };
    if interceptor.is_null() {
        return Err("Gum Interceptor unavailable".into());
    }
    let mut capture = Capture {
        interceptor,
        probes: Vec::with_capacity(r.functions.len()),
        out,
        flushed: None,
    };
    let mut unique = HashSet::new();
    let mut failures = Vec::new();
    for &address in &r.functions {
        if capture.out.stopped() {
            return Err("coverage cancelled during setup".into());
        }
        if unique.insert(address)
            && let Err(error) = capture.attach(address, scope)
        {
            failures.push(error);
        }
    }
    unsafe {
        gum_interceptor_flush(interceptor);
    }
    let mut accepted = Vec::with_capacity(capture.probes.len());
    for probe in &capture.probes {
        probe.count.store(0, Relaxed);
        accepted.push(&probe.address);
    }
    capture.out.send(
        json!({"kind":"started","mode":"coverage","accepted":accepted,"failures":failures}),
        &[],
    )?;
    let reason = capture.observe(r);
    if !capture.stop() {
        failures.push("Gum Interceptor callbacks remained pending at stop".into());
    }
    let mut delivered = 0u128;
    let mut counts = Vec::with_capacity(capture.probes.len());
    for probe in &capture.probes {
        let count = probe.count.load(Relaxed);
        delivered += u128::from(count);
        counts.push(
            json!({"address":probe.address,"count":count.to_string(),"hot_disabled":probe.hot}),
        );
    }
    capture
        .out
        .send(json!({"kind":"native_counts","counts":counts}), &[])?;
    capture.out.send(json!({"kind":"done","reason":reason,"delivered":delivered.to_string(),
        "discarded":0,"followed":[],"functions":counts.len(),"native_counter_code":format!("{:p}",hit as *const ()),
        "failures":failures,"completeness":"entry counters over explicitly accepted function hooks; setup/teardown are not globally atomic"
    }), &[])
}
