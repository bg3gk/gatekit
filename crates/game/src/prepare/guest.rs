//! One isolated instance per generator. No system, clock or profile imports.
//! The SDK scratch region receives CBOR [(Key, Value), ...] in read order.
//! The callback returns the length of a CBOR `Vec<Operation>` in the same region.
use super::*;
pub(super) use gatekit_packages::resources::prepare::{EXPORT, inspect};
use gatekit_packages::{WASM_MEMORY_BYTES, WASM_TABLE_ELEMENTS, WASM_TABLES};
use wasmi::{Config, EnforcedLimits, Engine, Linker, Module, Store, StoreLimitsBuilder};
const FUEL: u64 = 10_000_000;

pub(super) fn run(
    code: &[u8],
    input: &[u8],
    remaining: &mut u64,
    output_limit: usize,
) -> io::Result<Vec<u8>> {
    if input.len() > SCRATCH {
        return Err(fail("Prepare input budget exceeded"));
    }
    if output_limit == 0 {
        return Err(fail("Prepare output budget exceeded"));
    }
    if *remaining == 0 {
        return Err(fail("Prepare graph fuel exhausted"));
    }
    let mut config = Config::default();
    config
        .consume_fuel(true)
        .enforced_limits(EnforcedLimits::strict());
    // A fresh engine also drops compiled code before the next guest.
    let engine = Engine::new(&config);
    #[cfg(test)]
    let start = std::time::Instant::now();
    let module = Module::new(&engine, code).map_err(io::Error::other)?;
    #[cfg(test)]
    let compile = start.elapsed();
    let mut store = Store::new(
        &engine,
        StoreLimitsBuilder::new()
            .memory_size(WASM_MEMORY_BYTES)
            .memories(1)
            .instances(1)
            .tables(WASM_TABLES)
            .table_elements(WASM_TABLE_ELEMENTS)
            .trap_on_grow_failure(true)
            .build(),
    );
    store.limiter(|l| l);
    let allowance = FUEL.min(*remaining);
    store.set_fuel(allowance).map_err(io::Error::other)?;
    let guest = Linker::new(&engine)
        .instantiate_and_start(&mut store, &module)
        .map_err(io::Error::other)?;
    let memory = guest
        .get_memory(&store, "memory")
        .ok_or_else(|| fail("Missing Prepare guest memory"))?;
    let offset = guest
        .get_typed_func::<(), u32>(&store, "gatekit_buffer")
        .map_err(io::Error::other)?
        .call(&mut store, ())
        .map_err(io::Error::other)? as usize;
    if memory
        .data(&store)
        .len()
        .checked_sub(offset)
        .is_none_or(|n| n < SCRATCH)
    {
        return Err(fail("Prepare scratch outside guest memory"));
    }
    memory
        .write(&mut store, offset, input)
        .map_err(io::Error::other)?;
    let len = guest
        .get_typed_func::<u32, u32>(&store, EXPORT)
        .map_err(io::Error::other)?
        .call(&mut store, input.len() as u32)
        .map_err(io::Error::other)? as usize;
    if !(1..=SCRATCH).contains(&len) {
        return Err(fail("Invalid Prepare output size"));
    }
    if len > output_limit {
        return Err(fail("Prepare output budget exceeded"));
    }
    let used = allowance - store.get_fuel().map_err(io::Error::other)?;
    *remaining -= used;
    #[cfg(test)]
    eprintln!(
        "Prepare compile={compile:?} code={} fuel={used} memory={} input={} output={len}",
        code.len(),
        memory.data(&store).len(),
        input.len()
    );
    Ok(memory.data(&store)[offset..offset + len].to_vec())
}
