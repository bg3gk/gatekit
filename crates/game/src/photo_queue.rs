//! Passive evidence for UpdateSelectedVisibility. Offsets are pinned by the on-disk
//! verifier. No calls to native delegates, writes, retained handles or dispatch permits.
use super::*;
use std::time::{Duration, Instant};

pub const COMMAND: usize = 0x56d3960;
pub const INTERFACE: usize = 0x56d3918;
pub const DELEGATE: usize = 0x55926d0;
pub const UPDATE: usize = 0x15d3da0;
pub const JOB: [usize; 3] = [0x211aea0, 0x211ae00, 0x211ad50];

// The queue slot is released before the delegate runs. Independently look
// for the delegate's request for this one dummy. No rows are exported.
pub const CLIENT: usize = 0x6264c10;
pub const SYSTEM_INDEX: usize = 0x62e3b40;
pub const SYSTEM_VTABLE: usize = 0x5655c40;

fn request(view: &Scene<'_, Read<'_>>, settings: usize) -> Check<Option<bool>> {
    let client = view.ptr(view.base + CLIENT)?;
    let world = view.ptr(client + 0x1a8)?;
    let reference = view.ptr(settings + 0x68)?;
    let dummy = view.value(reference + 0x10)?;
    require(
        view.value(reference)? == view.base + HANDLE
            && view.value(reference + 0x18)? == world
            && dummy != 0
            && dummy != usize::MAX,
        "different dummy or world",
    )?;
    let header = view.bytes::<16>(world + 0x30)?;
    let id = u32::from_le_bytes(view.bytes(view.base + SYSTEM_INDEX)?) as usize;
    let n = u32::from_le_bytes(header[12..].try_into().unwrap()) as usize;
    let cap = u32::from_le_bytes(header[8..12].try_into().unwrap()) as usize;
    let table = location(usize::from_le_bytes(header[..8].try_into().unwrap()))?;
    require(
        id < n && n <= cap && n <= 4096 && table <= MAX - 4096 * 0xf8,
        "system list bounds",
    )?;
    let entry = table + id * 0xf8;
    let sys = view.ptr(entry)?;
    require(
        view.value(sys)? == view.base + SYSTEM_VTABLE && view.value(sys + 8)? == world,
        "visibility system identity",
    )?;
    let read = || -> Check<Option<bool>> {
        let map = view.bytes::<28>(sys + 0x38)?;
        let word = |i| u32::from_le_bytes(map[i..i + 4].try_into().unwrap()) as usize;
        let n = word(12);
        require(
            n <= word(8) && n <= word(24) && n <= 128,
            "request map bounds",
        )?;
        let keys = view.words(usize::from_le_bytes(map[..8].try_into().unwrap()), n, 128)?;
        let mut matches = keys
            .iter()
            .enumerate()
            .filter(|(_, key)| **key == dummy as u64);
        let value = if let Some((i, _)) = matches.next() {
            require(matches.next().is_none(), "ambiguous visibility request")?;
            let values = location(usize::from_le_bytes(map[16..24].try_into().unwrap()))?;
            Some(view.flag(values + i)?)
        } else {
            None
        };
        require(view.bytes::<28>(sys + 0x38)? == map, "changing request map")?;
        Ok(value)
    };
    let value = read()?;
    require(
        read()? == value
            && view.ptr(entry)? == sys
            && view.bytes::<16>(world + 0x30)? == header
            && view.ptr(client + 0x1a8)? == world
            && view.ptr(settings + 0x68)? == reference
            && view.value(reference + 0x10)? == dummy,
        "changing dummy request",
    )?;
    Ok(value)
}

fn state(request: &Check<Option<bool>>) -> Value {
    match request {
        Ok(Some(v)) => json!(v),
        Ok(None) => json!("absent"),
        Err(e) => json!({"unavailable":e}),
    }
}

// Stock UI property setters enqueue a boxed bool before the independent
// ICommand. Only examine the current head. Never chase a retiring linked list.
pub const PROPERTY: usize = 0x5574860;
pub const PROPERTY_QUEUE: usize = 0x629a5a8;
pub const BOXED_BOOL: usize = 0x5574888;
pub const SESSION_MODE: usize = 0x7a8;
pub const CHARACTER_MODE: usize = 0x610;

#[derive(PartialEq, Eq, Hash)]
struct Control {
    mode: u8,
    character: u8,
    predicate: bool,
    ready: bool,
}
impl Control {
    fn read(
        v: &Scene<'_, Read<'_>>,
        dc: usize,
        settings: usize,
        actor: usize,
        command: usize,
    ) -> Check<Self> {
        let mode = v.bytes::<1>(dc + SESSION_MODE)?[0];
        let character = v.bytes::<1>(actor + CHARACTER_MODE)?[0];
        let owner =
            v.value(settings + 0x160)? == v.base + PROPERTY && v.ptr(settings + 0x168)? == settings;
        require(owner, "wrong CharacterVisibility owner")?;
        // This is the default predicate object from the command constructor,
        // not the button's enabled flag. Button readiness is a separate check.
        let predicate = v.value(command + 0x80)? == v.base + 0x55dac30;
        let dispatcher = v.ptr(v.base + PROPERTY_QUEUE)?;
        let open = !v.flag(dispatcher + 0x98)? && v.bytes::<2>(dc + 0x40)? == [1, 1];
        Ok(Self {
            mode,
            character,
            predicate,
            ready: open && predicate && mode == 0 && character == 1,
        })
    }
}
fn property(v: &Scene<'_, Read<'_>>, settings: usize) -> Check<Option<bool>> {
    let dispatcher = v.ptr(v.base + PROPERTY_QUEUE)?;
    let head = v.value(dispatcher + 0x48)?;
    if head == 0 {
        return Ok(None);
    }
    let p = location(head)?;
    if v.value(p)? != settings + 0x160 {
        return Ok(None);
    }
    require(
        v.value(p + 8)? == settings && v.value(settings + 0x168)? == settings,
        "wrong property owner",
    )?;
    let boxed = v.ptr(p + 0x10)?;
    require(v.value(boxed)? == v.base + BOXED_BOOL, "wrong boxed value")?;
    let value = v.flag(boxed + 0x10)?;
    require(
        v.ptr(v.base + PROPERTY_QUEUE)? == dispatcher
            && v.ptr(dispatcher + 0x48)? == p
            && v.ptr(p + 0x10)? == boxed
            && v.value(p)? == settings + 0x160
            && v.value(p + 8)? == settings
            && v.value(boxed)? == v.base + BOXED_BOOL
            && v.flag(boxed + 0x10)? == value,
        "changed deferred property",
    )?;
    Ok(Some(value))
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Visibility {
    Hide,
    Restore,
}

/// One-shot observation, armed by a verified client callback. Only keyed digests,
/// sequence numbers and the immutable image base travel to the reader.
pub struct Watch {
    base: usize,
    salt: RandomState,
    binding: u64,
    generation: u64,
    tick: u64,
    ring: u64,
    head: usize,
    target: Visibility,
    start: Instant,
    before: Check<Option<bool>>,
    armed: u64,
    endpoint: Value,
}
#[derive(PartialEq, Eq, Hash)]
struct Ring {
    ui: usize,
    dc: usize,
    settings: usize,
    command: usize,
    control: Control,
    slots: usize,
    capacity: usize,
}
#[derive(Default)]
struct Evidence {
    pending: bool,
    ran: bool,
    changed: bool,
    locked_pending: Option<(u32, Instant, Option<u64>)>,
    pending_us: Option<u64>,
    consumed_us: Option<u64>,
    bursts: usize,
    pre_lock: Option<u32>,
    post_lock: Option<u32>,
    edge_tick: Option<u64>,
    after: Option<Check<Option<bool>>>,
    response_lock: Option<u32>,
    response_tick: Option<u64>,
    setter_us: Option<u64>,
    setter_value: Option<bool>,
    setter_issue: Option<String>,
    property_ready_us: Option<u64>,
    edge_us: Option<u64>,
    edge: Option<u32>,
    owners: std::collections::BTreeSet<u32>,
    snapshots: usize,
    read_us: u64,
}
impl Observer {
    /// Capture an empty queue just before an already authorized UI action.
    /// A failed observation must never block or repeat the user's action.
    pub fn watch_visibility(
        &self,
        copy: &Read<'_>,
        base: usize,
        now: u64,
        interval: u64,
        target: Visibility,
    ) -> Check<Watch> {
        let start = Instant::now();
        let tick = self.tick.ok_or("no matched client sample")?;
        require(
            now.checked_sub(tick).is_some_and(|n| n < interval)
                && self.last.is_some()
                && self.generation > 0
                && base <= MAX - 0x6840000,
            "expired client sample",
        )?;
        let mut watch = Watch {
            base: location(base)?,
            salt: self.salt.clone(),
            binding: self.binding.ok_or("missing owner")?,
            generation: self.generation,
            tick,
            ring: 0,
            head: 0,
            target,
            start,
            before: Ok(None),
            armed: now,
            endpoint: Value::Null,
        };
        let view = Scene { source: copy, base };
        let ring = watch.identify(&view)?;
        require(
            view.flag(ring.settings + 0x170)? == (target == Visibility::Hide),
            "unexpected initial visibility",
        )?;
        watch.before = request(&view, ring.settings);
        let c = &ring.control;
        watch.endpoint = json!({"mode":c.mode,"character_mode":c.character,"default_predicate":c.predicate,
            "binding_ready":c.ready,"dispatch":false});
        let (tail, head) = ring.cursors(&view)?;
        require(tail == head && head < usize::MAX / 4, "queue not idle")?;
        watch.ring = watch.salt.hash_one(&ring);
        watch.head = head;
        Ok(watch)
    }
}
impl Watch {
    fn identify(&self, view: &Scene<'_, Read<'_>>) -> Check<Ring> {
        let (ui, page) = view.page()?;
        let dc = page.ok_or("inactive page")?;
        require(
            view.value(ui)? == self.base + UI_VTABLE
                && view.value(self.base + UI_VTABLE + 0x68)? == self.base + UI_UPDATE
                && !view.flag(dc + 0x790)?,
            "unexpected page or GameUI",
        )?;
        let settings = view.ptr(dc + 0x818)?;
        let actor = view.ptr(settings + 0x48)?;
        let dummy = view.ptr(settings + 0x68)?;
        require(
            view.value(settings)? == self.base + SETTINGS
                && view.value(actor)? == self.base + CHARACTER
                && view.value(dummy)? == self.base + HANDLE
                && self.salt.hash_one([
                    self.base as u64,
                    ui as u64,
                    dc as u64,
                    settings as u64,
                    actor as u64,
                    view.value(actor + 0xa8)? as u64,
                    view.value(dummy + 0x10)? as u64,
                    view.value(dummy + 0x18)? as u64,
                ]) == self.binding,
            "selection changed",
        )?;
        let command = view.ptr(dc + 0xe80)?;
        require(
            view.value(command)? == self.base + COMMAND
                && view.value(command + 0x10)? == self.base + INTERFACE
                && view.value(command + 0x38)? == dc + 0x40
                && view.value(command + 0x60)? == self.base + DELEGATE
                && view.value(command + 0x68)? == dc
                && view.value(command + 0x70)? == self.base + UPDATE
                && view.bytes::<4>(command + 0x78)? == [0; 4],
            "UpdateSelectedVisibility delegate or owner",
        )?;
        let capacity = view.value(dc + 0x80)?;
        let slots = view.ptr(dc + 0x88)?;
        require(
            (1..=65536).contains(&capacity) && slots <= MAX - 128 * capacity,
            "queue storage",
        )?;
        let ring = Ring {
            ui,
            dc,
            settings,
            command,
            control: Control::read(view, dc, settings, actor, command)?,
            slots,
            capacity,
        };
        ring.guard(view)?;
        Ok(ring)
    }
    /// Bounded passive sampling on a QA worker. The caller must cancel on detach.
    /// Ownership during a counter edge is evidence only, never authority to dispatch.
    #[allow(dead_code, reason = "GateKit callers without a client callback marker")]
    pub fn observe(self, copy: &Read<'_>, alive: impl Fn() -> bool) -> Value {
        self.observe_during(copy, alive, || None)
    }

    /// Tick is Some only for the duration of the pre-existing original callback.
    /// Client activity and critical-section ownership are independent witnesses.
    pub fn observe_during(
        self,
        copy: &Read<'_>,
        alive: impl Fn() -> bool,
        tick: impl Fn() -> Option<u64>,
    ) -> Value {
        self.observe_with_clock(copy, alive, tick, Instant::now)
    }

    // Sample both endpoints of the same edge using one monotonic clock.
    pub(super) fn observe_with_clock(
        self,
        copy: &Read<'_>,
        alive: impl Fn() -> bool,
        tick: impl Fn() -> Option<u64>,
        edge_clock: impl Fn() -> Instant,
    ) -> Value {
        let view = Scene {
            source: copy,
            base: self.base,
        };
        let mut ev = Evidence::default();
        let check = || {
            require(
                alive() && self.start.elapsed() < Duration::from_millis(240),
                "expired observation",
            )
        };
        let res = (|| -> Check<()> {
            check()?;
            let ring = self.identify(&view)?;
            require(self.salt.hash_one(&ring) == self.ring, "queue changed")?;
            while ev.snapshots < 4096 && ev.read_us < 16000 {
                check()?;
                let t = Instant::now();
                ev.snapshots += 1;
                let busy = ring.sample(&view, &self, &mut ev, &tick, &edge_clock)?;
                ev.read_us += t.elapsed().as_micros().max(1) as u64;
                if ev.ran && ev.changed {
                    break;
                }
                if !busy {
                    // Coarse sleeps on Windows skipped an entire lock interval in vk45.
                    // A single 48 ms window runs only for an exactly identified job.
                    if ev
                        .pending_us
                        .is_some_and(|us| self.start.elapsed().as_micros() < us as u128 + 48_000)
                        && !ev.ran
                        && ev.bursts < 3000
                    {
                        ev.bursts += 1;
                        while t.elapsed() < Duration::from_micros(18) {
                            std::hint::spin_loop();
                        }
                    } else {
                        std::thread::sleep(Duration::from_micros(175))
                    }
                }
            }
            check()?;
            require(
                self.identify(&view)? == ring
                    && ring.cursors(&view)? == (self.head + 1, self.head + 1)
                    && view.flag(ring.settings + 0x170)? == (self.target == Visibility::Restore),
                "incomplete or ambiguous queue transition",
            )?;
            require(ev.ran && ev.changed, "no complete transition")
        })();
        json!({"command":"UpdateSelectedVisibility","generation":self.generation,"source_tick":self.tick,
            "visible":self.target==Visibility::Restore,"matched_job":ev.pending,"consumed":ev.ran,
            "changed":ev.changed,"edge_tid":ev.edge,"edge_us":ev.edge_us,"holders":ev.owners,"samples":ev.snapshots,
            "armed_tick":self.armed,"endpoint":self.endpoint,
            "setter_us":ev.setter_us,"setter_value":ev.setter_value,"setter_issue":ev.setter_issue,
            "property_ready_us":ev.property_ready_us,
            "pending_us":ev.pending_us,"consumed_us":ev.consumed_us,"bursts":ev.bursts,
            "pending_tid":ev.pre_lock,"consumed_tid":ev.post_lock,"edge_client_tick":ev.edge_tick,
            "invisibility_before":state(&self.before),"invisibility_after":ev.after.as_ref().map(state),
            "request_tid":ev.response_lock,"request_client_tick":ev.response_tick,
            "read_us":ev.read_us,"elapsed_us":self.start.elapsed().as_micros(),"error":res.err(),
            "dispatch":false})
    }
}
impl Ring {
    fn guard(&self, v: &Scene<'_, Read<'_>>) -> Check<()> {
        require(
            v.value(self.dc)? == v.base + PHOTO_DC
                && v.flag(self.dc + 0x1a0)?
                && v.value(self.dc + 0xe80)? == self.command
                && v.value(self.dc + 0x818)? == self.settings
                && v.value(self.dc + 0x80)? == self.capacity
                && v.value(self.dc + 0x88)? == self.slots,
            "lost queue or page",
        )
    }
    fn cursors(&self, v: &Scene<'_, Read<'_>>) -> Check<(usize, usize)> {
        let pair = v.bytes::<72>(self.dc + 0xc0)?;
        Ok((
            usize::from_le_bytes(pair[..8].try_into().unwrap()),
            usize::from_le_bytes(pair[64..].try_into().unwrap()),
        ))
    }
    fn sample(
        &self,
        v: &Scene<'_, Read<'_>>,
        w: &Watch,
        ev: &mut Evidence,
        tick: &impl Fn() -> Option<u64>,
        edge_clock: &impl Fn() -> Instant,
    ) -> Check<bool> {
        let marker = tick();
        // The short wait only rereads fixed UI fields. Full checks bracket
        // every accepted observation and recur even if the lock stays idle.
        if ev.pending
            && !ev.ran
            && !ev.snapshots.is_multiple_of(16)
            && v.lock_tid(self.ui) == Ok(None)
            && self.cursors(v)? == (w.head + 1, w.head)
        {
            ev.locked_pending = None;
            return Ok(false);
        }
        self.guard(v)?;
        let Ok(before) = v.lock_tid(self.ui) else {
            ev.locked_pending = None;
            return Ok(true);
        };
        if let Some(id) = before {
            ev.owners.insert(id);
        }
        let (tail, head) = self.cursors(v)?;
        if !ev.ran && ev.setter_us.is_none() && head == w.head {
            match property(v, self.settings) {
                Ok(Some(value)) => {
                    ev.setter_value = Some(value);
                    ev.setter_us = Some(w.start.elapsed().as_micros() as u64);
                    ev.setter_issue = None;
                }
                Ok(None) => {}
                Err(reason) => {
                    ev.setter_issue = Some(reason);
                }
            }
        }
        let i = w.head;
        require(
            (i..=i + 1).contains(&tail) && (i..=i + 1).contains(&head),
            "multiple or reset commands",
        )?;
        if tail == i {
            ev.locked_pending = None;
            return Ok(before.is_some());
        }
        let p = self.slots + (i % self.capacity) * 128;
        let turn = 2 * (i / self.capacity);
        let data = v.bytes::<48>(p)?;
        let word = |n: usize| usize::from_le_bytes(data[n * 8..n * 8 + 8].try_into().unwrap());
        if word(0) != turn + 1 && word(0) != turn + 2 {
            return Ok(true);
        }
        require(
            (0..3).all(|k| word(2 + k) == v.base + JOB[k]),
            "unexpected queue entry type",
        )?;
        if word(0) == turn + 1 && head == i && word(1) == p + 0x10 {
            // Never retain the job. The queue may release it while we are reading.
            let owner = location(word(5)).and_then(|a| v.value(a + 0x48));
            if v.bytes::<48>(p)? == data && self.cursors(v)? == (i + 1, i) {
                require(owner? == self.command, "different pending UI command")?;
                if ev.property_ready_us.is_none()
                    && v.flag(self.settings + 0x170)? == (w.target == Visibility::Restore)
                    && self.cursors(v)? == (i + 1, i)
                {
                    ev.property_ready_us = Some(w.start.elapsed().as_micros() as u64)
                }
                ev.pending = true;
                ev.pending_us
                    .get_or_insert_with(|| w.start.elapsed().as_micros() as u64);
                ev.locked_pending = before
                    .filter(|&id| v.lock_tid(self.ui) == Ok(Some(id)))
                    .map(|id| {
                        ev.pre_lock = Some(id);
                        (id, edge_clock(), marker.filter(|&m| tick() == Some(m)))
                    });
            }
        } else if word(0) == turn + 2 && head == i + 1 && word(1) == 0 && word(5) == 0 {
            if !ev.ran {
                ev.consumed_us = Some(w.start.elapsed().as_micros() as u64);
                ev.post_lock = before.filter(|&id| v.lock_tid(self.ui) == Ok(Some(id)));
                if let Some((id, last, entered)) = ev.locked_pending
                    && ev.post_lock == Some(id)
                    && let Some(elapsed) = edge_clock().checked_duration_since(last)
                    && elapsed <= Duration::from_micros(500)
                {
                    ev.edge_us = Some(elapsed.as_micros() as u64);
                    ev.edge = Some(id);
                    ev.edge_tick = entered.filter(|&m| marker == Some(m) && tick() == Some(m));
                }
                // A free slot alone does not show that the handler has run.
                let t = Instant::now();
                loop {
                    let after = request(v, self.settings);
                    let observed = after == Ok(Some(w.target == Visibility::Hide));
                    ev.after = Some(after);
                    if observed {
                        ev.response_lock = ev
                            .post_lock
                            .filter(|&id| v.lock_tid(self.ui) == Ok(Some(id)));
                        ev.response_tick = marker.filter(|&m| tick() == Some(m));
                        break;
                    }
                    if t.elapsed() >= Duration::from_micros(300)
                        || ev.after.as_ref().is_some_and(Result::is_err)
                    {
                        break;
                    }
                }
            }
            ev.ran = true;
            ev.changed = v.flag(self.settings + 0x170)? == (w.target == Visibility::Restore);
        }
        if before.is_none() {
            ev.locked_pending = None;
        }
        // Outside the critical section a job can wait for the next UI frame.
        // Yield the CPU then, reserving tight reads for the short held phase.
        Ok(before.is_some())
    }
}
