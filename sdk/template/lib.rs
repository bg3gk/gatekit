use gatekit_sdk::{Api, Client, Event, READY};
use std::sync::OnceLock;

static HOST: OnceLock<Client> = OnceLock::new();

unsafe extern "C" fn ready(_event: *const Event) {
    if let Some(host) = HOST.get() {
        host.log("My Plugin ready");
    }
}

/// # Safety
/// The host supplies a process-lifetime GateKit API table.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn GateKitPluginInit(api: *const Api) -> i32 {
    let Some(host) = (unsafe { Client::new(api) }) else {
        return 1;
    };
    i32::from(HOST.set(host).is_err() || !host.subscribe(READY, ready))
}
