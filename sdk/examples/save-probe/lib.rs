//! A second observer of two managed points. This package cannot attach an
//! adapter or touch an engine object. Only the Host opens the private archive.
use gatekit_sdk::{
    self as sdk, Client,
    bindings::{Binding, Observation, REJECTED},
};
use std::{
    panic::catch_unwind,
    sync::{Mutex, OnceLock},
};

use sdk::storage::{Schema, Scope};

// SHA-256 of "counter:u64le".
const SCHEMA: Schema<'static> = Schema {
    key: "counter",
    id: "counter",
    digest: "f690218f0278193c6ba35b8c6e6cec8d051809aadce1e03302a347357ce62629",
    encoding: "u64le",
    public: true,
};
static HOST: OnceLock<Client> = OnceLock::new();
static COUNTER: Mutex<Counter> = Mutex::new(Counter {
    generation: 0,
    revision: None,
    staged: None,
});

#[derive(Default)]
struct Counter {
    generation: u64,
    revision: Option<u64>,
    staged: Option<(u64, u64)>,
}

impl Counter {
    fn enter(&mut self, generation: u64, bytes: Option<&[u8]>) {
        self.generation = generation;
        self.staged = None;
        self.revision = match bytes {
            Some([]) => Some(0),
            Some(bytes) => bytes.try_into().ok().map(u64::from_le_bytes),
            None => None,
        };
    }

    fn stage(&mut self, generation: u64, id: u64) -> Option<u64> {
        if generation == 0 || generation != self.generation || id == 0 || self.staged.is_some() {
            return None;
        }
        let next = self.revision?.checked_add(1)?;
        self.staged = Some((id, next));
        Some(next)
    }

    fn finish(&mut self, generation: u64, id: u64) {
        if generation != self.generation {
            return;
        }
        if let Some((transaction, value)) = self.staged
            && (transaction == id || id == 0)
        {
            self.staged = None;
            if id != 0 {
                self.revision = Some(value);
            }
        }
    }
}

unsafe extern "C" fn decline(_: u64, _: u64, _: u32) -> i32 {
    REJECTED
}

unsafe extern "C" fn observe(ptr: *const Observation) {
    let _ = catch_unwind(|| {
        if let (Some(host), Some(event)) = (HOST.get(), unsafe { ptr.as_ref() }) {
            host.log(&format!(
                "Observed key={} phase={} epoch={} revision={}",
                event.key, event.phase, event.epoch, event.revision
            ));
        }
    });
}

fn claims(name: &str) -> Option<[Binding<'static>; 3]> {
    // The Host independently verifies this digest against the active image.
    let (digest, state, save) = match name {
        "bg3_dx11.exe" => (
            "96c77045bd06acf4821a0e3c7a44938b51adba19b41d696289693878177c2791",
            0x56141f8,
            0x56a8408,
        ),
        "bg3.exe" => (
            "0df32923e017924500ffb0cf7434075fb0dbc9bec8d17c24e08147674e5990d8",
            0x5628ee0,
            0x56bd068,
        ),
        _ => return None,
    };
    let mut image = [0; 32];
    for (i, byte) in image.iter_mut().enumerate() {
        *byte = u8::from_str_radix(&digest[2 * i..2 * i + 2], 16).ok()?;
    }
    Some([
        Binding::module(
            1,
            "probe.world",
            image,
            state,
            8,
            "client-state-x64-v1",
            decline,
        )
        .observe(observe),
        Binding::module(
            2,
            "probe.save",
            image,
            save,
            8,
            "client-save-x64-v1",
            decline,
        )
        .observe(observe),
        Binding::module(3, "probe.overlap", image, save + 4, 4, "word", decline).exclusive(),
    ])
}

fn renderer() -> Option<[Binding<'static>; 3]> {
    claims(std::env::current_exe().ok()?.file_name()?.to_str()?)
}

fn receive(host: Client, event: &sdk::Event) {
    let (generation, id) = (event.generation, event.value);
    let Ok(mut counter) = COUNTER.try_lock() else {
        return;
    };
    match event.kind {
        sdk::READY => {
            if let Some(claims) = renderer() {
                let rejected = host.replace_bindings(1, &claims).is_none();
                host.log(&format!("Overlapping claim rejected={rejected}"));
            }
        }
        sdk::WORLD_ENTER => {
            let campaign = host
                .read(sdk::CAMPAIGN, "", 0)
                .and_then(|v| String::from_utf8(v).ok());
            let bytes = host
                .load(Scope::Save(generation), SCHEMA)
                .ok()
                .map(Option::unwrap_or_default);
            counter.enter(generation, bytes.as_deref());
            host.log(&format!(
                "Enter world={generation} role={id} campaign={campaign:?} revision={:?}",
                counter.revision
            ));
        }
        sdk::BEFORE_SAVE => {
            let staged = counter.stage(generation, id).is_some_and(|n| {
                host.store(Scope::Save(generation), SCHEMA, Some(&n.to_le_bytes()))
                    .is_ok()
            });
            if !staged {
                counter.finish(generation, 0);
            }
            host.log(&format!(
                "Prepare world={generation} id={id} staged={staged}"
            ));
        }
        sdk::AFTER_SAVE => {
            counter.finish(generation, id);
            let bytes = host
                .load(Scope::Save(generation), SCHEMA)
                .ok()
                .map(Option::unwrap_or_default);
            let actual = bytes.and_then(|v| v.try_into().ok().map(u64::from_le_bytes));
            host.log(&format!(
                "Finish world={generation} id={id} revision={:?} read={actual:?}",
                counter.revision
            ));
        }
        sdk::WORLD_LEAVE | sdk::SHUTDOWN => {
            *counter = Counter::default();
            let expired = host
                .load(Scope::Save(generation), SCHEMA)
                .ok()
                .map(Option::unwrap_or_default)
                .is_none();
            host.log(&format!("Retired world={generation} expired={expired}"));
        }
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
/// The Host supplies a process-lifetime API table during initialization.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn GateKitPluginInit(api: *const sdk::Api) -> i32 {
    catch_unwind(|| {
        let Some(host) = (unsafe { Client::new(api) }) else {
            return 1;
        };
        if host.build() != sdk::REFERENCE_BUILD || !host.supports(sdk::CAN_SAVE | sdk::CAN_WORLD) {
            return 2;
        }
        let Some(claims) = renderer() else {
            return 3;
        };
        if HOST.set(host).is_err() || host.replace_bindings(0, &claims[..2]) != Some(1) {
            return 4;
        }
        for event in [
            sdk::READY,
            sdk::WORLD_ENTER,
            sdk::WORLD_LEAVE,
            sdk::BEFORE_SAVE,
            sdk::AFTER_SAVE,
            sdk::SHUTDOWN,
        ] {
            if !host.subscribe(event, callback) {
                return 5;
            }
        }
        0
    })
    .unwrap_or(6)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn updates_need_the_exact_callback_pair() {
        let mut c = Counter::default();
        c.enter(1, None);
        assert_eq!(c.stage(1, 1), None);
        c.enter(2, Some(&[]));
        assert_eq!(c.stage(1, 1), None);
        assert_eq!(c.stage(2, 1), Some(1));
        c.finish(2, 0);
        assert_eq!(c.revision, Some(0));
        assert_eq!(c.stage(2, 2), Some(1));
        c.finish(2, 1);
        assert_eq!(c.revision, Some(0));
        c.finish(2, 2);
        assert_eq!(c.revision, Some(1));
        c.enter(3, Some(&1u64.to_le_bytes()));
        assert_eq!(c.stage(3, 3), Some(2));
        c.finish(2, 3);
        assert_eq!(c.revision, Some(1));
    }
}
