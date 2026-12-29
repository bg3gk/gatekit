//! Reservations are capabilities for one delivery, never caller-chosen counters.
//! A missing reservation cannot create work, even after its receipt was evicted.
use super::*;
use once_cell::race::OnceBox;

#[derive(Clone, Copy)]
struct Claim {
    request: OpenRequest,
    generation: u64,
    key: Option<OpenKey>,
    ticket: OpenTicket,
    accepted: Instant,
}
use std::sync::Weak;
type Signal = notice::Signal<OpenStatus>;
pub(in crate::player) type Watch = notice::Watch<OpenStatus>;

#[derive(Default)]
pub(super) struct Book {
    pub(super) entries: Vec<Entry>,
    pub(super) keys: Vec<(OpenKey, Box<str>)>,
    pub(super) watchers: Vec<(OpenTicket, Weak<Signal>)>,
    next_key: u64,
    cursor: [u64; 2],
    pending: OnceBox<Claim>,
}

impl Book {
    pub(super) fn flush(&mut self) {
        self.publish();
        HAZARDS.store(
            self.entries.iter().any(Entry::hazardous) as u64,
            Ordering::Release,
        );
        if !self.entries.last().is_some_and(Entry::active) {
            ACTIVE.store(0, Ordering::Release);
        }
    }
    pub(super) const fn new() -> Self {
        Self {
            entries: Vec::new(),
            keys: Vec::new(),
            watchers: Vec::new(),
            next_key: 0,
            cursor: [0; 2],
            pending: OnceBox::new(),
        }
    }

    // The global bit is only a wake-up hint. Each side advances independently.
    // Repeated reads of an old ticket must not starve a more recent one.
    pub(super) fn next_sample(&mut self, side: u8) -> Option<&mut Entry> {
        let cursor = &mut self.cursor[usize::from(side == UI_SAMPLE)];
        let e = self
            .entries
            .iter_mut()
            .filter(|e| e.samples & side != 0)
            .min_by_key(|e| (e.ticket.id <= *cursor, e.ticket.id))?;
        *cursor = e.ticket.id;
        Some(e)
    }

    pub(super) fn reserve(
        &mut self,
        world: u64,
        session: u64,
        owner: &str,
    ) -> Result<OpenKey, Error> {
        self.next_key = self.next_key.checked_add(1).ok_or(Error::Capacity)?;
        let key = OpenKey {
            world,
            session,
            id: self.next_key,
        };
        if self.keys.len() == LIMIT {
            let _ = self.keys.remove(0);
        }
        self.keys.push((key, owner.into()));
        Ok(key)
    }

    pub(super) fn lookup(
        &self,
        request: OpenRequest,
        owner: &str,
        key: OpenKey,
    ) -> Result<Option<OpenTicket>, Error> {
        if key.world != request.actor.world {
            return Err(Error::Stale);
        }
        let matches = |(k, o): &(OpenKey, Box<str>)| *k == key && &**o == owner;
        if let Some(old) = self
            .entries
            .iter()
            .find(|e| e.delivery.as_ref().is_some_and(matches))
        {
            return if old.request == request {
                Ok(Some(old.ticket))
            } else {
                Err(Error::Conflict)
            };
        }
        if !self.keys.iter().any(matches) {
            return Err(Error::Stale);
        }
        if let Some(c) = self.pending.get()
            && c.key == Some(key)
        {
            return if c.request == request {
                Ok(Some(c.ticket))
            } else {
                Err(Error::Conflict)
            };
        }
        Ok(None)
    }

    // Publishers hold shared access. Only one command can own the keyboard
    // HUD. Publish the complete payload and ticket together, so a competing
    // delivery can return the winner without waiting for its caller.
    pub(super) fn claim(
        &self,
        request: OpenRequest,
        generation: u64,
        owner: &str,
        key: Option<OpenKey>,
    ) -> Result<OpenTicket, Error> {
        if let Some(k) = key
            && let Some(ticket) = self.lookup(request, owner, k)?
        {
            return Ok(ticket);
        }
        // One keyboard HUD. In flight, even a different actor can race this
        // menu. After the pair actually started and the item opened, retain
        // only the actor and item until Closed. UI preflight still applies.
        if self.entries.iter().any(|e| {
            e.active()
                || e.hazardous()
                    && (e.status.answer != YES
                        || e.status.world_seen == 0
                        || e.request.actor.uuid == request.actor.uuid
                        || e.request.container.uuid == request.container.uuid)
        }) {
            return Err(Error::Busy);
        }
        if self.entries.len() == LIMIT && self.entries.iter().all(Entry::hazardous) {
            return Err(Error::Capacity);
        }
        // Fresh calls never share a claim. Losing a race can skip an ID.
        let id = NEXT
            .try_update(Ordering::Relaxed, Ordering::Relaxed, |v| v.checked_add(1))
            .map_err(|_| Error::Capacity)?
            + 1;
        let ticket = OpenTicket {
            world: request.actor.world,
            id,
        };
        let won = self.pending.get_or_init(|| {
            Box::new(Claim {
                request,
                generation,
                key,
                ticket,
                accepted: Instant::now(),
            })
        });
        if won.ticket == ticket {
            return Ok(ticket);
        }
        if key.is_none() || key != won.key {
            return Err(Error::Busy);
        }
        if won.request != request {
            return Err(Error::Conflict);
        }
        Ok(won.ticket)
    }

    // Called with exclusive access before any mutation, including retirement.
    // Only claim() can publish between exclusive sections, so the reservation
    // and safe eviction candidate checked above are still present.
    pub(super) fn collect(&mut self) {
        let Some(&claim) = self.pending.get() else {
            return;
        };
        self.publish();
        if self.entries.len() == LIMIT {
            let Some(i) = self
                .entries
                .iter()
                .position(|e| !e.hazardous() && !e.active())
            else {
                return;
            };
            self.entries.remove(i);
        }
        let mut entry = Entry::new(claim.request, claim.ticket.id);
        entry.accepted = claim.accepted;
        entry.generation = claim.generation;
        if let Some(key) = claim.key {
            let Some(i) = self.keys.iter().position(|(k, _)| *k == key) else {
                return;
            };
            entry.delivery = Some(self.keys.remove(i));
        }
        self.entries.push(entry);
        self.pending = OnceBox::new();
    }

    #[cfg(test)]
    pub(super) fn admit(
        &mut self,
        request: OpenRequest,
        generation: u64,
        owner: &str,
        key: Option<OpenKey>,
    ) -> Result<OpenTicket, Error> {
        let ticket = self.claim(request, generation, owner, key)?;
        self.collect();
        Ok(ticket)
    }

    pub(super) fn retire(&mut self, world: u64) {
        self.publish();
        self.entries.retain(|e| e.ticket.world > world);
        self.keys.retain(|(k, _)| k.world > world);
        self.publish();
    }

    // Registration and publication share the same critical section. A
    // detached receiver leaves only a weak reference until the next drain.
    #[cfg(test)]
    pub(super) fn watch(&mut self, ticket: OpenTicket) -> Result<Watch, Error> {
        self.subscribe(ticket, None)
    }
    pub(super) fn subscribe(
        &mut self,
        ticket: OpenTicket,
        wake: Option<gatekit_session::inspector::Wake>,
    ) -> Result<Watch, Error> {
        self.publish();
        if !self.entries.iter().any(|e| e.ticket == ticket) {
            return Err(Error::Stale);
        }
        if self.watchers.len() == LIMIT {
            return Err(Error::Capacity);
        }
        let (signal, watch) = notice::channel(wake);
        self.watchers.push((ticket, signal));
        self.publish();
        Ok(watch)
    }

    pub(super) fn publish(&mut self) {
        self.watchers.retain(|(ticket, weak)| {
            let Some(tx) = weak.upgrade() else {
                return false;
            };
            let result = match self.entries.iter().find(|e| e.ticket == *ticket) {
                Some(e) if e.active() => return true,
                Some(e) => Ok(e.status),
                None => Err(Error::Stale),
            };
            tx.send(result);
            false
        });
    }
}
