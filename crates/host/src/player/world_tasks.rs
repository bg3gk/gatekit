//! One optional worker for installed tasks. Session entry runs once at
//! startup. World entry runs once per published world. Never replay an
//! entry on reload: the previous future may already have changed the game.
use super::{CLOSED, Context, game::Game, message, wasm};
use gatekit_session::inspector::Wake;
use serde_json::json;
use std::{
    io,
    sync::{
        OnceLock,
        atomic::{
            AtomicU64,
            Ordering::{AcqRel, Acquire},
        },
    },
    time::Instant,
};

static WORKER: OnceLock<Worker> = OnceLock::new();

#[cfg(test)]
pub(super) mod scale;

struct Worker {
    world: AtomicU64,
    wake: Wake,
}

struct Slot {
    ctx: &'static Context,
    entry: Entry,
    entered: Option<u64>,
    task: Option<Task>,
}

#[derive(Clone, Copy, PartialEq)]
enum Entry {
    Session,
    World,
}

impl Entry {
    fn module(self, guest: &wasm::Guest) -> Option<wasm::TaskFactory> {
        match self {
            Self::Session => guest.session(),
            Self::World => guest.world(),
        }
    }
}

struct Task {
    entry: Entry,
    generation: u64,
    guest: wasm::Task,
    game: Game,
    polls: u64,
}

pub(super) fn start(plugins: &[&'static Context]) -> io::Result<()> {
    let mut slots = Vec::new();
    for &ctx in plugins {
        let guest = ctx
            .guest
            .lock()
            .map_err(|_| io::Error::other("Guest unavailable"))?;
        for entry in [Entry::Session, Entry::World] {
            if guest
                .as_ref()
                .and_then(|guest| entry.module(guest))
                .is_some()
            {
                slots.push(Slot {
                    ctx,
                    entry,
                    entered: None,
                    task: None,
                });
            }
        }
    }
    if slots.is_empty() {
        return Ok(());
    }
    WORKER
        .set(Worker {
            world: AtomicU64::new(0),
            wake: Wake::new()?,
        })
        .map_err(|_| io::Error::other("Duplicate task worker"))?;
    let worker = WORKER.get().unwrap();
    std::thread::Builder::new()
        .name("GateKit installed tasks".into())
        .spawn(move || {
            while !CLOSED.load(Acquire) {
                for slot in &mut slots {
                    slot.dispatch(worker);
                }
                if let Err(e) = worker.wake.wait(None) {
                    message(
                        &slots[0].ctx.home,
                        &format!("Installed task wait failed: {e}"),
                    );
                    return;
                }
            }
        })?;
    Ok(())
}

pub(super) fn publish(world: u64) {
    if let Some(worker) = WORKER.get()
        && worker.world.swap(world, AcqRel) != world
    {
        worker.wake.notify();
    }
}

pub(super) fn reloaded() {
    if let Some(worker) = WORKER.get() {
        worker.wake.notify();
    }
}

pub(super) fn shutdown() {
    publish(0);
    reloaded();
}

impl Slot {
    fn dispatch(&mut self, worker: &Worker) {
        let ctx = self.ctx;
        // Zero is the session scope. World tasks only bind to positive
        // generations. UI sources check the actual world at every access.
        let world = match self.entry {
            Entry::Session => 0,
            Entry::World => worker.world.load(Acquire),
        };
        if let Some(task) = self.task.as_mut()
            && !task.current(ctx, worker)
        {
            task.game.retire();
            task.log(ctx, "retired", "", 0);
            self.task = None;
        }
        if (self.entry == Entry::World && world == 0)
            || CLOSED.load(Acquire)
            || !ctx.active.load(Acquire)
        {
            return;
        }
        let mut task;
        let input;
        if self.entered != Some(world) {
            self.entered = Some(world);
            match Task::start(ctx, self.entry, world) {
                Ok(new) => task = new,
                Err(e) => {
                    message(
                        &ctx.home,
                        &format!("Installed task {} failed to start: {e}", ctx.id),
                    );
                    return;
                }
            }
            input = Vec::new();
        } else {
            let Some(mut pending) = self.task.take() else {
                return;
            };
            let Some(reply) = pending.game.notification() else {
                self.task = Some(pending);
                return;
            };
            task = pending;
            input = reply.bytes();
        }
        let started = Instant::now();
        let mut output = String::new();
        let result = task.poll(ctx, worker, input, &mut output);
        task.game.finish_delivery();
        if !matches!(result, Ok(false)) {
            // Revoke pending input before writing the terminal log entry.
            task.game.retire();
        }
        let ns = started.elapsed().as_nanos();
        match result {
            Ok(true) => task.log(ctx, "completed", &output, ns),
            Ok(false) => {
                task.log(ctx, "pending", &output, ns);
                self.task = Some(task);
            }
            Err(error) => task.log(ctx, &format!("failed: {error}"), &output, ns),
        }
    }
}

impl Task {
    fn start(ctx: &Context, entry: Entry, world: u64) -> io::Result<Self> {
        let (module, generation) = {
            let _guard = ctx
                .services
                .code
                .read()
                .map_err(|_| io::Error::other("Code unavailable"))?;
            let guest = ctx
                .guest
                .lock()
                .map_err(|_| io::Error::other("Guest unavailable"))?;
            (
                guest
                    .as_ref()
                    .and_then(|guest| entry.module(guest))
                    .ok_or_else(|| io::Error::other("Missing installed task"))?,
                ctx.generation(),
            )
        };
        Ok(Self {
            entry,
            generation,
            guest: module.start()?,
            game: Game::package(&ctx.id, generation, world),
            polls: 0,
        })
    }

    fn current(&self, ctx: &Context, worker: &Worker) -> bool {
        !CLOSED.load(Acquire)
            && ctx.active.load(Acquire)
            && ctx.generation() == self.generation
            && (self.entry == Entry::Session || worker.world.load(Acquire) == self.game.world)
    }

    fn poll(
        &mut self,
        ctx: &Context,
        worker: &Worker,
        mut input: Vec<u8>,
        output: &mut String,
    ) -> Result<bool, String> {
        self.game.renew();
        loop {
            if !self.current(ctx, worker) {
                return Err("Retired installed task".into());
            }
            self.polls += 1;
            let turn = self
                .guest
                .poll_installed(&input)
                .map_err(|e| e.to_string())?;
            if !turn.output.is_empty() {
                if !output.is_empty() {
                    output.push('\n');
                }
                output.push_str(&turn.output);
            }
            let wasm::Wait::Inapi(key, bytes) = turn.wait else {
                return match turn.wait {
                    wasm::Wait::Done => Ok(true),
                    _ => Err("Guest error".into()),
                };
            };
            // Serialize only the Host operation with replacement. The guest
            // runs outside all package and publication locks.
            let _guard = ctx.services.code.read().map_err(|_| "Code unavailable")?;
            if !self.current(ctx, worker) {
                return Err("Retired installed task".into());
            }
            let response = match self.entry {
                Entry::World => {
                    self.game
                        .request(key, &bytes, None, &worker.world, &worker.wake)?
                }
                Entry::Session => self.game.session_request(key, &bytes, &worker.wake)?,
            };
            let Some(reply) = response else {
                return Ok(false);
            };
            input = reply.bytes();
        }
    }

    fn log(&self, ctx: &Context, status: &str, output: &str, ns: u128) {
        let entry = match self.entry {
            Entry::Session => "session_task",
            Entry::World => "world_task",
        };
        message(
            &ctx.home,
            &json!({(entry):ctx.id,"generation":self.generation,
            "status":status,"output":output,"polls":self.polls,"burst_ns":ns,"game":self.game})
            .to_string(),
        );
    }
}

#[test]
#[ignore = "requires GATEKIT_WORLD_SDK, the guest-enabled wasm32 gatekit-sdk rlib"]
fn a_fault_does_not_restart_or_block_a_peer_and_retirement_revokes_calls() -> io::Result<()> {
    use super::{open_context, packages, reload, samples};
    use std::{fs, sync::atomic::Ordering::Release};

    let home = std::env::current_exe()?.with_file_name(format!("entry-{}", std::process::id()));
    fs::create_dir(&home)?;
    let package = packages::verify(&samples::examples().join("data"))?;
    let worker = Worker {
        world: 0.into(),
        wake: Wake::new()?,
    };
    let create = |name: &str, body: &str| -> io::Result<Slot> {
        let path = home.join(name);
        fs::create_dir(&path)?;
        let ctx = open_context(&package, &path, Default::default(), 0)?;
        let bytes = wasm::world_guest(&format!(
            r#"
            use gatekit_sdk::inapi::guest::{{SessionGame, WorldGame, emit}};
            gatekit_sdk::session_task!(startup);
            async fn startup(_: SessionGame) -> Result<(), String> {{ emit("startup"); Ok(()) }}
            gatekit_sdk::world_task!(run);
            async fn run(_: WorldGame) -> Result<(), String> {{ {body} }}
        "#
        ));
        *ctx.guest.lock().unwrap() = Some(wasm::Guest::load(&bytes, &ctx.contracts)?);
        Ok(Slot {
            ctx,
            entry: Entry::World,
            entered: None,
            task: None,
        })
    };
    let mut fault = create("fault", "core::arch::wasm32::unreachable()")?;
    let mut peer = create("peer", r#"emit("entered"); Ok(())"#)?;
    let log = |slot: &Slot| slot.ctx.home.join("plugin.log");
    let mut session = Slot {
        ctx: peer.ctx,
        entry: Entry::Session,
        entered: None,
        task: None,
    };
    peer.dispatch(&worker);
    assert!(!log(&peer).exists());
    session.dispatch(&worker);
    let bound = Task::start(peer.ctx, Entry::Session, 0)?;
    assert!(bound.current(peer.ctx, &worker));
    worker.world.store(1, Release);
    assert!(bound.current(peer.ctx, &worker));
    for _ in 0..2 {
        session.dispatch(&worker);
        fault.dispatch(&worker);
        peer.dispatch(&worker);
    }
    let failed = fs::read_to_string(log(&fault))?;
    assert_eq!(failed.lines().count(), 1);
    assert!(failed.contains("failed:"));
    let before = fs::read_to_string(log(&peer))?;
    assert_eq!(before.matches("startup").count(), 1);
    assert_eq!(before.matches("entered").count(), 1);
    let mut stale = Task::start(peer.ctx, Entry::World, 1)?;
    let bytes = wasm::world_guest(
        r#"
        use gatekit_sdk::inapi::guest::{WorldGame, emit};
        gatekit_sdk::world_task!(run);
        async fn run(_: WorldGame) -> Result<(), String> { emit("replaced"); Ok(()) }
    "#,
    );
    let code = wasm::Guest::load(&bytes, &peer.ctx.contracts)?;
    reload::apply(&[peer.ctx], 1, reload::staged_guest(peer.ctx, code, 1))?;
    assert!(!bound.current(peer.ctx, &worker));
    session.dispatch(&worker);
    peer.dispatch(&worker);
    assert_eq!(before, fs::read_to_string(log(&peer))?);
    assert!(
        stale
            .poll(peer.ctx, &worker, vec![], &mut String::new())
            .is_err()
    );
    assert_eq!(stale.polls, 0);
    let mut closing = Task::start(peer.ctx, Entry::World, 1)?;
    worker.world.store(0, Release);
    assert!(
        closing
            .poll(peer.ctx, &worker, vec![], &mut String::new())
            .is_err()
    );
    worker.world.store(2, Release);
    peer.dispatch(&worker);
    assert_eq!(
        fs::read_to_string(log(&peer))?.matches("replaced").count(),
        1
    );
    for slot in [fault, peer] {
        fs::remove_file(log(&slot))?;
        fs::remove_dir(&slot.ctx.home)?;
        fs::remove_dir(slot.ctx.home.parent().unwrap())?;
        fs::remove_dir(slot.ctx.home.parent().unwrap().parent().unwrap())?;
    }
    fs::remove_dir(home)
}
