//! The same counter schema in three independent contexts. Never overwrite
//! an unknown encoding or assume that a queued operation has succeeded.
use gatekit_sdk::{
    self as sdk, Client,
    storage::{Error, Schema, Scope},
};
use std::{panic::catch_unwind, sync::OnceLock};

static HOST: OnceLock<Client> = OnceLock::new();

// SHA-256 of "counter:u64le".
const COUNT: Schema<'static> = Schema {
    key: "counter",
    id: "counter",
    digest: "f690218f0278193c6ba35b8c6e6cec8d051809aadce1e03302a347357ce62629",
    encoding: "u64le",
    public: true,
};

fn decode(bytes: Option<&[u8]>) -> Result<u64, Error> {
    match bytes {
        None => Ok(0),
        Some(bytes) => Ok(u64::from_le_bytes(
            bytes.try_into().map_err(|_| Error::Invalid)?,
        )),
    }
}

fn count(host: Client, scope: Scope, increment: bool) -> Result<(), Error> {
    let schema = Schema {
        public: scope != Scope::Profile,
        ..COUNT
    };
    let value = decode(host.load(scope, schema)?.as_deref())?;
    host.log(&format!("{scope:?} committed count {value}"));
    if increment {
        let next = value.checked_add(1).ok_or(Error::Invalid)?;
        let ticket = host.store(scope, schema, Some(&next.to_le_bytes()))?;
        if ticket != 0 {
            host.log(&format!(
                "{scope:?} queued count {next} with ticket {ticket}"
            ));
        }
    }
    Ok(())
}

fn receive(host: Client, event: &sdk::Event) {
    let save = Scope::Save(event.generation);
    let observe = |scope, increment| {
        if let Err(error) = count(host, scope, increment) {
            host.log(&format!("{scope:?} unchanged ({error:?})"));
        }
    };
    match event.kind {
        sdk::WORLD_ENTER => {
            observe(Scope::Profile, true);
            observe(Scope::Campaign(event.generation), true);
            observe(save, false);
        }
        // A cancelled or failed save leaves the committed value unchanged.
        sdk::BEFORE_SAVE => observe(save, true),
        sdk::AFTER_SAVE if event.value != 0 => observe(save, false),
        _ => {}
    }
}

unsafe extern "C" fn callback(event: *const sdk::Event) {
    let _ = catch_unwind(|| {
        if let (Some(host), Some(event)) = (HOST.get(), unsafe { event.as_ref() }) {
            receive(*host, event);
        }
    });
}

/// # Safety
/// Host supplies a process-lifetime API table at registration.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn GateKitPluginInit(api: *const sdk::Api) -> i32 {
    let Some(host) = (unsafe { Client::new(api) }) else {
        return 1;
    };
    if !host.supports(sdk::CAN_WORLD | sdk::CAN_SAVE) || HOST.set(host).is_err() {
        return 2;
    }
    for event in [sdk::WORLD_ENTER, sdk::BEFORE_SAVE, sdk::AFTER_SAVE] {
        if !host.subscribe(event, callback) {
            return 3;
        }
    }
    0
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_absence_initializes_a_new_counter() {
        assert_eq!(decode(None), Ok(0));
        assert_eq!(decode(Some(&[])), Err(Error::Invalid));
        assert_eq!(decode(Some(&[1, 2, 3])), Err(Error::Invalid));
        assert_eq!(decode(Some(&42u64.to_le_bytes())), Ok(42));
    }
}
