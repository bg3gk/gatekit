//! Package services. Synchronous fit accepts isolated guests and explicitly
//! declared stateless native responders.
pub(super) mod extensions;
mod fit;
#[cfg(test)]
mod native_fit;
use super::{CALL, Context, Event, context, input, message, sdk};
pub(super) use fit::FitBatch;
use gatekit_packages::contracts::{Export, Report, Status};
use sdk::exchange::*;
use std::{collections::BTreeMap, ffi::c_void, io, sync::atomic::Ordering};

// Replacement preserves the selected exports and import identities.
// An optional listener may register while a service is unavailable, but a
// failed initializer must never implicitly select another provider.
#[derive(Default)]
pub(super) struct Routes(BTreeMap<Export, String>);

impl Routes {
    pub(super) fn resolve(report: &Report) -> Self {
        Self(
            report
                .links
                .iter()
                .filter(|link| link.status == Status::Available)
                .filter_map(|link| Some((link.import.contract(), link.provider.clone()?)))
                .collect(),
        )
    }

    pub(super) fn allows(&self, provider: &str, op: &Export) -> bool {
        self.0.get(op).is_some_and(|owner| owner == provider)
    }
}

#[derive(Clone, PartialEq, Eq)]
struct Key {
    op: Export,
    phase: String,
    request: usize,
    response: usize,
}

struct Batch {
    key: Key,
    ticket: u64,
    bytes: Vec<u8>,
}

#[derive(Default)]
pub(super) struct State {
    provided: BTreeMap<Export, Slot<Key>>,
    handlers: BTreeMap<Export, Slot<Responder>>,
    pending: Vec<Batch>,
    resolved: Option<Batch>,
    sequence: u64,
}

// One slot per contract and direction, including dynamically addressable
// operations. They cannot shadow or replace a batch service.
enum Slot<T> {
    Batch(T),
    Extension(std::sync::Arc<extensions::Registration>),
}

impl<T> Slot<T> {
    fn batch(&self) -> Option<&T> {
        match self {
            Self::Batch(value) => Some(value),
            Self::Extension(_) => None,
        }
    }
}

struct Responder {
    direct: bool,
    contract: Key,
    installed: Handler,
    active: std::sync::Arc<Handler>,
}

impl Key {
    fn matches(&self, unit: &Unit<'_>) -> bool {
        self.op.operation == unit.operation
            && self.op.generation == unit.generation
            && self.phase == unit.phase
            && self.request == unit.request
            && self.response == unit.response
    }
}

// Each activation freezes its registration keys. Staging must never acquire
// the registry lock, since delivery cannot wait for a worker to release it.
pub(super) struct Responders(Box<[Key]>);

impl Responders {
    pub(super) fn check_unit(&self, unit: &Unit<'_>) -> io::Result<Export> {
        self.0
            .iter()
            .find(|key| key.matches(unit))
            .map(|key| key.op.clone())
            .ok_or_else(|| io::Error::other("No matching native responder registered"))
    }
}

impl State {
    pub(super) fn replace(&mut self, operation: &Export, next: Option<Handler>) -> io::Result<()> {
        let Some(Slot::Batch(responder)) = self.handlers.get_mut(operation) else {
            return Err(io::Error::other("Responder no longer registered"));
        };
        // Admission clones the slot while holding this same registry lock.
        // A callback cannot retire itself until its final invocation returns.
        let slot = std::sync::Arc::get_mut(&mut responder.active)
            .ok_or_else(|| io::Error::other("Native responder still executing"))?;
        *slot = next.unwrap_or(responder.installed);
        Ok(())
    }
}

pub(super) fn verify(ctx: &Context) -> io::Result<()> {
    let mut state = ctx
        .registered
        .write()
        .map_err(|_| io::Error::other("Service registry unavailable"))?;
    for export in &ctx.contracts.exports {
        if !state.provided.contains_key(export) {
            return Err(io::Error::other(format!(
                "Provider did not register {} v{}",
                export.operation, export.generation
            )));
        }
    }
    if state.handlers.values().any(|slot| slot.batch().is_some()) {
        if state
            .handlers
            .values()
            .filter_map(Slot::batch)
            .any(|r| r.contract.phase == "fit")
        {
            let entry = ctx
                .release
                .manifest
                .entry
                .as_ref()
                .ok_or_else(|| io::Error::other("Missing native fit entry"))?;
            let file = gatekit_session::packages::source::regular(&ctx.root.join(entry))?;
            let (_, section) = gatekit_packages::responder_image(file, true)?;
            let declarations = units(&section).map_err(io::Error::other)?;
            for responder in state
                .handlers
                .values_mut()
                .filter_map(|slot| match slot {
                    Slot::Batch(value) => Some(value),
                    Slot::Extension(_) => None,
                })
                .filter(|r| r.contract.phase == "fit")
            {
                if !declarations
                    .iter()
                    .any(|unit| responder.contract.matches(unit))
                {
                    return Err(io::Error::other(
                        "Native fit requires a stateless responder declaration",
                    ));
                }
                responder.direct = true;
            }
        }
        let keys = state
            .handlers
            .values()
            .filter_map(Slot::batch)
            .map(|r| r.contract.clone())
            .collect();
        ctx.release
            .responders
            .set(Responders(keys))
            .map_err(|_| io::Error::other("Responder registration already finalized"))?;
    }
    Ok(())
}

unsafe fn description(op: *const Operation) -> Option<Key> {
    if op.is_null() || unsafe { (*op).size } < size_of::<Operation>() as u32 {
        return None;
    }
    let op = unsafe { &*op };
    let name = unsafe { input(op.name, op.name_len) }?;
    let phase = unsafe { input(op.phase, op.phase_len as usize) }?;
    if name.is_empty()
        || phase.is_empty()
        || op.generation == 0
        || op.reserved != 0
        || !(1..=LIMIT).contains(&(op.request_stride as usize))
        || !(1..=LIMIT).contains(&(op.response_stride as usize))
    {
        return None;
    }
    Some(Key {
        op: Export {
            operation: name.to_owned(),
            generation: op.generation,
        },
        phase: phase.to_owned(),
        request: op.request_stride as usize,
        response: op.response_stride as usize,
    })
}

const EVENTS: &[(u32, &str)] = &[
    (sdk::READY, "ready"),
    (sdk::WORLD_ENTER, "world_enter"),
    (sdk::WORLD_LEAVE, "world_leave"),
    (sdk::KEY_DOWN, "key_down"),
    (sdk::BEFORE_SAVE, "before_save"),
    (sdk::AFTER_SAVE, "after_save"),
    (sdk::CATALOG_CHANGED, "catalog_changed"),
];

fn phase(kind: u32) -> Option<&'static str> {
    EVENTS
        .iter()
        .find_map(|&(event, name)| (kind == event).then_some(name))
}

/// # Safety
/// Operation fields and the two non-overlapping, caller-owned slices must
/// remain valid for this call. The callback remains valid through shutdown.
pub(super) unsafe extern "C" fn exchange(
    raw: *mut c_void,
    action: u32,
    op: *const Operation,
    handler: Option<Handler>,
    ticket: u64,
    src: *const u8,
    n: usize,
    dst: *mut u8,
    m: usize,
) -> usize {
    let run = || -> Option<usize> {
        let ctx = unsafe { context(raw) }?;
        if extensions::accepts(action) {
            return unsafe {
                extensions::exchange(ctx, action, op, handler, ticket, src, n, dst, m)
            };
        }
        let key = unsafe { description(op) }?;
        let ui = key.op.operation == sdk::ui::observe::OPERATION;
        if ui
            && (ctx.bindings.is_none()
                || key.op.generation != sdk::ui::observe::GENERATION
                || key.phase != sdk::ui::observe::PHASE
                || key.request != sdk::ui::observe::Control::SIZE
                || key.response != sdk::ui::observe::Queued::SIZE)
        {
            return None;
        }
        let (owner, event, _) = CALL.get();
        let current = std::ptr::eq(ctx, owner);
        if n > LIMIT || m > LIMIT {
            return None;
        }
        let mut state = ctx.registered.try_write().ok()?;
        match action {
            PROVIDE | RESPOND if current && event == 0 => {
                if action == PROVIDE {
                    if (requires_engine_provider(&key.op.operation) && ctx.bindings.is_none())
                        || !ctx.contracts.exports.contains(&key.op)
                        || state.provided.contains_key(&key.op)
                    {
                        return None;
                    }
                    state.provided.insert(key.op.clone(), Slot::Batch(key));
                } else {
                    if !ctx.contracts.imports.iter().any(|i| i.contract() == key.op)
                        || state.handlers.contains_key(&key.op)
                    {
                        return None;
                    }
                    let installed = handler?;
                    state.handlers.insert(
                        key.op.clone(),
                        Slot::Batch(Responder {
                            direct: false,
                            contract: key,
                            installed,
                            active: std::sync::Arc::new(installed),
                        }),
                    );
                }
                return Some(0);
            }
            RESULTS if current && event == sdk::RESOLVED => {
                let batch = state
                    .resolved
                    .as_ref()
                    .filter(|v| v.ticket == ticket && v.key == key)?;
                if m == 0 {
                    return Some(batch.bytes.len());
                }
                return unsafe { copy(&batch.bytes, dst, m) };
            }
            _ => {}
        }
        if state.provided.get(&key.op).and_then(Slot::batch) != Some(&key) {
            return None;
        }
        if action == REVISION {
            if ui {
                return (ctx.capabilities & sdk::CAN_RESEARCH != 0)
                    .then(|| super::developer::sample().unwrap_or(0) as usize);
            }
            return Some(ctx.services.revision.load(Ordering::Acquire) as usize);
        }
        if src.is_null()
            || n == 0
            || !n.is_multiple_of(key.request)
            || n / key.request * key.response > LIMIT
        {
            return None;
        }
        let bytes = unsafe { std::slice::from_raw_parts(src, n) };
        match action {
            SUBMIT if current && phase(event) == Some(&key.phase) && state.pending.len() < 16 => {
                state.sequence = state.sequence.checked_add(1)?;
                let ticket = state.sequence;
                state.pending.push(Batch {
                    key,
                    ticket,
                    bytes: bytes.to_vec(),
                });
                Some(ticket as usize)
            }
            TRANSFORM if owner.is_null() && ui && ctx.capabilities & sdk::CAN_RESEARCH != 0 => {
                let count = n / key.request;
                if count > sdk::ui::LIMIT || m < count * key.response || dst.is_null() {
                    return None;
                }
                drop(state);
                let accepted = super::developer::shared(ctx, bytes)?.into();
                let out = unsafe { std::slice::from_raw_parts_mut(dst, count * key.response) };
                for ack in out.chunks_exact_mut(key.response) {
                    sdk::ui::observe::Queued { accepted }.encode(ack)?;
                }
                Some(out.len())
            }
            TRANSFORM if owner.is_null() && key.phase == "visibility" => {
                if !state.provided.contains_key(&Export {
                    operation: sdk::visibility::OPERATION.into(),
                    generation: sdk::visibility::GENERATION,
                }) {
                    return None;
                }
                drop(state);
                let _generation = ctx.services.code.try_read().ok()?;
                let out = match key.op.operation.as_str() {
                    sdk::equipment::receipt::OPERATION => confirm(ctx, &key, bytes)?,
                    sdk::equipment::withdraw::OPERATION => withdraw(ctx, &key, bytes)?,
                    _ => super::equipment::resolve(ctx, &key.op, key.request, key.response, bytes)?,
                };
                unsafe { copy(&out, dst, m) }
            }
            TRANSFORM if owner.is_null() && key.phase == "fit" => {
                drop(state);
                let _generation = ctx.services.code.try_read().ok()?;
                let endpoints = ctx.services.endpoints.get()?;
                let mut trace = (ctx.capabilities & sdk::CAN_RESEARCH != 0)
                    .then(super::developer::begin_fit)
                    .flatten()
                    .map(|publish| {
                        (
                            publish,
                            fit::Handlers::new(ctx.services.revision.load(Ordering::Acquire)),
                        )
                    });
                let delivery = Delivery::Fit(trace.as_mut().map(|(_, handlers)| handlers));
                let out = dispatch(ctx, endpoints, &key, bytes, delivery)?;
                let written = unsafe { copy(&out, dst, m) }?;
                if let Some((publish, handlers)) = trace
                    && let Some(batch) = handlers.finish(
                        ctx.services.revision.load(Ordering::Acquire),
                        &ctx.id,
                        ctx.generation(),
                        key,
                        bytes,
                        out,
                    )
                {
                    publish(batch);
                }
                Some(written)
            }
            _ => None,
        }
    };
    run().unwrap_or(sdk::UNAVAILABLE)
}

fn withdraw(provider: &Context, key: &Key, bytes: &[u8]) -> Option<Vec<u8>> {
    use sdk::equipment::withdraw::{Acknowledgement, GENERATION, Withdrawal};
    if key.op.generation != GENERATION
        || key.request != Withdrawal::SIZE
        || key.response != Acknowledgement::SIZE
        || bytes.len() / key.request > 256
    {
        return None;
    }
    let rows = bytes
        .chunks_exact(key.request)
        .map(Withdrawal::decode)
        .collect::<Option<Vec<_>>>()?;
    if rows
        .iter()
        .any(|r| r.slot >= 4 || [r.world, r.subject, r.item, r.generation].contains(&0))
    {
        return None;
    }
    let accepted = super::equipment::withdraw(provider, &rows).into();
    let mut out = vec![0; key.response * rows.len()];
    for chunk in out.chunks_exact_mut(key.response) {
        Acknowledgement { accepted }.encode(chunk)?;
    }
    Some(out)
}

fn confirm(provider: &Context, key: &Key, bytes: &[u8]) -> Option<Vec<u8>> {
    use sdk::equipment::receipt::{Confirmation, GENERATION, Outcome};
    if key.op.generation != GENERATION
        || provider.bindings.is_none()
        || key.request != Outcome::SIZE
        || key.response != Confirmation::SIZE
        || bytes.len() / key.request > 256
    {
        return None;
    }
    let rows = bytes
        .chunks_exact(key.request)
        .map(Outcome::decode)
        .collect::<Option<Vec<_>>>()?;
    if rows
        .iter()
        .any(|row| row.receipt == 0 || row.applied > 2 || row.observed > 2)
    {
        return None;
    }
    let state = |n| (n != 0).then_some(n == 2);
    let mut out = vec![0; key.response * rows.len()];
    for (row, chunk) in rows.iter().zip(out.chunks_exact_mut(key.response)) {
        let accepted = super::equipment::acknowledge(
            provider,
            row.receipt,
            state(row.applied),
            state(row.observed),
        );
        Confirmation {
            accepted: accepted.into(),
        }
        .encode(chunk)?;
    }
    Some(out)
}

unsafe fn copy(bytes: &[u8], dst: *mut u8, size: usize) -> Option<usize> {
    if bytes.len() > size || dst.is_null() {
        return None;
    }
    unsafe {
        std::ptr::copy_nonoverlapping(bytes.as_ptr(), dst, bytes.len());
    }
    Some(bytes.len())
}

enum Delivery<'a> {
    Queued,
    Fit(Option<&'a mut fit::Handlers>),
}

fn dispatch(
    provider: &Context,
    endpoints: &[&Context],
    key: &Key,
    bytes: &[u8],
    mut delivery: Delivery<'_>,
) -> Option<Vec<u8>> {
    if !provider.services.routes.allows(&provider.id, &key.op) {
        return Some(Vec::new());
    }
    let size = bytes.len() / key.request * key.response;
    let mut output = Vec::new();
    for &consumer in endpoints {
        if !consumer.active.load(Ordering::Acquire)
            || !std::sync::Arc::ptr_eq(&consumer.services, &provider.services)
            || !consumer
                .contracts
                .imports
                .iter()
                .any(|v| v.operation == key.op.operation && v.generation == key.op.generation)
        {
            continue;
        }
        let mut guest = consumer.guest.try_lock().ok()?;
        if let Some(module) = guest.as_mut() {
            match module.apply(&key.op, bytes, size) {
                Ok(Some(response)) => {
                    if response.len() + output.len() > LIMIT {
                        return None;
                    }
                    if let Delivery::Fit(Some(handlers)) = &mut delivery {
                        handlers.record(&consumer.id, consumer.generation());
                    }
                    output.extend_from_slice(&response);
                }
                Ok(None) => {}
                Err(error) => {
                    drop(guest);
                    consumer.services.revision.fetch_add(1, Ordering::AcqRel);
                    message(
                        &consumer.home,
                        &format!(
                            "{} v{} generation {} disabled after guest fault: {error}",
                            key.op.operation,
                            key.op.generation,
                            consumer.generation()
                        ),
                    );
                }
            }
            continue;
        }
        drop(guest);
        let handler = consumer
            .registered
            .try_read()
            .ok()?
            .handlers
            .get(&key.op)
            .and_then(Slot::batch)
            .filter(|r| &r.contract == key)
            .filter(|r| matches!(delivery, Delivery::Queued) || r.direct)
            .map(|r| r.active.clone());
        let Some(handler) = handler else {
            continue;
        };
        let start = output.len();
        if start + size > LIMIT {
            return None;
        }
        output.resize(start + size, 0);
        let code = consumer.call(sdk::RESOLVED, 0, || unsafe {
            handler(
                bytes.as_ptr(),
                bytes.len(),
                output[start..].as_mut_ptr(),
                size,
            )
        });
        if code != 0 {
            output.truncate(start);
            if matches!(delivery, Delivery::Queued) {
                message(
                    &consumer.home,
                    &format!("{} rejected batch ({code})", key.op.operation),
                );
            }
        } else if let Delivery::Fit(Some(handlers)) = &mut delivery {
            handlers.record(&consumer.id, consumer.generation());
        }
    }
    Some(output)
}

pub(super) fn drain(plugins: &[&Context], generation: u64) {
    for &provider in plugins {
        let Ok(mut state) = provider.registered.write() else {
            continue;
        };
        let pending = std::mem::take(&mut state.pending);
        drop(state);
        for mut batch in pending {
            if !provider.active.load(Ordering::Acquire) {
                break;
            }
            let ticket = batch.ticket;
            let result = dispatch(
                provider,
                plugins,
                &batch.key,
                &batch.bytes,
                Delivery::Queued,
            );
            if let Ok(mut state) = provider.registered.write() {
                state.resolved = result.map(|bytes| {
                    batch.bytes = bytes;
                    batch
                });
            }
            provider.deliver(&Event {
                size: size_of::<Event>() as u32,
                kind: sdk::RESOLVED,
                generation,
                value: ticket,
            });
            if let Ok(mut state) = provider.registered.write() {
                state.resolved = None;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use gatekit_packages::contracts::{Candidate, Import, Requirements, inspect};

    #[test]
    fn an_admitted_call_holds_its_responder_until_return() {
        unsafe extern "C" fn installed(_: *const u8, _: usize, _: *mut u8, _: usize) -> i32 {
            0
        }
        unsafe extern "C" fn candidate(_: *const u8, _: usize, _: *mut u8, _: usize) -> i32 {
            1
        }
        let op = Export {
            operation: "gatekit/actor.sample".into(),
            generation: 1,
        };
        let mut state = State::default();
        state.handlers.insert(
            op.clone(),
            Slot::Batch(Responder {
                direct: false,
                contract: Key {
                    op: op.clone(),
                    phase: "ready".into(),
                    request: 1,
                    response: 1,
                },
                installed,
                active: std::sync::Arc::new(installed),
            }),
        );
        let admitted = state.handlers[&op].batch().unwrap().active.clone();
        assert!(state.replace(&op, Some(candidate)).is_err());
        assert!(std::ptr::fn_addr_eq(*admitted, installed as Handler));
        drop(admitted);
        state.replace(&op, Some(candidate)).unwrap();
        assert!(std::ptr::fn_addr_eq(
            *state.handlers[&op].batch().unwrap().active,
            candidate as Handler
        ));
    }

    #[test]
    fn only_one_provider_can_deliver_to_any_number_of_compatible_consumers() {
        let operation = "gatekit/actor.sample";
        let service = |generation| Export {
            operation: operation.to_owned(),
            generation,
        };
        let provider = Requirements {
            exports: vec![service(1)],
            imports: Vec::new(),
        };
        let independent = Requirements {
            exports: vec![service(2)],
            imports: Vec::new(),
        };
        let listener = |optional| Requirements {
            imports: vec![
                Import {
                    operation: operation.into(),
                    generation: 1,
                    optional,
                    feature: "Actor".into(),
                    source: None,
                },
                Import {
                    operation: operation.into(),
                    generation: 2,
                    optional: false,
                    feature: "Independent".into(),
                    source: None,
                },
            ],
            exports: Vec::new(),
        };
        let optional = listener(true);
        let required = listener(false);
        let mut selected = vec![
            Candidate::new("sample/a", "1", &provider),
            Candidate::new("sample/b", "1", &provider),
            Candidate::new("sample/c", "1", &independent),
            Candidate::new("sample/hud", "1", &optional),
            Candidate::new("sample/gear", "1", &required),
        ];
        let ambiguous = inspect(&selected);
        let routes = Routes::resolve(&ambiguous);
        assert!(!routes.allows("sample/a", &service(1)));
        assert!(!routes.allows("sample/b", &service(1)));
        assert!(routes.allows("sample/c", &service(2)));
        assert!(ambiguous.blocked.contains_key("sample/gear"));
        assert!(!ambiguous.blocked.contains_key("sample/hud"));
        selected[0].probe_failed(&service(1), "unavailable");
        let resolved = inspect(&selected);
        let routes = Routes::resolve(&resolved);
        assert!(!routes.allows("sample/a", &service(1)));
        assert!(routes.allows("sample/b", &service(1)));
        assert!(!routes.allows("sample/b", &service(2)));
        assert!(resolved.blocked.is_empty());
        assert_eq!(
            resolved
                .links
                .iter()
                .filter(|link| link.provider.as_deref() == Some("sample/b"))
                .count(),
            2
        );
        selected[1].probe_failed(&service(1), "unavailable");
        let rejected = inspect(&selected);
        let routes = Routes::resolve(&rejected);
        assert!(!routes.allows("sample/a", &service(1)));
        assert!(!routes.allows("sample/b", &service(1)));
        assert!(routes.allows("sample/c", &service(2)));
        assert!(rejected.blocked.contains_key("sample/gear"));
        assert!(!rejected.blocked.contains_key("sample/hud"));
    }
}
