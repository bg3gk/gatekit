//! Stable C JSON ABI. Sessions serialize calls; every returned buffer is freed by this library.
use crate::protocol::Session;
use serde_json::{Value, json};
use std::{
    panic::{AssertUnwindSafe, catch_unwind},
    sync::Mutex,
};
pub struct TadpoleSession {
    session: Mutex<Session>,
}
#[repr(C)]
pub struct TadpoleBuffer {
    pub data: *mut u8,
    pub len: usize,
}
fn buffer(value: Value) -> TadpoleBuffer {
    let bytes = serde_json::to_vec(&value)
        .unwrap_or_else(|_| {
            b"{\"id\":null,\"ok\":false,\"error\":\"serialization failed\"}".to_vec()
        })
        .into_boxed_slice();
    let len = bytes.len();
    let data = Box::into_raw(bytes) as *mut u8;
    TadpoleBuffer { data, len }
}
fn failed(message: &str) -> TadpoleBuffer {
    buffer(json!({"id":null,"ok":false,"error":message}))
}
/// ABI version is independent of the JSON protocol version; currently both are 1.
#[unsafe(no_mangle)]
pub extern "C" fn tadpole_abi_version() -> u32 {
    1
}
/// Returns null if a Rust panic occurs while allocating the session.
#[unsafe(no_mangle)]
pub extern "C" fn tadpole_session_new() -> *mut TadpoleSession {
    catch_unwind(|| {
        Box::into_raw(Box::new(TadpoleSession {
            session: Mutex::new(Session::default()),
        }))
    })
    .unwrap_or(std::ptr::null_mut())
}
/// Execute one JSON request. Calls on the same live session are serialized.
/// # Safety
/// session must be a live pointer returned by new, and data must reference len readable bytes.
/// The caller must prevent session_free until all requests have returned.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn tadpole_request(
    session: *mut TadpoleSession,
    data: *const u8,
    len: usize,
) -> TadpoleBuffer {
    if session.is_null() {
        return failed("null session");
    }
    if data.is_null() || len == 0 || len > 64 * 1024 * 1024 {
        return failed("request requires readable nonempty JSON bytes <=64MiB");
    }
    catch_unwind(AssertUnwindSafe(|| {
        let bytes = unsafe { std::slice::from_raw_parts(data, len) };
        let request: Value = match serde_json::from_slice(bytes) {
            Ok(value) => value,
            Err(e) => return failed(&e.to_string()),
        };
        let id = request.get("id").cloned().unwrap_or(Value::Null);
        let session = unsafe { &*session };
        let mut guard = match session.session.lock() {
            Ok(guard) => guard,
            Err(_) => {
                return failed(
                    "session mutex poisoned by an earlier panic; free session and create a new one",
                );
            }
        };
        let response = match guard.execute(request) {
            Ok(result) => json!({"id":id,"ok":true,"result":result}),
            Err(e) => json!({"id":id,"ok":false,"error":e.to_string()}),
        };
        buffer(response)
    }))
    .unwrap_or_else(|_| {
        failed("Rust panic while executing request; native guards ran during unwind")
    })
}
/// Release a buffer, including responses that contain errors.
/// # Safety
/// buffer must be the unchanged result of tadpole_request and must be freed exactly once.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn tadpole_buffer_free(buffer: TadpoleBuffer) {
    if !buffer.data.is_null() {
        unsafe {
            drop(Box::from_raw(std::ptr::slice_from_raw_parts_mut(
                buffer.data,
                buffer.len,
            )));
        }
    }
}
/// Stop/join jobs and freezes, then release the session. Null is accepted.
/// # Safety
/// Pointer must come from new, be freed once and have no concurrent outstanding requests.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn tadpole_session_free(session: *mut TadpoleSession) {
    if !session.is_null() {
        let _ = catch_unwind(AssertUnwindSafe(|| unsafe {
            drop(Box::from_raw(session));
        }));
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn c_session_serializes_calls_from_multiple_host_threads() {
        let session = tadpole_session_new() as usize;
        let workers:Vec<_>=(0..4).map(|thread|std::thread::spawn(move||{
            for item in 0..20 {
                let request=json!({"op":"name","module":"Game.exe","rva":thread*100+item,"name":format!("Point_λ_{thread}_{item}"),"evidence":["test"],"verified":false}).to_string();
                unsafe {let answer=tadpole_request(session as *mut TadpoleSession,request.as_ptr(),request.len());let value:Value=serde_json::from_slice(std::slice::from_raw_parts(answer.data,answer.len)).unwrap();assert_eq!(value["ok"],true);tadpole_buffer_free(answer);}
            }
        })).collect();
        for worker in workers {
            worker.join().unwrap();
        }
        unsafe {
            let request = b"{\"op\":\"symbols\"}";
            let answer = tadpole_request(
                session as *mut TadpoleSession,
                request.as_ptr(),
                request.len(),
            );
            let value: Value =
                serde_json::from_slice(std::slice::from_raw_parts(answer.data, answer.len))
                    .unwrap();
            assert_eq!(value["result"]["symbols"].as_array().unwrap().len(), 80);
            tadpole_buffer_free(answer);
            tadpole_session_free(session as *mut TadpoleSession);
        }
    }
    #[test]
    fn owned_c_buffers_and_errors_are_reusable() {
        unsafe {
            let session = tadpole_session_new();
            assert!(!session.is_null());
            for request in [
                b"bad".as_slice(),
                b"{\"id\":7,\"op\":\"encode\",\"type\":\"i32\",\"value\":\"-1\"}",
            ] {
                let answer = tadpole_request(session, request.as_ptr(), request.len());
                let value: Value =
                    serde_json::from_slice(std::slice::from_raw_parts(answer.data, answer.len))
                        .unwrap();
                if request == b"bad" {
                    assert_eq!(value["ok"], false);
                } else {
                    assert_eq!(value["id"], 7);
                    assert_eq!(value["result"]["hex"], "ff ff ff ff");
                }
                tadpole_buffer_free(answer);
            }
            tadpole_session_free(session);
        }
    }
}
