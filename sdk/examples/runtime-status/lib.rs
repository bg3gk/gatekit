//! Send one selector from the developer client. See the SDK guide.
mod flow;
use gatekit_sdk::{self as sdk, Client};
use std::sync::OnceLock;

static CLIENT: OnceLock<Client> = OnceLock::new();

unsafe extern "C" fn callback(event: *const sdk::Event) {
    let (Some(&client), Some(event)) = (CLIENT.get(), unsafe { event.as_ref() }) else {
        return;
    };
    let _ = std::panic::catch_unwind(|| {
        if event.kind == sdk::RESEARCH {
            if let Err(error) = flow::run(client, event.generation, event.value) {
                client.log(&format!(
                    "runtime-status selector={} {error:?}",
                    event.value
                ));
            }
        } else {
            flow::stop();
        }
    });
}

/// # Safety
/// Host supplies the immutable process-lifetime API table.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn GateKitPluginInit(api: *const sdk::Api) -> i32 {
    let Some(client) = (unsafe { Client::new(api) }) else {
        return 1;
    };
    if !client.supports(sdk::CAN_WORLD | sdk::CAN_RESEARCH) || CLIENT.set(client).is_err() {
        return 2;
    }
    for kind in [sdk::WORLD_LEAVE, sdk::SHUTDOWN, sdk::RESEARCH] {
        if !client.subscribe(kind, callback) {
            return 3;
        }
    }
    0
}
