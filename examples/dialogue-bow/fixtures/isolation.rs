//! Host test only. The optional handler can trap after modifying its globals.
#![no_std]

use core::sync::atomic::{AtomicU32, Ordering};
use gatekit_sdk::visibility;

gatekit_sdk::service! {
    mod count {
        operation: "example/counter/next", generation: 1,
        side: "client", phase: "ready", description: "Count calls to this instance.",
        request Input { id: u64 },
        response Output { id: u64, calls: u32 }
    }
}

static CALLS: AtomicU32 = AtomicU32::new(0);

fn next(input: count::Input) -> count::Output {
    count::Output {
        id: input.id,
        calls: CALLS.fetch_add(1, Ordering::Relaxed) + 1,
    }
}

fn fail(item: visibility::Observation) -> visibility::Resolution {
    CALLS.store(u32::MAX, Ordering::Relaxed);
    match item.slot {
        1 => {
            // Exceed the callback fuel allowance without an unbounded loop.
            for i in 0..(1 << 20) {
                core::hint::black_box(i);
            }
        }
        2 => core::arch::wasm32::unreachable(),
        3 => {
            // Adding 2 MiB to a nonempty instance exceeds its half of the budget.
            core::arch::wasm32::memory_grow::<0>(32);
        }
        _ => {}
    }
    visibility::Resolution::propose(Some(false))
}

gatekit_sdk::wasm_guest!();
gatekit_sdk::wasm_handler!(count, next);
gatekit_sdk::wasm_handler!(optional visibility, "Dialogue visibility", fail);
