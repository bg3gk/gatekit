//! A private, stateless responder uses the same wire records as its resident
//! handler. The descriptor is data in the PE file, independent of addresses.
use super::{LIMIT, Service};
use crate::{ABI, services::Layout};
use std::collections::BTreeSet;

pub const UNIT_SECTION: &str = ".gkunit";
pub const UNIT_EXPORT: &str = "GateKitResponderV1";
const MAGIC: &[u8] = b"GKU1";

/// A single declaration in a read-only [`UNIT_SECTION`]. Equality includes
/// both complete record layouts, even for equal-stride types and arrays.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Unit<'a> {
    pub operation: &'a str,
    pub generation: u32,
    pub phase: &'a str,
    pub request: usize,
    pub response: usize,
    pub abi: u32,
    bytes: &'a [u8],
}

impl<'a> Unit<'a> {
    pub fn bytes(&self) -> &'a [u8] {
        self.bytes
    }
}

// One const encoder measures the declaration before allocating its exact
// static storage. Lengths and integers are little-endian u32 throughout.
struct Writer<'a> {
    out: &'a mut [u8],
    position: usize,
}

impl Writer<'_> {
    const fn raw(&mut self, bytes: &[u8]) {
        if !self.out.is_empty() {
            let (_, tail) = self.out.split_at_mut(self.position);
            tail.split_at_mut(bytes.len()).0.copy_from_slice(bytes);
        }
        self.position += bytes.len();
    }

    const fn number(&mut self, n: usize) {
        assert!(n <= u32::MAX as usize);
        self.raw(&(n as u32).to_le_bytes());
    }

    const fn text(&mut self, text: &str) {
        assert!(!text.is_empty());
        self.number(text.len());
        self.raw(text.as_bytes());
    }

    const fn record(&mut self, layout: Layout) {
        self.text(layout.name);
        self.number(layout.fields.len());
        let mut fields = layout.fields;
        while let [field, rest @ ..] = fields {
            self.text(field.name);
            self.text(field.scalar);
            self.number(field.array as usize);
            self.number(field.count);
            self.number(field.size);
            fields = rest;
        }
    }

    const fn write(mut self, service: Service) -> usize {
        self.raw(MAGIC);
        self.number(self.out.len());
        self.number(ABI as usize);
        self.number(service.generation as usize);
        self.number(service.request.size);
        self.number(service.response.size);
        self.text(service.operation);
        self.text(service.side);
        self.text(service.phase);
        self.record(service.request);
        self.record(service.response);
        assert!(self.position <= LIMIT);
        self.position
    }
}

pub const fn descriptor_size(service: Service) -> usize {
    Writer {
        out: &mut [],
        position: 0,
    }
    .write(service)
}

pub const fn descriptor<const N: usize>(service: Service) -> [u8; N] {
    let mut out = [0; N];
    let size = Writer {
        out: &mut out,
        position: 0,
    }
    .write(service);
    assert!(size == N);
    out
}

type Check<T> = Result<T, &'static str>;

fn take<'a>(data: &mut &'a [u8], count: usize) -> Check<&'a [u8]> {
    data.split_off(..count)
        .ok_or("Truncated responder descriptor")
}

fn number(data: &mut &[u8]) -> Check<u32> {
    Ok(u32::from_le_bytes(take(data, 4)?.try_into().unwrap()))
}

fn text<'a>(data: &mut &'a [u8]) -> Check<&'a str> {
    let size = number(data)? as usize;
    let value = std::str::from_utf8(take(data, size)?).map_err(|_| "Invalid descriptor UTF-8")?;
    if value.is_empty() || value.chars().any(char::is_control) {
        return Err("Invalid responder name");
    }
    Ok(value)
}

fn record(data: &mut &[u8], stride: usize) -> Check<()> {
    text(data)?;
    let mut names = BTreeSet::new();
    let mut left = stride;
    for _ in 0..number(data)? {
        if !names.insert(text(data)?) {
            return Err("Duplicate responder field");
        }
        let width = match text(data)? {
            "u8" => 1,
            "u32" | "i32" | "f32" => 4,
            "u64" | "i64" => 8,
            _ => return Err("Invalid responder field type"),
        };
        let array = number(data)?;
        let count = number(data)? as usize;
        let size = number(data)? as usize;
        if array > 1
            || count == 0
            || (array == 0 && count != 1)
            || count.checked_mul(width) != Some(size)
            || size > left
        {
            return Err("Invalid responder field layout");
        }
        left -= size;
    }
    if left != 0 {
        return Err("Responder record size mismatch");
    }
    Ok(())
}

/// Decode a bounded read-only section before loading the library. A resident
/// may declare multiple units. A replacement must supply just its target.
pub fn units(mut section: &[u8]) -> Check<Vec<Unit<'_>>> {
    if section.len() > LIMIT {
        return Err("Responder declarations exceed 64 KiB");
    }
    let mut units = Vec::new();
    let mut keys = BTreeSet::new();
    // Linkers can insert zero padding between independent declarations.
    while let Some(start) = section.iter().position(|b| *b != 0) {
        section = &section[start..];
        let mut header = section;
        if take(&mut header, 4)? != MAGIC {
            return Err("Unsupported responder descriptor");
        }
        let length = number(&mut header)? as usize;
        let bytes = take(&mut section, length)?;
        let mut data = bytes
            .get(8..)
            .ok_or("Invalid responder descriptor length")?;
        let abi = number(&mut data)?;
        let generation = number(&mut data)?;
        let request = number(&mut data)? as usize;
        let response = number(&mut data)? as usize;
        let operation = text(&mut data)?;
        let side = text(&mut data)?;
        let phase = text(&mut data)?;
        if abi != ABI
            || generation == 0
            || side != "client"
            || !(1..=LIMIT).contains(&request)
            || !(1..=LIMIT).contains(&response)
        {
            return Err("Invalid responder ABI, generation, side or stride");
        }
        if !keys.insert((operation, generation)) {
            return Err("Duplicate responder declaration");
        }
        record(&mut data, request)?;
        record(&mut data, response)?;
        if !data.is_empty() {
            return Err("Unexpected responder descriptor data");
        }
        units.push(Unit {
            operation,
            generation,
            phase,
            request,
            response,
            abi,
            bytes,
        });
    }
    if units.is_empty() {
        return Err("Missing responder declaration");
    }
    Ok(units)
}

/// Opt in one stateless function when registering a native responder.
/// Pass the ordinary [`crate::import_service!`] to [`crate::Client::respond`].
/// Only the function is replaceable. Its owner and subscription stay active.
#[macro_export]
macro_rules! replaceable_handler {
    ($module:path, $handler:path) => {{
        use $module as service;
        const LENGTH: usize = $crate::exchange::descriptor_size(service::SERVICE);
        #[unsafe(link_section = ".gkunit")]
        static RECORD: [u8; LENGTH] = $crate::exchange::descriptor(service::SERVICE);
        core::hint::black_box(&RECORD);
        $crate::handler!($module, $handler)
    }};
}

/// Export one replacement from a separate Rust cdylib. The handler must be
/// pure and synchronous. Keep no borrowed data, state, threads, callbacks or
/// other live references after returning. No plugin initialization is run.
#[macro_export]
macro_rules! native_responder {
    ($module:path, $handler:path) => {
        const _: () = {
            #[unsafe(export_name = "GateKitResponderV1")]
            unsafe extern "C" fn invoke(src: *const u8, n: usize, dst: *mut u8, m: usize) -> i32 {
                let handler: $crate::exchange::Handler =
                    $crate::replaceable_handler!($module, $handler);
                // The resident caller owns both buffers for this call.
                unsafe { handler(src, n, dst, m) }
            }
        };
    };
}
