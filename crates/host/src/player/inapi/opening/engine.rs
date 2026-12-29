//! Container observations and the server/UI stages of a single request.
use super::*;
use std::sync::atomic::Ordering::*;

pub(in super::super) fn listens() -> bool {
    ACTIVE.load(Acquire) != 0 || HAZARDS.load(Acquire) != 0
}

pub(in super::super) struct Observation(OpenTicket, u32, bool);

pub(in super::super) fn event(
    id: u32,
    args: usize,
    generation: u64,
    same_scope: impl FnOnce() -> bool,
) -> Option<Observation> {
    let active = ACTIVE.load(Acquire);
    let candidates: Vec<_> = book()
        .ok()?
        .entries
        .iter()
        .rev()
        .filter(|e| {
            ((e.ticket.id == active && e.active()) || e.hazardous()) && e.generation == generation
        })
        .map(|e| (e.ticket, e.request, e.handles, e.stage))
        .collect();
    let (ticket, request, handles, stage, ord) =
        candidates
            .into_iter()
            .find_map(|(ticket, request, handles, stage)| {
                Some((
                    ticket,
                    request,
                    handles,
                    stage,
                    story::matches(id, args, request)?,
                ))
            })?;
    if stage == Stage::Sent {
        if !same_scope() {
            return None;
        }
        pair(request, Some(handles)).ok()?;
    }
    Some(Observation(ticket, ord, stage == Stage::Sent))
}

pub(in super::super) fn finish(Observation(ticket, ord, sent): Observation) {
    if let Ok(mut b) = book()
        && let Some(e) = b.entries.iter_mut().find(|e| e.ticket == ticket)
        && sent == (e.stage == Stage::Sent)
    {
        e.event(ticket, ord);
        if e.hazardous() && matches!(ord, 242 | 437) && e.status.ui_seen == 0 {
            // A new pair or opening event warrants one more UI
            // observation even if the caller has stopped waiting.
            e.late_ui = true;
            e.sample_revision = e.sample_revision.wrapping_add(1);
            e.samples |= UI_SAMPLE;
            READS.fetch_or(UI_SAMPLE, Release);
        }
        b.flush();
    }
}

#[derive(Clone, Copy)]
pub(in super::super) struct Work {
    ticket: OpenTicket,
    generation: u64,
    request: OpenRequest,
    stage: Stage,
    handles: [u64; 2],
}

fn current() -> Option<Work> {
    let mut book = book().ok()?;
    let e = book.entries.last_mut()?;
    if e.ticket.id != ACTIVE.load(Acquire) {
        return None;
    }
    e.expire();
    if !matches!(e.status.state, OPEN_QUEUED | OPEN_PENDING) {
        book.flush();
        return None;
    }
    Some(Work {
        ticket: e.ticket,
        generation: e.generation,
        request: e.request,
        stage: e.stage,
        handles: e.handles,
    })
}

impl Work {
    fn update(self, mutate: impl FnOnce(&mut Entry)) -> bool {
        let Ok(mut b) = book() else {
            return false;
        };
        let Some(e) = b.entries.last_mut() else {
            return false;
        };
        // A snapshot can outlive the registry transition that closed its
        // sources. Never spend it on another popup or Execute after exit.
        let updated =
            !crate::player::CLOSED.load(Acquire) && self.apply(e, ACTIVE.load(Acquire), mutate);
        b.flush();
        updated
    }

    // The UI and Story owners can both be holding a snapshot. Only the
    // owner of the still-current stage may commit its result.
    fn apply(self, e: &mut Entry, active: u64, mutate: impl FnOnce(&mut Entry)) -> bool {
        e.expire();
        if active != self.ticket.id
            || e.ticket != self.ticket
            || self.stage != e.stage
            || e.generation != self.generation
            || !matches!(e.status.state, OPEN_QUEUED | OPEN_PENDING)
        {
            return false;
        }
        mutate(e);
        true
    }
    fn reject(self, why: Error) {
        self.update(|e| {
            if e.status.dispatched == 0 {
                e.status.state = OPEN_REJECTED;
                e.status.reason = why as u8;
            } else {
                e.status.state = OPEN_UNKNOWN_COMPLETION;
            }
        });
    }
    pub(in super::super) fn bound(self, ready: bool) {
        if ready {
            self.update(|e| e.stage = Stage::Server);
        } else {
            self.reject(Error::Unavailable);
        }
    }
    fn check(self) -> Result<(), Error> {
        if routing::open_generation() != Some(self.generation) {
            return Err(Error::Stale);
        }
        validate(self.request)?;
        pair(self.request, Some(self.handles))?;
        Ok(())
    }
}

fn pair(request: OpenRequest, prior: Option<[u64; 2]>) -> Result<[u64; 2], Error> {
    server_handles(
        request.actor.world,
        [request.actor.uuid, request.container.uuid],
        prior,
    )
}

pub(in super::super) fn requested() -> Option<Work> {
    if RETIRED.load(Acquire) != 0 {
        drop(book());
    }
    (ACTIVE.load(Acquire) != 0)
        .then(current)
        .flatten()
        .filter(|w| w.stage == Stage::Requested)
}

pub(in super::super) fn needs_server() -> bool {
    ACTIVE.load(Acquire) != 0 || READS.load(Acquire) & WORLD_SAMPLE != 0
}

pub(in super::super) fn needs_ui() -> bool {
    ACTIVE.load(Acquire) != 0 || READS.load(Acquire) & UI_SAMPLE != 0
}

pub(in super::super) fn server(session: &story::image::Session, same_scope: impl Fn() -> bool) {
    sample_current(WORLD_SAMPLE, |e| {
        if !same_scope()
            || routing::open_generation() != Some(e.generation)
            || pair(e.request, Some(e.handles)).is_err()
        {
            return None;
        }
        story::opened(session, e.request)
    });
    let Some(work) = current() else { return };
    if !matches!(work.stage, Stage::Server | Stage::Recheck) {
        return;
    }
    let check = || {
        if !same_scope() || routing::open_generation() != Some(work.generation) {
            return Err(Error::Stale);
        }
        validate(work.request)?;
        let handles = pair(
            work.request,
            (work.stage == Stage::Recheck).then_some(work.handles),
        )?;
        story::preflight(session, work.request)?;
        if !same_scope() {
            return Err(Error::Stale);
        }
        Ok(handles)
    };
    match check() {
        Ok(handles) => {
            work.update(|e| {
                e.handles = handles;
                e.status.world_now = NO;
                e.stage = if work.stage == Stage::Server {
                    Stage::Popup
                } else {
                    Stage::Execute
                };
            });
        }
        Err(error) => work.reject(error),
    }
}

pub(in super::super) fn ui(pred: usize) {
    sample_current(UI_SAMPLE, |e| {
        let ui = unsafe { container_ui::Ui::from_pred(pred) }.ok()?;
        let r = e.request;
        ui.active(r.actor, r.player, r.container).ok()
    });
    let Some(work) = current() else { return };
    if !matches!(work.stage, Stage::Popup | Stage::Execute | Stage::Sent) {
        return;
    }
    let r = work.request;
    let result = (|| {
        let ui = unsafe { container_ui::Ui::from_pred(pred) }?;
        if work.stage == Stage::Sent {
            let active = ui.active(r.actor, r.player, r.container)?;
            work.update(|e| e.observe(UNKNOWN, if active { YES } else { NO }, UNKNOWN));
            return Ok(());
        }
        work.check()?;
        container_ui::eligible(r.actor, r.player, r.container)?;
        if ui.page("ContainerWidget")?.is_some() {
            return Err(Error::Busy);
        }
        if work.stage == Stage::Popup {
            if work.update(|e| {
                e.status.ui_now = NO;
                e.stage = Stage::OpeningMenu;
            }) {
                let reserved = Work {
                    stage: Stage::OpeningMenu,
                    ..work
                };
                match unsafe { context_menu::popup(pred, r) } {
                    Ok(()) => {
                        reserved.update(|e| e.stage = Stage::Recheck);
                    }
                    Err(why) => reserved.reject(why),
                }
            }
        } else {
            unsafe {
                context_menu::execute(pred, r, || {
                    work.check()?;
                    let mut sent = false;
                    work.update(|e| sent = e.dispatch());
                    sent.then_some(()).ok_or(Error::Busy)
                })
            }?;
        }
        Ok(())
    })();
    if let Err(error) = result {
        if work.stage == Stage::Sent {
            work.update(|e| e.status.ui_now = UNKNOWN);
        } else {
            work.reject(error);
        }
    }
}

// This read has no transition back to an executable stage. Handle one
// requested sample per invocation and never hold the lock across an engine call.
fn sample_current(side: u8, read: impl FnOnce(Work) -> Option<bool>) {
    if READS.load(Acquire) & side == 0 {
        return;
    }
    let (work, revision) = {
        let Ok(mut b) = book() else { return };
        let Some(e) = b.next_sample(side) else {
            READS.fetch_and(!side, AcqRel);
            return;
        };
        (
            Work {
                request: e.request,
                ticket: e.ticket,
                generation: e.generation,
                stage: e.stage,
                handles: e.handles,
            },
            e.sample_revision,
        )
    };
    let value = match read(work) {
        Some(true) => YES,
        Some(false) => NO,
        None => UNKNOWN,
    };
    if let Ok(mut b) = book()
        && let Some(e) = b.entries.iter_mut().find(|e| {
            e.ticket == work.ticket && e.generation == work.generation && e.samples & side != 0
        })
    {
        e.finish_sample(side, revision, value);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn late_callbacks_cannot_spend_a_cancelled_retired_or_replaced_stage() {
        let mut e = super::super::tests::queued();
        let snapshot = Work {
            ticket: e.ticket,
            request: e.request,
            stage: e.stage,
            generation: e.generation,
            handles: e.handles,
        };
        let active = e.ticket.id;
        let forbidden = |_: &mut Entry| panic!("stale work committed");
        assert!(!snapshot.apply(&mut e, 0, forbidden));
        assert!(!snapshot.apply(&mut e, active + 1, forbidden));
        e.generation += 1;
        assert!(!snapshot.apply(&mut e, active, forbidden));
        e.generation -= 1;
        e.cancel();
        assert!(!snapshot.apply(&mut e, active, forbidden));
        let mut e = super::super::tests::queued();
        assert!(snapshot.apply(&mut e, active, |entry| assert!(entry.dispatch())));
        assert!(!snapshot.apply(&mut e, active, forbidden));
        e.cancel();
        e.event(snapshot.ticket, 437);
        assert_eq!(e.status.world_seen, 1);
        assert!(e.status.valid());
    }
}
