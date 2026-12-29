//! The package verifier and launcher share the Prepare contract. Inspecting
//! declarations and bytecode never compiles, instantiates or runs a guest.
use crate::invalid;
use std::io;
use wasmparser::{Parser, Payload};

pub const MAX_GUESTS: usize = 64;
pub const GRAPH_CODE: usize = 8 << 20;

pub const EXPORT: &str = "gatekit:prepare@1";
pub const CODE: usize = 1 << 20;
const LOCALS: usize = 65536;
const FUNCTIONS: u32 = 4096;

pub fn inspect(bytes: &[u8]) -> io::Result<()> {
    if bytes.len() > CODE {
        return Err(invalid("Prepare guest exceeds code budget"));
    }
    // Tiny modules can encode huge locals arrays in a few LEB128 bytes.
    // Check expansion before the validator or compiler allocates them.
    let mut locals = LOCALS;
    for item in Parser::new(0).parse_all(bytes) {
        match item.map_err(io::Error::other)? {
            Payload::CodeSectionStart { count, .. } if count > FUNCTIONS => {
                return Err(invalid("Prepare guest exceeds function budget"));
            }
            Payload::CodeSectionEntry(body) => {
                for local in body.get_locals_reader().map_err(io::Error::other)? {
                    let (n, _) = local.map_err(io::Error::other)?;
                    locals = locals
                        .checked_sub(n as usize)
                        .ok_or_else(|| invalid("Prepare guest exceeds locals budget"))?;
                }
            }
            _ => {}
        }
    }
    let requirements = crate::private_wasm(bytes)?;
    if !requirements.exports.is_empty()
        || requirements.imports.len() != 1
        || requirements.imports[0].optional
        || requirements.imports[0].source.as_deref() != Some(EXPORT)
    {
        return Err(invalid("Expected one Prepare callback"));
    }
    Ok(())
}
