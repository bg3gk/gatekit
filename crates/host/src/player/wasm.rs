//! Wasm callbacks receive bounded batches, provider records or task replies. An empty linker
//! rules out reentry, host calls and ambient WASI capabilities.
use gatekit_packages::{
    WASM_SCRATCH_BYTES, WASM_SESSION, WASM_TABLES, WASM_WORLD,
    contracts::{Export, Requirements},
    wasm_import, wasm_limits,
};
pub(super) use gatekit_sdk::inapi::task::{Turn, Wait};
use gatekit_sdk::{
    extensions::{Proposal, Schema, provider::decode_catalog},
    inapi::Target,
};
use std::{collections::BTreeMap, io};
use wasmi::{
    Config, Engine, Linker, Memory, Module, Store, StoreLimits, StoreLimitsBuilder, TypedFunc,
};

pub(super) const SCRATCH: usize = WASM_SCRATCH_BYTES;
const FUEL: u64 = 1_000_000;

#[cfg(test)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(in crate::player) struct Metrics {
    pub wakes: u64,
    pub continuations: u64,
    pub empty: u64,
    pub unknown: u64,
    pub local_reentries: u64,
    pub fuel: u64,
    pub guest_ns: u64,
    pub memory: usize,
    pub last_trap: Option<wasmi::TrapCode>,
}

#[cfg(test)]
thread_local! {
    static METRICS: std::cell::Cell<Metrics> = Default::default();
}

#[cfg(test)]
pub(in crate::player) fn metrics() -> Metrics {
    METRICS.get()
}

#[cfg(test)]
pub(in crate::player) fn measure(update: impl FnOnce(&mut Metrics)) {
    let mut sample = metrics();
    update(&mut sample);
    METRICS.set(sample);
}

fn invalid(reason: impl Into<String>) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, reason.into())
}

pub(super) struct Guest {
    runtime: Runtime,
    world: Option<TaskFactory>,
    session: Option<TaskFactory>,
    handlers: BTreeMap<Export, Handler>,
    transforms: BTreeMap<Export, (Schema, Option<Handler>)>,
    provider: Option<Handler>,
    schemas: Vec<Schema>,
}

pub(super) fn controlled(world: u64) -> Option<Target> {
    let target = super::inapi::controlled().ok()?.target();
    (target.world == world).then_some(target)
}

#[derive(Clone, Copy)]
struct Handler {
    memory: Memory,
    offset: usize,
    func: TypedFunc<i32, i32>,
}

impl Guest {
    pub(super) fn load(bytes: &[u8], requirements: &Requirements) -> io::Result<Self> {
        Self::instantiate(module(bytes)?, requirements)
    }

    /// A Console provider has no installed manifest or package callbacks.
    /// Inspect the same offline metadata before executing its factory.
    pub(super) fn script(bytes: &[u8]) -> io::Result<Option<(Self, Requirements)>> {
        let module = module(bytes)?;
        if module.get_export(gatekit_packages::WASM_PROVIDER).is_none() {
            return Ok(None);
        }
        if module.get_export("gatekit_task").is_some() || installed_task(&module) {
            return Err(invalid("Expected one Console entry point"));
        }
        let requirements = gatekit_packages::wasm(bytes)?;
        if !requirements.imports.is_empty() {
            return Err(invalid(
                "Console providers cannot import services or callbacks",
            ));
        }
        let guest = Self::instantiate(module, &requirements)?;
        Ok(Some((guest, requirements)))
    }

    /// A synchronous rule has no task continuation or other callback that
    /// could share its state. Validate the declaration before admission.
    pub(super) fn rule(bytes: &[u8], owner: &str) -> io::Result<Self> {
        gatekit_packages::id(owner)?;
        let requirements = gatekit_packages::private_wasm(bytes)?;
        requirements.validate(owner)?;
        let module = module(bytes)?;
        if !requirements.exports.is_empty()
            || requirements.imports.len() != 1
            || module.get_export("gatekit_task").is_some()
        {
            return Err(invalid("Expected a single Console Transform"));
        }
        let guest = Self::instantiate(module, &requirements)?;
        if !matches!(guest.declarations().next(), Some((_, true))) {
            return Err(invalid("Expected an enabled Transform"));
        }
        Ok(guest)
    }

    fn instantiate(module: Module, requirements: &Requirements) -> io::Result<Self> {
        let mut exports = BTreeMap::new();
        let mut provider_name = None;
        for export in module.exports() {
            let name = export.name();
            if name == gatekit_packages::WASM_PROVIDER {
                provider_name = Some(name);
                continue;
            }
            let transform = gatekit_packages::wasm_transform(name)?;
            let is_transform = transform.is_some();
            let Some(import) = transform.or(wasm_import(name)?) else {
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
            if exports.insert(key, (name, is_transform)).is_some() {
                return Err(invalid("Duplicate guest callback"));
            }
        }
        // A trap can leave any guest global or memory cell half-written.
        // Give the entire provider one instance separate from each independent
        // callback. A faulty provider loses all of its publications together.
        if provider_name.is_some() == requirements.exports.is_empty() {
            return Err(invalid("Provider and declared exports disagree"));
        }
        let has_world = module.get_export(WASM_WORLD).is_some();
        let has_session = module.get_export(WASM_SESSION).is_some();
        let count = exports.len()
            + usize::from(provider_name.is_some())
            + usize::from(has_world)
            + usize::from(has_session);
        let mut runtime = Runtime::new(&module, count)?;
        let mut instantiate = |name: &str| runtime.instantiate(&module, name);
        let mut handlers = BTreeMap::new();
        let mut participants = Vec::new();
        for (key, (name, transform)) in exports {
            let handler = instantiate(name)?;
            if transform {
                participants.push((key, handler));
            } else {
                handlers.insert(key, handler);
            }
        }
        let provider = provider_name.map(instantiate).transpose()?;
        let task = |entry| -> io::Result<TaskFactory> {
            let factory = TaskFactory {
                module: module.clone(),
                count,
                entry,
            };
            // Validate the scratch buffer and entry signature before replacing
            // a live generation. No task receives a request at this point.
            drop(factory.start()?);
            Ok(factory)
        };
        let mut guest = Self {
            runtime,
            world: has_world.then(|| task(WASM_WORLD)).transpose()?,
            session: has_session.then(|| task(WASM_SESSION)).transpose()?,
            handlers,
            transforms: BTreeMap::new(),
            provider,
            schemas: Vec::new(),
        };
        for (key, handler) in participants {
            let (schema, enabled) =
                guest
                    .runtime
                    .invoke(handler, &[], SCRATCH, |written, bytes| {
                        let fail = || invalid("Invalid transform declaration");
                        let mut data = bytes.get(..written as usize).ok_or_else(fail)?;
                        let enabled = match data.split_off_first() {
                            Some(0) => false,
                            Some(1) => true,
                            _ => return Err(fail()),
                        };
                        let schema = Schema::decode(&mut data).ok_or_else(fail)?;
                        if !data.is_empty()
                            || schema.phase != "transform"
                            || schema.operation != key.operation
                            || schema.generation != key.generation
                        {
                            return Err(fail());
                        }
                        Ok((schema, enabled))
                    })?;
            guest
                .transforms
                .insert(key, (schema, enabled.then_some(handler)));
        }
        if provider.is_some() {
            guest.schemas = decode_catalog(&guest.provider_call(&[])?)
                .filter(|catalog| !catalog.is_empty())
                .ok_or_else(|| invalid("Invalid provider catalog"))?;
        }
        Ok(guest)
    }

    pub(super) fn schemas(&self) -> &[Schema] {
        &self.schemas
    }

    /// Clone just the compiled module while the package slot is held.
    /// The task owner creates its fresh store after releasing that slot.
    pub(super) fn world(&self) -> Option<TaskFactory> {
        self.world.clone()
    }

    pub(super) fn session(&self) -> Option<TaskFactory> {
        self.session.clone()
    }

    pub(super) fn declarations(&self) -> impl Iterator<Item = (&Schema, bool)> {
        self.transforms.values().map(|(s, h)| (s, h.is_some()))
    }

    pub(super) fn participates(&self) -> bool {
        !self.transforms.is_empty() || !self.schemas.is_empty()
    }

    pub(super) fn propose(&mut self, op: &Export, request: &[u8]) -> Option<io::Result<Proposal>> {
        let handler = self.transforms.get(op)?.1?;
        let result = self.runtime.invoke(handler, request, 5, |written, bytes| {
            if written != 5 {
                return Err(invalid("Invalid proposal size"));
            }
            match Proposal::decode(bytes) {
                Proposal::Invalid => Err(invalid("Invalid proposal")),
                proposal => Ok(proposal),
            }
        });
        if result.is_err() {
            self.transforms.get_mut(op)?.1 = None;
        }
        Some(result)
    }

    /// Only the loader sends an empty request, to fetch the declaration.
    pub(super) fn provider_call(&mut self, input: &[u8]) -> io::Result<Vec<u8>> {
        let handler = self.provider.ok_or_else(|| invalid("Missing provider"))?;
        self.runtime.exchange(handler, input)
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
        let result = self.runtime.invoke(handler, input, output_size, decode);
        if result.is_err() {
            self.handlers.remove(op);
        }
        result.map(Some)
    }
}

fn installed_task(module: &Module) -> bool {
    module.get_export(WASM_WORLD).is_some() || module.get_export(WASM_SESSION).is_some()
}

fn module(bytes: &[u8]) -> io::Result<Module> {
    let mut config = Config::default();
    config.consume_fuel(true);
    let engine = Engine::new(&config);
    let module = Module::new(&engine, bytes).map_err(io::Error::other)?;
    if module.imports().next().is_some() {
        return Err(invalid("Guest imports are unavailable"));
    }
    Ok(module)
}

struct Runtime {
    store: Store<StoreLimits>,
}

impl Runtime {
    fn new(module: &Module, count: usize) -> io::Result<Self> {
        let (bytes, elements) = wasm_limits(count)?;
        let limits = StoreLimitsBuilder::new()
            .instances(count)
            .memories(count)
            .tables(count * WASM_TABLES)
            .table_elements(elements)
            .memory_size(bytes)
            .trap_on_grow_failure(true)
            .build();
        let mut store = Store::new(module.engine(), limits);
        store.limiter(|limits| limits);
        store.set_fuel(FUEL).map_err(io::Error::other)?;
        Ok(Self { store })
    }

    fn instantiate(&mut self, module: &Module, name: &str) -> io::Result<Handler> {
        let linker = Linker::new(module.engine());
        let instance = linker
            .instantiate_and_start(&mut self.store, module)
            .map_err(io::Error::other)?;
        let memory = instance
            .get_memory(&self.store, "memory")
            .ok_or_else(|| invalid("Missing linear memory"))?;
        let offset = instance
            .get_typed_func::<(), i32>(&self.store, "gatekit_buffer")
            .and_then(|f| f.call(&mut self.store, ()))
            .map_err(io::Error::other)? as u32 as usize;
        if offset
            .checked_add(SCRATCH)
            .is_none_or(|end| end > memory.data_size(&self.store))
        {
            return Err(invalid("Scratch area outside guest memory"));
        }
        let func = instance
            .get_typed_func::<i32, i32>(&self.store, name)
            .map_err(io::Error::other)?;
        Ok(Handler {
            memory,
            offset,
            func,
        })
    }

    fn exchange(&mut self, handler: Handler, input: &[u8]) -> io::Result<Vec<u8>> {
        if input.len() > SCRATCH {
            return Err(invalid("Guest request exceeds scratch space"));
        }
        self.invoke(handler, input, SCRATCH, |written, bytes| {
            bytes
                .get(..written as usize)
                .filter(|out| !out.is_empty())
                .map(<[u8]>::to_vec)
                .ok_or_else(|| invalid("Invalid guest output length"))
        })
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
        #[cfg(test)]
        let started = std::time::Instant::now();
        let result = func.call(&mut self.store, input.len() as i32);
        #[cfg(test)]
        measure(|m| {
            m.guest_ns += started.elapsed().as_nanos() as u64;
            m.fuel += FUEL - self.store.get_fuel().unwrap();
            m.memory = m.memory.max(memory.data_size(&self.store));
            if let Err(error) = &result {
                m.last_trap = error.as_trap_code();
            }
        });
        let written = result.map_err(io::Error::other)?;
        decode(written, &memory.data(&self.store)[offset..offset + size])
    }
}

/// One share of the package generation's memory and table budgets.
/// Keep at most one live store per entry point.
#[derive(Clone)]
pub(super) struct TaskFactory {
    module: Module,
    count: usize,
    entry: &'static str,
}

impl TaskFactory {
    pub(super) fn start(&self) -> io::Result<Task> {
        let mut runtime = Runtime::new(&self.module, self.count)?;
        let handler = runtime.instantiate(&self.module, self.entry)?;
        Ok(Task { runtime, handler })
    }
}

/// Each asynchronous task keeps its own isolated store across suspensions.
pub(super) struct Task {
    runtime: Runtime,
    handler: Handler,
}

impl Task {
    pub(super) fn load(bytes: &[u8]) -> io::Result<Self> {
        let module = module(bytes)?;
        if installed_task(&module) {
            return Err(invalid("Expected one Console entry point"));
        }
        let mut runtime = Runtime::new(&module, 1)?;
        let handler = runtime.instantiate(&module, "gatekit_task")?;
        Ok(Self { runtime, handler })
    }

    pub(super) fn poll(&mut self, input: &[u8]) -> io::Result<Vec<u8>> {
        self.runtime.exchange(self.handler, input)
    }

    pub(super) fn poll_installed(&mut self, input: &[u8]) -> io::Result<Turn> {
        Turn::decode(&self.poll(input)?).ok_or_else(|| invalid("Invalid package task response"))
    }
}

#[cfg(test)]
pub(super) use tests::world_guest;

#[cfg(test)]
mod tests {
    use super::*;
    use gatekit_game::packages::{
        self,
        contracts::{Candidate, Status, inspect},
    };
    use gatekit_sdk::visibility::{Observation, Resolution};
    use std::path::PathBuf;

    pub(in crate::player) fn world_guest(source: &str) -> Vec<u8> {
        use std::{
            io::Write,
            process::{Command, Stdio},
            sync::atomic::{AtomicUsize, Ordering},
        };
        static NEXT: AtomicUsize = AtomicUsize::new(0);
        let library =
            PathBuf::from(std::env::var_os("GATEKIT_WORLD_SDK").expect("Set GATEKIT_WORLD_SDK"));
        let path = std::env::current_exe().unwrap().with_file_name(format!(
            "world-{}-{}.wasm",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        assert!(!path.exists());
        let mut child = Command::new(std::env::var_os("RUSTC").unwrap_or_else(|| "rustc".into()))
            .args([
                "--target=wasm32-unknown-unknown",
                "--edition=2024",
                "--crate-type=cdylib",
                "-Copt-level=1",
                "-Coverflow-checks=yes",
                "-Cpanic=abort",
                "-Cstrip=debuginfo",
                "--extern",
            ])
            .arg(format!("gatekit_sdk={}", library.display()))
            .arg("-o")
            .arg(&path)
            .arg("-")
            .stdin(Stdio::piped())
            .spawn()
            .unwrap();
        child
            .stdin
            .take()
            .unwrap()
            .write_all(source.as_bytes())
            .unwrap();
        assert!(child.wait().unwrap().success());
        let bytes = std::fs::read(&path).unwrap();
        std::fs::remove_file(path).unwrap();
        bytes
    }

    #[test]
    #[ignore = "set GATEKIT_WORLD_PACKAGE to a GKM that starts with controlled().await?"]
    fn world_task_from_pinned_package_propagates_failed_selection() -> io::Result<()> {
        use gatekit_sdk::{
            INAPI_PARTY_CONTROLLED,
            inapi::{Controlled, Error, encode},
        };
        let root = PathBuf::from(std::env::var_os("GATEKIT_WORLD_PACKAGE").unwrap());
        let package = packages::verify(&root)?;
        let bytes = packages::pin(&package)?.wasm(&package.manifest)?;
        let guest = Guest::load(&bytes, &package.manifest.contracts)?;
        let mut task = guest.world().unwrap().start()?;
        let turn = task.poll_installed(&[])?;
        assert_eq!(turn.wait, Wait::Inapi(INAPI_PARTY_CONTROLLED, vec![]));
        let mut input = vec![0];
        input.extend(INAPI_PARTY_CONTROLLED.to_le_bytes());
        input.extend(encode::<Controlled>(Err(Error::Ambiguous)));
        let denied = task.poll_installed(&input)?;
        assert_eq!(denied.wait, Wait::Error);
        assert_eq!(denied.output, "Ambiguous");
        Ok(())
    }

    #[test]
    #[ignore = "requires GATEKIT_WORLD_SDK, the guest-enabled wasm32 gatekit-sdk rlib"]
    fn installed_tasks_check_the_transfer_buffer_before_activation() -> io::Result<()> {
        for entry in [WASM_WORLD, WASM_SESSION] {
            let bytes = world_guest(&format!(
                r#"
                #[unsafe(no_mangle)]
                pub extern "C" fn gatekit_buffer() -> i32 {{ -1 }}
                #[unsafe(no_mangle)]
                pub extern "C" fn {entry}(len: i32) -> i32 {{ len }}
            "#,
            ));
            let requirements = gatekit_packages::wasm(&bytes)?;
            let err = Guest::load(&bytes, &requirements).err().unwrap();
            assert_eq!(err.to_string(), "Scratch area outside guest memory");
        }
        Ok(())
    }

    #[test]
    #[ignore = "requires GATEKIT_WORLD_SDK, the guest-enabled wasm32 gatekit-sdk rlib"]
    fn session_task_stays_suspended_across_independent_world_entries() -> io::Result<()> {
        use gatekit_sdk::{
            INAPI_KEYBOARD_WATCH,
            inapi::{Error, KeyboardWatch, encode},
        };
        let bytes = world_guest(
            r#"
            use gatekit_sdk::inapi::guest::{SessionGame, WorldGame, emit};
            gatekit_sdk::session_task!(session);
            gatekit_sdk::world_task!(world);
            async fn session(game: SessionGame) -> Result<(), String> {
                emit("session");
                let _watch = game.input().watch().await?;
                Ok(())
            }
            async fn world(_: WorldGame) -> Result<(), String> {
                emit("world");
                Ok(())
            }
        "#,
        );
        let requirements = gatekit_packages::wasm(&bytes)?;
        let guest = Guest::load(&bytes, &requirements)?;
        let mut session = guest.session().unwrap().start()?;
        let first = session.poll_installed(&[])?;
        assert_eq!(first.output, "session");
        assert_eq!(first.wait, Wait::Inapi(INAPI_KEYBOARD_WATCH, vec![]));
        for _ in 0..2 {
            let turn = guest.world().unwrap().start()?.poll_installed(&[])?;
            assert_eq!(turn.output, "world");
            assert_eq!(turn.wait, Wait::Done);
        }
        let mut input = vec![0];
        input.extend(INAPI_KEYBOARD_WATCH.to_le_bytes());
        input.extend(encode::<KeyboardWatch>(Err(Error::Stale)));
        let denied = session.poll_installed(&input)?;
        assert_eq!(denied.wait, Wait::Error);
        assert_eq!(denied.output, "Stale");
        Ok(())
    }

    #[test]
    #[ignore = "requires GATEKIT_WORLD_SDK, the guest-enabled wasm32 gatekit-sdk rlib"]
    fn console_task_cannot_admit_an_installed_session_entry() -> io::Result<()> {
        let bytes = world_guest(
            r#"
            use gatekit_sdk::inapi::guest::SessionGame;
            gatekit_sdk::session_task!(run);
            async fn run(_: SessionGame) -> Result<(), String> { Ok(()) }
            #[unsafe(no_mangle)]
            pub extern "C" fn gatekit_task(len: i32) -> i32 { len }
        "#,
        );
        let guest = Guest::load(&bytes, &gatekit_packages::wasm(&bytes)?)?;
        assert!(guest.world().is_none());
        assert_eq!(
            guest.session().unwrap().start()?.poll_installed(&[])?.wait,
            Wait::Done
        );
        assert!(Task::load(&bytes).is_err());
        Ok(())
    }

    gatekit_sdk::service! {
        pub mod world_vote {
            operation: "example/widget/adjust", generation: 1,
            side: "client", phase: "transform", description: "Adjust one value.",
            request Change { original: i32 }, response Vote { kind: u8, value: i32 }
        }
    }

    #[test]
    #[ignore = "requires GATEKIT_WORLD_SDK, the guest-enabled wasm32 gatekit-sdk rlib"]
    fn world_task_requests_are_invalid_transform_proposals() -> io::Result<()> {
        let contract = gatekit_sdk::extension!(world_vote, Fair, r#"{"original":1}"#);
        let declaration = contract.schema().encode().unwrap();
        let bytes = world_guest(&format!(
            r#"
            use gatekit_sdk::inapi::guest::WorldGame;
            gatekit_sdk::world_task!(run);
            async fn run(game: WorldGame) -> Result<(), String> {{
                let _key = game.open_key().await?;
                Ok(())
            }}
            #[unsafe(export_name = "gatekit_transform:example/widget/adjust@1")]
            pub extern "C" fn adjust(len: i32) -> i32 {{
                if len != 0 {{ return gatekit_world(0); }}
                gatekit_sdk::services::wasm::enter(|buffer| {{
                    let schema = {declaration:?};
                    buffer[0] = 1;
                    buffer[1..=schema.len()].copy_from_slice(&schema);
                    Some(1 + schema.len() as i32)
                }})
            }}
        "#
        ));
        let requirements = gatekit_packages::wasm(&bytes)?;
        let op = requirements.imports[0].contract();
        assert!(Guest::rule(&bytes, "sample/task").is_err());
        let mut guest = Guest::load(&bytes, &requirements)?;
        assert!(guest.propose(&op, &[1]).unwrap().is_err());
        assert!(guest.propose(&op, &[1]).is_none());
        let turn = guest.world().unwrap().start()?.poll_installed(&[])?;
        assert_eq!(turn.wait, Wait::Inapi(gatekit_sdk::INAPI_OPEN_KEY, vec![]));
        Ok(())
    }

    #[test]
    #[ignore = "requires GATEKIT_WORLD_SDK, the guest-enabled wasm32 gatekit-sdk rlib"]
    fn world_task_isolated_from_callbacks_and_previous_world() -> io::Result<()> {
        use gatekit_sdk::{
            INAPI_PARTY_CONTROLLED,
            inapi::{Controlled, Error, encode},
        };
        let bytes = world_guest(
            r#"
            use gatekit_sdk::inapi::guest::{WorldGame, emit};
            use std::cell::Cell;
            thread_local! { static ENTERED: Cell<bool> = const { Cell::new(false) }; }
            gatekit_sdk::world_task!(run);
            async fn run(game: WorldGame) -> Result<(), String> {
                assert!(!ENTERED.replace(true));
                emit("entered");
                let hero = game.party().controlled().await?;
                match hero.player {
                    1 => emit(hero.instance),
                    2 => loop { std::hint::spin_loop() },
                    3 => { std::hint::black_box(core::arch::wasm32::memory_grow::<0>(32)); }
                    4 => { emit("OutcomeUnknown"); return Err("Unconfirmed".into()); }
                    _ => unreachable!(),
                }
                Ok(())
            }
            #[unsafe(export_name = "gatekit:example/widget/echo@1")]
            pub extern "C" fn echo(len: i32) -> i32 {
                assert!(!ENTERED.get());
                len
            }
        "#,
        );
        let requirements = gatekit_packages::wasm(&bytes)?;
        let op = requirements.imports[0].contract();
        let mut guest = Guest::load(&bytes, &requirements)?;
        let world = guest.world().unwrap();
        let start = || -> io::Result<Task> {
            let mut task = world.start()?;
            let turn = task.poll_installed(&[])?;
            assert_eq!(turn.output, "entered");
            assert_eq!(turn.wait, Wait::Inapi(INAPI_PARTY_CONTROLLED, vec![]));
            Ok(task)
        };
        let reply = |payload: Vec<u8>| {
            let mut bytes = vec![0];
            bytes.extend(INAPI_PARTY_CONTROLLED.to_le_bytes());
            bytes.extend(payload);
            bytes
        };
        let select = |player| {
            reply(encode(Ok(Controlled {
                player,
                world: u64::MAX,
                uuid: [3; 16],
                instance: (1 << 53) + 1,
                revision: 1,
                age_micros: 0,
            })))
        };
        drop(start()?);
        for (player, trap) in [
            (2, wasmi::TrapCode::OutOfFuel),
            (3, wasmi::TrapCode::GrowthOperationLimited),
        ] {
            start()?.poll_installed(&select(player)).unwrap_err();
            assert_eq!(metrics().last_trap, Some(trap));
            assert_eq!(guest.apply(&op, &[1], 1)?, Some(vec![1]));
        }
        let rejected =
            start()?.poll_installed(&reply(encode::<Controlled>(Err(Error::NoWorld))))?;
        assert_eq!(rejected.wait, Wait::Error);
        assert_eq!(rejected.output, "NoWorld");
        let failed = start()?.poll_installed(&select(4))?;
        assert_eq!(failed.wait, Wait::Error);
        assert_eq!(failed.output, "OutcomeUnknown\nUnconfirmed");
        let done = start()?.poll_installed(&select(1))?;
        assert_eq!(done.wait, Wait::Done);
        assert_eq!(done.output, "9007199254740993");
        Ok(())
    }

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
