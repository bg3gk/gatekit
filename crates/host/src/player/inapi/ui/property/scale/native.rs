//! A private synchronous driver keeps every call on the benchmark clock.
//! Each installed DLL has its own Client and property subscription.
use gatekit_sdk::{
    self as sdk, Client,
    inapi::{Error, UiKey, UiPropertyWatch, UiVisibility},
};
use std::sync::{Mutex, OnceLock};

static CLIENT: OnceLock<Client> = OnceLock::new();
static WATCH: Mutex<Option<(UiKey, UiPropertyWatch)>> = Mutex::new(None);

/// # Safety
/// The Host provides its process-lifetime API table.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn GateKitPluginInit(api: *const sdk::Api) -> i32 {
    let Some(client) = (unsafe { Client::new(api) }) else {
        return 1;
    };
    i32::from(CLIENT.set(client).is_err())
}

fn run(op: u32, id: u64) -> Result<(), Error> {
    let ui = CLIENT.get().ok_or(Error::Unavailable)?.game().ui();
    let mut current = WATCH.try_lock().map_err(|_| Error::Busy)?;
    match op {
        0 => {
            if current.is_some() {
                return Err(Error::Invalid);
            }
            let key = UiKey {
                generation: 42,
                id,
                player: 0,
            };
            *current = Some((key, ui.watch_property(key)?));
        }
        1 => {
            let (key, watch) = current.ok_or(Error::Invalid)?;
            let row = ui.next_property(watch)?;
            if row.key != key || row.local != (id % 2 == 1).then_some(UiVisibility::Hidden) {
                return Err(Error::Invalid);
            }
        }
        2 => {
            let (_, watch) = current.take().ok_or(Error::Invalid)?;
            ui.stop_property(watch)?;
        }
        _ => return Err(Error::Invalid),
    }
    Ok(())
}

#[unsafe(no_mangle)]
pub extern "C" fn drive(op: u32, id: u64) -> u8 {
    run(op, id).map_or_else(|e| e as u8, |()| 0)
}
