//! Leave an existing marker to its current owner and natural lifetime.
pub const SOURCE: &[u8] = include_bytes!("lib.rs");

pub fn request_marker() -> bool {
    false
}
