use super::{Call, Contract, MAX_RECORD, Schema, wire};
use crate::{
    Client, exchange,
    inapi::Error,
    services::{Record, Service},
};
use std::marker::PhantomData;

/// A handler for one exact pair of records. Construct with
/// [`extension_handler!`](crate::extension_handler).
#[derive(Clone, Copy)]
pub struct Handler<I, O> {
    pub(super) entry: exchange::Handler,
    records: PhantomData<fn(I) -> O>,
}

impl<I, O> Handler<I, O> {
    #[doc(hidden)]
    pub const fn __new(entry: exchange::Handler) -> Self {
        Self {
            entry,
            records: PhantomData,
        }
    }
}

pub(super) fn exchange<'a>(
    client: Client,
    action: u32,
    service: Option<Service>,
    handler: Option<exchange::Handler>,
    token: u64,
    input: &[u8],
    output: &'a mut [u8],
) -> Result<&'a [u8], Error> {
    // Single dispatch. A sizing probe must never execute an action.
    let n = client
        .exchange(action, service, handler, token, input, output)
        .ok_or(Error::Unavailable)?;
    match output.get(..n) {
        Some([0, reply @ ..]) => Ok(reply),
        Some([code]) => Err(Error::from_status(*code).unwrap_or(Error::Unavailable)),
        _ => Err(Error::Unavailable),
    }
}

pub(super) fn check(client: Client, action: u32, token: u64) -> Result<(), Error> {
    if token == 0 {
        return Err(Error::Invalid);
    }
    exchange(client, action, None, None, token, &[], &mut [0]).map(|_| ())
}

impl<I: Record, O: Record> Contract<I, O> {
    pub(super) fn native_request(
        &self,
        world: Option<u64>,
        input: Option<I>,
    ) -> Result<Vec<u8>, Error> {
        self.encode_request(&self.schema(), world, input)
    }

    pub(super) fn encode_request(
        &self,
        schema: &Schema,
        world: Option<u64>,
        input: Option<I>,
    ) -> Result<Vec<u8>, Error> {
        self.check_layout()?;
        let schema = schema.encode().ok_or(Error::Invalid)?;
        let mut out = if let Some(world) = world {
            let mut out = world.to_le_bytes().to_vec();
            out.extend(schema);
            out
        } else {
            schema
        };
        if let Some(value) = input {
            append(&mut out, value)?;
        }
        Ok(out)
    }

    pub(super) fn register(
        &self,
        client: Client,
        service: Service,
        action: u32,
        handler: Option<Handler<I, O>>,
        replace: Option<u64>,
        schema: &Schema,
    ) -> Result<u64, Error> {
        if self.service != service || replace == Some(0) {
            return Err(Error::Invalid);
        }
        let mut out = [0; 9];
        let mut reply = exchange(
            client,
            action,
            Some(service),
            handler.map(|h| h.entry),
            replace.unwrap_or(0),
            &self.encode_request(schema, None, None)?,
            &mut out,
        )?;
        wire::id(&mut reply).ok_or(Error::Unavailable)
    }
}

pub(super) fn append<R: Record>(out: &mut Vec<u8>, value: R) -> Result<(), Error> {
    let start = out.len();
    out.resize(start + R::LAYOUT.size, 0);
    value.encode(&mut out[start..]).ok_or(Error::Invalid)
}

#[doc(hidden)]
/// # Safety
/// Host must supply disjoint readable input and writable output for this call.
pub unsafe fn respond<I: Record, O: Record>(
    src: *const u8,
    n: usize,
    dst: *mut u8,
    m: usize,
    handler: fn(Call, I) -> Result<O, Error>,
) -> i32 {
    if src.is_null()
        || dst.is_null()
        || n > MAX_RECORD + 8 + 8 + 2 + 128
        || m > MAX_RECORD
        || m != O::LAYOUT.size
    {
        return Error::Invalid as i32;
    }
    let result = std::panic::catch_unwind(|| {
        let mut input = unsafe { std::slice::from_raw_parts(src, n) };
        let call = Call::decode(&mut input).ok_or(Error::Invalid)?;
        let request = I::decode(input).ok_or(Error::Invalid)?;
        let reply = handler(call, request)?;
        let output = unsafe { std::slice::from_raw_parts_mut(dst, m) };
        reply.encode(output).ok_or(Error::Invalid)
    });
    match result {
        Ok(Ok(())) => 0,
        Ok(Err(error)) => error as i32,
        Err(_) => Error::Unavailable as i32,
    }
}

/// Type-check a native handler and keep Rust values on the package side.
/// The function takes [`Call`](crate::extensions::Call) and the service request by value and returns
/// `Result<Response, gatekit_sdk::inapi::Error>`.
#[macro_export]
macro_rules! extension_handler {
    ($module:path, $handler:path) => {{
        use $module as op;
        unsafe extern "C" fn invoke(src: *const u8, n: usize, dst: *mut u8, m: usize) -> i32 {
            unsafe {
                $crate::extensions::respond::<op::__Input, op::__Output>(src, n, dst, m, $handler)
            }
        }
        $crate::extensions::Handler::<op::__Input, op::__Output>::__new(invoke)
    }};
}
