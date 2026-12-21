//! Observe the fresh GameSessionID at the server's settings copy. The
//! archive load path copies its own UUID instead of calling this generator.
use super::{HOOK, Work};
use crate::player::world::{Provider, local};
use std::sync::OnceLock;

pub(super) const KEY: u64 = u64::from_le_bytes(*b"GKCAMPID");

pub(super) struct Generator {
    pub call: u32,
    pub original: usize,
    switches: usize,
    pub relay: OnceLock<Option<usize>>,
}

impl Generator {
    pub fn new(vulkan: bool) -> Self {
        let (call, original, switches) = if vulkan {
            (0x2fa1a4f, 0x10009a0, 0x62d59a0)
        } else {
            (0x2fa1bef, 0xfff930, 0x604c1f0)
        };
        Self {
            call,
            original,
            switches,
            relay: OnceLock::new(),
        }
    }
}

fn key(
    switches: usize,
    dest: usize,
    src: usize,
    result: usize,
    read: impl Fn(usize, &mut [u8]) -> bool,
) -> Option<u32> {
    // The generator stores a FixedString at +0x40 before copying the
    // settings into +0x58 from GlobalSwitches +0x740. The copy returns RCX.
    if dest != result || dest < 0x10058 || !dest.is_multiple_of(8) {
        return None;
    }
    let mut ptr = [0; 8];
    if !read(switches, &mut ptr) {
        return None;
    }
    let root = usize::from_le_bytes(ptr);
    if root < 0x10000 || !root.is_multiple_of(8) || root.checked_add(0x740)? != src {
        return None;
    }
    let mut bytes = [0; 4];
    read(dest - 0x18, &mut bytes).then_some(u32::from_le_bytes(bytes))
}

pub(super) unsafe extern "system" fn observe(dest: usize, src: usize) -> usize {
    // Registration installs this forwarding call only after publishing the
    // corresponding immutable layout. Keep the original return value.
    let Some(hook) = HOOK.get() else { return 0 };
    let probe = &hook.campaign;
    let original = unsafe {
        std::mem::transmute::<usize, unsafe extern "system" fn(usize, usize) -> usize>(
            hook.base + probe.original,
        )
    };
    let result = unsafe { original(dest, src) };
    let identity = key(hook.base + probe.switches, dest, src, result, local).and_then(|key| {
        Some((
            key,
            Provider::uuid_at(hook.base + hook.image.strings, key)?,
        ))
    });
    if hook.developer {
        (hook.send)(Work::Campaign("generated", identity.clone()));
    }
    crate::player::world::protocol::created(identity);
    result
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn observe_only_the_checked_campaign_key() {
        let read = |addr, out: &mut [u8]| {
            match addr {
                0x30000 => out.copy_from_slice(&0x10000usize.to_le_bytes()),
                0x20040 => out.copy_from_slice(&42u32.to_le_bytes()),
                _ => panic!("Unexpected read"),
            }
            true
        };
        assert_eq!(key(0x30000, 0x20058, 0x10740, 0x20058, read), Some(42));
        assert_eq!(key(0x30000, 0x20058, 0x10730, 0x20058, read), None);
        assert_eq!(key(0x30000, 0x20058, 0x10740, 0x20048, read), None);
        assert_eq!(key(0x30000, 0x20058, 0x10740, 0x20058, |_, _| false), None);
    }
}
