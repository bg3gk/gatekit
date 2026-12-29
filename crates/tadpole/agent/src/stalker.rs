//! Stalker observation through the Windows x64 Gum 17.9.5 ABI.
use crate::{
    Code, DbiRequest, Output,
    native_sink::{Budget, Record, State, machine_code},
};
use serde_json::json;
use std::{
    cell::UnsafeCell,
    ffi::{CStr, c_char, c_void},
    mem::ManuallyDrop,
    ptr::null_mut,
    sync::{
        Arc, OnceLock,
        atomic::{AtomicBool, AtomicUsize, Ordering::*},
    },
    time::{Duration, Instant},
};

type Ptr = *mut c_void;
type Signal = unsafe extern "C" fn(Ptr, *const ThreadDetails, *const c_void);

// Only the prefix of GumThreadDetails is read, never passed by value.
#[repr(C)]
struct ThreadDetails {
    flags: u32,
    id: usize,
    name: *const c_char,
}

unsafe extern "C" {
    fn gum_stalker_new() -> Ptr;
    fn gum_stalker_set_trust_threshold(stalker: Ptr, threshold: i32);
    fn gum_stalker_follow(stalker: Ptr, id: usize, transformer: Ptr, sink: Ptr);
    fn gum_stalker_unfollow(stalker: Ptr, id: usize);
    fn gum_stalker_flush(stalker: Ptr);
    fn gum_stalker_garbage_collect(stalker: Ptr) -> i32;
    fn gum_event_sink_make_from_callback(mask: u32, callback: Ptr, data: Ptr, destroy: Ptr) -> Ptr;
    fn gum_process_get_current_thread_id() -> usize;
    fn gum_process_enumerate_threads(
        found: unsafe extern "C" fn(*const ThreadDetails, Ptr) -> i32,
        data: Ptr,
        flags: u32,
    );
    fn gum_thread_registry_obtain() -> Ptr;
    fn gum_thread_registry_lock(registry: Ptr);
    fn gum_thread_registry_unlock(registry: Ptr);
    fn gum_thread_registry_enumerate_threads(
        registry: Ptr,
        found: unsafe extern "C" fn(*const ThreadDetails, Ptr) -> i32,
        data: Ptr,
    );
    fn g_signal_connect_data(
        instance: Ptr,
        name: *const c_char,
        callback: Signal,
        data: *const c_void,
        destroy: unsafe extern "C" fn(*const c_void, Ptr),
        flags: u32,
    ) -> u32;
    fn g_signal_handler_disconnect(instance: Ptr, id: u32);
    fn g_object_unref(obj: Ptr);
}

struct Entry {
    tid: u32,
    name: Option<String>,
    state: State,
    ring: Box<[UnsafeCell<Record>]>,
    accepted: AtomicBool,
    exited: AtomicBool,
}

// Gum writes one thread's ring only through State::ring. Only the controller
// reads records between the acquired head and the previously released tail.
unsafe impl Sync for Entry {}

struct Observer {
    stalker: usize,
    callback: usize,
    agent_tid: u32,
    mask: u32,
    scope: (u64, u64),
    capacity: usize,
    budget: Budget,
    initial: OnceLock<Snapshot>,
    // Slots are never reused, including after thread exit and TID reuse.
    entries: Vec<OnceLock<Entry>>,
    generations: AtomicUsize,
    failures: Vec<OnceLock<String>>,
    errors: AtomicUsize,
}

impl Observer {
    fn initial_thread(&self, tid: u32) -> Option<&Thread> {
        self.initial
            .get()?
            .iter()
            .find(|t| t.tid == tid && t.alive.load(Acquire))
    }

    fn fail(&self, reason: String) {
        if let Some(slot) = self.failures.get(self.errors.fetch_add(1, Relaxed)) {
            let _ = slot.set(reason);
        }
    }

    fn failures(&self) -> Vec<String> {
        let mut all: Vec<_> = self
            .failures
            .iter()
            .filter_map(OnceLock::get)
            .cloned()
            .collect();
        let omitted = self
            .errors
            .load(Relaxed)
            .saturating_sub(self.failures.len());
        if omitted != 0 {
            all.push(format!("{omitted} additional failures"));
        }
        all
    }

    fn threads(&self) -> impl DoubleEndedIterator<Item = (usize, &Entry)> {
        self.entries
            .iter()
            .enumerate()
            .filter_map(|(generation, slot)| Some((generation, slot.get()?)))
    }

    fn followed(&self) -> Vec<u32> {
        self.threads()
            .filter(|(_, e)| e.accepted.load(Acquire))
            .map(|(_, e)| e.tid)
            .collect()
    }

    fn follow(&self, tid: u32, name: Option<String>, requested: bool) {
        if tid == self.agent_tid
            || name.as_deref().is_some_and(|name| {
                ["gum-", "frida-", "gmain", "gdbus"]
                    .iter()
                    .any(|p| name.starts_with(p))
            })
        {
            if requested {
                self.fail(format!("requested internal/agent thread excluded: {tid}"));
            }
            return;
        }
        if self
            .threads()
            .any(|(_, e)| e.tid == tid && !e.exited.load(Acquire))
        {
            return;
        }
        let Some(slot) = self.entries.get(self.generations.fetch_add(1, Relaxed)) else {
            self.fail(format!("native thread/ring budget excluded tid {tid}"));
            return;
        };
        let ring: Box<[_]> = (0..self.capacity)
            .map(|_| UnsafeCell::new(Record::default()))
            .collect();
        let state = match State::new(
            &self.budget,
            ring.as_ptr().cast_mut().cast(),
            self.capacity,
            self.scope.0,
            self.scope.1,
        ) {
            Ok(state) => state,
            Err(e) => {
                self.fail(e.to_string());
                return;
            }
        };
        let entry = slot.get_or_init(|| Entry {
            tid,
            name,
            state,
            ring,
            accepted: AtomicBool::new(false),
            exited: AtomicBool::new(false),
        });
        if requested && self.initial_thread(tid).is_none() {
            entry.exited.store(true, Release);
            self.fail(format!("requested thread exited: {tid}"));
            return;
        }
        // Entry, Budget and producer code remain at fixed addresses through
        // garbage collection, including when the observer callback returns.
        unsafe {
            let sink = gum_event_sink_make_from_callback(
                self.mask,
                self.callback as Ptr,
                (&raw const entry.state).cast_mut().cast(),
                null_mut(),
            );
            if sink.is_null() {
                self.fail(format!("follow {tid}: no event sink"));
                return;
            }
            gum_stalker_follow(self.stalker as Ptr, tid as usize, null_mut(), sink);
            g_object_unref(sink);
            entry.accepted.store(true, Release);
        }
    }
}

unsafe fn thread_name(thread: &ThreadDetails) -> Option<String> {
    (thread.flags & 1 != 0 && !thread.name.is_null())
        .then(|| {
            unsafe { CStr::from_ptr(thread.name) }
                .to_string_lossy()
                .into_owned()
        })
        .filter(|s| !s.is_empty())
}

struct Thread {
    tid: u32,
    name: Option<String>,
    alive: AtomicBool,
}

type Snapshot = Vec<Thread>;

unsafe extern "C" fn enumerate(details: *const ThreadDetails, data: Ptr) -> i32 {
    unsafe {
        let thread = &*details;
        (*data.cast::<Snapshot>()).push(Thread {
            tid: thread.id as u32,
            name: thread_name(thread),
            alive: AtomicBool::new(true),
        });
    }
    1
}

unsafe extern "C" fn added(_: Ptr, details: *const ThreadDetails, data: *const c_void) {
    let data = data.cast::<Observer>();
    unsafe {
        let tid = (*details).id as u32;
        if (*data).initial_thread(tid).is_none() {
            (*data).follow(tid, thread_name(&*details), false);
        }
    }
}

unsafe extern "C" fn removed(_: Ptr, details: *const ThreadDetails, data: *const c_void) {
    let data = data.cast::<Observer>();
    let tid = unsafe { (*details).id as u32 };
    if let Some(thread) = unsafe { &*data }.initial_thread(tid) {
        thread.alive.store(false, Release);
    }
    if let Some((_, entry)) = unsafe { &*data }
        .threads()
        .rev()
        .find(|(_, e)| e.tid == tid)
    {
        entry.exited.store(true, Release);
    }
}

unsafe extern "C" fn release(data: *const c_void, _: Ptr) {
    unsafe {
        drop(Arc::from_raw(data.cast::<Observer>()));
    }
}

struct Subscription {
    registry: Ptr,
    signals: [u32; 2],
}

impl Subscription {
    fn start(observer: &Arc<Observer>) -> Result<Self, String> {
        // The registry is borrowed. Each GClosure owns a separate reference
        // until all signal invocations in progress have returned.
        let registry = unsafe { gum_thread_registry_obtain() };
        if registry.is_null() {
            return Err("Gum thread registry unavailable".into());
        }
        // Take the initial snapshot and register both signals under Gum's
        // recursive registry lock. Release it before adopting any thread.
        unsafe {
            gum_thread_registry_lock(registry);
        }
        let mut snapshot = Snapshot::new();
        unsafe {
            gum_thread_registry_enumerate_threads(registry, enumerate, (&raw mut snapshot).cast());
        }
        let _ = observer.initial.set(snapshot);
        let mut sub = Self {
            registry,
            signals: [0; 2],
        };
        for (slot, (name, callback)) in sub.signals.iter_mut().zip([
            (c"thread-added", added as Signal),
            (c"thread-removed", removed as Signal),
        ]) {
            *slot = unsafe {
                g_signal_connect_data(
                    registry,
                    name.as_ptr(),
                    callback,
                    Arc::into_raw(observer.clone()).cast(),
                    release,
                    0,
                )
            };
        }
        unsafe {
            gum_thread_registry_unlock(registry);
        }
        if sub.signals.contains(&0) {
            return Err("Gum thread observation failed".into());
        }
        Ok(sub)
    }
}

impl Drop for Subscription {
    fn drop(&mut self) {
        for id in self.signals {
            if id != 0 {
                unsafe {
                    g_signal_handler_disconnect(self.registry, id);
                }
            }
        }
    }
}

#[derive(Default)]
struct Pump {
    sent: u64,
    batches: u64,
    announced: Vec<bool>,
    removed: Vec<bool>,
}

impl Pump {
    fn drain(&mut self, observer: &Observer, out: &mut Output) -> Result<(), String> {
        self.announced.resize(observer.entries.len(), false);
        self.removed.resize(observer.entries.len(), false);
        for (generation, entry) in observer.threads() {
            if !entry.accepted.load(Acquire) {
                continue;
            }
            let tid = entry.tid;
            if !self.announced[generation] {
                out.send(json!({"kind":"thread_followed","tid":tid,"generation":generation,"name":entry.name}), &[])?;
                self.announced[generation] = true;
            }
            if entry.exited.load(Acquire) && !self.removed[generation] {
                out.send(
                    json!({"kind":"thread_removed","tid":tid,"generation":generation}),
                    &[],
                )?;
                self.removed[generation] = true;
            }
            let state = &entry.state;
            let head = state.head.load(Acquire);
            let mut tail = state.tail.load(Relaxed);
            if head < tail || head - tail > entry.ring.len() as u64 {
                return Err("native ring invariant failed".into());
            }
            while tail < head {
                let index = (tail & state.mask) as usize;
                let count = ((head - tail) as usize)
                    .min(4096)
                    .min(entry.ring.len() - index);
                // The producer cannot reuse any of these slots until send
                // consumes the borrowed bytes and we publish the new tail.
                let bytes = unsafe {
                    std::slice::from_raw_parts(
                        entry.ring.as_ptr().add(index).cast::<u8>(),
                        count * size_of::<Record>(),
                    )
                };
                out.send(
                    json!({"kind":"native_events","tid":tid,"generation":generation,
                    "records":count,"format":"tadpole-native-x64-v1"}),
                    bytes,
                )?;
                tail += count as u64;
                state.tail.store(tail, Release);
                self.sent += count as u64;
                self.batches += 1;
            }
        }
        Ok(())
    }

    fn observe(
        &mut self,
        observer: &Observer,
        r: &DbiRequest,
        out: &mut Output,
    ) -> Result<&'static str, String> {
        self.drain(observer, out)?;
        observer.budget.enabled.store(1, Release);
        out.send(
            json!({"kind":"started","mode":r.mode,"transport":"native",
            "followed":observer.followed(),"follow_new":r.follow_new,"failures":observer.failures(),
            "ring_capacity":r.native_capacity,"ring_byte_budget":r.native_buffer_bytes}),
            &[],
        )?;
        let deadline = Instant::now() + Duration::from_millis(r.duration_ms);
        loop {
            if observer.budget.admitted.load(Acquire) >= observer.budget.limit {
                return Ok("event_limit");
            }
            if out.stopped() {
                return Ok("host_stop");
            }
            if Instant::now() >= deadline {
                return Ok("deadline");
            }
            std::thread::sleep(Duration::from_millis(2));
            self.drain(observer, out)?;
        }
    }

    fn finish(
        &mut self,
        observer: &Observer,
        out: &mut Output,
        reason: &str,
    ) -> Result<(), String> {
        self.drain(observer, out)?;
        let mut eligible = 0;
        let mut overflow = 0;
        let mut ignored = 0;
        let mut published = 0;
        let mut unexpected = 0;
        let mut limited = 0;
        let mut reentrant = 0;
        let mut active = 0;
        let mut threads = vec![];
        for (generation, entry) in observer.threads() {
            let s = &entry.state;
            let calls = s.active.load(Acquire);
            let head = s.head.load(Acquire);
            let seen = s.eligible.load(Acquire);
            let full = s.overflow.load(Acquire);
            let outside = s.ignored.load(Acquire);
            let unknown = s.unexpected.load(Acquire);
            let excess = s.limit_discarded.load(Acquire);
            let nested = s.reentrant.load(Acquire);
            eligible += seen;
            overflow += full;
            ignored += outside;
            published += head;
            unexpected += unknown;
            limited += excess;
            reentrant += nested;
            active += calls;
            threads.push(json!({"tid":entry.tid,"generation":generation,
                "accepted":entry.accepted.load(Acquire),"exited":entry.exited.load(Acquire),
                "published":head.to_string(),"consumed":s.tail.load(Acquire).to_string(),
                "eligible":seen.to_string(),"overflow":full.to_string(),"ignored":outside.to_string(),
                "unexpected":unknown.to_string(),"limit_discarded":excess.to_string(),
                "reentrant":nested.to_string(),"active":calls}));
        }
        let admitted = observer.budget.admitted.load(Acquire);
        let limit_reached = admitted >= observer.budget.limit;
        let accounted = active == 0
            && published == self.sent
            && admitted == published
            && eligible == published + overflow + limited;
        let stats = json!({
            "eligible":eligible.to_string(),"overflow":overflow.to_string(),
            "ignored":ignored.to_string(),"published":published.to_string(),
            "admitted":admitted.to_string(),"drained":self.sent.to_string(),
            "unexpected":unexpected.to_string(),"limit_discarded":limited.to_string(),
            "reentrant":reentrant.to_string(),"active":active,"batches":self.batches,
            "ring_bytes":threads.len() * ring_bytes(observer.capacity),"threads":threads,
            "accounted":accounted,"limit_reached":limit_reached
        });
        out.send(json!({"kind":"native_statistics","statistics":stats}), &[])?;
        out.send(json!({"kind":"done","reason":if limit_reached { "event_limit" } else { reason },
            "delivered":self.sent,"discarded":(overflow + limited + reentrant).to_string(),
            "followed":observer.followed(),"failures":observer.failures(),"native":stats,
            "native_counter_code":format!("0x{:x}",observer.callback),
            "completeness":"native event admission/transport accounting for declared adopted threads and scope; finite window; native unload/detach still required; kernel execution excluded"
        }), &[])
    }
}

fn ring_bytes(capacity: usize) -> usize {
    size_of::<State>() + capacity * size_of::<Record>()
}

fn settle(observer: &Arc<Observer>) -> bool {
    let deadline = Instant::now() + Duration::from_secs(1);
    // Wait on the controller only. Signal teardown and Gum context reclamation
    // are independent of the producer's active count.
    while Arc::strong_count(observer) != 1 {
        if Instant::now() >= deadline {
            observer.fail("thread registry callback still active at stop".into());
            return false;
        }
        std::thread::sleep(Duration::from_millis(2));
    }
    std::sync::atomic::fence(Acquire);
    let stalker = observer.stalker as Ptr;
    unsafe {
        // Unfollow by ID once per accepted generation. Gum's blanket stop
        // rescans active contexts by TID and can revisit a reused ID.
        for tid in observer.followed() {
            gum_stalker_unfollow(stalker, tid as usize);
        }
        gum_stalker_flush(stalker);
    }
    loop {
        let pending = unsafe { gum_stalker_garbage_collect(stalker) } != 0;
        let active = observer
            .threads()
            .any(|(_, e)| e.state.active.load(Acquire) != 0);
        if !pending && !active {
            return true;
        }
        if Instant::now() >= deadline {
            if pending {
                observer.fail("Stalker contexts remained at stop".into());
            }
            if active {
                observer.fail("native callbacks remained active at stop".into());
            }
            return false;
        }
        std::thread::sleep(Duration::from_millis(5));
    }
}

pub(super) fn run(r: &DbiRequest, scope: (u64, u64), out: &mut Output) -> Result<(), String> {
    let mask = match r.mode.as_str() {
        "call" => 1 | 2,
        "exec" => 4,
        "block" => 8,
        _ => return Err("invalid Stalker event mask".into()),
    };
    let max_threads = (r.native_buffer_bytes / ring_bytes(r.native_capacity)).min(256);
    let machine = machine_code().map_err(|e| e.to_string())?;
    let code = Code::new(&machine.bytes)?;
    let stalker = unsafe { gum_stalker_new() };
    if stalker.is_null() {
        return Err("Stalker unavailable".into());
    }
    unsafe {
        gum_stalker_set_trust_threshold(stalker, 1);
    }
    let observer = Arc::new(Observer {
        stalker: stalker as usize,
        callback: code.ptr() as usize,
        agent_tid: unsafe { gum_process_get_current_thread_id() } as u32,
        mask,
        scope,
        capacity: r.native_capacity,
        budget: Budget::new(r.max_events),
        initial: OnceLock::new(),
        entries: (0..max_threads).map(|_| OnceLock::new()).collect(),
        generations: AtomicUsize::new(0),
        failures: (0..256).map(|_| OnceLock::new()).collect(),
        errors: AtomicUsize::new(0),
    });
    observer.budget.enabled.store(0, Release);
    // A panic must not free a producer that remains reachable from Gum.
    let resources = ManuallyDrop::new((observer, code));
    let observer = &resources.0;
    let mut pump = Pump::default();
    let observation = (|| {
        let _subscription = if r.follow_new {
            Some(Subscription::start(observer)?)
        } else {
            let mut snapshot = Snapshot::new();
            unsafe {
                gum_process_enumerate_threads(enumerate, (&raw mut snapshot).cast(), 1);
            }
            let _ = observer.initial.set(snapshot);
            None
        };
        for &tid in &r.tids {
            if let Some(thread) = observer.initial_thread(tid) {
                observer.follow(tid, thread.name.clone(), true);
            } else {
                observer.fail(format!("requested thread missing: {tid}"));
            }
        }
        let result = pump.observe(observer, r, out);
        observer.budget.enabled.swap(0, SeqCst);
        result
    })();
    let released = settle(observer);
    if released {
        unsafe {
            g_object_unref(stalker);
        }
    } else {
        // A suspended thread can still resume in Gum or the producer. Keep
        // this session's code and all data reachable for the process lifetime.
        out.retain();
    }
    let result = observation.and_then(|reason| pump.finish(observer, out, reason));
    if released {
        drop(ManuallyDrop::into_inner(resources));
    }
    result
}
