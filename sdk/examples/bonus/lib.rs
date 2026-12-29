//! One Wasm participant. Rebuild with `double` or `disabled` to replace
//! or withdraw its proposal in a running developer session.
include!("../reputation/adjust.rs");

use gatekit_sdk::extensions::{Call, Proposal};

fn offer(_: Call, snapshot: adjust::Snapshot) -> Proposal {
    #[cfg(target_arch = "wasm32")]
    if cfg!(feature = "trap") {
        core::arch::wasm32::unreachable();
    }
    let bonus = if cfg!(feature = "double") { 12 } else { 6 };
    match snapshot.original.checked_add(bonus) {
        Some(amount) => Proposal::Replace(amount),
        None => Proposal::Invalid,
    }
}

#[cfg(target_arch = "wasm32")]
gatekit_sdk::wasm_transform!(adjust, ADJUST, offer, !cfg!(feature = "disabled"));

#[test]
fn proposes_from_the_original_award() {
    let call = Call {
        world: 1,
        id: 2,
        caller: "gatekit/reputation".into(),
    };
    let snapshot = adjust::Snapshot {
        uuid: [1; 16],
        instance: 3,
        revision: 4,
        before: 50,
        original: 12,
    };
    let expected = if cfg!(feature = "double") { 24 } else { 18 };
    assert_eq!(offer(call.clone(), snapshot), Proposal::Replace(expected));
    let large = adjust::Snapshot {
        original: i32::MAX,
        ..snapshot
    };
    assert_eq!(offer(call, large), Proposal::Invalid);
}
