#![cfg_attr(target_arch = "wasm32", no_std)]

#[cfg(not(target_arch = "wasm32"))]
include!("service.rs");

#[cfg(not(target_arch = "wasm32"))]
#[unsafe(no_mangle)]
pub unsafe extern "C" fn GateKitPluginInit(api: *const gatekit_sdk::Api) -> i32 {
    use gatekit_sdk::{
        Client,
        equipment::{receipt, withdraw},
        export_service, visibility,
    };
    let Some(client) = (unsafe { Client::new(api) }) else {
        return 1;
    };
    let exports = [
        export_service!(visibility),
        export_service!(receipt),
        export_service!(withdraw),
        export_service!(gatekit_sdk::ui::observe),
        export_service!(transform),
    ];
    i32::from(!exports.into_iter().all(|service| client.provide(service)))
}

#[cfg(target_arch = "wasm32")]
gatekit_sdk::wasm_guest!();

#[cfg(all(target_arch = "wasm32", feature = "changed-import"))]
mod changed {
    use gatekit_sdk::visibility;
    fn respond(_: visibility::Observation) -> visibility::Resolution {
        visibility::Resolution::propose(None)
    }
    gatekit_sdk::wasm_handler!(visibility, respond);
}

#[cfg(all(target_arch = "wasm32", not(feature = "changed-import")))]
mod guest {
    include!("service.rs");

    fn double(input: transform::Input) -> transform::Output {
        if input.value == 2 {
            #[cfg(feature = "exhaust")]
            for i in 0..(1 << 20) {
                core::hint::black_box(i);
            }
            #[cfg(feature = "fault")]
            core::arch::wasm32::unreachable();
        }
        transform::Output {
            value: if cfg!(feature = "control") {
                0
            } else {
                u64::from(input.value) * 2
            },
        }
    }

    #[cfg(not(feature = "short-reply"))]
    gatekit_sdk::wasm_handler!(transform, double);

    #[cfg(feature = "short-reply")]
    #[unsafe(export_name = transform!())]
    pub extern "C" fn short(length: i32) -> i32 {
        let n = gatekit_sdk::services::wasm::dispatch(length, double);
        if n > 0 && length > 2 * transform::Input::SIZE as i32 {
            n - 1
        } else {
            n
        }
    }
}
