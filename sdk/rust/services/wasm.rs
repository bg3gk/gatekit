//! The host owns access between calls. The callback borrows no guest address.
use super::Record;
#[cfg(target_arch = "wasm32")]
use core::sync::atomic::{AtomicBool, Ordering};

#[cfg(target_arch = "wasm32")]
use crate::WASM_SCRATCH_BYTES as LIMIT;
#[cfg(target_arch = "wasm32")]
static mut BUFFER: [u8; LIMIT] = [0; LIMIT];
#[cfg(target_arch = "wasm32")]
static BUSY: AtomicBool = AtomicBool::new(false);

#[cfg(target_arch = "wasm32")]
#[unsafe(no_mangle)]
pub extern "C" fn gatekit_buffer() -> i32 {
    (&raw mut BUFFER).cast::<u8>() as i32
}

/// Reject re-entry. After a trap Host retires this handler's instance.
#[cfg(target_arch = "wasm32")]
pub fn dispatch<I: Record, O: Record>(length: i32, handler: fn(I) -> O) -> i32 {
    enter(|buffer| batch(buffer, length, handler))
}

/// Run a guest entry point with exclusive access to the SDK transfer buffer.
/// A nested call or a rejected transfer returns -1.
#[cfg(target_arch = "wasm32")]
pub fn enter(run: impl FnOnce(&mut [u8]) -> Option<i32>) -> i32 {
    if BUSY.swap(true, Ordering::AcqRel) {
        return -1;
    }
    // SAFETY: The host stops touching scratch for the duration of dispatch.
    // BUSY excludes any nested call, including during decoding and encoding.
    let buffer = &raw mut BUFFER;
    let result = run(unsafe { &mut *buffer });
    BUSY.store(false, Ordering::Release);
    result.unwrap_or(-1)
}

pub(super) fn batch<I: Record, O: Record>(
    bytes: &mut [u8],
    length: i32,
    handler: fn(I) -> O,
) -> Option<i32> {
    let input = I::LAYOUT.size;
    let output = O::LAYOUT.size;
    let length = usize::try_from(length).ok()?;
    if length > bytes.len() || input == 0 || output == 0 || !length.is_multiple_of(input) {
        return None;
    }
    let count = length / input;
    let size = count.checked_mul(output)?;
    if size > bytes.len() {
        return None;
    }
    // Make space up front to preserve callback order for expanding records.
    let offset = size.saturating_sub(length);
    bytes.copy_within(..length, offset);
    for index in 0..count {
        let from = offset + input * index;
        let to = output * index;
        let value = I::decode(&bytes[from..from + input])?;
        handler(value).encode(&mut bytes[to..to + output])?;
    }
    Some(size as i32)
}
