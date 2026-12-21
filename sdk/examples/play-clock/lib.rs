//! A branch carries the real time spent in its loaded worlds. The clock
//! includes pauses. Saving a second time must not count the first interval twice.
use gatekit_sdk::{self as sdk, Client};
use std::{
    panic::catch_unwind,
    sync::{Mutex, OnceLock},
    time::Instant,
};

use sdk::storage::{Schema, Scope};

// SHA-256 of "elapsed:u64le".
const SCHEMA: Schema<'static> = Schema {
    key: "elapsed",
    id: "elapsed",
    digest: "7e41e2bfe100896349a0f4f2c566dc910f2abf65c9c0628dd8f580025ea26196",
    encoding: "u64le",
    public: true,
};
static HOST: OnceLock<Client> = OnceLock::new();
static CLOCK: Mutex<Option<Clock>> = Mutex::new(None);

struct Clock {
    world: u64,
    entered: Instant,
    prior_ms: u64,
    pending: Option<(u64, u64)>,
}

impl Clock {
    fn load(world: u64, snapshot: &[u8], now: Instant) -> Option<Self> {
        let prior_ms = match snapshot {
            [] => 0,
            bytes => u64::from_le_bytes(bytes.try_into().ok()?),
        };
        Some(Self {
            world,
            entered: now,
            prior_ms,
            pending: None,
        })
    }

    fn stage(&mut self, id: u64, now: Instant, write: impl FnOnce(&[u8]) -> bool) {
        if id == 0 || self.pending.is_some() {
            return;
        }
        let elapsed = now.saturating_duration_since(self.entered).as_millis();
        if let Ok(total) = u64::try_from(u128::from(self.prior_ms) + elapsed)
            && write(&total.to_le_bytes())
        {
            self.pending = Some((id, total));
        }
    }

    fn finish(&mut self, id: u64) -> Option<u64> {
        let (expected, total) = self.pending?;
        if id != expected && id != 0 {
            return None;
        }
        self.pending = None;
        (id != 0).then_some(total)
    }
}

fn receive(host: Client, event: &sdk::Event) {
    let Ok(mut current) = CLOCK.try_lock() else {
        return;
    };
    let (world, id) = (event.generation, event.value);
    if event.kind == sdk::WORLD_ENTER {
        // A missing or undecodable section must survive the next save unchanged.
        *current = host
            .load(Scope::Save(world), SCHEMA)
            .ok()
            .map(Option::unwrap_or_default)
            .and_then(|data| Clock::load(world, &data, Instant::now()));
        if let Some(clock) = current.as_ref() {
            host.log(&format!(
                "Loaded play time: {} seconds",
                clock.prior_ms / 1000
            ));
        }
        return;
    }
    let Some(clock) = current.as_mut().filter(|c| c.world == world) else {
        return;
    };
    match event.kind {
        sdk::WORLD_LEAVE => *current = None,
        sdk::BEFORE_SAVE => clock.stage(id, Instant::now(), |bytes| {
            host.store(Scope::Save(world), SCHEMA, Some(bytes)).is_ok()
        }),
        sdk::AFTER_SAVE => {
            if let Some(ms) = clock.finish(id) {
                host.log(&format!("Saved play time: {} seconds", ms / 1000));
            }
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
/// Host supplies the process-lifetime API table during initialization.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn GateKitPluginInit(api: *const sdk::Api) -> i32 {
    let Some(host) = (unsafe { Client::new(api) }) else {
        return 1;
    };
    if !host.supports(sdk::CAN_WORLD | sdk::CAN_SAVE) || HOST.set(host).is_err() {
        return 2;
    }
    for event in [
        sdk::WORLD_ENTER,
        sdk::WORLD_LEAVE,
        sdk::BEFORE_SAVE,
        sdk::AFTER_SAVE,
    ] {
        if !host.subscribe(event, callback) {
            return 3;
        }
    }
    0
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    #[test]
    fn each_branch_counts_elapsed_time_once() {
        let now = Instant::now();
        let at = |s| now + Duration::from_secs(s);
        let mut clock = Clock::load(1, &[], now).unwrap();
        let mut branch = vec![];
        clock.stage(1, at(4), |bytes| {
            branch.extend_from_slice(bytes);
            true
        });
        assert_eq!(clock.finish(9), None);
        assert_eq!(clock.finish(1), Some(4000));
        clock.stage(2, at(8), |_| true);
        assert_eq!(clock.finish(2), Some(8000));
        let mut restored = Clock::load(2, &branch, at(10)).unwrap();
        restored.stage(3, at(11), |_| true);
        assert_eq!(restored.finish(3), Some(5000));
    }

    #[test]
    fn cancelled_writes_and_unknown_values_leave_the_original_section_intact() {
        let now = Instant::now();
        assert!(Clock::load(1, &[1, 2], now).is_none());
        let mut clock = Clock::load(1, &1u64.to_le_bytes(), now).unwrap();
        clock.stage(1, now, |_| false);
        assert_eq!(clock.finish(1), None);
        clock.stage(2, now, |_| true);
        assert_eq!(clock.finish(0), None);
        clock.stage(3, now, |_| true);
        assert_eq!(clock.finish(3), Some(1));
        let mut full = Clock::load(1, &u64::MAX.to_le_bytes(), now).unwrap();
        full.stage(4, now + Duration::from_millis(1), |_| panic!());
    }
}
