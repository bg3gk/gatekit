//! Input authority is issued by Host workers. No command or guest
//! payload contains an owner. The game thread only tries the registry lock.
use super::{Error, Query, inapi, notice, sdk, ui};
use gatekit_session::inspector::Wake;
use std::{collections::BTreeSet, sync::RwLock, time::Duration};

static OWNERS: RwLock<BTreeSet<String>> = RwLock::new(BTreeSet::new());

// Only the inspector worker executes Tools requests. Scope the implicit
// identity to its current transport lease, not the profile or game process.
thread_local! {
    static TOOLS: std::cell::RefCell<Option<String>> = const { std::cell::RefCell::new(None) };
}

pub(in crate::player) struct Clients;

impl Clients {
    pub(in crate::player) fn open() -> std::io::Result<Self> {
        input_register("console").map_err(|e| std::io::Error::other(e.as_str()))?;
        Ok(Self)
    }

    pub(in crate::player) fn connect(&self, lease: u64) -> Result<(), String> {
        TOOLS.with_borrow_mut(|slot| {
            if slot.is_none() {
                let key = format!("tools:{lease}");
                input_register(&key).map_err(|e| e.as_str().to_owned())?;
                *slot = Some(key);
            }
            Ok(())
        })
    }

    pub(in crate::player) fn disconnect(&self) {
        if let Some(owner) = TOOLS.take() {
            input_retire(&owner);
        }
    }
}

impl Drop for Clients {
    fn drop(&mut self) {
        self.disconnect();
        input_retire("console");
    }
}

pub(in crate::player) fn input_register(owner: &str) -> Result<(), Error> {
    if owner != "console"
        && !owner.starts_with("console:task:")
        && !owner.starts_with("tools:")
        && !owner.starts_with("wasm:")
    {
        return Err(Error::Invalid);
    }
    let mut owners = OWNERS.write().map_err(|_| Error::Unavailable)?;
    if !owners.insert(owner.to_owned()) {
        return Err(Error::Busy);
    }
    Ok(())
}

pub(super) fn authorize(owner: &str) -> Result<(), Error> {
    OWNERS
        .try_read()
        .map_err(|_| Error::Busy)?
        .contains(owner)
        .then_some(())
        .ok_or(Error::Stale)
}

pub(in crate::player) fn input_retire(owner: &str) {
    if !OWNERS
        .write()
        .unwrap_or_else(|e| e.into_inner())
        .remove(owner)
    {
        return;
    }
    ui::keyboard::SOURCE.retire_client(owner);
    ui::mouse::SOURCE.retire_client(owner);
    ui::focus::SOURCE.retire_client(owner);
    for source in &ui::pad::SOURCES {
        source.retire_client(owner);
    }
}

pub(in crate::player) fn input_operation(key: u32) -> bool {
    matches!(key, sdk::INAPI_FOCUS_READ..=sdk::INAPI_INPUT_CANCEL
        | sdk::INAPI_KEYBOARD_READ..=sdk::INAPI_PAD_CANCEL)
}

fn request(key: u32, len: usize) -> Result<Query, Error> {
    if !input_operation(key) {
        return Err(Error::Invalid);
    }
    Query::for_request(key, len)
        .filter(|q| q.input == len)
        .ok_or(Error::Invalid)
}

pub(in crate::player) fn input_read(
    owner: &str,
    key: u32,
    bytes: &[u8],
    wake: Option<Wake>,
) -> Result<notice::Watch<Vec<u8>>, Error> {
    authorize(owner)?;
    request(key, bytes.len())?;
    match key {
        sdk::INAPI_KEYBOARD_READ | sdk::INAPI_KEYBOARD_NEXT => {
            let reader = inapi::KeyboardWatch::decode(bytes).map(|w| w.id);
            ui::keyboard::SOURCE.access(owner, |book| {
                book.wait(owner, reader, wake, |row| inapi::encode(Ok(row)))
            })
        }
        sdk::INAPI_MOUSE_READ | sdk::INAPI_MOUSE_NEXT => {
            let reader = inapi::MouseWatch::decode(bytes).map(|w| w.id);
            ui::mouse::SOURCE.access(owner, |book| {
                book.wait(owner, reader, wake, |row| inapi::encode(Ok(row)))
            })
        }
        sdk::INAPI_FOCUS_READ | sdk::INAPI_FOCUS_NEXT => ui::focus::SOURCE.access(owner, |book| {
            let reader = if key == sdk::INAPI_FOCUS_READ {
                ui::focus::select(book, inapi::UiKey::decode(bytes).ok_or(Error::Invalid)?)?;
                None
            } else {
                Some(inapi::UiFocusWatch::decode(bytes).ok_or(Error::Invalid)?.id)
            };
            book.wait(owner, reader, wake, |row| inapi::encode_focus(Ok(row)))
        }),
        sdk::INAPI_PAD_READ | sdk::INAPI_PAD_NEXT => {
            let (slot, reader) = if key == sdk::INAPI_PAD_READ {
                (bytes[0], None)
            } else {
                let w = inapi::PadWatch::decode(bytes).ok_or(Error::Invalid)?;
                (w.slot, Some(w.source_id().ok_or(Error::Invalid)?))
            };
            ui::pad::source(slot)?.access(owner, |book| {
                book.bind(slot)?;
                book.wait(owner, reader, wake, |row| inapi::encode(Ok(row)))
            })
        }
        _ => Err(Error::Invalid),
    }
}

pub(crate) fn input_query(owner: &str, key: u32, bytes: &[u8]) -> Result<Vec<u8>, Error> {
    let lease = if owner == "developer" {
        Some(TOOLS.with_borrow(Clone::clone).ok_or(Error::Stale)?)
    } else {
        None
    };
    let owner = lease.as_deref().unwrap_or(owner);
    authorize(owner)?;
    let query = request(key, bytes.len())?;
    // Only a synchronous Tools or quick command can wait here. Rust tasks
    // park on input_read with their own wake and drain NEXT asynchronously.
    if matches!(
        key,
        sdk::INAPI_KEYBOARD_READ
            | sdk::INAPI_MOUSE_READ
            | sdk::INAPI_PAD_READ
            | sdk::INAPI_FOCUS_READ
    ) {
        if owner.starts_with("console:task:") || owner.starts_with("wasm:") {
            return Err(Error::Invalid);
        }
        return input_read(owner, key, bytes, None)?.receive(Duration::from_secs(2));
    }
    (query.invoke)(owner, bytes).ok_or(Error::Invalid)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dispatch_is_limited_to_input_and_valid_record_lengths() {
        assert!(request(sdk::INAPI_KEYBOARD_READ, 0).is_ok());
        assert!(request(sdk::INAPI_MOUSE_WATCH, 0).is_ok());
        assert!(request(sdk::INAPI_PAD_READ, 1).is_ok());
        assert!(request(sdk::INAPI_PAD_READ, 0).is_err());
        assert!(request(sdk::INAPI_KEYBOARD_NEXT, 0).is_err());
        assert!(request(sdk::INAPI_FRAME_READ, 8).is_err());
        assert!(request(sdk::INAPI_PARTY_CONTROLLED, 0).is_err());
        assert_eq!(input_register("native:other:1"), Err(Error::Invalid));
        assert_eq!(input_register("developer"), Err(Error::Invalid));
    }

    #[test]
    fn lease_loss_leaves_quick_commands_and_tasks_registered() {
        let worker = Clients::open().unwrap();
        worker.connect(51).unwrap();
        let task = "console:task:912:12:0";
        input_register(task).unwrap();
        assert_eq!(input_register(task), Err(Error::Busy));
        worker.disconnect();
        worker.connect(52).unwrap();
        {
            let owners = OWNERS.read().unwrap();
            assert!(!owners.contains("tools:51"));
            assert!(owners.contains("tools:52"));
            assert!(owners.contains("console"));
            assert!(owners.contains(task));
        }
        input_retire(task);
        drop(worker);
        let owners = OWNERS.read().unwrap();
        assert!(!owners.contains("tools:52"));
        assert!(!owners.contains("console"));
        assert!(!owners.contains(task));
    }
}
