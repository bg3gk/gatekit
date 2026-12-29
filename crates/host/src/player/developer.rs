//! Optional session inspector. Producer callbacks only copy bounded records.
//! Producers can also signal an armed frame with one state transition.
//! Built-in commands and capture setup happen on the inspector thread.
mod delivery;
mod dialogue;
mod extensions;
mod health;
pub(super) mod input;
mod open;
pub(super) mod panel;
mod tasks;
pub(super) use tasks::TASK_READERS;
mod watch;
mod workbench;
use super::{LIVE, Plan, exchange::FitBatch, localization::Messages, reload, sdk};
use crate::research::inspector::{
    Action, ConsoleEdit, Inspector, ResearchTarget, Stamp, extension_stream,
};
use gatekit_sdk::equipment::visibility::Observation as VisibilityItem;
use gatekit_sdk::equipment::withdraw::Withdrawal;
use gatekit_session::Startup;
use gatekit_session::capture::transport::commands::{Controls, Trigger};
use gatekit_session::inspector::tasks::{Command, Upload};
use gatekit_session::inspector::{self, Channel, Server, Wake};
use serde_json::json;
use std::{
    io,
    sync::{
        Arc, Mutex, OnceLock, RwLock,
        atomic::{AtomicBool, AtomicU64, Ordering::*},
        mpsc::{self, Receiver, SyncSender},
    },
    thread,
};

const LIMIT: usize = 64;
static ENABLED: AtomicBool = AtomicBool::new(false);
static CURRENT: RwLock<Option<Arc<Runtime>>> = RwLock::new(None);

enum Work {
    Host(u32, u64, u64, Stamp),
    World(Box<(u64, super::world::Sample)>),
    Fit(u64, Box<FitBatch>, Stamp),
    Visibility(Vec<VisibilityItem>, Stamp),
    Withdraw(Vec<Withdrawal>, Stamp),
    Console { generation: u64, source: String },
    Shared(crate::contracts::Owner, Vec<u8>),
}

enum Publication {
    Extension(crate::research::inspector::Invocation),
    Snapshot(std::sync::Weak<extensions::Snapshot>),
    Console(bool, Option<ConsoleEdit>, u64),
    SubmitConsole(u64, bool),
    Code(reload::Staged),
    Responder(reload::Replacement),
    Catalog(Messages, u64),
    Research(ResearchTarget, std::num::NonZeroU32),
}

fn stage(plan: &Plan, action: Action) -> io::Result<Publication> {
    match action {
        Action::Invoke(call) => Ok(Publication::Extension(call)),
        Action::Console(open, draft, revision) => Ok(Publication::Console(open, draft, revision)),
        Action::SubmitConsole(revision, preview) => {
            Ok(Publication::SubmitConsole(revision, preview))
        }
        Action::Code(id) => reload::stage(id.as_deref()).map(Publication::Code),
        Action::Responder(id, image) => {
            if !plan.startup.developer {
                return Err(io::Error::other("Developer mode is unavailable"));
            }
            LIVE.get()
                .ok_or_else(|| io::Error::other("No running session"))?
                .stage_responder(&plan.state, &id, &image)
                .map(Publication::Responder)
        }
        Action::Run(target, selector) => {
            if !plan.startup.developer || plan.session != target.session {
                return Err(io::Error::other("Research session expired"));
            }
            Ok(Publication::Research(target, selector))
        }
        Action::Catalog(id) => {
            let (messages, revision) = LIVE
                .get()
                .ok_or_else(|| io::Error::other("No running session"))?
                .stage_catalog(&plan.state, &id)?;
            Ok(Publication::Catalog(messages, revision))
        }
    }
}

impl Publication {
    fn commit(self) -> io::Result<Committed> {
        match self {
            Self::Extension(call) => call.dispatch(),
            Self::Snapshot(task) => extensions::Snapshot::dispatch(task),
            Self::Console(open, draft, revision) => panel::set(
                current()
                    .ok_or_else(|| io::Error::other("Session ended"))?
                    .as_ref(),
                open,
                draft.as_ref(),
                revision,
            ),
            Self::SubmitConsole(revision, preview) => {
                return panel::submit(
                    current()
                        .ok_or_else(|| io::Error::other("Session ended"))?
                        .as_ref(),
                    revision,
                    preview,
                );
            }
            Self::Code(staged) => reload::publish(staged),
            Self::Responder(staged) => LIVE
                .get()
                .ok_or_else(|| io::Error::other("No running session"))?
                .replace_responder(staged),
            Self::Catalog(messages, revision) => LIVE
                .get()
                .ok_or_else(|| io::Error::other("No running session"))?
                .publish_messages(messages, Some(revision)),
            Self::Research(target, selector) => LIVE
                .get()
                .ok_or_else(|| io::Error::other("No running session"))?
                .research(&target, selector),
        }
        .map(Committed::Revision)
    }
}

// The command and its editor receipt cross the same boundary. Sending the
// command separately can wake the worker before submitConsole has released
// the single action slot, rejecting the submitted command as busy.
enum Committed {
    Revision(u64),
    Submitted {
        revision: u64,
        generation: u64,
        source: String,
    },
}

fn finish(
    inspector: &Inspector,
    result: &io::Result<Committed>,
) -> (serde_json::Value, Option<Work>) {
    let (result, work) = match result {
        Ok(Committed::Revision(value)) => (Ok(*value), None),
        Ok(Committed::Submitted {
            revision,
            generation,
            source,
        }) => (
            Ok(*revision),
            Some(Work::Console {
                generation: *generation,
                source: source.clone(),
            }),
        ),
        Err(error) => (Err(error.to_string()), None),
    };
    (inspector.finish_action(result), work)
}

type Reply = Arc<OnceLock<io::Result<Committed>>>;

// The inspector holds the reply until completion. SDL never waits for
// the inspector, including while a candidate is still being published.
struct Boundary<T>(Mutex<Option<(T, Reply)>>);

impl<T> Boundary<T> {
    fn stage(&self, value: T) -> io::Result<Reply> {
        let mut slot = self
            .0
            .lock()
            .map_err(|_| io::Error::other("Publication failed"))?;
        if slot.is_some() {
            return Err(io::Error::other("Duplicate staged action"));
        }
        let reply = Arc::new(OnceLock::new());
        *slot = Some((value, reply.clone()));
        Ok(reply)
    }

    fn dispatch(&self, commit: impl FnOnce(T) -> io::Result<Committed>) -> bool {
        let Some((value, reply)) = self.0.try_lock().ok().and_then(|mut slot| slot.take()) else {
            return false;
        };
        // Release the slot before calling a provider that may re-enter SDL.
        let _ = reply.set(commit(value));
        true
    }
}

struct Runtime {
    input: input::Bridge,
    tx: SyncSender<Work>,
    wake: Wake,
    stop: AtomicBool,
    dropped: AtomicU64,
    display: Mutex<panel::Display>,
    console: Mutex<Option<Arc<serde_json::Value>>>,
    semantic: std::sync::OnceLock<Arc<crate::ui::console::Channel>>,
    shared: std::sync::OnceLock<Arc<crate::ui::console::Channel>>,
    capture: std::sync::OnceLock<Controls>,
    world: AtomicU64,
    task_world: AtomicU64,
    publication: Boundary<Publication>,
    interactive: bool,
}

fn current() -> Option<Arc<Runtime>> {
    if !ENABLED.load(Acquire) {
        return None;
    }
    CURRENT.try_read().ok()?.clone()
}

pub(crate) fn console_state(identity: &inspector::Identity) -> Result<serde_json::Value, String> {
    let runtime = current()
        .filter(|r| r.semantic.get().is_some_and(|c| &c.identity == identity))
        .ok_or("Console session unavailable")?;
    let state = runtime
        .console
        .lock()
        .map_err(|_| "Console offline")?
        .clone();
    Ok(state.map_or_else(|| json!({"open":false,"revision":0}), |s| (*s).clone()))
}

fn interactive(startup: &Startup) -> bool {
    startup.developer && !startup.hidden && !startup.inactive
}

pub(crate) fn developer_surface(
    identity: &inspector::Identity,
    request: &serde_json::Value,
) -> Option<Arc<crate::ui::console::Channel>> {
    let runtime = current()?;
    if request["player"] == "shared" {
        return runtime
            .shared
            .get()
            .filter(|s| &s.identity == identity)
            .cloned();
    }
    runtime
        .semantic
        .get()
        .filter(|s| &s.identity == identity && s.visible.load(Acquire) && request["op"] != "ticket")
        .cloned()
        .or_else(|| crate::player::semantic(identity))
}

pub(super) fn sample() -> Option<u64> {
    current()?.shared.get()?.requested()
}

pub(super) fn shared(provider: &super::Context, data: &[u8]) -> Option<bool> {
    let runtime = current()?;
    let sample = runtime.shared.get()?.requested()?;
    use sdk::ui::observe::Control;
    if Control::decode(data.get(..Control::SIZE)?)?.sample != sample {
        return None;
    }
    let owner = crate::contracts::Owner {
        package: provider.id.clone(),
        generation: provider.generation(),
    };
    Some(runtime.submit(Work::Shared(owner, data.to_vec())))
}

/// The dispatcher checks the author again under the transport lease.
/// A new client can arrive while the worker is draining engine events.
fn update_client(active: &mut Option<u64>, observed: Option<u64>, retire: impl FnOnce()) {
    if active.is_some() && *active != observed {
        retire();
    }
    *active = observed;
}

impl Runtime {
    fn bind_capture(&self, inspector: &Inspector, plan: &Plan) {
        if self.capture.get().is_none()
            && let Some(controls) = inspector.bind_capture(plan)
        {
            let source = self.capture.get_or_init(|| controls);
            source.initialize_world(self.world.load(Acquire));
        }
    }

    fn retire_samples(&self) {
        if let Some(channel) = self.shared.get() {
            channel.retire_samples();
        }
    }

    fn submit(&self, item: Work) -> bool {
        if self.tx.try_send(item).is_err() {
            self.dropped.fetch_add(1, Relaxed);
            self.wake.notify();
            return false;
        }
        self.wake.notify();
        true
    }
    fn display(&self, text: String) {
        if let Ok(mut display) = self.display.lock() {
            display.notice(text);
        }
    }
    fn run(&self, plan: &Plan, rx: Receiver<Work>) -> io::Result<()> {
        let identity = inspector::identify(plan, Channel::Developer)?;
        let mut providers = LIVE.get().map(|s| s.ui_providers()).unwrap_or_default();
        let mut dialogue = LIVE
            .get()
            .and_then(|s| dialogue::Observer::register(s, &identity, &mut providers));
        if let Ok(channel) = crate::ui::console::Channel::shared(identity.clone(), providers) {
            self.shared.get_or_init(|| Arc::new(channel));
        }
        if let Ok(channel) = panel::channel(identity.clone()) {
            self.semantic.get_or_init(|| Arc::new(channel));
        }
        let mut inspector = Inspector::new(identity.clone()).map_err(io::Error::other)?;
        if let Some(catalog) = LIVE.get().and_then(|session| session.catalog()) {
            inspector.bind_catalog(catalog);
        }
        let server = Server::open(&plan.state, &identity, &self.wake, Channel::Developer)?;
        let inputs = super::inapi::InputClients::open()?;
        let mut connected = None;
        let mut completion: Option<(Reply, Option<reload::resources::Change>)> = None;
        let mut delivery = delivery::Delivery::default();
        let mut watches = open::Delivery::default();
        let mut streams = watch::Delivery::default();
        let mut package = extensions::Delivery::default();
        let mut panel_streams = extensions::Delivery::default();
        let mut snapshot: Option<Reply> = None;
        let mut console = workbench::Workbench::default();
        let mut upload = Upload::default();
        let mut tasks = tasks::Tasks::new(&identity.session, &self.task_world, &self.wake);
        let reply = |generation, text| {
            if let Ok(mut display) = self.display.lock() {
                display.reply(generation, text);
            }
        };
        let detach = |console: &mut workbench::Workbench| {
            if let Some(editor) = console.disconnect() {
                reply(editor, "Tools disconnected".into());
            }
        };
        inspector.event(
            "Ready",
            "",
            json!({"renderer":identity.renderer}),
            Stamp::now(),
        );
        while !self.stop.load(Acquire) {
            server.wait(&self.wake, inspector.deadline())?;
            if self.stop.load(Acquire) {
                break;
            }
            let retire = |inspector: &mut Inspector, console: &mut workbench::Workbench| {
                inputs.disconnect();
                detach(console);
                self.input.disconnect();
                self.retire_samples();
                inspector.disconnect();
            };
            update_client(&mut connected, server.client(), || {
                upload = Upload::default();
                watches.clear();
                streams.clear();
                package = extensions::Delivery::default();
                delivery.clear();
                retire(&mut inspector, &mut console)
            });
            inspector.samples_dropped(self.dropped.swap(0, Relaxed));
            inspector.expire();
            snapshot.take_if(|reply| reply.get().is_some());
            let mut submission = None;
            if let Some(result) = completion.as_ref().and_then(|(r, _)| r.get()) {
                // Publication completion survives a full producer queue.
                if result.is_ok() {
                    inspector.refresh_label();
                }
                let (event, work) = finish(&inspector, result);
                completion = None;
                submission = work;
                if delivery.complete(&event) {
                    server.notify()?;
                }
                // Acknowledging an edit must not itself mutate the transcript.
                if event["event"] != "consoleChanged" {
                    self.display(event.to_string());
                }
            }
            for work in rx.try_iter().take(LIMIT).chain(submission) {
                if self.stop.load(Acquire) {
                    break;
                }
                match work {
                    Work::Console { generation, source } => {
                        if let Some(command) = Command::console(&source) {
                            let output = command
                                .and_then(|c| tasks.command(c, inspector.world()))
                                .map_or_else(|err| err, |data| data.to_string());
                            reply(generation, output);
                            continue;
                        }
                        if let Some(request) = extension_stream::console(&source) {
                            let output = request
                                .and_then(|r| {
                                    panel_streams.command(
                                        "console",
                                        r,
                                        inspector.world(),
                                        &self.wake,
                                    )
                                })
                                .map_or_else(|err| err, |data| data.to_string());
                            reply(generation, output);
                            continue;
                        }
                        if workbench::handles(&source) {
                            if let Err(error) =
                                console.submit(generation, inspector.revision().0, &source)
                            {
                                reply(generation, error);
                            }
                            continue;
                        }
                        self.bind_capture(&inspector, plan);
                        let output = inspector
                            .line(&source)
                            .map_or_else(|err| err, |data| data.to_string());
                        if panel::game_input(&source) {
                            self.display(output);
                        } else {
                            reply(generation, output);
                        }
                    }
                    Work::Shared(owner, rows) => {
                        if let Some(channel) = self.shared.get()
                            && let Err(e) = channel.observe(&owner, &rows)
                            && e != crate::ui::Failure::Stale
                        {
                            inspector.event(
                                "UIRejected",
                                "",
                                json!({"provider":owner.package,"reason":e}),
                                Stamp::now(),
                            );
                        }
                    }
                    Work::World(context) => {
                        if let Some(observer) = &mut dialogue {
                            observer.world = Some(*context);
                        }
                    }
                    Work::Fit(world, batch, stamp) => inspector.fit(world, batch.details(), stamp),
                    Work::Visibility(batch, stamp) => inspector.visibility(&batch, stamp),
                    Work::Withdraw(batch, stamp) => inspector.withdraw(&batch, stamp),
                    Work::Host(kind, world, value, stamp) => {
                        if matches!(kind, sdk::WORLD_LEAVE | sdk::SHUTDOWN)
                            && let Some(observer) = &mut dialogue
                        {
                            observer.world = None;
                        }
                        inspector.host(kind, world, value, stamp);
                        if kind == sdk::CATALOG_CHANGED {
                            inspector.refresh_label();
                        }
                    }
                }
            }
            server.dispatch_for(|owner, request| {
                if self.stop.load(Acquire) {
                    return Err("Developer session closing".into());
                }
                update_client(&mut connected, Some(owner), || {
                    upload = Upload::default();
                    watches.clear();
                    streams.clear();
                    package = extensions::Delivery::default();
                    delivery.clear();
                    retire(&mut inspector, &mut console)
                });
                inputs.connect(owner)?;
                if extension_stream::handles(&request) {
                    let stream = serde_json::from_value(request).map_err(|e| e.to_string())?;
                    return package.command("developer", stream, inspector.world(), &self.wake);
                }
                match request["op"].as_str() {
                    Some("taskStart" | "taskChunk" | "taskActivate" | "tasks" | "cancelTask") => {
                        let Some(command) =
                            upload.receive(owner, inspector.revision().0, request)?
                        else {
                            return Ok(json!(true));
                        };
                        return tasks.command(command, inspector.world());
                    }
                    Some(
                        "healthWatch" | "healthUnwatch" | "spatialWatch" | "spatialUnwatch"
                        | "watchNotice",
                    ) => {
                        let mut result =
                            streams.command(&request, inspector.world(), &self.wake)?;
                        if request["op"] == "watchNotice" {
                            package.take(|name, row| result[name] = json!({"update":row}));
                        }
                        return Ok(result);
                    }
                    Some(
                        "openWatch" | "openUnwatch" | "openNotice" | "reactionWatch"
                        | "reactionUnwatch" | "reactionNotice" | "activationWatch"
                        | "activationUnwatch" | "activationNotice",
                    ) => {
                        return watches.command(&request, &self.wake);
                    }
                    Some("action") => return delivery.submit(&mut inspector, request),
                    Some("actionNotice") => return Ok(delivery.take()),
                    Some("call") => self.bind_capture(&inspector, plan),
                    Some("input" | "inputResult" | "inputNotice") => {
                        return self.input.command(request, &identity.session, owner);
                    }
                    Some("workbench" | "submission" | "answer") => {
                        return console.command(&request, inspector.revision().0, reply);
                    }
                    Some("disconnect") => {
                        inputs.disconnect();
                        upload = Upload::default();
                        watches.clear();
                        streams.clear();
                        package = extensions::Delivery::default();
                        delivery.clear();
                        detach(&mut console);
                        self.retire_samples();
                        self.input.disconnect();
                        connected = None;
                    }
                    _ => {}
                }
                let evidence = request["op"] == "evidence";
                let value = inspector.command(request)?;
                if evidence {
                    self.display(value.to_string());
                }
                Ok(value)
            });
            if self.stop.load(Acquire) {
                break;
            }
            if let Some(label) = inspector.take_label_change()
                && let Ok(mut display) = self.display.lock()
            {
                display.label(label);
            }
            if let (Some(observer), Some(channel)) = (dialogue.as_mut(), self.shared.get()) {
                observer.sample(self, channel, &mut inspector);
            }
            let input_ready = self.input.ready();
            tasks.pump(|notice| self.display(notice));
            let receipts_ready = watches.completed();
            if panel_streams.pump(&self.wake) {
                panel_streams
                    .take(|name, row| self.display(json!({"event":name,"update":row}).to_string()));
            }
            let streams_ready = streams.signalled() | package.pump(&self.wake);
            if console.ready(inspector.revision()) || receipts_ready || streams_ready || input_ready
            {
                server.notify()?;
            }
            if snapshot.is_some() || completion.is_some() {
                continue;
            }
            if let Some(task) = panel_streams
                .snapshot()
                .or_else(|| package.snapshot())
                .or_else(|| tasks.snapshot())
            {
                snapshot = Some(self.publication.stage(Publication::Snapshot(task))?);
            } else if let Some(action) = inspector.take_action() {
                match stage(plan, action) {
                    Ok(publication) => {
                        // Retire either large catalog here on the inspector worker.
                        let held = match &publication {
                            Publication::Code(staged) => staged.resources.clone(),
                            _ => None,
                        };
                        completion = Some((self.publication.stage(publication)?, held));
                    }
                    Err(error) => {
                        let event = inspector.finish_action(Err(error.to_string()));
                        if delivery.complete(&event) {
                            server.notify()?;
                        }
                        self.display(event.to_string());
                    }
                }
            }
        }
        inspector.disconnect();
        let active = tasks.active();
        drop(tasks);
        if active != 0 {
            super::message(
                &plan.state,
                &format!(
                    "Developer session {} released {active} active task records on exit",
                    identity.session
                ),
            );
        }
        Ok(())
    }
}

pub(super) fn start(plan: &'static Plan) -> io::Result<()> {
    if !plan.startup.developer {
        return Ok(());
    }
    let (tx, rx) = mpsc::sync_channel(LIMIT);
    let runtime = Arc::new(Runtime {
        input: input::Bridge::default(),
        tx,
        wake: Wake::new()?,
        stop: AtomicBool::new(false),
        dropped: AtomicU64::new(0),
        display: Mutex::default(),
        console: Mutex::default(),
        semantic: std::sync::OnceLock::new(),
        shared: std::sync::OnceLock::new(),
        capture: std::sync::OnceLock::new(),
        world: AtomicU64::new(0),
        task_world: AtomicU64::new(0),
        publication: Boundary(Mutex::default()),
        interactive: interactive(&plan.startup),
    });
    let worker = runtime.clone();
    // The worker owns its stores and a strong runtime reference until it
    // returns. SDL must never join a worker staging a build or serving Tools.
    thread::Builder::new()
        .name("GateKit inspector".into())
        .spawn(move || {
            if let Err(error) = worker.run(plan, rx) {
                if let Some(controls) = worker.capture.get() {
                    controls.revoke();
                }
                worker.input.disconnect();
                worker.display(format!("Inspector unavailable: {error}"));
            }
        })?;
    *CURRENT.write().unwrap() = Some(runtime);
    ENABLED.store(true, Release);
    Ok(())
}

pub(super) fn shutdown() {
    if !ENABLED.swap(false, AcqRel) {
        return;
    }
    panel::close();
    if let Some(runtime) = CURRENT.write().unwrap().take() {
        runtime.stop.store(true, Release);
        runtime.task_world.store(0, Release);
        if let Some(controls) = runtime.capture.get() {
            controls.revoke();
        }
        runtime.wake.notify();
        // The bridge is no longer polled. Release SDL-owned state directly
        // without taking the worker's queue lock or executing a queued input.
        super::virtual_input::disconnect();
    }
}

/// Copy the SDL owner's witness only when it changes. The worker cannot
/// take the session transition lock without risking a missed game event.
pub(super) fn observed(generation: u64, sample: super::world::Sample) {
    if let Some(runtime) = current() {
        runtime.submit(Work::World(Box::new((generation, sample))));
    }
}

/// Unlike WORLD_ENTER, publication means providers have returned and the
/// client view is readable. Keep the generation even if the event queue fills.
pub(super) fn task_world(generation: u64) {
    if let Some(runtime) = current()
        && runtime.task_world.swap(generation, AcqRel) != generation
    {
        runtime.wake.notify();
    }
}

pub(super) fn wake_tasks() {
    if let Some(runtime) = current() {
        runtime.wake.notify();
    }
}

pub(super) fn event(kind: u32, generation: u64, value: u64) {
    if kind != sdk::KEY_DOWN
        && let Some(runtime) = current()
    {
        let stamp = Stamp::now();
        if matches!(kind, sdk::WORLD_ENTER | sdk::WORLD_LEAVE | sdk::SHUTDOWN) {
            let entering = kind == sdk::WORLD_ENTER;
            runtime
                .world
                .store(if entering { generation } else { 0 }, Release);
            if let Some(capture) = runtime.capture.get() {
                if kind == sdk::WORLD_LEAVE {
                    capture.signal(Trigger::WorldLeave, generation, stamp.qpc_100ns);
                } else if entering {
                    capture.enter_world(generation);
                } else {
                    capture.revoke();
                }
            }
            runtime.retire_samples();
        }
        runtime.submit(Work::Host(kind, generation, value, stamp));
    }
}

/// Bind before dispatch. A delayed return belongs to the world that
/// requested it, even if another world is active when the worker wakes.
pub(super) fn begin_fit() -> Option<impl FnOnce(FitBatch)> {
    let runtime = current()?;
    let world = runtime.world.load(Acquire);
    if world == 0 {
        return None;
    }
    Some(move |batch| {
        runtime.submit(Work::Fit(world, Box::new(batch), Stamp::now()));
    })
}

pub(super) fn visibility(items: &[VisibilityItem]) {
    if let Some(runtime) = current() {
        if items.len() > 256 {
            runtime.dropped.fetch_add(items.len() as u64, Relaxed);
            return;
        }
        runtime.submit(Work::Visibility(items.to_vec(), Stamp::now()));
    }
}

pub(super) fn withdraw(rows: &[Withdrawal]) -> bool {
    current().is_none_or(|runtime| runtime.submit(Work::Withdraw(rows.to_vec(), Stamp::now())))
}

pub(super) fn refresh() {
    if let Some(runtime) = current() {
        if runtime.input.poll() {
            runtime.wake.notify();
        }
        if runtime.publication.dispatch(Publication::commit) {
            runtime.wake.notify();
        }
        panel::refresh(&runtime);
    }
}

/// The caller supplies one successful, non-peek SDL2 poll.
pub(super) unsafe fn keyboard(event: *const u8) -> bool {
    let Some(runtime) = current().filter(|r| r.interactive) else {
        return false;
    };
    let kind = unsafe { event.cast::<u32>().read_unaligned() };
    if matches!(kind, 0x400..=0x403) {
        return unsafe { panel::pointer(&runtime, event, kind) };
    }
    if matches!(kind, 0x302 | 0x303) && panel::accepts_text() {
        if kind == 0x303 {
            // SDL_TextInputEvent contains one fixed UTF-8 buffer. Do not
            // treat composition updates as committed text.
            let bytes = unsafe { std::slice::from_raw_parts(event.add(12), 32) };
            panel::text(bytes);
        }
        return true;
    }
    if !matches!(kind, 0x300 | 0x301) {
        return false;
    }
    let key = unsafe { event.add(20).cast::<u32>().read_unaligned() };
    let mods = unsafe { event.add(24).cast::<u16>().read_unaligned() };
    let repeat = unsafe { *event.add(13) } != 0;
    panel::key(&runtime, key, mods, kind == 0x300, repeat)
}

#[test]
fn a_new_request_owner_retires_the_previous_client_before_dispatch() {
    let mut client = None;
    let mut retired = 0;
    update_client(&mut client, Some(5), || retired += 1);
    update_client(&mut client, Some(5), || retired += 1);
    assert_eq!(retired, 0);
    // Dispatch sees a successor without observing an idle interval.
    update_client(&mut client, Some(7), || retired += 1);
    assert_eq!(retired, 1);
    assert_eq!(client, Some(7));
    update_client(&mut client, None, || retired += 1);
    update_client(&mut client, None, || retired += 1);
    assert_eq!(retired, 2);
}

#[test]
fn publication_skips_a_busy_slot_and_cannot_reenter_or_repeat() {
    let boundary = Boundary(Mutex::default());
    let reply = boundary.stage(17).unwrap();
    assert!(boundary.stage(18).is_err());
    let held = boundary.0.lock().unwrap();
    assert!(!boundary.dispatch(|_| unreachable!()));
    assert!(reply.get().is_none());
    drop(held);
    assert!(boundary.dispatch(|revision| {
        assert!(!boundary.dispatch(|_| unreachable!()));
        assert!(reply.get().is_none());
        Ok(Committed::Revision(revision))
    }));
    assert!(matches!(reply.get(), Some(Ok(Committed::Revision(17)))));
    assert!(!boundary.dispatch(|_| unreachable!()));
    let failed = boundary.stage(19).unwrap();
    assert!(boundary.dispatch(|_| Err(io::Error::other("expired"))));
    assert!(failed.get().unwrap().is_err());
    assert!(!boundary.dispatch(|_| unreachable!()));
}

#[test]
fn interactive_panel_requires_explicit_visible_launch() {
    let mut startup = Startup::default();
    assert!(!interactive(&startup));
    startup.developer = true;
    assert!(interactive(&startup));
    for (hidden, inactive) in [(true, false), (false, true), (true, true)] {
        startup.hidden = hidden;
        startup.inactive = inactive;
        assert!(!interactive(&startup));
    }
}

#[cfg(all(test, feature = "visual-tests"))]
#[test]
fn console_pixels() {
    let image = panel::fixture_frame().rasterize().unwrap();
    let color = |x, y| u32::from_be_bytes(image.get_pixel(x, y).0) >> 8;
    assert_eq!(color(1100, 600), 0x10151e);
    assert_eq!(color(1100, 10), 0x1a2230);
    assert_eq!(color(178, 9), 0x79e4c2);
    assert_eq!(color(9, 440), 0x79e4c2);
    assert!((100..145).any(|x| (98..120).any(|y| color(x, y) == 0xffcc84)));
    assert!((19..55).any(|x| (434..456).any(|y| color(x, y) >> 16 > 150)));
}
