//! Sequential calls from a Wasm [relay](super::provider::Provider::relay)
//! or [listener](super::provider::Provider::listener). Each await returns
//! control to Host. Each listener has one outstanding operation at a time.
//! Separate listeners can wait independently. No timers or ambient imports.
//! A missing action reply can mean the provider has already committed.
//! Recover by key through a separate query. Host never retries the action.
use super::{Call, Contract, Error, Record, Reference, Schema};
use std::{
    cell::{Cell, RefCell},
    collections::BTreeMap,
    future::poll_fn,
    marker::PhantomData,
    pin::Pin,
    task::{Context, Poll, Waker},
};

/// A request to Host. A lookup has neither a handle nor a payload.
#[derive(Debug, PartialEq, Eq)]
pub struct Request<'a> {
    pub schema: Schema,
    pub handle: Option<(u64, u64)>,
    pub input: &'a [u8],
}

impl<'a> Request<'a> {
    pub(super) fn decode(mut bytes: &'a [u8]) -> Option<Self> {
        let schema = Schema::decode(&mut bytes)?;
        if !matches!(schema.phase.as_str(), "query" | "action")
            && !(schema.phase == "event" && bytes.is_empty())
        {
            return None;
        }
        let handle = if bytes.is_empty() {
            None
        } else {
            let token = super::wire::id(&mut bytes)?;
            let world = super::wire::id(&mut bytes)?;
            if bytes.len() != schema.request_size() {
                return None;
            }
            Some((token, world))
        };
        Some(Self {
            schema,
            handle,
            input: bytes,
        })
    }
}

/// Open at the current tail (`after == u64::MAX`) or wait for a later row.
/// A watch requires a linked query. Only the first park acknowledges the
/// starting action with its typed output.
#[derive(Debug, PartialEq, Eq)]
pub struct StreamRequest<'a> {
    pub schema: Schema,
    pub handle: (u64, u64),
    pub watch: bool,
    pub after: u64,
    pub key: &'a [u8],
    pub output: Option<&'a [u8]>,
}

impl<'a> StreamRequest<'a> {
    pub(super) fn decode(mut bytes: &'a [u8], size: usize) -> Option<Self> {
        let schema = Schema::decode(&mut bytes)?;
        if schema.phase != "event" {
            return None;
        }
        let handle = (super::wire::id(&mut bytes)?, super::wire::id(&mut bytes)?);
        let after = u64::from_le_bytes(bytes.split_off(..8)?.try_into().ok()?);
        let watch = match bytes.split_off_first()? {
            0 => false,
            1 if schema.query.is_some() => true,
            _ => return None,
        };
        let key = bytes.split_off(..schema.request_size())?;
        let output = match bytes.len() {
            0 => None,
            n if after != u64::MAX && n == size => Some(bytes),
            _ => return None,
        };
        Some(Self {
            schema,
            handle,
            watch,
            after,
            key,
            output,
        })
    }
}

/// Resume only the suspended call in its original instance.
pub fn resume(index: u8, call: &Call, result: Result<Vec<u8>, Error>) -> Option<Vec<u8>> {
    let mut out = vec![index];
    out.extend(call.encode()?);
    out.push(2);
    match result {
        Ok(data) => {
            out.push(0);
            out.extend(data);
        }
        Err(error) => out.push(error as u8),
    }
    Some(out)
}

/// Return a failed first park to the still synchronous starting action.
/// Errors from an accepted listener, even on its first wake, use [resume].
pub fn reject_park(index: u8, call: &Call, error: Error) -> Option<Vec<u8>> {
    let mut out = vec![index];
    out.extend(call.encode()?);
    out.extend([3, error as u8]);
    Some(out)
}

enum Mail {
    Idle,
    Ready,
    Out(Vec<u8>),
    In(Vec<u8>),
}
thread_local! {
    static MAIL: RefCell<Mail> = const { RefCell::new(Mail::Idle) };
    static WAIT: Cell<Waiting> = const { Cell::new(Waiting::Disabled) };
}

pub(super) enum Waiting {
    Disabled,
    Starting(u64),
    Prepared(Vec<u8>),
    Submitting,
    Active,
}

/// One typed acknowledgement for the action that starts this listener.
pub struct Listener<O> {
    pub(super) id: u64,
    pub(super) output: PhantomData<fn(O)>,
}

impl<O: Record> Listener<O> {
    /// Supply the starting action's result after opening a reader and before
    /// its first `next().await`. Host returns this result only when it has
    /// accepted the wait. Later wakeups resume this same future.
    pub fn started(self, output: O) -> Result<(), Error> {
        let mut bytes = vec![0; O::LAYOUT.size];
        output.encode(&mut bytes).ok_or(Error::Invalid)?;
        match WAIT.replace(Waiting::Prepared(bytes)) {
            Waiting::Starting(id) if id == self.id => Ok(()),
            other => {
                WAIT.set(other);
                Err(Error::Stale)
            }
        }
    }
}

/// Stop a listener owned by this instance. Save its original `ctx.call.id`
/// to use here. A successful response drops the suspended future before
/// returning to the caller. A stale ID cannot cancel a new listener.
pub async fn cancel(id: u64) -> Result<(), Error> {
    if id == 0 {
        return Err(Error::Invalid);
    }
    let mut out = vec![6];
    out.extend(id.to_le_bytes());
    if !transfer(out).await?.is_empty() {
        return Err(Error::Unavailable);
    }
    Ok(())
}

pub(super) async fn park(mut out: Vec<u8>) -> Result<Vec<u8>, Error> {
    match WAIT.replace(Waiting::Active) {
        Waiting::Prepared(output) => {
            out.extend(output);
            WAIT.set(Waiting::Submitting);
        }
        Waiting::Active => (),
        other => {
            WAIT.set(other);
            return Err(Error::Invalid);
        }
    }
    let result = transfer(out).await;
    if matches!(result, Err(error) if error != Error::Changed) {
        WAIT.set(Waiting::Disabled);
    }
    result
}

pub(super) struct Pending {
    pub slot: usize,
    pub call: Call,
    pub task: Pin<Box<dyn Future<Output = Option<Vec<u8>>>>>,
    pub waiting: Waiting,
    pub cancelling: Option<u64>,
}

/// The owner serializes synchronous calls. If Host lost admission after a
/// peer call, it cannot resume that exchange after entering another call.
/// Parked listeners can resume later, including partway through a peer call.
#[derive(Default)]
pub(super) struct Tasks {
    pub synchronous: Option<Pending>,
    pub parked: BTreeMap<u64, Pending>,
}

impl Tasks {
    pub fn resume(
        &mut self,
        slot: usize,
        call: &Call,
        reply: &[u8],
        rejected: bool,
    ) -> Option<Vec<u8>> {
        if rejected && !matches!(reply, [code] if Error::from_status(*code).is_some()) {
            return None;
        }
        if let Some(task) = self.synchronous.take()
            && task.slot == slot
            && task.call == *call
            && !rejected
        {
            return task.step(Some(reply), self, false);
        }
        let task = self.parked.get_mut(&call.id)?;
        if task.slot != slot || task.call != *call {
            return None;
        }
        if matches!(task.waiting, Waiting::Submitting) {
            task.waiting = if rejected {
                Waiting::Disabled
            } else {
                Waiting::Active
            };
        } else if rejected {
            return None;
        }
        self.parked
            .remove(&call.id)?
            .step(Some(reply), self, !rejected)
    }
}

impl Pending {
    pub fn step(
        mut self,
        reply: Option<&[u8]>,
        tasks: &mut Tasks,
        detached: bool,
    ) -> Option<Vec<u8>> {
        if !MAIL.with_borrow(|m| matches!(m, Mail::Idle)) {
            return None;
        }
        if let Some(id) = self.cancelling.take()
            && reply == Some(&[0])
        {
            tasks.parked.remove(&id);
        }
        WAIT.set(self.waiting);
        MAIL.replace(reply.map_or(Mail::Ready, |data| Mail::In(data.to_vec())));
        let poll = self
            .task
            .as_mut()
            .poll(&mut Context::from_waker(Waker::noop()));
        self.waiting = WAIT.replace(Waiting::Disabled);
        match (poll, MAIL.replace(Mail::Idle)) {
            (Poll::Ready(out), Mail::Ready) => out,
            (Poll::Pending, Mail::Out(out)) => {
                if let [6, bytes @ ..] = out.as_slice() {
                    self.cancelling = Some(u64::from_le_bytes(bytes.try_into().ok()?));
                }
                if detached || matches!(self.waiting, Waiting::Submitting) {
                    tasks.parked.insert(self.call.id, self);
                } else {
                    tasks.synchronous = Some(self);
                }
                Some(out)
            }
            _ => None,
        }
    }
}

pub(super) async fn transfer(request: Vec<u8>) -> Result<Vec<u8>, Error> {
    let mut request = Some(request);
    poll_fn(move |_| {
        MAIL.with_borrow_mut(|mail| match (request.take(), &*mail) {
            (Some(out), Mail::Ready) => {
                *mail = Mail::Out(out);
                Poll::Pending
            }
            (None, Mail::In(data)) => {
                let result = match data.as_slice() {
                    [0, value @ ..] => Ok(value.to_vec()),
                    [code] => Err(Error::from_status(*code).unwrap_or(Error::Unavailable)),
                    _ => Err(Error::Unavailable),
                };
                *mail = Mail::Ready;
                Poll::Ready(result)
            }
            _ => Poll::Ready(Err(Error::Busy)),
        })
    })
    .await
}

pub(super) async fn lookup(out: Vec<u8>) -> Result<(u64, u64), Error> {
    let data = transfer(out).await?;
    let mut bytes = data.as_slice();
    let token = super::wire::id(&mut bytes).ok_or(Error::Unavailable)?;
    let world = super::wire::id(&mut bytes).ok_or(Error::Unavailable)?;
    if !bytes.is_empty() {
        return Err(Error::Unavailable);
    }
    Ok((token, world))
}

impl<I: Record, O: Record> Contract<I, O> {
    fn outbound(&self) -> Result<Vec<u8>, Error> {
        self.check_layout()?;
        if !matches!(self.service.phase, "query" | "action") {
            return Err(Error::Invalid);
        }
        let mut out = vec![4];
        out.extend(self.schema().encode().ok_or(Error::Invalid)?);
        Ok(out)
    }
    /// Resolve a declared import for the current world and registration.
    pub async fn acquire(self) -> Result<Reference<I, O>, Error> {
        let (token, world) = lookup(self.outbound()?).await?;
        Ok(Reference {
            contract: self,
            token,
            world,
        })
    }
    /// Acquire and invoke once. Retain the reference for repeated reads.
    pub async fn request(self, input: I) -> Result<O, Error> {
        self.acquire().await?.send(input).await
    }
}

impl<I: Record, O: Record> Reference<I, O> {
    /// Submit one request. A stale reference never resolves to a replacement.
    pub async fn send(self, input: I) -> Result<O, Error> {
        let mut out = self.contract.outbound()?;
        out.extend(self.token.to_le_bytes());
        out.extend(self.world.to_le_bytes());
        let start = out.len();
        out.resize(start + I::LAYOUT.size, 0);
        input.encode(&mut out[start..]).ok_or(Error::Invalid)?;
        O::decode(&transfer(out).await?).ok_or(Error::Unavailable)
    }
}

#[doc(hidden)]
#[cfg(target_arch = "wasm32")]
pub fn propose<I: Record, O: Record>(
    length: i32,
    point: Contract<I, O>,
    handler: fn(Call, I) -> super::Proposal,
    enabled: bool,
) -> i32 {
    use super::Proposal;
    crate::services::wasm::enter(|buffer| {
        if length == 0 {
            let schema = point.schema().encode()?;
            buffer[0] = u8::from(enabled);
            buffer.get_mut(1..=schema.len())?.copy_from_slice(&schema);
            return Some(schema.len() as i32 + 1);
        }
        let mut input = buffer.get(..length as usize)?;
        let call = Call::decode(&mut input)?;
        let proposal = handler(call, I::decode(input)?);
        buffer[..5].fill(0);
        match proposal {
            Proposal::Replace(value) => {
                buffer[0] = 1;
                buffer[1..5].copy_from_slice(&value.to_le_bytes());
            }
            Proposal::Abstain => (),
            Proposal::Cancel => buffer[0] = 2,
            Proposal::Invalid => buffer[0] = 255,
        }
        Some(5)
    })
}

/// Export one Wasm transform callback. The optional last argument controls
/// registration when a new generation is loaded.
#[macro_export]
macro_rules! wasm_transform {
    ($op:ident, $point:expr, $handler:path) => {
        $crate::wasm_transform!($op, $point, $handler, true);
    };
    ($op:ident, $point:expr, $handler:path, $enabled:expr) => {
        const _: () = {
            #[unsafe(export_name = $op!(transform))]
            pub extern "C" fn transform(length: i32) -> i32 {
                $crate::extensions::consumer::propose(length, $point, $handler, $enabled)
            }
        };
    };
}
