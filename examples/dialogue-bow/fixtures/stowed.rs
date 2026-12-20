//! A live replacement for checking a competing rule during gameplay.
#![no_std]

use gatekit_sdk::visibility;

fn choose(item: visibility::Observation) -> visibility::Resolution {
    let stowed = item.slot == 2 && item.drawn == 0;
    visibility::Resolution::propose(stowed.then_some(false))
}

gatekit_sdk::wasm_guest!();
gatekit_sdk::wasm_handler!(visibility, choose);
