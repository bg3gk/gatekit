#![no_std]

use gatekit_sdk::visibility;

fn choose(item: visibility::Observation) -> visibility::Resolution {
    let hide = item.slot == 2 && item.drawn == 0 && (item.dialogue != 0 || item.cinematic != 0);
    visibility::Resolution::propose(hide.then_some(false))
}

gatekit_sdk::wasm_guest!();
gatekit_sdk::wasm_handler!(visibility, choose);
