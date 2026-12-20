//! Isolated developer observation of Osiris registration and event dispatch.
//! Gameplay changes require the separate, single-shot experimental builds.
#[cfg(feature = "dialogue")]
mod actors;
mod bindings;
#[cfg(feature = "camp-check")]
mod camp;
#[cfg(feature = "volo-dialog")]
mod conversation;
#[cfg(any(feature = "volo-interaction", feature = "camp-check"))]
mod dialogs;
mod identity;
#[cfg(feature = "inventory")]
mod kit;
#[cfg(feature = "equipment")]
mod loadouts;
mod observations;
mod queries;
#[cfg(feature = "staging")]
mod scene;
#[cfg(all(feature = "actor-experiment", not(feature = "equipment")))]
mod spawn;
#[cfg(feature = "volo-check")]
mod volo;

use bindings::{EVENT, MAPPINGS, Slots};
use gatekit_sdk::{self as sdk, Client, bindings::Observation};
use identity::Session;
use observations::{Local, Memory, Table};
#[cfg(all(feature = "actor-experiment", not(feature = "equipment")))]
use queries::actor as experiment;
#[cfg(feature = "equipment")]
use queries::equipment as experiment;
use serde_json::{Value, json};
use std::{
    collections::VecDeque,
    hash::{BuildHasher, RandomState},
    panic::catch_unwind,
    sync::{
        Mutex, OnceLock,
        atomic::{AtomicBool, AtomicU64, Ordering},
    },
};
use windows_sys::Win32::System::Threading::GetCurrentThreadId;

static PROBE: OnceLock<Probe> = OnceLock::new();
const PENDING_LIMIT: usize = 128;

struct Active {
    generation: u64,
    owner: u64,
    thread: u32,
    table: Table,
}

impl Active {
    fn current(&self, generation: u64, owner: u64) -> bool {
        self.generation == generation && self.owner == owner
    }
}

#[derive(Default)]
struct State {
    active: Option<Active>,
    pending: VecDeque<Value>,
    sequence: u64,
}

impl State {
    fn publish(&mut self, generation: u64, owner: u64, copy: Result<Table, &'static str>) -> Value {
        self.active = None;
        match copy {
            Ok(mut table) => {
                let report = table.report.take();
                self.active = Some(Active {
                    generation,
                    owner,
                    thread: thread(),
                    table,
                });
                report
            }
            Err(reason) => json!({"error":reason}),
        }
    }
}

struct Probe {
    session: Session,
    slots: Slots,
    client: Client,
    ready: AtomicBool,
    generation: AtomicU64,
    counters: Counters,
    #[cfg(any(feature = "equipment", feature = "actor-experiment"))]
    experiment: experiment::Control,
    #[cfg(feature = "guide-check")]
    guide: queries::guide::Control,
    #[cfg(feature = "volo-arrival")]
    arrival: queries::volo::arrival::Gate,
    owners: RandomState,
    state: Mutex<State>,
}

#[derive(Default)]
struct Counters {
    stale: AtomicU64,
    busy: AtomicU64,
    full: AtomicU64,
    closed: AtomicU64,
    deferred: AtomicU64,
}

impl Counters {
    fn snapshot(&self) -> Value {
        json!({"stale":self.stale.load(Ordering::Relaxed),"busy":self.busy.load(Ordering::Relaxed),
            "queue_full":self.full.load(Ordering::Relaxed),"closed":self.closed.load(Ordering::Relaxed),
            "notify_deferred":self.deferred.load(Ordering::Relaxed)})
    }
}

fn thread() -> u32 {
    unsafe { GetCurrentThreadId() }
}

impl Probe {
    fn server(&self) -> Option<Value> {
        let image = self.session.image;
        observations::server(&Local, self.session.base, image.server, image.running_table)
    }

    fn enqueue(&self, state: &mut State, key: u64, generation: u64, report: Value) {
        if !self.ready.load(Ordering::Acquire) {
            self.counters.closed.fetch_add(1, Ordering::Relaxed);
            return;
        }
        if state.pending.len() >= PENDING_LIMIT {
            self.counters.full.fetch_add(1, Ordering::Relaxed);
            return;
        }
        state.sequence += 1;
        state.pending.push_back(
            json!({"generation":generation,"thread":thread(),"seq":state.sequence,
            "session":self.session.stamp["session"], "server":self.server(), "observation":report}),
        );
        // The host can be in a binding transition. In that case keep the
        // owned record for the next valid notice or shutdown.
        if !self.client.notify(key, 1, key as u32, state.sequence) {
            self.counters.deferred.fetch_add(1, Ordering::Relaxed);
        }
    }

    fn begin_mapping(&self) -> u64 {
        let generation = self.generation.fetch_add(1, Ordering::AcqRel) + 1;
        #[cfg(feature = "guide-check")]
        self.guide.changed();
        #[cfg(feature = "volo-arrival")]
        if generation != 1 {
            self.arrival.expire();
        }
        #[cfg(any(feature = "equipment", feature = "actor-experiment"))]
        if generation != 1 {
            self.experiment.revoke(self, "mapping changed");
        }
        generation
    }

    fn mapping(&self, generation: u64, owner: usize, rows: usize, count: usize) {
        if !self.ready.load(Ordering::Acquire) {
            return;
        }
        let copy = Local
            .pointer(rows, 0)
            .zip(Local.word(count, 0))
            .filter(|_| owner != 0)
            .ok_or("invalid mapping outputs")
            .and_then(|(address, n)| observations::mappings(&Local, address, n));
        let Ok(mut state) = self.state.lock() else {
            return;
        };
        if generation != self.generation.load(Ordering::Acquire) {
            self.counters.stale.fetch_add(1, Ordering::Relaxed);
            return;
        }
        let report = state.publish(generation, self.owners.hash_one(owner), copy);
        self.enqueue(&mut state, MAPPINGS, generation, json!({"mappings":report}));
    }

    fn event(&self, owner: usize, id: u32, args: usize) -> Option<queries::Start> {
        if !self.ready.load(Ordering::Acquire) {
            return None;
        }
        let Ok(mut state) = self.state.try_lock() else {
            self.counters.busy.fetch_add(1, Ordering::Relaxed);
            return None;
        };
        let active = state.active.as_mut()?;
        let generation = active.generation;
        if !active.current(
            self.generation.load(Ordering::Acquire),
            self.owners.hash_one(owner),
        ) {
            self.counters.stale.fetch_add(1, Ordering::Relaxed);
            return None;
        }
        let sample = active.table.sample(&Local, id, args)?;
        let same_thread = active.thread == thread();
        let start = active.table.take_start(&Local, id, args, same_thread);
        #[cfg(feature = "inventory")]
        let inventory = active.table.inventory();
        if generation == self.generation.load(Ordering::Acquire) {
            self.enqueue(
                &mut state,
                EVENT,
                generation,
                json!({"event":sample,"mapping_thread":same_thread}),
            );
            start.then(|| {
                queries::Start::capture(
                    &self.session,
                    owner,
                    generation,
                    #[cfg(feature = "inventory")]
                    inventory,
                )
            })
        } else {
            self.counters.stale.fetch_add(1, Ordering::Relaxed);
            None
        }
    }

    fn flush(&self) {
        let Ok(mut state) = self.state.lock() else {
            return;
        };
        let batch = std::mem::take(&mut state.pending);
        drop(state);
        for report in batch {
            self.client.log(&report.to_string());
        }
    }

    fn lifecycle(&self, kind: u32) {
        match kind {
            sdk::READY => {
                self.client
                    .log(&json!({"armed":self.session.stamp}).to_string());
                self.ready.store(true, Ordering::Release);
            }
            sdk::SHUTDOWN => {
                #[cfg(any(feature = "equipment", feature = "actor-experiment"))]
                self.experiment.revoke(self, "shutdown");
                self.ready.store(false, Ordering::Release);
                self.flush();
                self.client.log(
                    &json!({"stopped":self.session.stamp["session"],
                    "mappings":self.generation.load(Ordering::Acquire),
                    "counters":self.counters.snapshot()})
                    .to_string(),
                );
            }
            _ => (),
        }
    }
}

unsafe extern "C" fn drain(notice: *const Observation) {
    let _ = catch_unwind(|| {
        if let (Some(probe), Some(notice)) = (PROBE.get(), unsafe { notice.as_ref() })
            && notice.revision == 1
            && matches!(notice.key, MAPPINGS | EVENT)
            && probe.ready.load(Ordering::Acquire)
        {
            probe.flush();
        }
    });
}

unsafe extern "C" fn lifecycle(event: *const sdk::Event) {
    let _ = catch_unwind(|| {
        if let (Some(probe), Some(event)) = (PROBE.get(), unsafe { event.as_ref() }) {
            #[cfg(feature = "guide-check")]
            probe.guide.lifecycle(probe, event);
            #[cfg(any(
                feature = "scrolls",
                all(feature = "paired-daggers", not(feature = "equipment"))
            ))]
            if !cfg!(feature = "volo-interaction")
                || event.kind != sdk::RESEARCH
                || event.value == 2
            {
                probe.experiment.lifecycle(probe, event);
            }
            #[cfg(feature = "volo-check")]
            queries::volo::lifecycle(probe, event);
            #[cfg(feature = "volo-arrival")]
            if !cfg!(feature = "volo-interaction")
                || event.kind != sdk::RESEARCH
                || event.value != 2
            {
                probe.arrival.lifecycle(probe, event);
            }
            probe.lifecycle(event.kind);
        }
    });
}

fn initialize(client: Client) -> i32 {
    #[cfg(feature = "volo-dialog")]
    if !client.supports(sdk::CAN_RESEARCH) || !client.supports(sdk::CAN_WORLD) {
        return 7;
    }
    if cfg!(feature = "camp-check") && cfg!(any(feature = "volo-arrival", feature = "equipment")) {
        return 7;
    }
    if [
        cfg!(feature = "guide-check"),
        cfg!(feature = "volo-check"),
        cfg!(feature = "actor-experiment"),
    ]
    .into_iter()
    .filter(|v| *v)
    .count()
        > 1
    {
        return 7;
    }
    // A read-only build must never acquire mutation slots, including when
    // cargo was given --all-features by mistake.
    #[cfg(feature = "equipment")]
    if cfg!(feature = "dialogue") && !cfg!(feature = "volo-interaction")
        || !queries::equipment::single_selection()
    {
        return 7;
    }
    let Some(session) = identity::identify(client) else {
        return 2;
    };
    let Some(slots) = Slots::resolve(&session) else {
        return 3;
    };
    let claims = Slots::claims(&session);
    if PROBE
        .set(Probe {
            session,
            slots,
            client,
            ready: AtomicBool::new(false),
            generation: AtomicU64::new(0),
            counters: Counters::default(),
            #[cfg(any(feature = "equipment", feature = "actor-experiment"))]
            experiment: experiment::Control::default(),
            #[cfg(feature = "guide-check")]
            guide: queries::guide::Control::default(),
            #[cfg(feature = "volo-arrival")]
            arrival: queries::volo::arrival::Gate::default(),
            owners: RandomState::new(),
            state: Mutex::default(),
        })
        .is_err()
    {
        return 4;
    }
    #[cfg(any(
        feature = "guide-check",
        feature = "scrolls",
        feature = "volo-check",
        feature = "paired-daggers"
    ))]
    if !client.subscribe(sdk::WORLD_ENTER, lifecycle)
        || !client.subscribe(sdk::WORLD_LEAVE, lifecycle)
    {
        return 5;
    }
    #[cfg(any(
        feature = "guide-entry",
        feature = "volo-arrival",
        feature = "scrolls",
        feature = "paired-daggers"
    ))]
    if !client.subscribe(sdk::RESEARCH, lifecycle)
        || (client.supports(sdk::CAN_SAVE) && !client.subscribe(sdk::BEFORE_SAVE, lifecycle))
    {
        return 5;
    }
    if !client.subscribe(sdk::READY, lifecycle)
        || !client.subscribe(sdk::SHUTDOWN, lifecycle)
        || client.replace_bindings(0, &claims) != Some(1)
    {
        return 5;
    }
    0
}

/// # Safety
/// Called once by the GateKit Host with a process-lifetime API table.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn GateKitPluginInit(api: *const sdk::Api) -> i32 {
    catch_unwind(|| unsafe { Client::new(api) }.map_or(1, initialize)).unwrap_or(6)
}

#[cfg(test)]
mod tests;
