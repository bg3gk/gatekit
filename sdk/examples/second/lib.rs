use gatekit_sdk::{Api, Client, Event, READY};
use std::sync::OnceLock;

include!("../first/lamp.rs");

static HOST: OnceLock<Client> = OnceLock::new();

fn adjust(light: lamp::Lamp) -> lamp::Adjustment {
    lamp::Adjustment {
        brightness: (light.brightness + 0.25).clamp(0.0, 1.0),
    }
}

unsafe extern "C" fn ready(_event: *const Event) {
    if let Some(host) = HOST.get() {
        host.log("Observer ready");
    }
}

/// # Safety
/// The host supplies a process-lifetime GateKit API table.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn GateKitPluginInit(api: *const Api) -> i32 {
    let Some(host) = (unsafe { Client::new(api) }) else {
        return 1;
    };
    let service = gatekit_sdk::import_service!(lamp, "Startup brightness");
    i32::from(
        HOST.set(host).is_err()
            || !host.respond(service, gatekit_sdk::handler!(lamp, adjust))
            || !host.subscribe(READY, ready),
    )
}
