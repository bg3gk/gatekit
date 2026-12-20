//! Wasm callbacks can only transform bounded value batches. An empty linker
//! rules out reentry, host calls and ambient WASI capabilities.
use gatekit_packages::{
    WASM_SCRATCH_BYTES, WASM_TABLES,
    contracts::{Export, Requirements},
    wasm_import, wasm_limits,
};
use std::{collections::BTreeMap, io};
use wasmi::{
    Config, Engine, Linker, Memory, Module, Store, StoreLimits, StoreLimitsBuilder, TypedFunc,
};

pub(super) const SCRATCH: usize = WASM_SCRATCH_BYTES;
const FUEL: u64 = 1_000_000;

fn invalid(reason: impl Into<String>) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, reason.into())
}

pub(super) struct Guest {
    store: Store<StoreLimits>,
    handlers: BTreeMap<Export, Handler>,
}

#[derive(Clone, Copy)]
struct Handler {
    memory: Memory,
    offset: usize,
    func: TypedFunc<i32, i32>,
}

impl Guest {
    pub(super) fn load(bytes: &[u8], requirements: &Requirements) -> io::Result<Self> {
        let mut config = Config::default();
        config.consume_fuel(true);
        let engine = Engine::new(&config);
        let module = Module::new(&engine, bytes).map_err(io::Error::other)?;
        if module.imports().next().is_some() {
            return Err(invalid("Guest imports are unavailable"));
        }
        let mut exports = BTreeMap::new();
        for export in module.exports() {
            let name = export.name();
            let Some(import) = wasm_import(name)? else {
                continue;
            };
            let key = import.contract();
            if !requirements.imports.iter().any(|i| {
                i.operation == key.operation
                    && i.generation == key.generation
                    && (import.optional || !i.optional)
            }) {
                return Err(invalid(format!("Undeclared guest callback {name}")));
            }
            if exports.insert(key, name).is_some() {
                return Err(invalid("Duplicate guest callback"));
            }
        }
        // A trap can leave any guest global or memory cell half-written.
        // Share compiled code and a bounded store, never mutable instances.
        let count = exports.len();
        let (bytes, elements) = wasm_limits(count)?;
        let limits = StoreLimitsBuilder::new()
            .instances(count)
            .memories(count)
            .tables(count * WASM_TABLES)
            .table_elements(elements)
            .memory_size(bytes)
            .trap_on_grow_failure(true)
            .build();
        let mut store = Store::new(&engine, limits);
        store.limiter(|limits| limits);
        store.set_fuel(FUEL).map_err(io::Error::other)?;
        let linker = Linker::new(&engine);
        let mut handlers = BTreeMap::new();
        for (key, name) in exports {
            let instance = linker
                .instantiate_and_start(&mut store, &module)
                .map_err(io::Error::other)?;
            let memory = instance
                .get_memory(&store, "memory")
                .ok_or_else(|| invalid("Missing linear memory"))?;
            let offset = instance
                .get_typed_func::<(), i32>(&store, "gatekit_buffer")
                .and_then(|f| f.call(&mut store, ()))
                .map_err(io::Error::other)? as u32 as usize;
            if offset
                .checked_add(SCRATCH)
                .is_none_or(|end| end > memory.data_size(&store))
            {
                return Err(invalid("Scratch area outside guest memory"));
            }
            let func = instance
                .get_typed_func::<i32, i32>(&store, name)
                .map_err(io::Error::other)?;
            handlers.insert(
                key,
                Handler {
                    memory,
                    offset,
                    func,
                },
            );
        }
        Ok(Self { store, handlers })
    }

    /// A fault retires the callback for this generation. Only a complete,
    /// correctly sized response leaves the guest, even when it wrote before a trap.
    pub(super) fn apply(
        &mut self,
        op: &Export,
        input: &[u8],
        output_size: usize,
    ) -> io::Result<Option<Vec<u8>>> {
        self.apply_checked(op, input, output_size, Ok)
    }

    pub(super) fn apply_checked<T>(
        &mut self,
        op: &Export,
        input: &[u8],
        output_size: usize,
        decode: impl FnOnce(Vec<u8>) -> io::Result<T>,
    ) -> io::Result<Option<T>> {
        self.run(op, input, output_size, |written, bytes| {
            if written != output_size as i32 {
                return Err(invalid(format!(
                    "Expected {output_size} result bytes, received {written}"
                )));
            }
            decode(bytes.to_vec())
        })
    }

    /// A declined request can fall back without retiring the formatter.
    /// A trap or a malformed result retires only this ID in this generation.
    pub(super) fn format(&mut self, id: &str, input: &[u8]) -> io::Result<Option<String>> {
        let op = Export {
            operation: id.into(),
            generation: gatekit_sdk::formatter::GENERATION,
        };
        self.run(&op, input, SCRATCH, |written, bytes| {
            if written == gatekit_sdk::formatter::FALLBACK {
                return Ok(None);
            }
            let text = bytes
                .get(..written as usize)
                .filter(|data| !data.contains(&0))
                .and_then(|data| std::str::from_utf8(data).ok())
                .ok_or_else(|| invalid("Invalid locale formatter response"))?;
            Ok(Some(text.to_owned()))
        })?
        .ok_or_else(|| invalid("Retired locale formatter"))
    }

    fn run<T>(
        &mut self,
        op: &Export,
        input: &[u8],
        output_size: usize,
        decode: impl FnOnce(i32, &[u8]) -> io::Result<T>,
    ) -> io::Result<Option<T>> {
        let Some(&handler) = self.handlers.get(op) else {
            return Ok(None);
        };
        if input.is_empty() || input.len() > SCRATCH || !(1..=SCRATCH).contains(&output_size) {
            return Err(invalid("Batch exceeds guest scratch area"));
        }
        let result = self.invoke(handler, input, output_size, decode);
        if result.is_err() {
            self.handlers.remove(op);
        }
        result.map(Some)
    }

    fn invoke<T>(
        &mut self,
        Handler {
            memory,
            offset,
            func,
        }: Handler,
        input: &[u8],
        size: usize,
        decode: impl FnOnce(i32, &[u8]) -> io::Result<T>,
    ) -> io::Result<T> {
        self.store.set_fuel(FUEL).map_err(io::Error::other)?;
        if size > input.len() {
            memory.data_mut(&mut self.store)[offset + input.len()..offset + size].fill(0);
        }
        memory
            .write(&mut self.store, offset, input)
            .map_err(io::Error::other)?;
        let written = func
            .call(&mut self.store, input.len() as i32)
            .map_err(io::Error::other)?;
        decode(written, &memory.data(&self.store)[offset..offset + size])
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use gatekit_game::packages::{
        self,
        contracts::{Candidate, Status, inspect},
    };
    use gatekit_sdk::visibility::{Observation, Resolution};
    use std::path::PathBuf;

    #[test]
    #[ignore = "set GATEKIT_VISIBILITY_PACKAGE to the compiled Dialogue Bow package"]
    fn dialogue_bow_proposes_only_for_the_sheathed_ranged_main_hand() -> io::Result<()> {
        let root = PathBuf::from(std::env::var_os("GATEKIT_VISIBILITY_PACKAGE").unwrap());
        let package = packages::verify(&root)?;
        assert_eq!(package.manifest.id, "example/dialogue-bow");
        let requirements = &package.manifest.contracts;
        let [rule] = requirements.imports.as_slice() else {
            panic!("Expected one visibility callback");
        };
        let operation = rule.contract();
        assert_eq!(operation.operation, gatekit_sdk::visibility::OPERATION);
        assert_eq!(operation.generation, gatekit_sdk::visibility::GENERATION);
        assert!(!rule.optional);
        let bytes = packages::pin(&package)?.wasm(&package.manifest)?;
        let mut guest = Guest::load(&bytes, requirements)?;
        // Match the provider's initial cinematic copy. It has an item and a
        // hidden baseline before the private model has been created.
        let copy = Observation {
            world: 1,
            subject: (1 << 53) + 1,
            item: u64::MAX,
            generation: 1,
            model: 0,
            skeleton: 0,
            camera: 0,
            slot: 2,
            view: 4,
            drawn: 0,
            cinematic: 1,
            dialogue: 0,
            visible: 0,
            proposal: 0,
        };
        let world = Observation {
            subject: 1 << 53,
            view: 0,
            cinematic: 0,
            ..copy
        };
        let rows = [
            (copy, 1),
            (
                Observation {
                    model: 12,
                    generation: 2,
                    ..copy
                },
                1,
            ),
            (Observation { slot: 1, ..copy }, 0),
            (Observation { slot: 3, ..copy }, 0),
            (Observation { drawn: 1, ..copy }, 0),
            (world, 0),
            (
                Observation {
                    dialogue: 1,
                    ..world
                },
                1,
            ),
        ];
        let mut input = vec![0; Observation::SIZE * rows.len()];
        for ((row, _), bytes) in rows
            .iter()
            .zip(input.as_chunks_mut::<{ Observation::SIZE }>().0)
        {
            row.encode(bytes).unwrap();
        }
        let result = guest
            .apply(&operation, &input, rows.len() * Resolution::SIZE)?
            .unwrap();
        let (replies, rest) = result.as_chunks::<{ Resolution::SIZE }>();
        assert!(rest.is_empty());
        assert_eq!(replies.len(), rows.len());
        for ((_, expected), bytes) in rows.iter().zip(replies) {
            let reply = Resolution::decode(bytes).unwrap();
            assert_eq!((reply.choice, reply.receipt), (*expected, 0));
        }
        Ok(())
    }

    #[test]
    #[ignore = "set GATEKIT_ISOLATION_PACKAGE to the compiled dialogue-bow isolation fixture"]
    fn wasm_trap_preserves_the_independent_counter() -> io::Result<()> {
        let root = PathBuf::from(std::env::var_os("GATEKIT_ISOLATION_PACKAGE").unwrap());
        let package = packages::verify(&root)?;
        let bytes = packages::pin(&package)?.wasm(&package.manifest)?;
        let requirements = &package.manifest.contracts;
        let [counter, visibility] = requirements.imports.as_slice() else {
            panic!("Expected two compiled callbacks");
        };
        assert!(!counter.optional && visibility.optional);
        assert_eq!(visibility.feature, "Dialogue visibility");
        let provider = |op| Requirements {
            exports: vec![op],
            imports: Vec::new(),
        };
        let count = provider(counter.contract());
        let rule = provider(visibility.contract());
        for (n, expected) in [
            (0, Status::MissingOperation),
            (1, Status::Available),
            (2, Status::Ambiguous),
        ] {
            let candidates = [
                Candidate::new("example/counter", "1", &count),
                Candidate::new("example/listener", "1", requirements),
                Candidate::new("example/first", "1", &rule),
                Candidate::new("example/second", "1", &rule),
            ];
            let report = inspect(&candidates[..2 + n]);
            assert!(report.blocked.is_empty());
            assert_eq!(report.links[1].status, expected);
            assert_eq!(
                report.dependencies("example/listener").collect::<Vec<_>>(),
                ["example/counter"]
            );
        }
        let next = |guest: &mut Guest, id: u64, expected: u32| -> io::Result<()> {
            let data = guest
                .apply(&counter.contract(), &id.to_le_bytes(), 12)?
                .unwrap();
            assert_eq!(&data[..8], &id.to_le_bytes());
            assert_eq!(&data[8..], &expected.to_le_bytes());
            Ok(())
        };
        for (slot, expected) in [
            (2, wasmi::TrapCode::UnreachableCodeReached),
            (1, wasmi::TrapCode::OutOfFuel),
            (3, wasmi::TrapCode::GrowthOperationLimited),
        ] {
            let mut guest = Guest::load(&bytes, requirements)?;
            next(&mut guest, 1 << 53, 1)?;
            let mut batch = [0; Observation::SIZE * 2];
            // The first row already wrote a response when the second one traps.
            let mut row = Observation::decode(&batch[..Observation::SIZE]).unwrap();
            row.slot = slot;
            row.encode(&mut batch[Observation::SIZE..]).unwrap();
            let operation = visibility.contract();
            let failure = guest
                .apply(&operation, &batch, Resolution::SIZE * 2)
                .unwrap_err();
            let trap = failure
                .get_ref()
                .and_then(|e| e.downcast_ref::<wasmi::Error>())
                .and_then(wasmi::Error::as_trap_code);
            assert_eq!(trap, Some(expected), "slot {slot}: {failure}");
            let valid = &batch[..Observation::SIZE];
            assert!(guest.apply(&operation, valid, Resolution::SIZE)?.is_none());
            next(&mut guest, (1 << 53) + 1, 2)?;
            let mut replacement = Guest::load(&bytes, requirements)?;
            let reply = replacement
                .apply(&operation, valid, Resolution::SIZE)?
                .unwrap();
            let resolution = Resolution::decode(&reply).unwrap();
            assert_eq!((resolution.choice, resolution.receipt), (1, 0));
            next(&mut replacement, u64::MAX, 1)?;
            next(&mut guest, u64::MAX, 3)?;
        }
        Ok(())
    }
}
