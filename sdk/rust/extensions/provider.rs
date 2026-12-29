//! Publish a group of services from one Rust/Wasm instance.
//!
//! Enable the SDK's `provider` feature for a `wasm32-unknown-unknown`
//! cdylib. Use ordinary Rust with the standard library and no imports.
//! Host supplies a bounded scratch buffer and owns dispatch. All linked
//! operations see the same state for a world. The first call in a new
//! world initializes fresh state. Replacing the module starts empty.
//! A failed preparation leaves the old generation running.
//!
//! An action can return one immutable transform snapshot. Host resolves
//! the proposals after the guest returns, then calls the same action with
//! the original request and a decision. Validate the target and revision
//! again. Do not change state while preparing or rejecting a request.
//! Stage at most one fact and its post-write state with the successful
//! response. A trap, bad reply or failed journal commit makes this instance
//! unavailable. This contains uncommitted mutations without promising rollback.
//! Use a separate outcome query and request keys to recover a lost reply.
//!
//! See [`crate::wasm_provider!`] for a complete query and [`Provider`]
//! for actions, events and correction points.

use super::{Call, Decision, MAX_RECORD, Schema};
use crate::{
    WASM_SCRATCH_BYTES,
    inapi::{Error, Target},
};

mod guest;
pub use guest::*;

#[cfg(test)]
mod tests;

/// One validated reply borrowing the guest's copied output. Event payloads
/// consist of a key, a fact and the linked query state, in that order.
#[derive(Debug, PartialEq, Eq)]
pub enum Reply<'a> {
    Done {
        output: &'a [u8],
        event: Option<(u8, &'a [u8])>,
    },
    Resolve {
        index: u8,
        input: &'a [u8],
    },
    Rejected(Error),
    Request(super::consumer::Request<'a>),
    /// Open a source or park a listener for its next row.
    Stream(super::consumer::StreamRequest<'a>),
    /// Cancel another listener in this guest by its original call ID.
    Cancel(u64),
}

/// Decode the activation reply. Indices are zero-based positions in this
/// catalog. Host also checks package ownership, exports and JSON examples.
pub fn decode_catalog(mut bytes: &[u8]) -> Option<Vec<Schema>> {
    if bytes.is_empty() || bytes.len() > WASM_SCRATCH_BYTES {
        return None;
    }
    let mut schemas = Vec::<Schema>::new();
    while !bytes.is_empty() {
        u8::try_from(schemas.len()).ok()?;
        let schema = Schema::decode(&mut bytes)?;
        if schemas.iter().any(|s| s.operation == schema.operation) {
            return None;
        }
        schemas.push(schema);
    }
    for schema in &schemas {
        if let Some(query) = &schema.query
            && !schemas.contains(query)
        {
            return None;
        }
    }
    Some(schemas)
}

/// Encode a call or its single continuation. Host supplies the same call
/// identity and request on both legs and samples control independently.
pub fn encode_call(
    index: u8,
    call: &Call,
    controlled: Option<Target>,
    request: &[u8],
    decision: Option<&Decision>,
) -> Option<Vec<u8>> {
    if request.is_empty() || request.len() > MAX_RECORD {
        return None;
    }
    let mut out = vec![index];
    out.extend(call.encode()?);
    out.push(u8::from(controlled.is_some()));
    if let Some(target) = controlled {
        if target.world != call.world {
            return None;
        }
        out.extend(target.uuid);
        out.extend(target.instance.to_le_bytes());
    }
    out.extend(request);
    if let Some(decision) = decision {
        out.extend(decision.encode()?);
    }
    Some(out)
}

/// Check all record lengths and phases against a catalog from
/// [`decode_catalog`]. Host additionally rejects a second resolve request.
pub fn decode_reply<'a>(schemas: &[Schema], index: u8, bytes: &'a [u8]) -> Option<Reply<'a>> {
    let schema = schemas.get(index as usize)?;
    let action = schema.phase == "action";
    if !action && schema.phase != "query" {
        return None;
    }
    match bytes {
        [tag @ (0 | 3), rest @ ..] => {
            let mut rest = rest;
            let output = rest.split_off(..schema.response_size())?;
            let event = match (tag, rest) {
                (0, []) => None,
                (3, [index, data @ ..]) if action => {
                    let target = schemas.get(*index as usize)?;
                    let state = target.query.as_ref().map_or(0, |q| q.response_size());
                    if target.phase != "event"
                        || data.len() != target.request_size() + target.response_size() + state
                    {
                        return None;
                    }
                    Some((*index, data))
                }
                _ => return None,
            };
            Some(Reply::Done { output, event })
        }
        [1, index, input @ ..] if action => {
            let target = schemas.get(*index as usize)?;
            target.original(input)?;
            Some(Reply::Resolve {
                index: *index,
                input,
            })
        }
        [4, bytes @ ..] if action => Some(Reply::Request(super::consumer::Request::decode(bytes)?)),
        [5, bytes @ ..] if action => Some(Reply::Stream(super::consumer::StreamRequest::decode(
            bytes,
            schema.response_size(),
        )?)),
        [6, bytes @ ..] if action && bytes.len() == 8 => {
            Some(Reply::Cancel(super::wire::id(&mut &bytes[..])?))
        }
        [2, code] => Some(Reply::Rejected(Error::from_status(*code)?)),
        _ => None,
    }
}
