//! Optional high-throughput Frida Stalker backend. Direct official C bindings avoid wrapper callbacks.
use crate::{Result, error};
use frida_sys as f;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{
    ffi::{CStr, CString, c_void},
    io::Write,
    path::PathBuf,
    ptr::null_mut,
    sync::{
        Arc, Once,
        atomic::{AtomicU64, Ordering},
        mpsc::{SyncSender, TrySendError, sync_channel},
    },
    time::{Duration, Instant},
};
static INIT: Once = Once::new();
fn default_events() -> u64 {
    100000
}
fn default_hot_limit() -> u64 {
    200000
}
fn default_native_capacity() -> usize {
    16384
}
fn default_native_buffer_bytes() -> usize {
    64 * 1024 * 1024
}
#[derive(Deserialize, Serialize)]
pub struct DbiRequest {
    #[serde(default)]
    pub tids: Vec<u32>,
    pub mode: String,
    pub duration_ms: u64,
    #[serde(default = "default_events")]
    pub max_events: u64,
    pub output: PathBuf,
    #[serde(default)]
    pub module: Option<String>,
    #[serde(default)]
    pub follow_new: bool,
    #[serde(default)]
    pub functions: Vec<u64>,
    #[serde(default = "default_hot_limit")]
    pub hot_limit: u64,
    #[serde(default = "default_native_capacity")]
    pub native_capacity: usize,
    #[serde(default = "default_native_buffer_bytes")]
    pub native_buffer_bytes: usize,
}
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
struct Attached(*mut f::FridaSession);
impl Drop for Attached {
    fn drop(&mut self) {
        if self.0.is_null() {
            return;
        }
        unsafe {
            f::frida_session_detach(self.0, null_mut(), None, null_mut());
            f::g_object_unref(self.0 as _);
        }
    }
}
struct Loaded(*mut f::FridaScript);
impl Drop for Loaded {
    fn drop(&mut self) {
        if self.0.is_null() {
            return;
        }
        unsafe {
            f::frida_script_unload(self.0, null_mut(), None, null_mut());
            f::g_object_unref(self.0 as _);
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
struct Callback {
    tx: SyncSender<Value>,
    dropped: Arc<AtomicU64>,
}
unsafe extern "C" fn destroy(data: *mut c_void, _closure: *mut f::GClosure) {
    unsafe {
        drop(Box::from_raw(data as *mut Callback));
    }
}
unsafe extern "C" fn message(
    _script: *mut f::FridaScript,
    raw: *const i8,
    data: *mut f::GBytes,
    user: *mut c_void,
) {
    let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| unsafe {
        if raw.is_null() || user.is_null() {
            return;
        }
        let callback = &*(user as *const Callback);
        let mut value = serde_json::from_slice::<Value>(CStr::from_ptr(raw).to_bytes())
            .unwrap_or_else(|e| json!({"type":"parse_error","error":e.to_string()}));
        if value["payload"]["kind"] == "native_events" {
            let mut size = 0;
            let bytes = if data.is_null() {
                &[][..]
            } else {
                let pointer = f::g_bytes_get_data(data, &mut size);
                if pointer.is_null() {
                    &[][..]
                } else {
                    std::slice::from_raw_parts(pointer as *const u8, size as usize)
                }
            };
            match decode_native_events(bytes, value["payload"]["records"].as_u64()) {
                Ok(events) => {
                    value["payload"]["kind"] = json!("events");
                    value["payload"]["events"] = json!(events);
                    value["payload"]["sequences"] = json!(
                        bytes
                            .as_chunks::<32>()
                            .0
                            .iter()
                            .map(|row| u64::from_le_bytes(row[24..32].try_into().unwrap())
                                .to_string())
                            .collect::<Vec<_>>()
                    );
                }
                Err(e) => {
                    value = json!({"type":"error","description":e.to_string()});
                }
            }
        }
        if value["payload"]["kind"] == "done" || value["type"] == "error" {
            let _ = callback.tx.send(value);
        } else if let Err(TrySendError::Full(_)) = callback.tx.try_send(value) {
            callback.dropped.fetch_add(1, Ordering::Relaxed);
        }
    }));
}
pub fn trace(pid: u32, r: &DbiRequest) -> Result<DbiResult> {
    if pid == std::process::id() {
        return Err(error("DBI self-attachment is unsupported"));
    }
    if (r.mode != "coverage" && r.tids.is_empty())
        || r.tids.len() > 256
        || r.duration_ms == 0
        || r.duration_ms > 60000
        || r.max_events == 0
        || r.max_events > 5_000_000
        || !["exec", "block", "call", "coverage"].contains(&r.mode.as_str())
    {
        return Err(error(
            "DBI requires 1..256 tids, mode exec/block/call, duration_ms 1..60000, max_events 1..5000000",
        ));
    }
    if !(256..=65536).contains(&r.native_capacity)
        || !r.native_capacity.is_power_of_two()
        || !(1024 * 1024..=256 * 1024 * 1024).contains(&r.native_buffer_bytes)
    {
        return Err(error(
            "native_capacity must be power-of-two 256..65536; native_buffer_bytes must be 1..256MiB",
        ));
    }
    if r.hot_limit > 1_000_000_000 {
        return Err(error(
            "hot_limit must be 0..1000000000; zero disables throttling",
        ));
    }
    if r.mode == "coverage" && (r.functions.is_empty() || r.functions.len() > 16384) {
        return Err(error("coverage requires 1..16384 function addresses"));
    }
    let target = crate::memory::Process::open(pid, false)?;
    let output = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&r.output)?;
    let start = Instant::now();
    let dropped = Arc::new(AtomicU64::new(0));
    let mut output = std::io::BufWriter::with_capacity(1024 * 1024, output);
    let (tx, rx) = sync_channel(64);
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
        let session = Attached(f::frida_device_attach_sync(
            device.0,
            pid,
            null_mut(),
            deadline.cancel.0,
            &mut e,
        ));
        check(e)?;
        if session.0.is_null() {
            return Err(error("Frida attach returned null"));
        }
        let mut config = serde_json::to_value(r)?;
        config["transport"] = json!("native");
        config["trust_threshold"] = json!(1);
        let config = serde_json::to_string(&config)?;
        let machine = serde_json::to_string(&crate::native_sink::machine_code()?)?;
        let source = CString::new(format!(
            "const TADPOLE_CONFIG={config}; const TADPOLE_NATIVE_CONFIG={machine};\n{}\n{}",
            include_str!("../instrumentation/native-sink.js"),
            include_str!("../instrumentation/stalker.js")
        ))?;
        let options = Object(f::frida_script_options_new());
        e = null_mut();
        let raw = f::frida_session_create_script_sync(
            session.0,
            source.as_ptr(),
            options.0,
            deadline.cancel.0,
            &mut e,
        );
        check(e)?;
        if raw.is_null() {
            return Err(error("Frida script missing"));
        }
        let script = Loaded(raw);
        let callback = Box::into_raw(Box::new(Callback {
            tx,
            dropped: dropped.clone(),
        }));
        let erased: unsafe extern "C" fn() = std::mem::transmute(
            message
                as unsafe extern "C" fn(
                    *mut f::FridaScript,
                    *const i8,
                    *mut f::GBytes,
                    *mut c_void,
                ),
        );
        let signal = f::g_signal_connect_data(
            script.0 as _,
            c"message".as_ptr(),
            Some(erased),
            callback as _,
            Some(destroy),
            0,
        );
        if signal == 0 {
            drop(Box::from_raw(callback));
            return Err(error("Frida signal connection failed"));
        }
        e = null_mut();
        f::frida_script_load_sync(script.0, deadline.cancel.0, &mut e);
        check(e)?;
        writeln!(
            output,
            "{}",
            json!({"kind":"metadata","pid":pid,"creation_filetime":target.creation_filetime,"request":r,"complete":false,"backend":if r.mode=="coverage" {"Frida Interceptor native AMD64 counters"} else {"Frida Stalker"}})
        )?;
        let mut messages = 0;
        let mut final_status = Value::Null;
        let mut requested_stop = false;
        while start.elapsed() < Duration::from_millis(r.duration_ms + 10000) {
            match rx.recv_timeout(Duration::from_millis(100)) {
                Ok(v) => {
                    messages += 1;
                    writeln!(output, "{v}")?;
                    output.flush()?;
                    if v["type"] == "send" && v["payload"]["kind"] == "done" {
                        final_status = v["payload"].clone();
                        break;
                    }
                    if v["type"] == "error" {
                        return Err(error(format!("Frida script error: {v}")));
                    }
                }
                Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => break,
                Err(_) => {}
            }
            if !requested_stop && start.elapsed() > Duration::from_millis(r.duration_ms + 5000) {
                let request = c"{\"type\":\"stop\"}";
                f::frida_script_post(script.0, request.as_ptr(), null_mut());
                requested_stop = true;
            }
        }

        writeln!(output, "{}", json!({"kind":"host_cleanup_started"}))?;
        output.flush()?;
        let mut cleanup_errors = vec![];
        let unload_deadline = Cancellation::new(Duration::from_secs(5))?;
        e = null_mut();
        f::frida_script_unload_sync(script.0, unload_deadline.cancel.0, &mut e);
        let unload_error = take_error(e);
        let script_unloaded = unload_error.is_none();
        if let Some(e) = unload_error {
            cleanup_errors.push(format!("script unload: {e}"));
        }
        drop(unload_deadline);
        let detach_deadline = Cancellation::new(Duration::from_secs(5))?;
        e = null_mut();
        f::frida_session_detach_sync(session.0, detach_deadline.cancel.0, &mut e);
        let detach_error = take_error(e);
        let session_detached = detach_error.is_none();
        if let Some(e) = detach_error {
            cleanup_errors.push(format!("session detach: {e}"));
        }
        drop(detach_deadline);
        drop(script);
        drop(session);
        drop(device);
        drop(manager);
        if final_status.is_null() {
            return Err(error(format!(
                "DBI finished without cleanup acknowledgment; partial output {}",
                r.output.display()
            )));
        }
        writeln!(
            output,
            "{}",
            json!({"kind":"host_summary","queue_dropped_messages":dropped.load(Ordering::Relaxed),"complete":false,"script_unloaded":script_unloaded,"session_detached":session_detached,"cleanup_errors":cleanup_errors})
        )?;
        output.flush()?;
        output.get_ref().sync_all()?;
        Ok(DbiResult {
            output: r.output.clone(),
            messages,
            host_queue_dropped_messages: dropped.load(Ordering::Relaxed),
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
