use gatekit_sdk::{Api, Client, Event, READY, RESOLVED};
use std::sync::OnceLock;

include!("lamp.rs");

static HOST: OnceLock<Client> = OnceLock::new();

unsafe extern "C" fn ready(_event: *const Event) {
    if let Some(host) = HOST.get() {
        host.log(&format!("First Light on build {}", host.build()));
        let light = lamp::Lamp {
            build: host.build(),
            brightness: 0.5,
        };
        if gatekit_sdk::submit!(host, lamp, &[light]).is_none() {
            host.log("Could not queue the brightness request");
        }
    }
}

unsafe extern "C" fn resolved(event: *const Event) {
    // SAFETY: Event pointers are valid for the duration of a callback.
    if let (Some(host), Some(event)) = (HOST.get(), unsafe { event.as_ref() })
        && let Some(results) = gatekit_sdk::results!(host, lamp, event.value)
    {
        for value in results {
            if (0.0..=1.0).contains(&value.brightness) {
                host.log(&format!("Suggested brightness {}", value.brightness));
            }
        }
    }
}

/// # Safety
/// The host supplies a process-lifetime GateKit API table.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn GateKitPluginInit(api: *const Api) -> i32 {
    let Some(host) = (unsafe { Client::new(api) }) else {
        return 1;
    };
    let service = gatekit_sdk::export_service!(lamp);
    i32::from(
        HOST.set(host).is_err()
            || !host.provide(service)
            || !host.subscribe(RESOLVED, resolved)
            || !host.subscribe(READY, ready),
    )
}
