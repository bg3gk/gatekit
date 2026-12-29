//! Compiled for wasm32 by the provider integration test.
mod shop;
use gatekit_sdk::{
    self as sdk,
    extensions::provider::{Plan, Provider},
    inapi::Error,
};
use shop::*;
use std::sync::atomic::{AtomicI32, Ordering};

static FAULT: AtomicI32 = AtomicI32::new(0);

// Same operation and record lengths, different signedness.
#[cfg(alternate)]
sdk::service! {
    pub mod unsigned {
        operation: "sample/shop/supply", generation: 1,
        side: "client", phase: "action", description: "Add units of stock.",
        request Add { amount: u32 }, response Receipt { quantity: i32 }
    }
}

fn shop() -> Provider<i32> {
    let mut owner = Provider::new(|_| 0i32);
    owner.query(STOCK, |quantity, _, _| {
        Ok(stock::Count {
            quantity: *quantity,
        })
    });
    owner.watched(SUPPLIED);
    #[cfg(alternate)]
    let service: sdk::extensions::Contract<unsigned::Add, unsigned::Receipt> =
        sdk::extension!(unsigned, Fair, r#"{"amount":12}"#);
    #[cfg(alternate)]
    use unsigned::Receipt;
    #[cfg(not(alternate))]
    let service = SUPPLY;
    #[cfg(not(alternate))]
    use supply::Receipt;
    owner.transformed(
        service,
        ADJUST,
        |_, _, request| {
            if request.amount == 0 {
                return Err(Error::Invalid);
            }
            Ok(Plan::Resolve(adjust::Change {
                original: request.amount as i32,
            }))
        },
        |state, _, request, decision| {
            let quantity = state.checked_add(decision.value).ok_or(Error::Invalid)?;
            let emission = SUPPLIED.stage(
                supplied::Bin { id: 1 },
                supplied::Fact {
                    delta: decision.value,
                },
                stock::Count { quantity },
            )?;
            *state = quantity;
            FAULT.store(request.amount as i32, Ordering::Relaxed);
            Ok((Receipt { quantity }, Some(emission)))
        },
    );
    owner
}

#[unsafe(no_mangle)]
pub extern "C" fn gatekit_provider(length: i32) -> i32 {
    let written = sdk::wasm_provider!(length, i32, shop, [stock, supplied, adjust, supply]);
    // Corrupt execution only after both the state write and the scratch copy.
    match FAULT.swap(0, Ordering::Relaxed) {
        -1 => core::arch::wasm32::unreachable(),
        -2 => loop {
            std::hint::spin_loop();
        },
        -3 => written - 1,
        -4 => {
            // Forge a well-formed stream open after Resolve. It must fail
            // before the host performs any lookup or parks the caller.
            let mut open = vec![5];
            open.extend(SUPPLIED.schema().encode().unwrap());
            open.extend(1u64.to_le_bytes());
            open.extend(1u64.to_le_bytes());
            open.extend(u64::MAX.to_le_bytes());
            open.push(0);
            open.extend(1u32.to_le_bytes());
            assert!(open.len() <= sdk::WASM_SCRATCH_BYTES);
            // SAFETY: dispatch has returned the guest scratch buffer.
            let dst = sdk::services::wasm::gatekit_buffer() as *mut u8;
            unsafe { dst.copy_from_nonoverlapping(open.as_ptr(), open.len()) };
            open.len() as i32
        }
        _ => written,
    }
}
