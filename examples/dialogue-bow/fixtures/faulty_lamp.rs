//! Regression fixture for discarding a partially written batch.
#![no_std]

include!("../../../sdk/examples/first/lamp.rs");

fn adjust(light: lamp::Lamp) -> lamp::Adjustment {
    if light.brightness > 0.5 {
        core::arch::wasm32::unreachable();
    }
    lamp::Adjustment { brightness: 0.0 }
}

gatekit_sdk::wasm_guest!();
gatekit_sdk::wasm_handler!(lamp, adjust);
