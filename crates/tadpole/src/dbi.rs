//! Optional high-throughput Frida Stalker backend. Direct official C bindings avoid wrapper callbacks.
use crate::{Result, error};
use frida_sys as f;
use serde::Serialize;
use serde_json::{Value, json};
use std::{
    ffi::{CStr, CString, c_void},
    io::Write,
    path::PathBuf,
    ptr::null_mut,
    sync::{
        Once,
        mpsc::{Sender, channel as queue},
    },
    time::{Duration, Instant},
};
static INIT: Once = Once::new();
mod channel;
mod request;
pub use request::DbiRequest;
#[derive(Serialize)]
pub struct DbiResult {
    pub output: PathBuf,
    pub messages: u64,
    pub host_queue_dropped_messages: u64,
    pub elapsed_ms: u128,
    pub final_status: Value,
    pub complete: bool,
    pub script_unloaded: bool,
    pub session_detached: bool,
    pub cleanup_errors: Vec<String>,
    pub note: &'static str,
}
struct Object<T>(*mut T);
impl<T> Drop for Object<T> {
    fn drop(&mut self) {
        if !self.0.is_null() {
            unsafe {
                f::g_object_unref(self.0 as _);
            }
        }
    }
}
unsafe fn take_error(e: *mut f::GError) -> Option<String> {
    if e.is_null() {
        None
    } else {
        unsafe {
            let message = CStr::from_ptr((*e).message).to_string_lossy().into_owned();
            f::g_error_free(e);
            Some(message)
        }
    }
}
unsafe fn check(e: *mut f::GError) -> Result<()> {
    if let Some(message) = unsafe { take_error(e) } {
        Err(error(message))
    } else {
        Ok(())
    }
}
struct Cancellation {
    cancel: Object<f::GCancellable>,
    stop: std::sync::mpsc::Sender<()>,
    worker: Option<std::thread::JoinHandle<()>>,
}
impl Cancellation {
    fn new(timeout: Duration) -> Result<Self> {
        unsafe {
            let cancel = Object(f::g_cancellable_new());
            let raw = f::g_object_ref(cancel.0 as _) as usize;
            let (tx, rx) = std::sync::mpsc::channel();
            let worker = std::thread::Builder::new()
                .name("tadpole-dbi-deadline".into())
                .spawn(move || {
                    let pointer = raw as *mut f::GCancellable;
                    if rx.recv_timeout(timeout).is_err() {
                        f::g_cancellable_cancel(pointer);
                    }
                    f::g_object_unref(pointer as _);
                });
            let worker = match worker {
                Ok(worker) => worker,
                Err(e) => {
                    f::g_object_unref(raw as *mut c_void);
                    return Err(e.into());
                }
            };
            Ok(Self {
                cancel,
                stop: tx,
                worker: Some(worker),
            })
        }
    }
}
impl Drop for Cancellation {
    fn drop(&mut self) {
        let _ = self.stop.send(());
        if let Some(worker) = self.worker.take() {
            let _ = worker.join();
        }
    }
}
unsafe extern "C" fn destroy(data: *mut c_void, _: *mut f::GClosure) {
    unsafe {
        drop(Box::from_raw(data.cast::<Sender<u32>>()));
    }
}
unsafe extern "C" fn unloaded(_device: *mut f::FridaDevice, id: u32, data: *mut c_void) {
    let _ = unsafe { &*data.cast::<Sender<u32>>() }.send(id);
}
fn decode_frame(mut payload: Value, bytes: &[u8]) -> Result<Value> {
    if payload["kind"] == "native_events" {
        let events = decode_native_events(bytes, payload["records"].as_u64())?;
        payload["kind"] = json!("events");
        payload["events"] = json!(events);
        payload["sequences"] = json!(
            bytes
                .as_chunks::<32>()
                .0
                .iter()
                .map(|row| u64::from_le_bytes(row[24..32].try_into().unwrap()).to_string())
                .collect::<Vec<_>>()
        );
    } else if !bytes.is_empty() {
        return Err(error("unexpected binary payload"));
    }
    Ok(json!({"type":"send","payload":payload}))
}
use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
use windows_sys::Win32::{
    Foundation::*,
    System::{
        Memory::{SECTION_MAP_READ, SECTION_MAP_WRITE},
        Threading::{GetCurrentProcess, OpenProcess, PROCESS_DUP_HANDLE},
    },
};

// The isolated player has its own object namespace. Share only this section,
// with the same read/write mapping rights as the developer channel.
struct SectionLoan {
    process: OwnedHandle,
    remote: HANDLE,
}
impl SectionLoan {
    fn new(pid: u32, section: HANDLE) -> Result<Self> {
        unsafe {
            let handle = OpenProcess(PROCESS_DUP_HANDLE, 0, pid);
            if handle.is_null() {
                return Err(std::io::Error::last_os_error().into());
            }
            let process = OwnedHandle::from_raw_handle(handle);
            let mut remote = null_mut();
            if DuplicateHandle(
                GetCurrentProcess(),
                section,
                handle,
                &mut remote,
                SECTION_MAP_READ | SECTION_MAP_WRITE,
                0,
                0,
            ) == 0
            {
                return Err(std::io::Error::last_os_error().into());
            }
            Ok(Self { process, remote })
        }
    }
}
impl Drop for SectionLoan {
    fn drop(&mut self) {
        // The observer borrows this handle, never closes or reuses it.
        unsafe {
            DuplicateHandle(
                self.process.as_raw_handle(),
                self.remote,
                null_mut(),
                null_mut(),
                0,
                0,
                DUPLICATE_CLOSE_SOURCE,
            );
        }
    }
}
struct Observation(channel::Channel);
impl Drop for Observation {
    fn drop(&mut self) {
        self.0.stop()
    }
}
pub fn trace(pid: u32, r: &DbiRequest) -> Result<DbiResult> {
    if pid == std::process::id() {
        return Err(error("DBI self-attachment is unsupported"));
    }
    r.validate()?;
    let target = crate::memory::Process::open(pid, false)?;
    let modules = target.modules()?;
    let image = modules.first().ok_or("missing image")?;
    if !["bg3.exe", "bg3_dx11.exe", "tadpole.exe"]
        .iter()
        .any(|n| image.name.eq_ignore_ascii_case(n))
    {
        return Err(error("DBI requires local BG3 or the Tadpole fixture"));
    }
    let scope = if let Some(name) = &r.module {
        let m = modules
            .iter()
            .find(|m| m.name.eq_ignore_ascii_case(name))
            .ok_or("DBI module missing")?;
        (m.base, m.base + u64::from(m.size))
    } else {
        (0, 0)
    };
    let mut guard = Observation(channel::Channel::create()?);
    let pipe = &mut guard.0;
    pipe.push(
        &serde_json::to_vec(&(pid, target.creation_filetime, r, scope))?,
        &[],
    )?;
    let output = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&r.output)?;
    let start = Instant::now();
    let mut output = std::io::BufWriter::with_capacity(1024 * 1024, output);
    unsafe {
        INIT.call_once(|| f::frida_init());
        let deadline = Cancellation::new(Duration::from_millis(r.duration_ms + 20000))?;
        let mut e = null_mut();
        let manager = Object(f::frida_device_manager_new());
        let device = Object(f::frida_device_manager_get_device_by_type_sync(
            manager.0,
            f::FridaDeviceType_FRIDA_DEVICE_TYPE_LOCAL,
            1000,
            deadline.cancel.0,
            &mut e,
        ));
        check(e)?;
        if device.0.is_null() {
            return Err(error("Frida local device missing"));
        }
        e = null_mut();
        let (tx, rx) = queue::<u32>();
        let callback = Box::into_raw(Box::new(tx));
        let signal = f::g_signal_connect_data(
            device.0.cast(),
            c"uninjected".as_ptr(),
            Some(std::mem::transmute::<
                unsafe extern "C" fn(*mut f::FridaDevice, u32, *mut c_void),
                unsafe extern "C" fn(),
            >(unloaded)),
            callback.cast(),
            Some(destroy),
            0,
        );
        if signal == 0 {
            drop(Box::from_raw(callback));
            return Err(error("Frida unload signal unavailable"));
        }
        static AGENT: &[u8] = include_bytes!(env!("TADPOLE_AGENT"));
        let section = SectionLoan::new(pid, pipe.section())?;
        let name = CString::new(format!("Tadpole:{}", section.remote as usize))?;
        let blob = f::g_bytes_new_static(AGENT.as_ptr().cast(), AGENT.len() as _);
        let id = f::frida_device_inject_library_blob_sync(
            device.0,
            pid,
            blob,
            c"tadpole_observe".as_ptr(),
            name.as_ptr(),
            deadline.cancel.0,
            &mut e,
        );
        f::g_bytes_unref(blob);
        check(e)?;
        writeln!(
            output,
            "{}",
            json!({"kind":"metadata","pid":pid,"creation_filetime":target.creation_filetime,"request":r,"complete":false,"backend":if r.mode=="coverage" {"Frida Interceptor native AMD64 counters"} else {"Frida Stalker"}})
        )?;
        let mut messages = 0;
        let mut final_status = Value::Null;
        let mut failure = None;
        let mut session_detached = false;
        while start.elapsed() < Duration::from_millis(r.duration_ms + 10000) {
            if start.elapsed() > Duration::from_millis(r.duration_ms + 5000) {
                pipe.stop()
            }
            if pipe.ready(false)
                && let Some((header, bytes)) = pipe.pop()?
            {
                let v = decode_frame(serde_json::from_slice(&header)?, &bytes)?;
                messages += 1;
                writeln!(output, "{v}")?;
                output.flush()?;
                match v["payload"]["kind"].as_str() {
                    Some("done") => {
                        final_status = v["payload"].clone();
                        break;
                    }
                    Some("failure") => {
                        failure = Some(v["payload"]["error"].to_string());
                        break;
                    }
                    _ => continue,
                }
            }
            if session_detached {
                break;
            }
            session_detached = rx.recv_timeout(Duration::from_millis(1)) == Ok(id);
        }
        writeln!(output, "{}", json!({"kind":"host_cleanup_started"}))?;
        output.flush()?;
        pipe.stop();
        let end = Instant::now() + Duration::from_secs(5);
        while !session_detached
            && let Ok(other) = rx.recv_timeout(end.saturating_duration_since(Instant::now()))
        {
            session_detached = other == id;
        }
        f::g_signal_handler_disconnect(device.0.cast(), signal);
        let script_unloaded = session_detached && pipe.cleanup() == 1;
        let mut cleanup_errors = Vec::new();
        if !session_detached {
            cleanup_errors.push("Frida unload notification missing".to_string())
        }
        if !script_unloaded {
            cleanup_errors.push(
                if pipe.cleanup() == 2 {
                    "observer retained: pending callbacks"
                } else {
                    "observer cleanup unconfirmed"
                }
                .to_string(),
            )
        }
        let dropped = pipe.dropped();
        drop(device);
        drop(manager);
        writeln!(
            output,
            "{}",
            json!({"kind":"host_summary","queue_dropped_messages":dropped,"complete":false,"script_unloaded":script_unloaded,"session_detached":session_detached,"cleanup_errors":cleanup_errors})
        )?;
        output.flush()?;
        output.get_ref().sync_all()?;
        if let Some(e) = failure {
            return Err(error(format!(
                "DBI observer failed: {e}; cleanup: {cleanup_errors:?}"
            )));
        }
        if final_status.is_null() {
            return Err(error(format!(
                "DBI finished without cleanup acknowledgment; partial output {}",
                r.output.display()
            )));
        }
        Ok(DbiResult {
            output: r.output.clone(),
            messages,
            host_queue_dropped_messages: dropped,
            elapsed_ms: start.elapsed().as_millis(),
            final_status,
            complete: false,
            script_unloaded,
            session_detached,
            cleanup_errors,
            note: if r.mode == "coverage" {
                "atomic native entry counters for explicitly accepted function hooks; setup/teardown are not globally atomic; inspect hook failures, hot-disabled functions and native cleanup flags"
            } else {
                "instruction/block/call events for adopted threads and declared scope; native producer admission/overflow and binary transport counted; inspect native accounting and host drops; sleeping-thread unfollow may prevent clean unload"
            },
        })
    }
}

/// Decode the pinned little-endian v1 binary records without pointer casts or alignment assumptions.
fn decode_native_events(bytes: &[u8], records: Option<u64>) -> Result<Vec<Value>> {
    if !bytes.len().is_multiple_of(32)
        || bytes.len() > 4096 * 32
        || records != Some((bytes.len() / 32) as u64)
    {
        return Err(error("invalid native event record count/size"));
    }
    bytes
        .as_chunks::<32>()
        .0
        .iter()
        .map(|row| {
            let kind = u32::from_le_bytes(row[0..4].try_into().unwrap());
            let depth = i32::from_le_bytes(row[4..8].try_into().unwrap());
            let location = u64::from_le_bytes(row[8..16].try_into().unwrap());
            let target = u64::from_le_bytes(row[16..24].try_into().unwrap());
            let location = format!("0x{location:x}");
            let target = format!("0x{target:x}");
            Ok(match kind {
                1 => json!(["call", location, target, depth]),
                2 => json!(["ret", location, target, depth]),
                4 => json!(["exec", location]),
                8 => json!(["block", location, target]),
                _ => return Err(error("unknown native GumEvent kind")),
            })
        })
        .collect()
}

#[cfg(test)]
mod transport_tests {
    use super::*;
    #[test]
    fn binary_records_preserve_large_addresses_and_signed_depth() {
        let mut row = vec![0u8; 32];
        row[..4].copy_from_slice(&1u32.to_le_bytes());
        row[4..8].copy_from_slice(&(-3i32).to_le_bytes());
        row[8..16].copy_from_slice(&0xffff_ffff_ffff_fff0u64.to_le_bytes());
        row[16..24].copy_from_slice(&0x140001234u64.to_le_bytes());
        let result = decode_native_events(&row, Some(1)).unwrap();
        assert_eq!(
            result[0],
            json!(["call", "0xfffffffffffffff0", "0x140001234", -3])
        );
        assert!(decode_native_events(&row, Some(2)).is_err());
        assert!(decode_native_events(&row[..31], Some(1)).is_err());
        row[0] = 255;
        assert!(decode_native_events(&row, Some(1)).is_err());
    }
}
