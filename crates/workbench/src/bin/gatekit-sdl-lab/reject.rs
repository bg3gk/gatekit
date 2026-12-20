//! A deliberately incompatible Dynamic API provider for the SDL fixture.
use std::sync::atomic::{AtomicU32, Ordering};

static OBSERVED_VERSION: AtomicU32 = AtomicU32::new(0);

#[unsafe(no_mangle)]
pub extern "C" fn observed_version() -> u32 {
    OBSERVED_VERSION.load(Ordering::Acquire)
}

#[unsafe(no_mangle)]
pub extern "C" fn SDL_DYNAPI_entry(version: u32, _table: *mut usize, _size: u32) -> i32 {
    OBSERVED_VERSION.store(version, Ordering::Release);
    -1
}
