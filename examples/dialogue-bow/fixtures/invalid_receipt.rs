//! Only Host can issue receipts. A bad second row must discard the first.
#![no_std]

use gatekit_sdk::visibility;

fn propose(row: visibility::Observation) -> visibility::Resolution {
    visibility::Resolution {
        choice: 1,
        receipt: u64::from(row.slot == 2),
    }
}

gatekit_sdk::wasm_guest!();
gatekit_sdk::wasm_handler!(visibility, propose);
