#[path = "../reputation/adjust.rs"]
mod transform;

use gatekit_sdk::{self as sdk, Client, extensions::Call, inapi::Error};
use std::sync::{
    OnceLock,
    atomic::{AtomicU64, Ordering},
};
use transform::{ADJUST, adjust};

// Each DLL has its own registration. A replacement captures its policy in
// the callback, so the old callback keeps its meaning until it retires.
static CLIENT: OnceLock<Client> = OnceLock::new();
static TOKEN: AtomicU64 = AtomicU64::new(0);

fn offer<const KIND: u8, const OFFSET: i32>(
    _: Call,
    snapshot: adjust::Snapshot,
) -> Result<adjust::Offer, Error> {
    let value = if KIND == 1 {
        snapshot
            .original
            .checked_add(OFFSET)
            .ok_or(Error::Invalid)?
    } else {
        0
    };
    Ok(adjust::Offer { kind: KIND, value })
}

fn configure(client: Client, selector: u64) -> Result<u64, Error> {
    let token = TOKEN.load(Ordering::Acquire);
    let previous = (token != 0).then_some(token);
    if selector == 5 {
        if let Some(token) = previous {
            client.remove_extension(token)?;
            TOKEN.store(0, Ordering::Release);
        }
        return Ok(0);
    }
    let handler = match selector {
        1 => sdk::extension_handler!(adjust, offer::<1, DELTA>),
        2 => sdk::extension_handler!(adjust, offer::<1, 6>),
        3 => sdk::extension_handler!(adjust, offer::<0, 0>),
        4 | 6 => sdk::extension_handler!(adjust, offer::<2, 0>),
        _ => return Err(Error::Invalid),
    };
    // With a current registration, 6 deliberately omits its replacement
    // token. A failed attempt leaves both the callback and token intact.
    let replace = if selector == 6 {
        previous.ok_or(Error::Unavailable)?;
        None
    } else {
        previous
    };
    let token = ADJUST.participate(
        client,
        sdk::import_service!(optional adjust, "Lantern Guild award"),
        handler,
        replace,
    )?;
    TOKEN.store(token, Ordering::Release);
    Ok(token)
}

#[test]
fn corrections_use_the_original_delta_and_reject_overflow() {
    let call = Call {
        world: 1,
        id: 1,
        caller: "gatekit/reputation".into(),
    };
    let snapshot = adjust::Snapshot {
        uuid: [1; 16],
        instance: 7,
        revision: 2,
        before: 31,
        original: 12,
    };
    assert_eq!(
        offer::<1, DELTA>(call.clone(), snapshot).unwrap().value,
        12 + DELTA
    );
    assert_eq!(
        offer::<0, 0>(call.clone(), snapshot).unwrap(),
        adjust::Offer { kind: 0, value: 0 }
    );
    let limit = if DELTA > 0 { i32::MAX } else { i32::MIN };
    assert_eq!(
        offer::<1, DELTA>(
            call,
            adjust::Snapshot {
                original: limit,
                ..snapshot
            }
        ),
        Err(Error::Invalid)
    );
}

unsafe extern "C" fn event(raw: *const sdk::Event) {
    let (Some(&client), Some(event)) = (CLIENT.get(), unsafe { raw.as_ref() }) else {
        return;
    };
    let _ = std::panic::catch_unwind(|| {
        let result = configure(client, event.value);
        client.log(&format!("Participant selector {} {result:?}", event.value));
    });
}

/// # Safety
/// Host supplies an immutable process-lifetime API table.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn GateKitPluginInit(api: *const sdk::Api) -> i32 {
    let Some(client) = (unsafe { Client::new(api) }) else {
        return 1;
    };
    i32::from(
        !client.supports(sdk::CAN_RESEARCH)
            || CLIENT.set(client).is_err()
            || !client.subscribe(sdk::RESEARCH, event),
    )
}
