//! Compiled separately from the caller and provider.
mod shop;
use gatekit_sdk::extensions::{Call, Proposal};
#[cfg(not(no_cancel))]
use shop::ADJUST;
use shop::adjust;

// Same operation, generation and binary layout, different veto rights.
#[cfg(no_cancel)]
const ADJUST: gatekit_sdk::extensions::Contract<adjust::Change, adjust::Vote> =
    gatekit_sdk::extension!(adjust, Fair, r#"{"original":12}"#);

fn propose(call: Call, change: adjust::Change) -> Proposal {
    assert_eq!(call.caller, "sample/shop");
    if cfg!(edited) {
        return Proposal::Replace(8);
    }
    match change.original {
        -1 => core::arch::wasm32::unreachable(),
        -2 => loop {
            std::hint::spin_loop();
        },
        -3 => Proposal::Invalid,
        -4 => Proposal::Cancel,
        original => Proposal::Replace(original + 6),
    }
}

gatekit_sdk::wasm_transform!(adjust, ADJUST, propose, !cfg!(disabled));
