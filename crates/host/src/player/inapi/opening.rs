//! World-scoped requests. Never hold the book across an engine call.
use super::*;
use inapi::*;
use std::{
    sync::{RwLock, atomic::AtomicU8},
    time::Duration,
};
pub(super) mod engine;

const LIMIT: usize = 128;
mod book;
#[cfg(test)]
mod races;
use book::Book;
static BOOK: RwLock<Book> = RwLock::new(Book::new());
static HAZARDS: AtomicU64 = AtomicU64::new(0);
static NEXT: AtomicU64 = AtomicU64::new(0);
static ACTIVE: AtomicU64 = AtomicU64::new(0);
static READS: AtomicU8 = AtomicU8::new(0);
const WORLD_SAMPLE: u8 = 1;
const UI_SAMPLE: u8 = 2;
#[derive(Clone, Copy, PartialEq, Eq)]
enum Stage {
    Requested,
    Server,
    Popup,
    OpeningMenu,
    Recheck,
    Execute,
    Sent,
}

struct Entry {
    delivery: Option<(OpenKey, Box<str>)>,
    closed: bool,
    late_ui: bool,
    sample_revision: u64,
    samples: u8,
    stage: Stage,
    handles: [u64; 2],
    generation: u64,
    request: OpenRequest,
    ticket: OpenTicket,
    accepted: Instant,
    status: OpenStatus,
}

impl Entry {
    fn new(request: OpenRequest, id: u64) -> Self {
        Self {
            delivery: None,
            closed: false,
            late_ui: false,
            sample_revision: 0,
            samples: 0,
            stage: Stage::Requested,
            handles: [0; 2],
            generation: 0,
            request,
            ticket: OpenTicket {
                world: request.actor.world,
                id,
            },
            accepted: Instant::now(),
            status: OpenStatus {
                state: OPEN_QUEUED,
                dispatched: 0,
                answer: UNKNOWN,
                world_seen: 0,
                ui_seen: 0,
                world_now: UNKNOWN,
                ui_now: UNKNOWN,
                reason: 0,
                dispatch_micros: 0,
                world_micros: 0,
                ui_micros: 0,
                answer_micros: 0,
                world_sample_micros: 0,
                ui_sample_micros: 0,
            },
        }
    }
    fn elapsed(&self) -> u64 {
        (self.accepted.elapsed().as_micros() as u64).max(1)
    }
    fn expire(&mut self) {
        // The deadline only ends observation. It cannot prove a refusal.
        if self.accepted.elapsed() >= Duration::from_secs(60) {
            self.status.state = match self.status.state {
                OPEN_QUEUED => OPEN_EXPIRED,
                OPEN_PENDING => OPEN_UNKNOWN_COMPLETION,
                value => value,
            };
        }
    }
    fn cancel(&mut self) {
        self.expire();
        if matches!(self.status.state, OPEN_QUEUED | OPEN_PENDING) {
            self.status.state = OPEN_CANCELLED;
        }
    }
    fn dispatch(&mut self) -> bool {
        self.expire();
        if self.status.state != OPEN_QUEUED || self.stage != Stage::Execute {
            return false;
        }
        self.status.dispatch_micros = self.elapsed();
        self.stage = Stage::Sent;
        self.status.dispatched = 1;
        self.status.state = OPEN_PENDING;
        true
    }
    fn active(&self) -> bool {
        matches!(self.status.state, OPEN_QUEUED | OPEN_PENDING)
    }
    fn hazardous(&self) -> bool {
        self.status.dispatched == 1
            && matches!(self.status.state, OPEN_CANCELLED | OPEN_UNKNOWN_COMPLETION)
            && !(self.status.answer == YES && self.closed)
    }
    fn observe(&mut self, world: u8, ui: u8, answer: u8) {
        self.expire();
        if self.status.state != OPEN_PENDING && !self.hazardous() {
            return;
        }
        let now = self.elapsed();
        let s = &mut self.status;
        if world != UNKNOWN {
            s.world_now = world;
        }
        if ui != UNKNOWN {
            s.ui_now = ui;
        }
        if answer == YES && s.answer == UNKNOWN {
            s.answer = answer;
            s.answer_micros = now;
        }
        if world == YES && s.world_seen == 0 {
            s.world_seen = 1;
            s.world_micros = now;
        }
        if ui == YES && s.ui_seen == 0 {
            s.ui_seen = 1;
            s.ui_micros = now;
        }
        if s.state == OPEN_PENDING && s.world_seen == 1 && s.ui_seen == 1 && s.answer == YES {
            s.state = OPEN_CONFIRMED;
        }
    }
    fn request_samples(&mut self) -> u8 {
        if self.status.dispatched == 1 && self.status.state != OPEN_PENDING {
            self.sample_revision = self.sample_revision.wrapping_add(1);
            self.samples |= WORLD_SAMPLE | UI_SAMPLE;
        }
        self.samples
    }
    fn sample(&mut self, side: u8, value: u8) {
        let now = self.elapsed();
        match side {
            WORLD_SAMPLE => {
                self.status.world_now = value;
                self.status.world_sample_micros = now;
            }
            UI_SAMPLE => {
                self.status.ui_now = value;
                self.status.ui_sample_micros = now;
            }
            _ => unreachable!(),
        }
    }
    fn finish_sample(&mut self, side: u8, revision: u64, value: u8) {
        // A status request or late event can arrive while a read is in
        // progress. Preserve that request for another owner callback.
        if self.sample_revision == revision {
            self.samples &= !side;
            if side == UI_SAMPLE && std::mem::take(&mut self.late_ui) && self.hazardous() {
                self.observe(UNKNOWN, value, UNKNOWN);
            }
        }
        self.sample(side, value);
    }
    fn event(&mut self, ticket: OpenTicket, ord: u32) {
        if self.ticket != ticket || !matches!(ord, 242 | 437 | 443) {
            return;
        }
        if self.status.state == OPEN_QUEUED {
            self.status.reason = Error::Changed as u8;
            self.status.state = OPEN_REJECTED;
            return;
        }
        if self.status.state != OPEN_PENDING && !self.hazardous() {
            return;
        }
        let world = match ord {
            437 => YES,
            443 => NO,
            _ => UNKNOWN,
        };
        // UseStarted identifies both participants. The command returns void
        // and UseFinished may wait for a later close.
        let answer = if ord == 242 { YES } else { UNKNOWN };
        // Explicit samples must never become historical signals.
        self.observe(world, UNKNOWN, answer);
        if ord == 443 && self.status.world_seen == 1 {
            self.closed = true;
        } else if ord == 437 {
            self.closed = false;
        }
    }
}

fn control(request: OpenRequest, hero: Controlled) -> Result<(), Error> {
    unchanged(request.actor.world, hero.world)?;
    if request.player != hero.player || request.actor != hero.target() {
        return Err(Error::NotControlled);
    }
    Ok(())
}

pub(super) fn validate(request: OpenRequest) -> Result<(), Error> {
    request.validate()?;
    control(request, controlled()?)?;
    let target = request.container;
    super::observe(Some(target.world), |source, proof, _| {
        in_world(source, proof, |w| {
            let l = proof.party;
            let fields = Fields::new(l);
            let entity = w.entity(target.instance)?;
            let has = |field: Field| -> client::Result<bool> {
                Ok(w.column(&entity, field.resolve(w)?)?.is_some())
            };
            let kind = placed(
                has(fields.character)?,
                has(Field::new(l.item, 902, 1))?,
                has(Field::new(l.inventory_owner, 877, 24))?,
                has(Field::new(l.inventory_member, 873, 16))?,
                has(Field::new(l.off_stage, 607, 1))?,
            );
            if kind != Some(CONTAINER) || !has(fields.transform)? {
                return Err(Error::Invalid.into());
            }
            let at = w
                .column(&entity, fields.uuid.resolve(w)?)?
                .ok_or(Error::Unavailable)?;
            unchanged(
                target.uuid,
                canonical(source.at(at, 0, 16)?.try_into().unwrap()),
            )?;
            Ok(())
        })
    })?;
    Ok(())
}

// The developer console and its reconnecting clients share one session.
// Package IDs are supplied by Host and cannot be empty.
pub(crate) fn open_key() -> Result<OpenKey, Error> {
    reserve("")
}
pub(super) fn reserve(owner: &str) -> Result<OpenKey, Error> {
    let session = gatekit_session::creation_time(unsafe {
        windows_sys::Win32::System::Threading::GetCurrentProcess()
    })
    .map_err(|_| Error::Unavailable)?;
    let mut book = book()?;
    let (world, _) = LIVE.get().ok_or(Error::Unavailable)?.client_view()?;
    book.reserve(world, session, owner)
}

pub(crate) fn open(request: OpenRequest) -> Result<OpenTicket, Error> {
    submit(request, "", None)
}
pub(crate) fn open_with(request: OpenRequest, key: OpenKey) -> Result<OpenTicket, Error> {
    submit(request, "", Some(key))
}

pub(super) fn submit(
    request: OpenRequest,
    owner: &str,
    key: Option<OpenKey>,
) -> Result<OpenTicket, Error> {
    if let Some(key) = key {
        let b = BOOK.try_read().map_err(|_| Error::Busy)?;
        check_world(key.world)?;
        if let Some(ticket) = b.lookup(request, owner, key)? {
            return Ok(ticket);
        }
    }
    let validated =
        validate(request).and_then(|_| routing::open_generation().ok_or(Error::Unavailable));
    let b = BOOK.try_read().map_err(|_| Error::Busy)?;
    check_world(request.actor.world)?;
    if let Some(key) = key
        && let Some(ticket) = b.lookup(request, owner, key)?
    {
        return Ok(ticket);
    }
    if RETIRED.load(Ordering::Acquire) != 0 {
        return Err(Error::Busy);
    }
    let ticket = b.claim(request, validated?, owner, key)?;
    ACTIVE.store(ticket.id, Ordering::Release);
    Ok(ticket)
}

static RETIRED: AtomicU64 = AtomicU64::new(0);
fn book() -> Result<std::sync::RwLockWriteGuard<'static, Book>, Error> {
    let mut b = BOOK.try_write().map_err(|_| Error::Busy)?;
    b.collect();
    let retired = RETIRED.swap(0, Ordering::AcqRel);
    if retired != 0 {
        b.retire(retired);
        b.flush();
    }
    Ok(b)
}

pub(in crate::player) fn retire(world: u64) {
    ACTIVE.store(0, Ordering::Release);
    READS.store(0, Ordering::Release);
    HAZARDS.store(0, Ordering::Release);
    RETIRED.store(world, Ordering::Release);
    drop(book());
}

use book::Watch;
pub(in crate::player) fn watch(
    ticket: OpenTicket,
    wake: &gatekit_session::inspector::Wake,
    owner: &str,
) -> Result<Watch, Error> {
    let mut b = book()?;
    check_world(ticket.world)?;
    if !b.entries.iter().any(|e| owns(e, ticket, owner)) {
        return Err(Error::Stale);
    }
    b.subscribe(ticket, Some(wake.clone()))
}

fn check_world(expected: u64) -> Result<(), Error> {
    let (world, _) = LIVE.get().ok_or(Error::Unavailable)?.client_view()?;
    unchanged(expected, world)?;
    Ok(())
}

fn owns(entry: &Entry, ticket: OpenTicket, owner: &str) -> bool {
    entry.ticket == ticket && entry.delivery.as_ref().map_or("", |(_, id)| id.as_ref()) == owner
}

pub(super) fn read(ticket: OpenTicket, cancel: bool, owner: &str) -> Result<OpenStatus, Error> {
    if !ticket.valid() {
        return Err(Error::Invalid);
    }
    let mut book = book()?;
    check_world(ticket.world)?;
    let entry = book
        .entries
        .iter_mut()
        .find(|e| owns(e, ticket, owner))
        .ok_or(Error::Stale)?;
    entry.expire();
    if cancel {
        entry.cancel();
    }
    if !cancel {
        // A status read requests one fresh copy on each owning thread.
        // The reply is the latest completed observation on each side.
        let samples = entry.request_samples();
        if samples != 0 {
            READS.fetch_or(samples, Ordering::Release);
        }
    }
    let status = entry.status;
    book.flush();
    Ok(status)
}

pub(crate) fn open_status(ticket: OpenTicket) -> Result<OpenStatus, Error> {
    read(ticket, false, "")
}
pub(crate) fn open_cancel(ticket: OpenTicket) -> Result<OpenStatus, Error> {
    read(ticket, true, "")
}

#[cfg(test)]
mod tests {
    use super::*;

    pub(super) fn request(id: u8) -> OpenRequest {
        let target = |n: u8| Target {
            world: 7,
            uuid: [n; 16],
            instance: (1 << 60) + u64::from(n),
        };
        OpenRequest {
            actor: target(1),
            player: 1,
            container: target(id),
        }
    }
    pub(super) fn queued() -> Entry {
        let mut e = Entry::new(request(2), 10);
        e.stage = Stage::Execute;
        e.status.world_now = NO;
        e.status.ui_now = NO;
        e
    }

    #[test]
    fn a_ticket_is_bound_to_the_claiming_package_generation() {
        let mut e = queued();
        assert!(owns(&e, e.ticket, ""));
        assert!(!owns(&e, e.ticket, "wasm:one/test:1"));
        e.delivery = Some((
            OpenKey {
                world: 7,
                session: 9,
                id: 1,
            },
            "wasm:one/test:1".into(),
        ));
        assert!(owns(&e, e.ticket, "wasm:one/test:1"));
        for other in ["", "one/test", "wasm:one/test:2", "wasm:two/test:1"] {
            assert!(!owns(&e, e.ticket, other));
        }
    }

    #[test]
    fn ui_and_world_can_close_before_the_actor_answer() {
        let mut e = queued();
        assert!(e.dispatch());
        e.observe(NO, YES, UNKNOWN);
        let early = e.status.ui_micros;
        e.event(e.ticket, 437);
        let first = e.status.world_micros;
        e.event(e.ticket, 437);
        e.event(e.ticket, 443);
        e.observe(NO, NO, UNKNOWN);
        assert_eq!(e.status.state, OPEN_PENDING);
        e.event(e.ticket, 242);
        assert_eq!(e.status.state, OPEN_CONFIRMED);
        assert_eq!((e.status.world_now, e.status.ui_now), (NO, NO));
        assert_eq!((e.status.world_micros, e.status.ui_micros), (first, early));
        assert!(e.status.valid() && early > 0 && first >= early);
        assert!(!e.dispatch());
    }

    #[test]
    fn response_alone_wrong_ticket_or_old_world_never_complete() {
        let mut e = queued();
        assert!(e.dispatch());
        e.event(e.ticket, 242);
        e.event(OpenTicket { id: 9, ..e.ticket }, 437);
        e.event(
            OpenTicket {
                world: 6,
                ..e.ticket
            },
            437,
        );
        e.event(e.ticket, 243);
        assert_eq!(
            (e.status.answer, e.status.world_seen, e.status.state),
            (YES, 0, OPEN_PENDING)
        );
        e.event(e.ticket, 437);
        assert_eq!(e.status.state, OPEN_PENDING);
        e.observe(YES, YES, UNKNOWN);
        assert!(e.status.valid());
        assert_eq!(e.status.state, OPEN_CONFIRMED);
    }

    #[test]
    fn queued_transition_is_a_conflict_not_a_new_effect() {
        let mut e = queued();
        e.event(e.ticket, 437);
        assert!(!e.dispatch());
        assert_eq!(e.status.reason(), Some(Error::Changed));
        assert_eq!(e.status.world_seen, 0);
        assert!(e.status.valid());
    }

    #[test]
    fn cancellation_races_are_one_way() {
        for sent in [false, true] {
            let mut e = queued();
            if sent {
                assert!(e.dispatch());
            }
            e.cancel();
            e.cancel();
            e.event(e.ticket, 242);
            e.event(e.ticket, 437);
            assert_eq!(e.status.state, OPEN_CANCELLED);
            assert_eq!(e.status.dispatched, u8::from(sent));
            assert!(!e.dispatch() && e.status.valid());
        }
    }

    #[test]
    fn deadline_before_or_after_dispatch_with_late_delivery() {
        let mut e = queued();
        e.accepted -= Duration::from_secs(61);
        assert!(!e.dispatch());
        assert_eq!(e.status.state, OPEN_EXPIRED);
        assert!(e.status.valid());
        let mut e = queued();
        assert!(e.dispatch());
        e.observe(YES, YES, UNKNOWN);
        e.accepted -= Duration::from_secs(61);
        e.event(e.ticket, 242);
        assert_eq!(e.status.state, OPEN_UNKNOWN_COMPLETION);
        assert!(e.status.valid());
        assert_eq!(e.status.answer, YES);
        assert!(!e.dispatch());
    }

    #[test]
    fn fresh_samples_do_not_reopen_a_completed_observation() {
        let mut e = queued();
        assert_eq!(e.request_samples(), 0);
        assert!(e.dispatch());
        assert_eq!(e.request_samples(), 0);
        e.event(e.ticket, 242);
        let first = e.status.answer_micros;
        e.event(e.ticket, 242);
        e.event(e.ticket, 437);
        e.observe(YES, YES, UNKNOWN);
        assert_eq!(e.status.state, OPEN_CONFIRMED);
        assert_eq!(e.status.answer_micros, first);
        assert_eq!(
            (e.status.ui_sample_micros, e.status.world_sample_micros),
            (0, 0)
        );
        for _ in 0..2 {
            assert_eq!(e.request_samples(), WORLD_SAMPLE | UI_SAMPLE);
        }
        e.sample(WORLD_SAMPLE, NO);
        assert_eq!((e.status.world_now, e.status.ui_now), (NO, YES));
        assert!(e.status.world_sample_micros >= e.status.ui_micros);
        e.sample(UI_SAMPLE, UNKNOWN);
        assert!(e.status.ui_sample_micros >= e.status.world_sample_micros);
        e.event(e.ticket, 437);
        assert_eq!((e.status.world_now, e.status.ui_now), (NO, UNKNOWN));
        assert_eq!((e.status.world_seen, e.status.ui_seen), (1, 1));
        assert!(e.status.valid() && !e.dispatch());
    }

    #[test]
    fn side_reads_are_fair_and_an_inflight_read_cannot_consume_a_later_request() {
        let mut b = Book::new();
        for id in 1..=3 {
            let mut e = queued();
            e.ticket.id = id;
            assert!(e.dispatch());
            e.cancel();
            e.request_samples();
            b.entries.push(e);
        }
        let old = b.next_sample(UI_SAMPLE).unwrap();
        let rev = old.sample_revision;
        old.request_samples();
        old.late_ui = true;
        old.finish_sample(UI_SAMPLE, rev, YES);
        assert_eq!(old.status.ui_seen, 0);
        assert_eq!(old.samples, UI_SAMPLE | WORLD_SAMPLE);
        assert_eq!(b.next_sample(WORLD_SAMPLE).unwrap().ticket.id, 1);
        assert_eq!(b.next_sample(UI_SAMPLE).unwrap().ticket.id, 2);
        assert_eq!(b.next_sample(UI_SAMPLE).unwrap().ticket.id, 3);
        let fresh = b.next_sample(UI_SAMPLE).unwrap();
        fresh.finish_sample(UI_SAMPLE, fresh.sample_revision, YES);
        assert_eq!(fresh.status.ui_seen, 1);
        assert_eq!(fresh.samples, WORLD_SAMPLE);
        assert_eq!(fresh.status.state, OPEN_CANCELLED);
    }
    #[test]
    fn lost_control_and_reused_slots() {
        let r = request(2);
        let hero = Controlled {
            world: r.actor.world,
            uuid: r.actor.uuid,
            instance: r.actor.instance,
            player: r.player,
            revision: 1,
            age_micros: 0,
        };
        assert_eq!(control(r, hero), Ok(()));
        assert_eq!(
            control(r, Controlled { world: 9, ..hero }),
            Err(Error::Stale)
        );
        for changed in [
            Controlled { player: 2, ..hero },
            Controlled {
                instance: hero.instance + (1 << 32),
                ..hero
            },
            Controlled {
                uuid: [4; 16],
                ..hero
            },
        ] {
            assert_eq!(control(r, changed), Err(Error::NotControlled));
        }
    }
}
