//! Look up the provider for each experiment. Selector 5 intentionally
//! keeps a reference from selector 1 to demonstrate stale call rejection.
#[path = "../reputation/contracts.rs"]
mod contracts;
mod streams;
use contracts::{CHANGE, READ, RESULT, change, read, result};
use gatekit_sdk::{self as sdk, Client, extensions::Reference, inapi::Error};
use std::sync::{
    OnceLock,
    atomic::{AtomicU64, Ordering},
};

static CLIENT: OnceLock<Client> = OnceLock::new();
static FIRST: OnceLock<Reference<read::Read, read::Score>> = OnceLock::new();
// Reserve the upper half of the example's key space. A new selector 2
// requests a new action even after cancellation or a change of character.
static NEXT: AtomicU64 = AtomicU64::new((1 << 63) + 1);

fn run(client: Client, selector: u64) -> Result<(), Error> {
    if selector >= 6 {
        return streams::control(client, selector);
    }
    let query = read::Read { faction: 1 };
    if selector == 5 {
        let saved = FIRST.get().ok_or(Error::Unavailable)?;
        let previous = saved.call(client, query);
        let fresh = READ
            .lookup(client)
            .and_then(|provider| provider.call(client, query));
        client.log(&format!(
            "Saved reference {previous:?}, fresh lookup {fresh:?}"
        ));
        return previous.map(|_| ());
    }
    if selector == 4 {
        let outcome = RESULT
            .lookup(client)?
            .call(client, result::Lookup { key: 1 })?;
        client.log(&format!("Result {outcome:?}"));
        return Ok(());
    }
    let provider = READ.lookup(client)?;
    let before = provider.call(client, query)?;
    client.log(&format!("Read {before:?}"));
    let key = match selector {
        1 => {
            let _ = FIRST.set(provider);
            return Ok(());
        }
        2 => NEXT
            .try_update(Ordering::Relaxed, Ordering::Relaxed, |key| {
                key.checked_add(1)
            })
            .map_err(|_| Error::Capacity)?,
        3 => 1,
        _ => return Err(Error::Invalid),
    };
    let action = CHANGE.lookup(client)?;
    let results = RESULT.lookup(client)?;
    let request = change::Change {
        world: before.world,
        uuid: before.uuid,
        instance: before.instance,
        revision: before.revision,
        amount: 12,
        key,
    };
    let ticket = action.call(client, request)?;
    let outcome = results.call(client, result::Lookup { key })?;
    let after = provider.call(client, query)?;
    client.log(&format!("Key {key} {ticket:?} {outcome:?} Read {after:?}"));
    if outcome.ticket != ticket.ticket
        || after.value != outcome.value
        || after.revision != outcome.revision
        || before.uuid != after.uuid
        || before.instance != after.instance
        || before.world != after.world
    {
        return Err(Error::Changed);
    }
    Ok(())
}

unsafe extern "C" fn event(raw: *const sdk::Event) {
    let (Some(&client), Some(event)) = (CLIENT.get(), unsafe { raw.as_ref() }) else {
        return;
    };
    let _ = std::panic::catch_unwind(|| {
        if event.kind != sdk::RESEARCH {
            streams::stop_all();
            return;
        }
        if let Err(error) = run(client, event.value) {
            client.log(&format!("Observer selector {} {error:?}", event.value));
        }
    });
}

/// # Safety
/// Host supplies an immutable process-lifetime API table.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn GateKitPluginInit(api: *const sdk::Api) -> i32 {
    let Some(client) = (unsafe { Client::new(api) }) else {
        return 1;
    };
    if !client.supports(sdk::CAN_RESEARCH | sdk::CAN_WORLD) || CLIENT.set(client).is_err() {
        return 2;
    }
    for kind in [sdk::WORLD_LEAVE, sdk::SHUTDOWN, sdk::RESEARCH] {
        if !client.subscribe(kind, event) {
            return 3;
        }
    }
    0
}
