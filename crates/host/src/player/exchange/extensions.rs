//! Addressable operations share the package service slots. Admission
//! runs on the event owner inside Session::transition. Registration changes
//! never free active code. Each invocation retains its registration snapshot.
mod consumer;
mod guest;
mod script;
mod stream;
#[cfg(test)]
mod tests;
mod transform;
pub(in crate::player) use consumer::Continuation;
pub(in crate::player) use guest::{Publications, prepare};
use script::Endpoint;
pub(in crate::player) use script::{
    ScriptCandidate, Scripts, activate_script, cancel_script, script_status,
};
pub(crate) use stream::{ExtensionFeed, ExtensionSample, stream_extension};
pub(in crate::player) use stream::{arm_native, retire_world, section_page, summary_sections};
pub(in crate::player) use transform::decide;

use super::{CALL, Context, Export, Handler, Key, LIMIT, Operation, Slot, description, sdk};
use crate::player::{LIVE, storage::Session};
use sdk::{extensions::*, inapi::Error};
use std::{
    cell::{Cell, OnceCell, RefCell},
    collections::BTreeMap,
    hash::{BuildHasher, RandomState},
    io,
    rc::Rc,
    sync::{
        Arc, LazyLock,
        atomic::{AtomicU64, Ordering},
    },
};

type Result<T> = std::result::Result<T, Error>;

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Extension {
    pub script: Option<gatekit_session::inspector::tasks::Key>,
    pub token: u64,
    pub world: u64,
    pub schema: Schema,
}

pub(super) struct Registration {
    generation: u64,
    token: u64,
    schema: Schema,
    handler: Option<Handler>,
    guest: Option<guest::Publication>,
    journal: Option<Arc<std::sync::Mutex<stream::Journal>>>,
}

impl<T> Slot<T> {
    fn extension(&self) -> Option<&Arc<Registration>> {
        match self {
            Self::Extension(registration) => Some(registration),
            Self::Batch(_) => None,
        }
    }
}

impl Registration {
    fn available(&self, ctx: &Context) -> bool {
        ctx.active.load(Ordering::Acquire) && self.current(ctx.generation())
    }

    fn current(&self, generation: u64) -> bool {
        generation == self.generation
            && self
                .guest
                .as_ref()
                .is_none_or(guest::Publication::available)
    }
}

// A handle is not authority. Also verify the caller, live owner, operation
// and world. Randomize the start so handles do not repeat on every launch.
fn next_id() -> Result<u64> {
    static NEXT: LazyLock<AtomicU64> =
        LazyLock::new(|| AtomicU64::new(RandomState::new().hash_one(std::process::id()) >> 1));
    NEXT.try_update(Ordering::Relaxed, Ordering::Relaxed, |n| n.checked_add(1))
        .map(|n| n + 1)
        .map_err(|_| Error::Capacity)
}

fn live(ctx: &Context, generation: u64) -> bool {
    ctx.active.load(Ordering::Acquire) && ctx.generation() == generation
}

fn contract(schema: &Schema) -> Export {
    Export {
        operation: schema.operation.clone(),
        generation: schema.generation,
    }
}

fn endpoints(session: &Session, world: u64) -> Result<impl Iterator<Item = Endpoint> + '_> {
    Ok(session
        .extension_endpoints()
        .iter()
        .copied()
        .map(Endpoint::Package)
        .chain(session.scripts.endpoints(world)?))
}

fn catalog(session: &Session) -> Result<Vec<Extension>> {
    let world = session.extension_world();
    let mut rows = Vec::new();
    for endpoint in endpoints(session, world)? {
        endpoint.inspect(|state, generation| {
            let mut slots = state
                .provided
                .values()
                .filter_map(Slot::extension)
                .peekable();
            // A Wasm owner publishes exactly one group. A trap can retire it
            // concurrently with discovery. Sample once so even a racing reader
            // sees the entire old group or none of it.
            if generation == 0
                || slots
                    .peek()
                    .and_then(|r| r.guest.as_ref())
                    .is_some_and(|p| !p.available())
            {
                return Ok(());
            }
            for slot in slots {
                if slot.generation == generation {
                    rows.push(Extension {
                        script: endpoint.script_key(),
                        world,
                        token: slot.token,
                        schema: slot.schema.clone(),
                    });
                }
            }
            Ok(())
        })?;
    }
    Ok(rows)
}

pub(crate) fn extensions() -> std::result::Result<Vec<Extension>, String> {
    let session = LIVE.get().ok_or_else(|| Error::Unavailable.to_string())?;
    catalog(session).map_err(|e| e.to_string())
}

fn lookup(session: &Session, schema: &Schema) -> Result<(Endpoint, Arc<Registration>)> {
    let (id, _) = schema.operation.rsplit_once('/').ok_or(Error::Invalid)?;
    let endpoint = if let Some(&ctx) = session
        .extension_endpoints()
        .iter()
        .find(|ctx| ctx.id == id)
    {
        Endpoint::Package(ctx)
    } else {
        session
            .scripts
            .endpoints(session.extension_world())?
            .into_iter()
            .find(|s| s.id() == id)
            .ok_or(Error::Unavailable)?
    };
    let registration = endpoint.lookup(schema)?;
    Ok((endpoint, registration))
}

fn install<T>(
    slots: &mut BTreeMap<Export, Slot<T>>,
    registration: Registration,
    expected: u64,
) -> Result<u64> {
    stream::validate_section(&registration.schema)?;
    let key = contract(&registration.schema);
    match (slots.get(&key), expected) {
        (None, 0) => {}
        (Some(_), 0) => return Err(Error::Conflict),
        (Some(Slot::Extension(old)), token) if old.token == token => {
            if old.schema != registration.schema {
                return Err(Error::Invalid);
            }
        }
        _ => return Err(Error::Stale),
    }
    let token = registration.token;
    slots.insert(key, Slot::Extension(Arc::new(registration)));
    Ok(token)
}

fn register(
    ctx: &Context,
    session: Option<&Session>,
    publish: bool,
    schema: Schema,
    handler: Option<Handler>,
    expected: u64,
) -> Result<u64> {
    let key = contract(&schema);
    let transform = schema.phase == "transform";
    if publish {
        if !ctx.contracts.exports.contains(&key)
            || schema.operation.rsplit_once('/').map(|(id, _)| id) != Some(ctx.id.as_str())
            || (transform || schema.phase == "event") != handler.is_none()
            || (expected != 0 && schema.phase != "event")
        {
            return Err(Error::Invalid);
        }
    } else {
        if !transform
            || handler.is_none()
            || !ctx
                .contracts
                .imports
                .iter()
                .any(|import| import.contract() == key)
        {
            return Err(Error::Invalid);
        }
        // Initializers run before the endpoints are published. Their
        // declarations are checked against the provider at dispatch too.
        if let Some(session) = session {
            lookup(session, &schema)?;
        }
    }
    crate::research::inspector::extension_example(&schema).map_err(|_| Error::Invalid)?;
    let registration = Registration {
        guest: None,
        journal: (schema.phase == "event").then(Default::default),
        generation: ctx.generation(),
        token: next_id()?,
        schema,
        handler,
    };
    let mut state = ctx.registered.try_write().map_err(|_| Error::Busy)?;
    if publish {
        if let Some(query) = &registration.schema.query {
            let linked = state
                .provided
                .get(&contract(query))
                .and_then(Slot::extension)
                .ok_or(Error::Unavailable)?;
            if &linked.schema != query.as_ref() || linked.generation != registration.generation {
                return Err(Error::Invalid);
            }
        }
        install(&mut state.provided, registration, expected)
    } else {
        install(&mut state.handlers, registration, expected)
    }
}

fn retire<T>(slots: &mut BTreeMap<Export, Slot<T>>, token: u64) -> bool {
    let before = slots.len();
    slots.retain(|_, s| s.extension().is_none_or(|r| r.token != token));
    slots.len() != before
}

fn remove(ctx: &Context, token: u64) -> Result<()> {
    let mut state = ctx.registered.try_write().map_err(|_| Error::Busy)?;
    // A new Query with the same name must not inherit the old continuation.
    if let Some(query) = state
        .provided
        .values()
        .filter_map(Slot::extension)
        .find(|r| r.token == token && r.schema.phase == "query")
        .cloned()
    {
        state.provided.retain(|_, slot| {
            slot.extension()
                .is_none_or(|r| r.schema.query.as_deref() != Some(&query.schema))
        });
    }
    if retire(&mut state.handlers, token) || retire(&mut state.provided, token) {
        Ok(())
    } else {
        Err(Error::Stale)
    }
}

struct Invocation {
    session: &'static Session,
    provider: Endpoint,
    caller: Option<(&'static Context, u64)>,
    operation: Arc<Registration>,
    // Keep admitted scripts alive through the provider's commit.
    point: OnceCell<(Arc<Registration>, Vec<Endpoint>)>,
    emitted: Cell<bool>,
    call: Call,
}

impl Invocation {
    fn current(&self) -> Result<()> {
        if self.session.extension_world() != self.call.world
            || self
                .caller
                .is_some_and(|(ctx, generation)| !live(ctx, generation))
        {
            return Err(Error::Stale);
        }
        self.provider.inspect(|state, generation| {
            if !self.operation.current(generation) {
                return Err(Error::Stale);
            }
            for registration in
                std::iter::once(&self.operation).chain(self.point.get().map(|(point, _)| point))
            {
                if !state
                    .provided
                    .get(&contract(&registration.schema))
                    .and_then(Slot::extension)
                    .is_some_and(|r| Arc::ptr_eq(r, registration))
                {
                    return Err(Error::Stale);
                }
            }
            Ok(())
        })
    }
}

thread_local! {
    static ACTIVE: RefCell<Option<Rc<Invocation>>> = const { RefCell::new(None) };
    static PROPOSING: Cell<bool> = const { Cell::new(false) };
}

pub(in crate::player) fn proposing() -> bool {
    PROPOSING.get()
}

// Private phase. Neither queued batches nor tickets from another service
// may run in an addressable callback.
const SERVING: u32 = u32::MAX;

fn invoke(
    session: &'static Session,
    caller: &str,
    origin: Option<&'static Context>,
    extension: &Extension,
    input: &[u8],
) -> Result<Vec<u8>> {
    if ACTIVE.with_borrow(Option::is_some) {
        return Err(Error::Busy);
    }
    if extension.world == 0 || session.extension_world() != extension.world {
        return Err(Error::Stale);
    }
    let (provider, operation) = lookup(session, &extension.schema).map_err(|e| {
        if e == Error::Unavailable {
            Error::Stale
        } else {
            e
        }
    })?;
    if operation.token != extension.token {
        return Err(Error::Stale);
    }
    if !matches!(operation.schema.phase.as_str(), "query" | "action")
        || input.len() != operation.schema.request_size()
    {
        return Err(Error::Invalid);
    }
    let invocation = Rc::new(Invocation {
        session,
        provider,
        caller: origin.map(|ctx| (ctx, ctx.generation())),
        operation,
        point: OnceCell::new(),
        emitted: Cell::new(false),
        call: Call {
            world: extension.world,
            id: next_id()?,
            caller: caller.to_owned(),
        },
    });
    invocation.current()?;
    ACTIVE.replace(Some(invocation.clone()));
    let result = invocation.provider.call(extension.world, || {
        if let Some(publication) = &invocation.operation.guest {
            publication.execute(&invocation, input)
        } else {
            native(&invocation, input)
        }
    });
    ACTIVE.take();
    // A late read cannot describe the current registration. A successful
    // Action receipt can describe an already committed write even if the
    // provider was retired after applying it. Never resubmit on its behalf.
    if result.is_ok() && invocation.operation.schema.phase == "query" {
        invocation.current()?;
    }
    result
}

fn native(invocation: &Invocation, input: &[u8]) -> Result<Vec<u8>> {
    let handler = invocation.operation.handler.ok_or(Error::Invalid)?;
    let mut output = vec![0; invocation.operation.schema.response_size()];
    let mut request = invocation.call.encode().ok_or(Error::Invalid)?;
    request.extend_from_slice(input);
    let status = unsafe {
        handler(
            request.as_ptr(),
            request.len(),
            output.as_mut_ptr(),
            output.len(),
        )
    };
    if status != 0 {
        return Err(u8::try_from(status)
            .ok()
            .and_then(Error::from_status)
            .unwrap_or(Error::Invalid));
    }
    Ok(output)
}

pub(crate) fn invoke_extension(
    caller: &str,
    extension: &Extension,
    input: &[u8],
) -> std::result::Result<Vec<u8>, String> {
    if !matches!(caller, "console" | "developer") {
        return Err(Error::Invalid.to_string());
    }
    let session = LIVE.get().ok_or_else(|| Error::Unavailable.to_string())?;
    session
        .extension_call(|| {
            invoke(session, caller, None, extension, input).map_err(io::Error::other)
        })
        .map_err(|e| e.to_string())
}

pub(super) fn accepts(action: u32) -> bool {
    matches!(
        action,
        PUBLISH | LOOKUP | INVOKE | PARTICIPATE | REMOVE | RESOLVE | CURRENT | EMIT | STREAM
    )
}

struct Request<'a> {
    action: u32,
    key: Option<Key>,
    handler: Option<Handler>,
    ticket: u64,
    bytes: &'a [u8],
    capacity: usize,
}

impl Request<'_> {
    fn run(mut self, ctx: &Context) -> Result<Vec<u8>> {
        let (owner, event, generation) = CALL.get();
        if !std::ptr::eq(owner, ctx) {
            return Err(Error::Unavailable);
        }
        let active = ACTIVE.with_borrow(Clone::clone);
        let action = self.action;
        let session = match event {
            0 if matches!(action, PUBLISH | PARTICIPATE) => None,
            sdk::RESEARCH | sdk::KEY_DOWN | sdk::INAPI_WAKE if active.is_none() => {
                let session = LIVE.get().ok_or(Error::Unavailable)?;
                if generation == 0 || generation != session.extension_world() {
                    return Err(Error::NoWorld);
                }
                Some(session)
            }
            SERVING => {
                let invocation = active.as_ref().ok_or(Error::Stale)?;
                if !std::ptr::eq(invocation.provider.package()?, ctx)
                    || invocation.call.world != generation
                {
                    return Err(Error::Stale);
                }
                if action != CURRENT
                    && (invocation.operation.schema.phase != "action"
                        || !matches!(action, RESOLVE | PARTICIPATE | REMOVE | EMIT))
                {
                    return Err(Error::Busy);
                }
                invocation.current()?;
                Some(invocation.session)
            }
            _ => return Err(Error::Unavailable),
        };
        if matches!(action, REMOVE | CURRENT) {
            if self.key.is_some()
                || self.handler.is_some()
                || self.ticket == 0
                || !self.bytes.is_empty()
            {
                return Err(Error::Invalid);
            }
            if action == REMOVE {
                remove(ctx, self.ticket)?;
            } else if active.is_none_or(|i| i.call.id != self.ticket) {
                return Err(Error::Stale);
            }
            return Ok(Vec::new());
        }
        let key = self.key.ok_or(Error::Invalid)?;
        let world = if action == INVOKE {
            u64::from_le_bytes(
                self.bytes
                    .split_off(..8)
                    .ok_or(Error::Invalid)?
                    .try_into()
                    .unwrap(),
            )
        } else {
            generation
        };
        let schema = Schema::decode(&mut self.bytes).ok_or(Error::Invalid)?;
        if contract(&schema) != key.op
            || key.phase != schema.phase
            || key.request != schema.request_size()
            || key.response != schema.response_size()
        {
            return Err(Error::Invalid);
        }
        // Check the entire output before entering a callback. In particular,
        // a sizing probe or a short buffer cannot commit a mutation.
        let required = match action {
            PUBLISH | PARTICIPATE => 8,
            LOOKUP => 16,
            INVOKE => key.response,
            EMIT | STREAM => 0,
            RESOLVE => MAX_DECISION,
            _ => return Err(Error::Invalid),
        };
        if self.capacity < required {
            return Err(Error::Capacity);
        }
        if matches!(action, PUBLISH | PARTICIPATE) && self.bytes.is_empty() {
            let token = register(
                ctx,
                session,
                action == PUBLISH,
                schema,
                self.handler,
                self.ticket,
            )?;
            return Ok(token.to_le_bytes().to_vec());
        }
        if self.handler.is_some() {
            return Err(Error::Invalid);
        }
        let session = session.ok_or(Error::Unavailable)?;
        match action {
            EMIT => stream::emit(
                active.as_deref().ok_or(Error::Unavailable)?,
                &schema,
                self.ticket,
                self.bytes,
            ),
            STREAM => {
                stream::read_native(session, ctx, schema, self.ticket, self.bytes, self.capacity)
            }
            LOOKUP if self.bytes.is_empty() && self.ticket == 0 && schema.phase != "transform" => {
                let (_, registration) = lookup(session, &schema)?;
                Ok([registration.token.to_le_bytes(), world.to_le_bytes()].concat())
            }
            INVOKE if self.bytes.len() == key.request => {
                let origin = session
                    .extension_endpoints()
                    .iter()
                    .copied()
                    .find(|c| std::ptr::eq(*c, ctx))
                    .ok_or(Error::Stale)?;
                let handle = Extension {
                    script: None,
                    world,
                    token: self.ticket,
                    schema,
                };
                invoke(session, &ctx.id, Some(origin), &handle, self.bytes)
            }
            RESOLVE if self.bytes.len() == key.request => {
                let invocation = active.as_ref().ok_or(Error::Unavailable)?;
                transform::resolve(invocation, &schema, self.ticket, self.bytes)?
                    .encode()
                    .ok_or(Error::Invalid)
            }
            _ => Err(Error::Invalid),
        }
    }
}

// The containing exchange verifies the owner. The caller supplies disjoint
// buffers valid for the entire call, as for a batch operation.
#[allow(clippy::too_many_arguments)]
pub(super) unsafe fn exchange(
    ctx: &Context,
    action: u32,
    op: *const Operation,
    handler: Option<Handler>,
    ticket: u64,
    src: *const u8,
    n: usize,
    dst: *mut u8,
    m: usize,
) -> Option<usize> {
    if n > LIMIT || m == 0 || m > LIMIT || dst.is_null() || (n != 0 && src.is_null()) {
        return None;
    }
    let key = if op.is_null() {
        None
    } else {
        Some(unsafe { description(op) }?)
    };
    let request = Request {
        action,
        key,
        handler,
        ticket,
        bytes: if n == 0 {
            &[]
        } else {
            unsafe { std::slice::from_raw_parts(src, n) }
        },
        capacity: m - 1,
    };
    match request.run(ctx) {
        Ok(bytes) if bytes.len() < m => {
            unsafe {
                *dst = 0;
                std::ptr::copy_nonoverlapping(bytes.as_ptr(), dst.add(1), bytes.len());
            }
            Some(bytes.len() + 1)
        }
        Ok(_) => None,
        Err(error) => {
            unsafe { *dst = error as u8 };
            Some(1)
        }
    }
}
