//! A private synthetic provider. No game image, SDL window, live profile
//! or research database is needed for this loader test.
use gatekit_sdk::{self as sdk, bindings::*};
use std::{
    io::Read,
    sync::{
        OnceLock,
        atomic::{AtomicBool, Ordering::*},
    },
};

const INSTANCE: Instance = Instance {
    world: 1,
    entity: 42,
    model: 5,
    skeleton: 3,
    generation: 1,
};
const STORAGE: u64 = 0x50554c5345;

struct Provider {
    client: sdk::Client,
    key: u64,
    attached: AtomicBool,
    first: AtomicBool,
}
static PROVIDER: OnceLock<Provider> = OnceLock::new();

unsafe extern "C" fn adapter(key: u64, generation: u64, action: u32) -> i32 {
    let Some(p) = PROVIDER.get() else {
        return REJECTED;
    };
    if key != p.key || generation != INSTANCE.generation {
        return REJECTED;
    }
    let applied = match action {
        ATTACH => !p.attached.swap(true, AcqRel),
        DETACH => p.attached.swap(false, AcqRel),
        VERIFY => p.attached.load(Acquire),
        VERIFY_GONE => !p.attached.load(Acquire),
        _ => return REJECTED,
    };
    if !applied {
        return UNCERTAIN;
    }
    match action {
        ATTACH => p.client.log("attached"),
        DETACH => p.client.log("detached"),
        VERIFY_GONE => p.client.log("verified gone"),
        _ => {}
    }
    OK
}

unsafe extern "C" fn observe(event: *const Observation) {
    // SAFETY: The host lends the observation only for this callback.
    if let (Some(p), Some(v)) = (PROVIDER.get(), unsafe { event.as_ref() })
        && v.size == size_of::<Observation>() as u32
        && v.instance == INSTANCE
        && v.key == p.key
        && v.revision == 1
        && v.phase == 7
    {
        p.client.log(&format!("received {} on {}", v.epoch, v.key));
    }
}

unsafe extern "C" fn pulse(event: *const sdk::Event) {
    // SAFETY: The host lends the event only for this callback.
    let (Some(p), Some(e)) = (PROVIDER.get(), unsafe { event.as_ref() }) else {
        return;
    };
    let epoch = match e.kind {
        sdk::READY => {
            p.first.store(p.attached.load(Acquire), Release);
            1
        }
        sdk::WORLD_ENTER => {
            if p.first.swap(false, AcqRel) {
                p.client
                    .log(&format!("retired {:?}", p.client.replace_bindings(1, &[])));
            }
            2
        }
        sdk::SHUTDOWN => {
            p.client.log(if p.attached.load(Acquire) {
                "shutdown while attached"
            } else {
                "shutdown"
            });
            return;
        }
        _ => return,
    };
    // Both subscribers try to publish. Only the current adapter can.
    let sent = p.client.notify(p.key, 1, 7, epoch);
    p.client.log(&format!("published {epoch} {sent}"));
}

fn observation(
    key: u64,
    alias: &'static str,
    offset: u32,
    format: &'static str,
) -> Binding<'static> {
    Binding::component(key, alias, STORAGE, INSTANCE, offset, 8, format, adapter).observe(observe)
}

fn initialize(client: sdk::Client) -> Option<i32> {
    let mut mode = String::new();
    std::fs::File::open(client.path(sdk::PACKAGE_ROOT)?.join("mode.txt"))
        .ok()?
        .take(64)
        .read_to_string(&mut mode)
        .ok()?;
    let mode = mode.trim();
    let mut claims = match mode {
        "source" | "ordinary" | "reject" => vec![observation(11, "pulse", 0, "pulse-u64")],
        "observer" => vec![observation(22, "mirror", 0, "pulse-u64")],
        "neighbor" => vec![observation(33, "adjacent", 8, "pulse-u64")],
        "overlap" => vec![observation(44, "shifted", 4, "pulse-u64")],
        "representation" => vec![observation(55, "vector", 0, "pulse-pair")],
        "exclusive" => vec![observation(66, "writer", 0, "pulse-u64").exclusive()],
        "image" => vec![Binding::module(
            77,
            "elsewhere",
            [0x35; 32],
            16,
            8,
            "pulse-u64",
            adapter,
        )],
        "rollback" => vec![observation(88, "tentative", 16, "pulse-u64")],
        _ => return None,
    };
    let key = claims[0].declaration().key;
    if mode == "rollback" {
        // Only the first key has an adapter. The next attachment fails.
        claims.push(observation(89, "declined", 24, "pulse-u64"));
    }
    PROVIDER
        .set(Provider {
            client,
            key,
            attached: AtomicBool::new(false),
            first: AtomicBool::new(false),
        })
        .ok()?;
    if !client.subscribe(sdk::READY, pulse)
        || !client.subscribe(sdk::WORLD_ENTER, pulse)
        || !client.subscribe(sdk::SHUTDOWN, pulse)
    {
        return Some(2);
    }
    if client.replace_bindings(0, &claims) != Some(1) {
        return Some(3);
    }
    // A staged declaration cannot notify or be committed twice.
    if client.notify(key, 1, 7, 10) || client.replace_bindings(0, &claims).is_some() {
        return Some(4);
    }
    Some(if mode == "reject" { 5 } else { 0 })
}

/// # Safety
/// The Host supplies a process-lifetime table of ABI 2 functions.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn GateKitPluginInit(api: *const sdk::Api) -> i32 {
    // SAFETY: The caller owns the immutable API for the life of this process.
    unsafe { sdk::Client::new(api) }
        .and_then(initialize)
        .unwrap_or(1)
}
