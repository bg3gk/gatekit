//! Batch registration is confined to initialization. The host copies submitted
//! records and calls native responders after the submitting callback returns.
//! For direct calls to a provider see [extensions](crate::extensions).
use crate::{
    Client, UNAVAILABLE,
    services::{Record, Service},
};
use std::ffi::c_void;

#[cfg(test)]
mod tests;
mod unit;
pub use unit::{UNIT_EXPORT, UNIT_SECTION, Unit, units};
#[doc(hidden)]
pub use unit::{descriptor, descriptor_size};

pub const PROVIDE: u32 = 1;
pub const RESPOND: u32 = 2;
pub const SUBMIT: u32 = 3;
pub const RESULTS: u32 = 4;
pub const TRANSFORM: u32 = 5;
pub const REVISION: u32 = 6;
pub const LIMIT: usize = 65536;

/// A native registration includes binary metadata for its direction.
/// Use [`crate::import_service!`] or [`crate::export_service!`].
#[derive(Clone, Copy, Debug)]
pub struct Registration<const PROVIDER: bool>(pub(crate) Service);

pub type Imported = Registration<false>;
pub type Exported = Registration<true>;

impl<const PROVIDER: bool> Registration<PROVIDER> {
    #[doc(hidden)]
    pub fn __reference(service: Service, record: &'static [u8]) -> Self {
        core::hint::black_box(record);
        Self(service)
    }
}

/// Built-in observations whose publisher needs a verified engine binding.
pub fn requires_engine_provider(operation: &str) -> bool {
    matches!(
        operation,
        crate::equipment::visibility::OPERATION
            | crate::equipment::receipt::OPERATION
            | crate::equipment::withdraw::OPERATION
            | crate::ui::observe::OPERATION
    )
}

#[repr(C)]
pub struct Operation {
    pub size: u32,
    pub generation: u32,
    pub request_stride: u32,
    pub response_stride: u32,
    pub name: *const u8,
    pub name_len: usize,
    pub phase: *const u8,
    pub phase_len: u32,
    pub reserved: u32,
}

pub type Handler = unsafe extern "C" fn(*const u8, usize, *mut u8, usize) -> i32;
pub type Exchange = unsafe extern "C" fn(
    *mut c_void,
    u32,
    *const Operation,
    Option<Handler>,
    u64,
    *const u8,
    usize,
    *mut u8,
    usize,
) -> usize;

impl Client {
    pub(crate) fn exchange(
        self,
        action: u32,
        service: impl Into<Option<Service>>,
        handler: Option<Handler>,
        ticket: u64,
        input: &[u8],
        output: &mut [u8],
    ) -> Option<usize> {
        let describe = |service: Service| {
            Some(Operation {
                size: size_of::<Operation>() as u32,
                generation: service.generation,
                request_stride: service.request.size.try_into().ok()?,
                response_stride: service.response.size.try_into().ok()?,
                name: service.operation.as_ptr(),
                name_len: service.operation.len(),
                phase: service.phase.as_ptr(),
                phase_len: service.phase.len().try_into().ok()?,
                reserved: 0,
            })
        };
        let op = match service.into() {
            Some(service) if service.side == "client" => Some(describe(service)?),
            Some(_) => return None,
            None => None,
        };
        let n = unsafe {
            (self.0.exchange)(
                self.0.context,
                action,
                op.as_ref().map_or(std::ptr::null(), std::ptr::from_ref),
                handler,
                ticket,
                input.as_ptr(),
                input.len(),
                output.as_mut_ptr(),
                output.len(),
            )
        };
        (n != UNAVAILABLE).then_some(n)
    }

    /// Supply an export so a package reader can identify the provider.
    ///
    /// ```compile_fail
    /// use gatekit_sdk::{Client, equipment::visibility};
    /// fn init(client: Client) {
    ///     client.provide(visibility::SERVICE);
    /// }
    /// ```
    pub fn provide(self, service: Exported) -> bool {
        self.exchange(PROVIDE, service.0, None, 0, &[], &mut []) == Some(0)
    }

    /// A responder imports the service, even if its handler is optional.
    ///
    /// ```compile_fail
    /// use gatekit_sdk::{Client, equipment::visibility, exchange::Handler};
    /// fn init(client: Client, handler: Handler) {
    ///     client.respond(gatekit_sdk::export_service!(visibility), handler);
    /// }
    /// ```
    pub fn respond(self, service: Imported, handler: Handler) -> bool {
        self.exchange(RESPOND, service.0, Some(handler), 0, &[], &mut []) == Some(0)
    }

    pub fn revision(self, service: Service) -> Option<u64> {
        self.exchange(REVISION, service, None, 0, &[], &mut [])
            .map(|v| v as u64)
    }

    #[doc(hidden)]
    pub fn submit<I: Record>(self, service: Service, values: &[I]) -> Option<u64> {
        let input = encode(service, values)?;
        self.exchange(SUBMIT, service, None, 0, &input, &mut [])
            .map(|v| v as u64)
    }

    #[doc(hidden)]
    pub fn results<O: Record>(self, service: Service, ticket: u64) -> Option<Vec<O>> {
        let size = self.exchange(RESULTS, service, None, ticket, &[], &mut [])?;
        if size > LIMIT {
            return None;
        }
        let mut bytes = vec![0; size];
        let n = self.exchange(RESULTS, service, None, ticket, &[], &mut bytes)?;
        if size != n {
            return None;
        }
        decode(service, &bytes)
    }

    /// Bounded interpreter transforms cannot call native responders or use
    /// ambient host services. Each accepted reply covers the entire batch.
    /// During fit, malformed records discard their contributor's batch.
    /// A partial batch or a response with no decodable batches fails the call.
    /// No replies is a valid empty result.
    pub fn transform<I: Record, O: Record>(self, service: Service, values: &[I]) -> Option<Vec<O>> {
        let input = encode(service, values)?;
        let mut output = vec![0; LIMIT];
        let n = self.exchange(TRANSFORM, service, None, 0, &input, &mut output)?;
        decode_transform(service, output.get(..n)?, values.len())
    }
}

fn encode<I: Record>(service: Service, values: &[I]) -> Option<Vec<u8>> {
    let stride = I::LAYOUT.size;
    let size = values.len().checked_mul(stride)?;
    if stride != service.request.size || !(1..=LIMIT).contains(&size) {
        return None;
    }
    let mut input = vec![0; size];
    for (v, chunk) in values.iter().zip(input.chunks_exact_mut(stride)) {
        v.encode(chunk)?;
    }
    Some(input)
}
fn decode<O: Record>(service: Service, bytes: &[u8]) -> Option<Vec<O>> {
    let stride = O::LAYOUT.size;
    if stride == 0 || stride != service.response.size || !bytes.len().is_multiple_of(stride) {
        return None;
    }
    bytes.chunks_exact(stride).map(O::decode).collect()
}

fn decode_transform<O: Record>(service: Service, bytes: &[u8], count: usize) -> Option<Vec<O>> {
    if service.phase != "fit" {
        return decode(service, bytes);
    }
    // Host checks each fit handler's byte count before concatenation.
    // Only the provider's codec knows which fields must be finite.
    let stride = O::LAYOUT.size;
    let batch = stride.checked_mul(count)?;
    if stride != service.response.size
        || !(1..=LIMIT).contains(&batch)
        || !bytes.len().is_multiple_of(batch)
    {
        return None;
    }
    let mut replies = Vec::with_capacity(bytes.len() / stride);
    for group in bytes.chunks_exact(batch) {
        let start = replies.len();
        for record in group.chunks_exact(stride) {
            let Some(value) = O::decode(record) else {
                replies.truncate(start);
                break;
            };
            replies.push(value);
        }
    }
    (bytes.is_empty() || !replies.is_empty()).then_some(replies)
}

#[doc(hidden)]
/// # Safety
/// The host supplies two disjoint regions valid for this call.
pub unsafe fn respond<I: Record, O: Record>(
    src: *const u8,
    n: usize,
    dst: *mut u8,
    m: usize,
    handler: fn(I) -> O,
) -> i32 {
    if src.is_null()
        || dst.is_null()
        || n == 0
        || n > LIMIT
        || m > LIMIT
        || I::LAYOUT.size == 0
        || O::LAYOUT.size == 0
        || !n.is_multiple_of(I::LAYOUT.size)
        || (n / I::LAYOUT.size).checked_mul(O::LAYOUT.size) != Some(m)
    {
        return 1;
    }
    let accepted = std::panic::catch_unwind(|| {
        let src = unsafe { std::slice::from_raw_parts(src, n) };
        let dst = unsafe { std::slice::from_raw_parts_mut(dst, m) };
        src.chunks_exact(I::LAYOUT.size)
            .zip(dst.chunks_exact_mut(O::LAYOUT.size))
            .all(|(item, out)| {
                I::decode(item)
                    .and_then(|v| handler(v).encode(out))
                    .is_some()
            })
    });
    if matches!(accepted, Ok(true)) { 0 } else { 1 }
}

#[macro_export]
macro_rules! handler {
    ($module:path, $handler:path) => {{
        use $module as op;
        unsafe extern "C" fn invoke(src: *const u8, n: usize, dst: *mut u8, m: usize) -> i32 {
            unsafe {
                $crate::exchange::respond::<op::__Input, op::__Output>(src, n, dst, m, $handler)
            }
        }
        invoke
    }};
}
#[macro_export]
macro_rules! submit {
    ($client:expr,$module:path,$items:expr) => {{
        use $module as op;
        $client.submit::<op::__Input>(op::SERVICE, $items)
    }};
}
#[macro_export]
macro_rules! results {
    ($client:expr,$module:path,$ticket:expr) => {{
        use $module as op;
        $client.results::<op::__Output>(op::SERVICE, $ticket)
    }};
}
