//! Request a visible marker only when scouting is enabled.
pub const SOURCE: &[u8] = include_bytes!("lib.rs");

pub fn request_marker(scouting: bool) -> bool {
    scouting
}
