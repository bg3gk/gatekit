#![no_std]

include!("../first/lamp.rs");

fn dim(light: lamp::Lamp) -> lamp::Adjustment {
    lamp::Adjustment {
        brightness: light.brightness.clamp(0.0, 1.0) * 0.5,
    }
}

gatekit_sdk::wasm_handler!(lamp, dim);

gatekit_sdk::wasm_guest!();
