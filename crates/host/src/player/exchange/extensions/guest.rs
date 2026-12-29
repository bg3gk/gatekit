//! A guest publishes one fixed group. Reload replaces all its tokens and
//! journals together. A fault closes the group but leaves the declarations
//! available to validate a replacement.
use super::*;
use crate::player::{exchange::State, inapi::events::Delivery, wasm};
use consumer::Reader;
use sdk::extensions::consumer::{reject_park, resume};
use sdk::extensions::provider::{Reply, decode_reply, encode_call};
use std::sync::{Mutex, OnceLock, RwLockWriteGuard, atomic::AtomicBool};

#[cfg(test)]
pub(super) use wasm::{measure, metrics};

#[derive(Default)]
struct Group {
    closed: AtomicBool,
    events: Vec<Arc<Mutex<stream::Journal>>>,
    waits: OnceLock<&'static Delivery>,
}

impl Group {
    fn close(&self) {
        if !self.closed.swap(true, Ordering::AcqRel) {
            if let Some(delivery) = self.waits.get() {
                delivery.retire_guests();
            }
            // All journal operations, including arm, run on the session
            // owner. Workers retain feeds, never a journal guard.
            for journal in &self.events {
                if let Ok(mut log) = journal.try_lock() {
                    *log = stream::Journal::default();
                }
            }
        }
    }
}

pub(super) struct Publication {
    index: u8,
    group: Arc<Group>,
}

pub(in crate::player) struct Publications<'a> {
    state: RwLockWriteGuard<'a, State>,
    next: BTreeMap<Export, Slot<Key>>,
    handlers: BTreeMap<Export, Slot<super::super::Responder>>,
}

impl Publications<'_> {
    pub(in crate::player) fn commit(mut self) {
        close(&self.state);
        self.state.provided = self.next;
        self.state.handlers = self.handlers;
    }
}

pub(super) fn close(state: &State) {
    if let Some(old) = state
        .provided
        .values()
        .find_map(|s| s.extension()?.guest.as_ref())
    {
        old.group.close();
    }
}

/// The loader has decoded the entire bounded catalog, including its links.
/// Match the manifest, validate all examples and freeze the candidate before
/// touching any installed registration.
pub(in crate::player) fn prepare<'a>(
    ctx: &'a Context,
    code: &wasm::Guest,
    generation: u64,
) -> io::Result<Publications<'a>> {
    stage(ctx, code.schemas(), generation, code.declarations())
}

pub(super) fn stage<'a, 'b>(
    ctx: &'a Context,
    schemas: &[Schema],
    generation: u64,
    participants: impl Iterator<Item = (&'b Schema, bool)>,
) -> io::Result<Publications<'a>> {
    let invalid = || io::Error::other("Provider catalog does not match declared exports");
    let mut participants = participants.peekable();
    if schemas.is_empty() && participants.peek().is_none() {
        return Err(invalid());
    }
    let next = entries(&ctx.id, &ctx.contracts.exports, schemas, generation)?;
    let handlers = handlers(participants, generation)?;
    let state = ctx
        .registered
        .try_write()
        .map_err(|_| io::Error::other("Provider busy"))?;
    if generation == 1 {
        if !state.provided.is_empty() {
            return Err(invalid());
        }
    } else {
        compatible(&state, &next, generation - 1)?;
    }
    Ok(Publications {
        state,
        next,
        handlers,
    })
}

pub(super) fn handlers<'a>(
    participants: impl Iterator<Item = (&'a Schema, bool)>,
    generation: u64,
) -> io::Result<BTreeMap<Export, Slot<super::super::Responder>>> {
    let mut handlers = BTreeMap::new();
    for (schema, enabled) in participants {
        crate::research::inspector::extension_example(schema).map_err(io::Error::other)?;
        if enabled {
            install(
                &mut handlers,
                Registration {
                    generation,
                    token: next_id().map_err(io::Error::other)?,
                    schema: schema.clone(),
                    handler: None,
                    guest: None,
                    journal: None,
                },
                0,
            )
            .map_err(io::Error::other)?;
        }
    }
    Ok(handlers)
}

pub(super) fn entries(
    id: &str,
    exports: &[Export],
    schemas: &[Schema],
    generation: u64,
) -> io::Result<BTreeMap<Export, Slot<Key>>> {
    let invalid = || io::Error::other("Provider catalog does not match declared exports");
    if schemas.len() != exports.len() {
        return Err(invalid());
    }
    let journals: Vec<_> = schemas
        .iter()
        .map(|s| (s.phase == "event").then(|| Arc::new(Mutex::new(stream::Journal::default()))))
        .collect();
    let group = Arc::new(Group {
        events: journals.iter().flatten().cloned().collect(),
        ..Group::default()
    });
    let mut next = BTreeMap::new();
    for (index, (schema, journal)) in schemas.iter().zip(journals).enumerate() {
        if schema.operation.rsplit_once('/').map(|(id, _)| id) != Some(id)
            || !exports.contains(&contract(schema))
        {
            return Err(invalid());
        }
        crate::research::inspector::extension_example(schema).map_err(io::Error::other)?;
        let registration = Registration {
            generation,
            token: next_id().map_err(io::Error::other)?,
            schema: schema.clone(),
            handler: None,
            guest: Some(Publication {
                index: u8::try_from(index).map_err(io::Error::other)?,
                group: group.clone(),
            }),
            journal,
        };
        install(&mut next, registration, 0).map_err(io::Error::other)?;
    }
    Ok(next)
}

pub(super) fn compatible(
    state: &State,
    next: &BTreeMap<Export, Slot<Key>>,
    previous: u64,
) -> io::Result<()> {
    let invalid = || io::Error::other("Provider catalog does not match declared exports");
    if state.provided.len() != next.len() {
        return Err(invalid());
    }
    for (op, slot) in next {
        let old = state
            .provided
            .get(op)
            .and_then(Slot::extension)
            .filter(|r| r.guest.is_some() && r.generation == previous)
            .ok_or_else(invalid)?;
        if old.schema != slot.extension().ok_or_else(invalid)?.schema {
            return Err(io::Error::other(format!(
                "Provider schema changed for {}",
                op.operation
            )));
        }
    }
    Ok(())
}

enum Step {
    Request(Schema, Option<(u64, u64)>, Vec<u8>),
    Stream(Reader, Option<Vec<u8>>),
    Cancel(u64),
    Resolve(Arc<Registration>, Vec<u8>),
    Complete(Result<Vec<u8>>),
}

/// One bounded run between journal positions. If a synchronous engine
/// callback owns the store, keep the reply and never replay the peer call.
#[derive(Clone, Default)]
pub(super) struct Progress {
    reader: Option<Reader>,
    incoming: Option<Incoming>,
    steps: usize,
    sent: bool,
}

#[derive(Clone)]
enum Incoming {
    Notification,
    Reply(Result<Vec<u8>>),
    RejectedPark(Error),
}

impl Progress {
    pub(super) fn waiting(reader: Reader) -> Self {
        Self {
            reader: Some(reader),
            incoming: Some(Incoming::Notification),
            ..Self::default()
        }
    }

    fn advance(&mut self, invocation: &Invocation) -> Result<Vec<u8>> {
        #[cfg(test)]
        measure(|m| m.wakes += 1);
        let result = self
            .reader
            .as_mut()
            .ok_or(Error::Invalid)?
            .advance(invocation);
        if result.is_err() {
            self.reader = None;
        }
        result
    }
}

impl Publication {
    pub(super) fn available(&self) -> bool {
        !self.group.closed.load(Ordering::Acquire)
    }

    pub(super) fn execute(&self, invocation: &Invocation, input: &[u8]) -> Result<Vec<u8>> {
        let mut progress = Progress::default();
        let result = self.run(invocation, Some(input), &mut progress);
        // Even a well-formed rejection may follow an accepted peer action.
        if progress.sent && result.is_err() {
            return Err(Error::OutcomeUnknown);
        }
        result
    }

    pub(super) fn resume(&self, invocation: &Invocation, progress: &mut Progress) -> bool {
        let result = self.run(invocation, None, progress);
        if result == Err(Error::Busy) && progress.incoming.is_some() {
            return false;
        }
        // The start receipt has already been returned. Any peer action
        // committed before a failed continuation must be reconciled by key.
        if progress.sent && result.is_err() {
            crate::player::message(
                &invocation
                    .provider
                    .package()
                    .expect("package listener")
                    .home,
                &format!(
                    "{} listener {}: peer action outcome unknown",
                    invocation.operation.schema.operation, invocation.call.id
                ),
            );
            #[cfg(test)]
            measure(|m| m.unknown += 1);
        }
        true
    }

    fn run(
        &self,
        invocation: &Invocation,
        input: Option<&[u8]>,
        progress: &mut Progress,
    ) -> Result<Vec<u8>> {
        let call = &invocation.call;
        let detached = input.is_none();
        let target = if detached {
            None
        } else {
            wasm::controlled(call.world)
        };
        let mut decision = None;
        let mut local = None;
        loop {
            invocation.current()?;
            if decision.is_some() && wasm::controlled(call.world) != target {
                return Err(Error::Stale);
            }
            let step = {
                let mut guard = match local.take() {
                    Some(guard) => {
                        #[cfg(test)]
                        measure(|m| m.local_reentries += 1);
                        guard
                    }
                    None => invocation
                        .provider
                        .guest()
                        .try_lock()
                        .map_err(|_| Error::Busy)?,
                };
                let guest = guard.as_mut().ok_or(Error::Unavailable)?;
                let request = match progress.incoming.take() {
                    Some(incoming) => {
                        // Read the notified position only after admission.
                        // Its source may have retired while the store was busy.
                        #[cfg(test)]
                        measure(|m| m.continuations += 1);
                        match incoming {
                            Incoming::Notification => {
                                resume(self.index, call, progress.advance(invocation))
                            }
                            Incoming::Reply(data) => resume(self.index, call, data),
                            Incoming::RejectedPark(error) => reject_park(self.index, call, error),
                        }
                        .ok_or(Error::Invalid)?
                    }
                    None => encode_call(
                        self.index,
                        call,
                        target,
                        input.ok_or(Error::Invalid)?,
                        decision.as_ref(),
                    )
                    .ok_or(Error::Invalid)?,
                };
                let reply = guest.provider_call(&request);
                let result = reply
                    .as_deref()
                    .map_err(|_| Error::Unavailable)
                    .and_then(|bytes| {
                        self.finish(invocation, guest.schemas(), bytes, progress.steps, detached)
                    });
                // Cancel removes a parked future in Host and guest. A failed
                // first arm must return the future to synchronous ownership.
                // Keep the store through both local handoffs. The queue and
                // journal guards have gone before the next Wasmi entry.
                match &result {
                    Ok(Step::Cancel(_)) => local = Some(guard),
                    Ok(Step::Stream(reader, _)) if !reader.opening() => local = Some(guard),
                    _ => drop(guard),
                }
                // Guest memory may have been mutated before a trap or
                // malformed return. Close every entry before reporting.
                result.inspect_err(|error| {
                    self.group.close();
                    let Ok(owner) = invocation.provider.package() else {
                        if let Ok(mut store) = invocation.provider.guest().try_lock() {
                            *store = None;
                        }
                        crate::player::developer::wake_tasks();
                        return;
                    };
                    owner.services.revision.fetch_add(1, Ordering::AcqRel);
                    let reason = match reply {
                        Err(detail) => detail.to_string(),
                        Ok(_) => format!("reply or publication failed ({error:?})"),
                    };
                    crate::player::message(
                        &owner.home,
                        &format!(
                            "{} generation {} disabled provider after guest fault: {reason}",
                            invocation.operation.schema.operation, invocation.operation.generation
                        ),
                    );
                })?
            };
            // No registry or guest lock crosses into another package.
            let first_park =
                !detached && matches!(&step, Step::Stream(reader, _) if !reader.opening());
            let result = match step {
                Step::Complete(result) => return result,
                Step::Request(schema, handle, payload) => {
                    let action = handle.is_some() && schema.phase == "action";
                    let result = super::consumer::dispatch(invocation, schema, handle, &payload);
                    progress.sent |=
                        action && (result.is_ok() || matches!(result, Err(Error::OutcomeUnknown)));
                    result
                }
                Step::Stream(mut cursor, _) if cursor.opening() => {
                    let result = cursor.open(invocation);
                    progress.reader = result.is_ok().then_some(cursor);
                    result
                }
                Step::Stream(cursor, output) => {
                    if progress.reader.as_ref() != Some(&cursor) {
                        Err(Error::Invalid)
                    } else {
                        self.group.waits.get_or_init(|| &invocation.session.waits);
                        match cursor.park(invocation) {
                            Ok(()) => return Ok(output.unwrap_or_default()),
                            Err(error) => Err(error),
                        }
                    }
                }
                Step::Cancel(id) if id == call.id => Err(Error::Busy),
                Step::Cancel(id) => invocation
                    .session
                    .waits
                    .cancel_guest(
                        &invocation.provider.package()?.id,
                        invocation.operation.generation,
                        id,
                    )
                    .map(|()| Vec::new()),
                Step::Resolve(point, snapshot) => {
                    decision = Some(transform::resolve(
                        invocation,
                        &point.schema,
                        point.token,
                        &snapshot,
                    )?);
                    continue;
                }
            };
            progress.steps += 1;
            progress.incoming = Some(match result {
                Err(error) if first_park => Incoming::RejectedPark(error),
                other => Incoming::Reply(other),
            });
        }
    }

    fn finish(
        &self,
        invocation: &Invocation,
        schemas: &[Schema],
        bytes: &[u8],
        steps: usize,
        detached: bool,
    ) -> Result<Step> {
        let reply = decode_reply(schemas, self.index, bytes).ok_or(Error::Invalid)?;
        match &reply {
            Reply::Request(_) | Reply::Stream(_) | Reply::Cancel(_) => {
                if steps >= 16 {
                    return Err(Error::Capacity);
                }
                if invocation.point.get().is_some() {
                    return Err(Error::Invalid);
                }
            }
            Reply::Resolve { .. } if steps != 0 || detached => return Err(Error::Invalid),
            _ => (),
        }
        let linked = |index: u8| {
            let schema = schemas.get(index as usize).ok_or(Error::Invalid)?;
            let slot = invocation.provider.lookup(schema)?;
            if !slot
                .guest
                .as_ref()
                .is_some_and(|p| p.index == index && Arc::ptr_eq(&self.group, &p.group))
            {
                return Err(Error::Stale);
            }
            Ok(slot)
        };
        invocation.current()?;
        match reply {
            Reply::Stream(request) => {
                if request.after != stream::OPEN && request.output.is_some() == detached {
                    return Err(Error::Invalid);
                }
                let output = request.output.map(<[u8]>::to_vec);
                Ok(Step::Stream(Reader::new(request), output))
            }
            Reply::Cancel(id) => Ok(Step::Cancel(id)),
            Reply::Request(request) => Ok(Step::Request(
                request.schema,
                request.handle,
                request.input.to_vec(),
            )),
            Reply::Rejected(error) => Ok(Step::Complete(Err(error))),
            Reply::Resolve { index, input } => {
                if invocation.point.get().is_some() {
                    return Err(Error::Invalid);
                }
                Ok(Step::Resolve(linked(index)?, input.to_vec()))
            }
            Reply::Done { output, event } => {
                let output = output.to_vec();
                if let Some((index, payload)) = event {
                    let source = linked(index)?;
                    stream::emit(invocation, &source.schema, source.token, payload)?;
                }
                Ok(Step::Complete(Ok(output)))
            }
        }
    }
}
