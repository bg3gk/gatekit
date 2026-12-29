//! Client-side panel command drain, ck:426/427. No Noesis calls here.
use super::*;
const KEY: u64 = u64::from_le_bytes(*b"GKINVTRY");
static RELAY: OnceLock<Option<usize>> = OnceLock::new();
static READY: AtomicBool = AtomicBool::new(false);

fn sites(e: &Engine) -> (u32, usize) {
    if e.session.image.name == "bg3.exe" {
        (0x20f13a3, 0x20e5c20)
    } else {
        (0x20f04b3, 0x20e4d30)
    }
}

pub(super) fn ensure() -> bool {
    let Some(e) = ENGINE.get() else { return false };
    if !READY.load(Acquire) {
        let binding = abi::Binding::module(
            KEY,
            "inapi.inventory",
            e.session.digest,
            sites(e).0,
            5,
            "x64-direct-call",
            adapter,
        )
        .exclusive();
        if e.hub
            .upgrade()
            .is_none_or(|h| h.register("gatekit/inapi-inventory", &[binding]).is_err())
        {
            return false;
        }
        READY.store(true, Release);
    }
    true
}

unsafe extern "C" fn adapter(key: u64, generation: u64, action: u32) -> i32 {
    let Some(e) = ENGINE.get() else {
        return abi::REJECTED;
    };
    if key != KEY || generation != 0 {
        return abi::REJECTED;
    }
    if action == abi::DETACH {
        READY.store(false, Release);
        activation::lost();
    }
    let (site, original) = sites(e);
    visitor::call::exchange(
        e.session.base + site as usize,
        e.session.base + original,
        drain as *const () as usize,
        &RELAY,
        [0x90, 0x48],
        action,
    )
}

unsafe extern "C" fn drain(queue: usize, ctx: usize) {
    let Some(e) = ENGINE.get() else { return };
    // SAFETY: forward the two native arguments at the checked direct call.
    let original: unsafe extern "C" fn(usize, usize) =
        unsafe { std::mem::transmute(e.session.base + sites(e).1) };
    unsafe { original(queue, ctx) };
    if READY.load(Acquire)
        && !crate::player::CLOSED.load(Acquire)
        && std::panic::catch_unwind(|| activation::client(&e.session, queue, ctx)).is_err()
    {
        activation::lost();
    }
}
