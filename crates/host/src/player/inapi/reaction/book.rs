use super::*;
use gatekit_session::inspector::Wake;
use std::sync::Weak;

const LIMIT: usize = 128;

#[derive(Default)]
pub(super) struct Book {
    pub(super) events: events::Stream<ReactionOffer>,
    pub(super) empty: Option<(u64, u64)>,
    pub(super) scan: Option<(u64, u64)>,
    // One-shot observations have no reader to own their prepared result.
    pub(super) probe: bool,
    // A perspective query requests one UI publication. Full observation
    // and live subscriptions keep their existing refresh policy.
    pub(super) view_only: bool,
    pub(super) view_pending: bool,
    pub(super) current: Option<Question>,
    pub(super) shown: Option<Result<[bool; 2], Error>>,
    pub(super) absent: Option<Result<(Target, u32), Error>>,
    pub(super) entries: Vec<Entry>,
    keys: Vec<(ReactionKey, Box<str>)>,
    pub(super) watchers: Vec<(ReactionTicket, Weak<notice::Signal<ReactionStatus>>)>,
    next: u64,
    pub(super) serial: u64,
    pub(super) ask: Option<Id>,
    pub(super) error: Option<Error>,
}

impl Book {
    pub(super) fn reserve(
        &mut self,
        world: u64,
        session: u64,
        owner: &str,
    ) -> Result<ReactionKey, Error> {
        self.next = self.next.checked_add(2).ok_or(Error::Capacity)?;
        let key = ReactionKey {
            world,
            session,
            id: self.next - 1,
        };
        if self.keys.len() == LIMIT {
            let _ = self.keys.remove(0);
        }
        self.keys.push((key, owner.into()));
        Ok(key)
    }

    // Reservation consumption and ticket publication share one nonblocking
    // critical section. Even eviction cannot turn a retry into new work.
    pub(super) fn submit(
        &mut self,
        r: ReactionRequest,
        k: ReactionKey,
        owner: &str,
    ) -> Result<ReactionTicket, Error> {
        if !r.valid() || !k.valid() {
            return Err(Error::Invalid);
        }
        if let Some(e) = self
            .entries
            .iter()
            .find(|e| e.key == k && &*e.owner == owner)
        {
            return if e.request == r {
                Ok(e.ticket)
            } else {
                Err(Error::Conflict)
            };
        }
        let idx = self
            .keys
            .iter()
            .position(|(key, o)| *key == k && &**o == owner)
            .ok_or(Error::Stale)?;
        let q = self.current.ok_or(Error::Stale)?;
        let o = q.offer;
        if (k.world, k.session) != (r.world, r.session)
            || (r.world, r.session, r.question, r.option)
                != (o.world, o.session, o.question, o.option)
        {
            return Err(Error::Stale);
        }
        if self.entries.iter().any(|e| {
            e.active()
                || (e.question.offer.world == o.world
                    && e.question.offer.event == o.event
                    && e.status.dispatched != 0)
        }) {
            return Err(Error::Conflict);
        }
        if !o.valid()
            || match r.decision {
                ACCEPT => o.accept_reason != ANSWER_ALLOWED,
                DECLINE => o.decline_reason != ANSWER_ALLOWED,
                _ => true,
            }
        {
            return Err(Error::Unavailable);
        }
        if self.entries.len() == LIMIT {
            self.entries.remove(0);
        }
        let ticket = ReactionTicket {
            world: k.world,
            session: k.session,
            id: k.id + 1,
        };
        let (_, owner) = self.keys.remove(idx);
        self.entries.push(Entry {
            ticket,
            request: r,
            key: k,
            owner,
            question: q,
            accepted: Instant::now(),
            checked: false,
            outcome: false,
            status: ReactionStatus {
                state: REACTION_QUEUED,
                decision: r.decision,
                before: o.points,
                expected_cost: if r.decision == ACCEPT { o.cost } else { 0 },
                actual_action: [0; 128],
                after: 0,
                dispatched: 0,
                manual: UNKNOWN,
                resolved: UNKNOWN,
                resumed: UNKNOWN,
                attack: UNKNOWN,
                hit: UNKNOWN,
                reason: 0,
                cost_known: 0,
                attack_id: 0,
                dispatch_micros: 0,
                completion_micros: 0,
            },
        });
        Ok(ticket)
    }

    pub(super) fn replace(&mut self, mut q: Option<Question>) {
        if q != self.current {
            self.shown = None;
            if let Some(e) = self
                .entries
                .last_mut()
                .filter(|e| e.status.state == REACTION_QUEUED)
            {
                e.fail(Error::Stale);
            }
            // An already published choice must never acquire new semantics,
            // even if the same ActionNeeded is still being displayed.
            if let Some(old) = self.current.filter(|old| old.shared != 0)
                && q.is_none_or(|next| next.offer.option == old.offer.option)
            {
                let Some(serial) = self.serial.max(old.offer.option).checked_add(2) else {
                    self.current = None;
                    self.ask = None;
                    self.error = Some(Error::Capacity);
                    return;
                };
                self.serial = serial;
                if let Some(next) = &mut q {
                    next.offer.question = if next.offer.event == old.offer.event {
                        old.offer.question
                    } else {
                        serial - 1
                    };
                    next.offer.option = serial;
                }
            }
            self.current = q;
        }
    }
    pub(super) fn retire(&mut self, world: u64) {
        self.absent = None;
        self.events.retire(world);
        self.empty = self.empty.filter(|(w, _)| *w > world);
        self.scan = self.scan.filter(|(w, _)| *w > world);
        self.publish();
        self.entries.retain(|e| e.ticket.world > world);
        self.keys.retain(|(k, _)| k.world > world);
        if self.current.is_none_or(|q| q.offer.world <= world) {
            self.probe = false;
            self.current = None;
            self.shown = None;
            self.ask = None;
            self.error = None;
        }
        self.publish();
    }
    pub(super) fn watch(
        &mut self,
        ticket: ReactionTicket,
        wake: &Wake,
        owner: &str,
    ) -> Result<notice::Watch<ReactionStatus>, Error> {
        if !self
            .entries
            .iter()
            .any(|e| e.ticket == ticket && &*e.owner == owner)
        {
            return Err(Error::Stale);
        }
        self.subscribe(ticket, Some(wake.clone()))
    }

    pub(super) fn subscribe(
        &mut self,
        ticket: ReactionTicket,
        wake: Option<Wake>,
    ) -> Result<notice::Watch<ReactionStatus>, Error> {
        self.publish();
        if !self.entries.iter().any(|e| e.ticket == ticket) {
            return Err(Error::Stale);
        }
        if self.watchers.len() >= LIMIT {
            return Err(Error::Capacity);
        }
        let (signal, watch) = notice::channel(wake);
        self.watchers.push((ticket, signal));
        self.publish();
        Ok(watch)
    }
    pub(super) fn publish(&mut self) {
        self.watchers.retain(|(ticket, weak)| {
            let Some(signal) = weak.upgrade() else {
                return false;
            };
            let result = match self.entries.iter().find(|e| e.ticket == *ticket) {
                Some(e) if e.active() => return true,
                Some(e) => Ok(e.status),
                None => Err(Error::Stale),
            };
            signal.send(result);
            false
        });
    }
}

pub(super) struct Entry {
    pub(super) ticket: ReactionTicket,
    request: ReactionRequest,
    key: ReactionKey,
    pub(super) owner: Box<str>,
    pub(super) question: Question,
    accepted: Instant,
    pub(super) checked: bool,
    pub(super) status: ReactionStatus,
    outcome: bool,
}

impl Entry {
    pub(super) fn active(&self) -> bool {
        matches!(self.status.state, REACTION_QUEUED | REACTION_PENDING)
    }
    fn elapsed(&self) -> u64 {
        (self.accepted.elapsed().as_micros() as u64).max(1)
    }
    fn finish(&mut self, state: u8) {
        self.status.state = state;
        self.status.completion_micros = self.elapsed();
    }
    pub(super) fn fail(&mut self, reason: Error) {
        if !self.active() {
            return;
        }
        self.status.reason = reason as u8;
        self.finish(if self.status.dispatched == 1 {
            REACTION_UNKNOWN_COMPLETION
        } else {
            REACTION_REJECTED
        });
    }
    pub(super) fn cancel(&mut self) {
        if self.active() {
            self.finish(REACTION_CANCELLED)
        }
    }
    pub(super) fn dispatch(&mut self) -> bool {
        if self.status.state != REACTION_QUEUED {
            return false;
        }
        self.status.dispatch_micros = self.elapsed();
        self.status.dispatched = 1;
        self.status.state = REACTION_PENDING;
        true
    }
    pub(super) fn sample(&mut self, resolved: bool, points: u32) {
        if self.status.state != REACTION_PENDING || !resolved {
            return;
        }
        let s = &mut self.status;
        s.resolved = YES;
        // Latch the first cost in the resolution window. Replenishment on a
        // subsequent turn cannot substitute for observing the debit.
        if s.cost_known == 0 || s.decision == DECLINE || (s.after == s.before && s.resumed != YES) {
            s.after = points;
            s.cost_known = 1;
        }
        if points.saturating_add(s.expected_cost) < s.before
            || (s.decision == DECLINE && points != s.before)
        {
            self.fail(Error::Changed);
            return;
        }
        self.evaluate();
    }
    pub(super) fn signal(&mut self, event: Event) {
        if self.status.state != REACTION_PENDING {
            return;
        }
        let o = self.question.offer;
        let s = &mut self.status;
        match event {
            Event::Use(a, name, auto) if a == o.reactor => {
                if name.as_bytes() != o.definition_name().as_bytes()
                    || auto != 0
                    || s.manual != UNKNOWN
                    || s.decision != ACCEPT
                {
                    self.fail(Error::Conflict);
                    return;
                }
                s.manual = YES;
            }
            Event::Attack(a, t, name, id) if a == o.reactor => {
                if t != o.provoker
                    || name.into_array() != o.action
                    || s.attack != UNKNOWN
                    || s.manual != YES
                    || id <= 0
                {
                    self.fail(Error::Conflict);
                    return;
                }
                s.attack = YES;
                s.actual_action = name.into_array();
                s.attack_id = id;
            }
            Event::Miss(t, a, id)
                if a == o.reactor && t == o.provoker && s.attack == YES && id == s.attack_id =>
            {
                if s.hit == YES {
                    self.fail(Error::Conflict);
                    return;
                }
                s.hit = NO;
            }
            Event::Result(t, a, id, damage) if a == o.reactor && t == o.provoker => {
                if s.attack != YES || id != s.attack_id || self.outcome {
                    self.fail(Error::Conflict);
                    return;
                }
                self.outcome = true;
                if damage > 0 {
                    if s.hit == NO {
                        self.fail(Error::Conflict);
                        return;
                    }
                    s.hit = YES
                }
            }
            Event::Round(c) if c == o.combat => s.resumed = YES,
            Event::TurnEnd(t) if t == o.provoker => s.resumed = YES,
            Event::End(c) if c == o.combat => {
                self.fail(Error::Unavailable);
                return;
            }
            Event::Ask(_) => {
                self.fail(Error::Changed);
                return;
            }
            _ => return,
        }
        self.evaluate();
    }

    fn evaluate(&mut self) {
        let s = &mut self.status;
        if s.resolved != YES || s.resumed != YES || s.cost_known != 1 {
            return;
        }
        if s.decision == DECLINE
            && s.manual == UNKNOWN
            && s.attack == UNKNOWN
            && s.before == s.after
        {
            s.manual = NO;
            s.attack = NO;
        } else if s.decision == ACCEPT
            && (!self.outcome || s.hit == UNKNOWN)
            && s.before.checked_sub(s.after) == Some(s.expected_cost)
        {
            // The resource and turn may arrive before the matching Story records.
            return;
        } else if !(s.decision == ACCEPT
            && self.outcome
            && s.manual == YES
            && s.attack == YES
            && s.before.checked_sub(s.after) == Some(s.expected_cost))
        {
            self.fail(Error::Unavailable);
            return;
        }
        self.finish(REACTION_CONFIRMED)
    }
}
