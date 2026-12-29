//! The SDL 2.30.6 dynamic API runs in the child selected by Player.
//! Only the stock archive index is bound before the first event poll.
//! No package code runs under the SDL initialization lock.
mod achievements;
mod game;
mod inapi;
pub(crate) use inapi::{
    activation, controlled, health, health_disconnect, health_next, health_subscribe,
    health_unsubscribe, input_query, inspect, native_ui_busy, nearby, open, open_cancel, open_key,
    open_status, open_with, position, reaction_answer, reaction_cancel, reaction_disconnect,
    reaction_key, reaction_next, reaction_status, reaction_subscribe, reaction_unsubscribe,
    reactions, snapshot, snapshots, spatial_disconnect, spatial_next, spatial_subscribe,
    spatial_unsubscribe, summary, tab_page_busy, ui_query, view,
};
use inapi::{input_read, input_register, input_retire};
mod bindings;
mod developer;
mod dx11;
mod equipment;
#[cfg(test)]
#[path = "../../../sdk/tests/samples.rs"]
mod samples;
mod slot;
pub(crate) use developer::{console_state, developer_surface};
pub(crate) use equipment::semantic;
mod exchange;
pub(crate) use exchange::extensions::{
    Extension, ExtensionFeed, ExtensionSample, extensions, invoke_extension, stream_extension,
};
mod localization;
pub(crate) use localization::Service as CatalogService;
mod reload;
pub(crate) fn retained_responders() -> Option<(usize, u64)> {
    reload::retained()
}
pub mod storage;
mod virtual_input;
mod visitor;
mod wasm;
mod world;
mod world_tasks;
use gatekit_sdk as sdk;
use gatekit_session::packages::{self, Package, directory};
use gatekit_session::{Plan, Ready};
use sdk::{Api, Callback, Event};
use std::{
    cell::Cell,
    collections::{BTreeMap, BTreeSet},
    ffi::c_void,
    fs,
    io::{self, Write},
    os::windows::ffi::OsStrExt,
    path::{Path, PathBuf},
    sync::{
        Arc, Mutex, OnceLock,
        atomic::{AtomicBool, AtomicU64, Ordering},
    },
};
use windows_sys::Win32::System::LibraryLoader::*;

// The same Player DLL implements SDL and the optional Vulkan capture layer.
#[used]
static LAYER: unsafe extern "system" fn(*mut c_void) -> i32 =
    gatekit_vulkan_canary::vkNegotiateLoaderLayerInterfaceVersion;

type Poll = unsafe extern "C" fn(*mut u8) -> i32;
type Quit = unsafe extern "C" fn();
static SDL: OnceLock<(Poll, Quit)> = OnceLock::new();
static LIVE: OnceLock<storage::Session> = OnceLock::new();
static STARTED: AtomicBool = AtomicBool::new(false);
static CLOSED: AtomicBool = AtomicBool::new(false);
static ENTRY_US: AtomicU64 = AtomicU64::new(0);
static LAUNCH: OnceLock<Option<Plan>> = OnceLock::new();
static ACHIEVEMENTS: OnceLock<String> = OnceLock::new();

fn receipt(plan: &Plan, first_poll_unix_us: u64) -> Ready {
    Ready {
        session: plan.session.clone(),
        pid: std::process::id(),
        achievements_status: ACHIEVEMENTS.get().cloned().unwrap_or_default(),
        sdl_entry_unix_us: ENTRY_US.load(Ordering::Acquire),
        first_poll_unix_us,
        loaded: vec![],
        sha256: vec![],
        errors: vec![],
        startup_error: None,
    }
}

fn timestamp_us() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_micros() as u64
}

// SDL_dynapi_procs.h, release-2.30.6, Windows, including varargs entries.
const POLL: usize = 85;
const QUIT: usize = 21;
type Entry = unsafe extern "C" fn(u32, *mut usize, u32) -> i32;

/// # Safety
/// Called by the supported SDL implementation with its writable ABI v1 table.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn SDL_DYNAPI_entry(version: u32, table: *mut usize, bytes: u32) -> i32 {
    let _ = ENTRY_US.compare_exchange(0, timestamp_us(), Ordering::Release, Ordering::Relaxed);
    if version != 1 || table.is_null() || (bytes as usize) < (POLL + 1) * size_of::<usize>() {
        return -1;
    }
    unsafe {
        let sdl = GetModuleHandleW(windows_sys::core::w!("SDL2.dll"));
        if sdl.is_null() {
            return -1;
        }
        let Some(entry) = GetProcAddress(sdl, c"SDL_DYNAPI_entry".as_ptr().cast()) else {
            return -1;
        };
        let delegate: Entry = std::mem::transmute(entry);
        if delegate(version, table, bytes) != 0 {
            return -1;
        }
        let poll = table.add(POLL);
        let quit = table.add(QUIT);
        if *poll == 0 || *quit == 0 {
            return -1;
        }
        let _ = SDL.set((
            std::mem::transmute::<usize, Poll>(*poll),
            std::mem::transmute::<usize, Quit>(*quit),
        ));
    }
    let mut args = std::env::args_os();
    if args.any(|arg| arg == "-mediaPath")
        && let Some(media) = args.next()
    {
        LAUNCH.get_or_init(|| {
            let plan = Plan::read().ok()?;
            // Plan::read authenticated this renderer, its pinned view and session.
            let binding = unsafe {
                gatekit_session::media::bind_archives(&plan, Path::new(&media))
                    .and_then(|_| gatekit_session::media::configure_startup(&plan, table, bytes))
            };
            if let Err(error) = binding {
                let mut ready = receipt(&plan, 0);
                ready.startup_error = Some(format!("Cannot prepare BG3 startup. {error}"));
                let _ = gatekit_session::publication::write_json(&plan.report(), &ready);
                return None;
            }
            // Initialize while the renderer is still loading SDL, before
            // the game starts checking modules and opening saved games.
            ACHIEVEMENTS.get_or_init(|| achievements::configure(&plan));
            Some(plan)
        });
    }
    // Publish callbacks only after the installation view is ready.
    unsafe {
        if LAUNCH
            .get()
            .and_then(Option::as_ref)
            .is_some_and(|p| p.startup.developer)
        {
            gatekit_session::overlay::enable();
        }
        if LAUNCH.get().and_then(Option::as_ref).is_some() {
            // A controller provider is optional. An incompatible SDL table
            // leaves the stock functions in place and input state unavailable.
            let _ = virtual_input::pad::install(table, bytes);
            let _ = virtual_input::sdl::pointer::install(table, bytes);
        }
        *table.add(POLL) = poll_event as *const () as usize;
        *table.add(QUIT) = quit_event as *const () as usize;
    }
    0
}

unsafe extern "C" fn poll_event(event: *mut u8) -> i32 {
    let Some(&(poll, _)) = SDL.get() else {
        return 0;
    };
    if CLOSED.load(Ordering::Acquire) {
        bindings::finish_shutdown();
        return unsafe { poll(event) };
    }
    if !STARTED.load(Ordering::Acquire) && !STARTED.swap(true, Ordering::AcqRel) {
        let first_poll_unix_us = timestamp_us();
        let Some(plan) = LAUNCH.get_or_init(|| Plan::read().ok()) else {
            return unsafe { poll(event) };
        };
        let mut ready = receipt(plan, first_poll_unix_us);
        if let Err(e) = gatekit_session::fault::enable_runtime_dump(&plan.state, &plan.session) {
            ready.errors.push(format!("Crash monitor unavailable: {e}"));
        }
        if let Err(e) = activate(plan, &mut ready) {
            ready.errors.push(e.to_string());
        } else if !CLOSED.load(Ordering::Acquire)
            && let Err(e) = developer::start(plan)
        {
            ready
                .errors
                .push(format!("Developer inspector unavailable: {e}"));
        }
        let _ = gatekit_session::publication::write_json(&plan.report(), &ready);
    }
    if CLOSED.load(Ordering::Acquire) {
        developer::shutdown();
        bindings::finish_shutdown();
        return unsafe { poll(event) };
    }
    // Complete a virtual tap before another physical event can interleave.
    if unsafe { virtual_input::sdl::release(event) } {
        unsafe { notify_key(event, 1) };
        return 1;
    }
    bindings::drain();
    if CLOSED.load(Ordering::Acquire) {
        return unsafe { poll(event) };
    }
    world::refresh();
    inapi::routing::refresh();
    developer::refresh();
    equipment::refresh();
    let result = unsafe { poll(event) };
    // BG3 can exit without calling SDL_Quit. Only consume the notification
    // for Host lifecycle purposes. The game still owns the original event.
    if unsafe { terminal_event(event, result) } {
        shutdown();
        return result;
    }
    // Host overlays handle real events. A virtual chord intended for the
    // game must never reopen Console or type into the submitting editor.
    let original = result == 1;
    let result = unsafe { virtual_input::sdl::event(event, result) };
    // SDL_KeyboardEvent in SDL2. Ignore repeated keys and peek calls.
    if result == 1
        && !event.is_null()
        && unsafe { (original && developer::keyboard(event)) || equipment::keyboard(event) }
    {
        return 0;
    }
    unsafe { notify_key(event, result) };
    result
}

unsafe fn notify_key(event: *const u8, result: i32) {
    if result == 1
        && !event.is_null()
        && unsafe { event.cast::<u32>().read_unaligned() } == 0x300
        && unsafe { *event.add(13) } == 0
    {
        let key = unsafe { event.add(20).cast::<u32>().read_unaligned() };
        let mods = unsafe { event.add(24).cast::<u16>().read_unaligned() };
        if let Some(session) = LIVE.get() {
            session.key_down(u64::from(key) | (u64::from(mods) << 32));
        }
    }
}
unsafe fn terminal_event(event: *const u8, result: i32) -> bool {
    const SDL_QUIT: u32 = 0x100;
    result == 1 && !event.is_null() && unsafe { event.cast::<u32>().read_unaligned() } == SDL_QUIT
}

#[test]
fn shutdown_requires_a_dequeued_quit_event() {
    let event = 0x100u32.to_ne_bytes();
    unsafe {
        assert!(!terminal_event(std::ptr::null(), 1));
        assert!(!terminal_event(event.as_ptr(), 0));
        assert!(!terminal_event(event.as_ptr(), -1));
        // A window can be replaced while the game remains active.
        assert!(!terminal_event(0x200u32.to_ne_bytes().as_ptr(), 1));
        assert!(terminal_event(event.as_ptr(), 1));
    }
}

fn shutdown() {
    if CLOSED.swap(true, Ordering::AcqRel) {
        bindings::finish_shutdown();
        return;
    }
    close_session();
}

fn close_session() {
    virtual_input::sdl::mouse::shutdown();
    if let Some(session) = LIVE.get() {
        session.close_admission();
    }
    developer::shutdown();
    world_tasks::shutdown();
    equipment::shutdown();
    bindings::shutdown(|| {
        if let Some(session) = LIVE.get() {
            session.shutdown();
        }
    });
}

unsafe extern "C" fn quit_event() {
    shutdown();
    if let Some((_, quit)) = SDL.get() {
        unsafe { quit() };
    }
}

type Resources = BTreeMap<String, Vec<PathBuf>>;
#[cfg_attr(test, derive(Default))]
struct Services {
    build: u32,
    storage: Arc<storage::Hub>,
    code: std::sync::RwLock<()>,
    routes: exchange::Routes,
    equipment: equipment::Equipment,
    bindings: Arc<bindings::Hub>,
    resources: OnceLock<Resources>,
    records: Arc<reload::resources::Hub>,
    localization: localization::Service,
    endpoints: OnceLock<Vec<&'static Context>>,
    revision: AtomicU64,
}

#[cfg(test)]
impl Services {
    fn fixture() -> Self {
        Self {
            build: gatekit_session::BUILD,
            ..Self::default()
        }
    }
}

struct Context {
    release: reload::Release,
    bindings: Option<bindings::Staging>,
    id: String,
    contracts: packages::contracts::Requirements,
    rules: Vec<crate::composition::Compatibility>,
    registered: std::sync::RwLock<exchange::State>,
    capabilities: u64,
    root: PathBuf,
    home: PathBuf,
    services: Arc<Services>,
    events: Mutex<BTreeMap<u32, (u64, Callback)>>,
    guest: Mutex<Option<wasm::Guest>>,
    active: AtomicBool,
    files: Mutex<packages::Pinned>,
}

// Scope sensitive calls to this package's synchronous callback. A delayed
// worker must never write into a different save of the same world.
thread_local! {
    static CALL: Cell<(*const Context, u32, u64)> = const { Cell::new((std::ptr::null(),0,0)) };
}

impl Context {
    fn call<T>(&self, kind: u32, generation: u64, run: impl FnOnce() -> T) -> T {
        let previous = CALL.replace((self, kind, generation));
        let result = run();
        CALL.set(previous);
        result
    }
    fn deliver(&self, event: &Event) {
        if !self.active.load(Ordering::Acquire) {
            return;
        }
        if event.kind == sdk::SHUTDOWN
            && let Ok(mut guest) = self.guest.lock()
        {
            *guest = None;
        }
        if let Some(f) = self.callback(event.kind, event.generation) {
            self.call(event.kind, event.generation, || unsafe { f(event) });
        }
        if event.kind == sdk::WORLD_LEAVE
            && let Ok(mut events) = self.events.lock()
        {
            events.retain(|_, (generation, _)| *generation == 0);
        }
        if event.kind == sdk::SHUTDOWN {
            self.active.store(false, Ordering::Release);
            inapi::retire_ui_readers(&self.id, self.generation());
        }
    }

    fn cancel_startup(&self) {
        self.deliver(&Event {
            size: size_of::<Event>() as u32,
            kind: sdk::SHUTDOWN,
            generation: 0,
            value: 0,
        });
    }

    fn callback(&self, kind: u32, world: u64) -> Option<Callback> {
        let (generation, f) = self.events.lock().ok()?.get(&kind).copied()?;
        ((generation == 0 || generation == world) && self.active.load(Ordering::Acquire))
            .then_some(f)
    }
}

unsafe fn context<'a>(raw: *mut c_void) -> Option<&'a Context> {
    // A synchronous contributor receives only the supplied snapshot. This
    // gate covers every API entry, including waits, writes and nested calls.
    if exchange::extensions::proposing() {
        return None;
    }
    unsafe { raw.cast::<Context>().as_ref() }.filter(|c| c.active.load(Ordering::Acquire))
}
unsafe fn input<'a>(data: *const u8, len: usize) -> Option<&'a str> {
    if len == 0 {
        return Some("");
    }
    if data.is_null() || len > 8192 {
        return None;
    }
    std::str::from_utf8(unsafe { std::slice::from_raw_parts(data, len) }).ok()
}
fn message(home: &Path, text: &str) {
    let log = home.join("plugin.log");
    if log.exists() {
        if gatekit_session::validate_writable_file(&log).is_err() {
            return;
        }
        if log.metadata().is_ok_and(|m| m.len() >= 1 << 20) {
            let _ = fs::rename(&log, home.join("plugin.previous.log"));
        }
    }
    if let Ok(mut stream) = fs::OpenOptions::new().append(true).create(true).open(log) {
        let _ = writeln!(stream, "{text}");
    }
}
unsafe extern "C" fn log(raw: *mut c_void, data: *const u8, len: usize) {
    if let (Some(ctx), Some(text)) = unsafe { (context(raw), input(data, len)) } {
        message(&ctx.home, text);
    }
}
unsafe extern "C" fn read(
    raw: *mut c_void,
    key: u32,
    name: *const u8,
    len: usize,
    index: u32,
    out: *mut u8,
    cap: usize,
) -> usize {
    let Some(ctx) = (unsafe { context(raw) }) else {
        return sdk::UNAVAILABLE;
    };
    let query = inapi::Query::for_request(key, len);
    if key == sdk::INAPI_UI || query.is_some() {
        let (valid, size) = match &query {
            Some(q) => (q.input == len, q.output),
            None => (
                sdk::inapi::UiQuery::accepts_len(len),
                sdk::inapi::UI_MAX_BYTES,
            ),
        };
        if index != 0 || !valid || (len != 0 && name.is_null()) {
            return sdk::UNAVAILABLE;
        }
        if !out.is_null() && cap >= size {
            let input = if len == 0 {
                &[]
            } else {
                unsafe { std::slice::from_raw_parts(name, len) }
            };
            let result = match query {
                Some(q)
                    if matches!(
                        key,
                        sdk::INAPI_UI_KEY
                            | sdk::INAPI_UI_ACTIVATE
                            | sdk::INAPI_UI_STATUS
                            | sdk::INAPI_UI_CANCEL
                            | sdk::INAPI_DIALOGUE_READ
                            ..=sdk::INAPI_DIALOGUE_STATUS
                            | sdk::INAPI_CREATION_READ
                            ..=sdk::INAPI_CREATION_STATUS
                            | sdk::INAPI_TRADE_READ
                            ..=sdk::INAPI_TRADE_STATUS
                            | sdk::INAPI_CHECK_READ
                            ..=sdk::INAPI_CHECK_STATUS
                            | sdk::INAPI_PROPERTY_READ
                            ..=sdk::INAPI_PROPERTY_STATUS
                            | sdk::INAPI_FOCUS_READ
                            ..=sdk::INAPI_PAD_CANCEL
                    ) =>
                {
                    (q.invoke)(&format!("native:{}:{}", ctx.id, ctx.generation()), input)
                }
                Some(q) => (q.invoke)(&ctx.id, input),
                None => inapi::ui::native(&ctx.id, ctx.generation(), input),
            };
            let Some(bytes) = result else {
                return sdk::UNAVAILABLE;
            };
            if bytes.is_empty() || bytes.len() > size {
                return sdk::UNAVAILABLE;
            }
            unsafe { std::ptr::copy_nonoverlapping(bytes.as_ptr(), out, bytes.len()) };
            return bytes.len();
        }
        return size;
    }
    // Invalid counted binary input must never fall through to the text reader.
    if key == sdk::INAPI_CHARACTER_SNAPSHOTS {
        return sdk::UNAVAILABLE;
    }
    let Some(name) = (unsafe { input(name, len) }) else {
        return sdk::UNAVAILABLE;
    };
    if matches!(key, sdk::CAMPAIGN | sdk::STORAGE_READ) {
        let Some(data) = ctx.services.storage.read(&ctx.id, key, name, index) else {
            return sdk::UNAVAILABLE;
        };
        if !out.is_null() && cap >= data.len() {
            unsafe { std::ptr::copy_nonoverlapping(data.as_ptr(), out, data.len()) };
        }
        return data.len();
    }
    if key == sdk::RESOLVED_RESOURCES && index == 0 {
        let Some(bytes) = ctx.services.records.read(ctx, name, !out.is_null(), cap) else {
            return sdk::UNAVAILABLE;
        };
        if !out.is_null() && cap >= bytes.len() {
            unsafe { std::ptr::copy_nonoverlapping(bytes.as_ptr(), out, bytes.len()) };
        }
        return bytes.len();
    }
    let path = match key {
        sdk::PACKAGE_ROOT => Some(&ctx.root),
        sdk::PROFILE_ROOT => Some(&ctx.home),
        sdk::RESOURCE => ctx
            .services
            .resources
            .get()
            .and_then(|r| r.get(name))
            .and_then(|list| list.get(index as usize)),
        _ => None,
    };
    let Some(text) = path.and_then(|p| p.to_str()) else {
        return sdk::UNAVAILABLE;
    };
    if !out.is_null() && cap >= text.len() {
        unsafe { std::ptr::copy_nonoverlapping(text.as_ptr(), out, text.len()) };
    }
    text.len()
}
unsafe extern "C" fn write(
    raw: *mut c_void,
    key: u32,
    generation: u64,
    data: *const u8,
    len: usize,
) -> i32 {
    let Some(ctx) = (unsafe { context(raw) }) else {
        return -1;
    };
    if key == sdk::RESOURCE_ACK && len == 1 && !data.is_null() {
        return reload::resources::acknowledge(ctx, generation, unsafe { *data });
    }
    if key != sdk::STORAGE_WRITE || len > sdk::MAX_VALUE || data.is_null() {
        return -1;
    }
    let bytes = unsafe { std::slice::from_raw_parts(data, len) };
    let Some(edit) = sdk::storage::Edit::decode(generation, bytes) else {
        return -1;
    };
    let before_save = CALL.get() == (ctx, sdk::BEFORE_SAVE, generation);
    match ctx.services.storage.write(&ctx.id, edit, before_save) {
        Ok(ticket) => ticket,
        Err(e) if e.kind() == io::ErrorKind::Unsupported => -2,
        Err(_) => -1,
    }
}
unsafe extern "C" fn subscribe(raw: *mut c_void, kind: u32, f: Option<Callback>) -> i32 {
    let Some(ctx) = (unsafe { context(raw) }) else {
        return 1;
    };
    let (owner, phase, generation) = CALL.get();
    if !std::ptr::eq(owner, ctx)
        || phase == sdk::SHUTDOWN
        || (kind == sdk::INAPI_WAKE && (generation == 0 || phase == sdk::WORLD_LEAVE))
        || (kind == sdk::RESOURCES_CHANGED && phase != 0)
    {
        return 1;
    }
    let required = match kind {
        sdk::READY | sdk::SHUTDOWN | sdk::RESOLVED | sdk::RESOURCES_CHANGED => 0,
        sdk::KEY_DOWN => sdk::CAN_INPUT,
        sdk::CATALOG_CHANGED => sdk::CAN_LOCALIZE,
        sdk::RESEARCH => sdk::CAN_WORLD | sdk::CAN_RESEARCH,
        sdk::WORLD_ENTER | sdk::WORLD_LEAVE | sdk::INAPI_WAKE => sdk::CAN_WORLD,
        sdk::BEFORE_SAVE | sdk::AFTER_SAVE => sdk::CAN_WORLD | sdk::CAN_SAVE,
        _ => return 1,
    };
    if ctx.capabilities & required != required {
        return 1;
    }
    let Ok(mut events) = ctx.events.lock() else {
        return 1;
    };
    if let Some(f) = f {
        events.insert(kind, (generation, f));
    } else {
        events.remove(&kind);
    }
    0
}

fn load_library(path: &Path) -> io::Result<windows_sys::Win32::Foundation::HMODULE> {
    let wide: Vec<_> = path.as_os_str().encode_wide().chain([0]).collect();
    // Keep a successful module resident until process teardown. Foreign plugins
    // may own callbacks beyond the last event. Do not force a hot unload.
    let library = unsafe {
        LoadLibraryExW(
            wide.as_ptr(),
            std::ptr::null_mut(),
            LOAD_LIBRARY_SEARCH_DLL_LOAD_DIR | LOAD_LIBRARY_SEARCH_SYSTEM32,
        )
    };
    if library.is_null() {
        return Err(io::Error::last_os_error());
    }
    Ok(library)
}

fn native(path: &Path, ctx: &'static Context) -> io::Result<()> {
    let library = load_library(path)?;
    let init = unsafe { GetProcAddress(library, c"GateKitPluginInit".as_ptr().cast()) }
        .ok_or_else(io::Error::last_os_error)?;
    let init =
        unsafe { std::mem::transmute::<unsafe extern "system" fn() -> isize, sdk::Init>(init) };
    initialize(ctx, init)
}

fn initialize(ctx: &'static Context, init: sdk::Init) -> io::Result<()> {
    let api = Box::leak(Box::new(Api {
        size: size_of::<Api>() as u32,
        abi: sdk::ABI,
        build: ctx.services.build,
        reserved: 0,
        capabilities: ctx.capabilities,
        context: std::ptr::from_ref(ctx).cast_mut().cast(),
        log,
        read,
        write,
        subscribe,
        localize: localization::localize,
        exchange: exchange::exchange,
        replace_bindings: bindings::replace,
        notify: bindings::notify,
        fields: bindings::field_request,
    }));
    let code = ctx.call(0, 0, || unsafe { init(api) });
    if code != 0 {
        ctx.active.store(false, Ordering::Release);
        return Err(io::Error::other(format!(
            "Plugin rejected activation ({code})"
        )));
    }
    Ok(())
}

fn wasm(pkg: &Package, ctx: &Context) -> io::Result<()> {
    let bytes = ctx
        .files
        .lock()
        .map_err(|_| io::Error::other("Package files unavailable"))?
        .wasm(&pkg.manifest)?;
    let prepared = wasm::Guest::load(&bytes, &pkg.manifest.contracts)?;
    let publications = prepared
        .participates()
        .then(|| exchange::extensions::prepare(ctx, &prepared, ctx.generation()))
        .transpose()?;
    *ctx.guest
        .lock()
        .map_err(|_| io::Error::other("Guest unavailable"))? = Some(prepared);
    if let Some(publications) = publications {
        publications.commit();
    }
    Ok(())
}

fn start(pkg: &Package, ctx: &'static Context) -> io::Result<()> {
    if let Some(entry) = &pkg.manifest.entry {
        let path = pkg.root.join(entry);
        let result = if pkg.manifest.is_native() {
            native(&path, ctx)
        } else if pkg.manifest.is_wasm() {
            wasm(pkg, ctx)
        } else {
            Err(io::Error::other("Unsupported package entry"))
        };
        if let Err(e) = result {
            ctx.active.store(false, Ordering::Release);
            return Err(e);
        }
    }
    if let Err(error) = exchange::verify(ctx).and_then(|()| bindings::commit(ctx)) {
        // A successful initializer may already own files and workers.
        // Its failed binding transaction has returned and released its locks.
        if pkg.manifest.is_native() {
            ctx.cancel_startup();
        } else {
            ctx.active.store(false, Ordering::Release);
        }
        return Err(error);
    }
    Ok(())
}

fn open_context(
    pkg: &Package,
    home: &Path,
    services: Arc<Services>,
    capabilities: u64,
) -> io::Result<&'static Context> {
    if pkg.manifest.side != "client" {
        return Err(io::Error::other("Game host role is unconfirmed"));
    }
    if !pkg.manifest.supports_build(services.build)
        || (pkg.manifest.engine_provider && pkg.manifest.builds.is_empty())
    {
        return Err(io::Error::other("Package does not support this game build"));
    }
    let mut files = packages::pin(pkg)?;
    let rules = crate::composition::Compatibility::load(pkg, &mut files)?;
    let mut home = home.to_owned();
    for name in pkg.manifest.id.split('/') {
        home = directory(&home, name)?;
    }
    gatekit_session::validate_tree(&home, true)?;
    let ctx: &'static Context = Box::leak(Box::new(Context {
        release: reload::Release::new(pkg),
        bindings: pkg
            .manifest
            .engine_provider
            .then(|| bindings::Staging::new(pkg.manifest.version.clone())),
        id: pkg.manifest.id.clone(),
        contracts: pkg.manifest.contracts.clone(),
        rules,
        registered: Default::default(),
        capabilities,
        root: pkg.root.clone(),
        home,
        services,
        events: Mutex::default(),
        guest: Mutex::default(),
        active: AtomicBool::new(true),
        files: Mutex::new(files),
    }));
    Ok(ctx)
}

fn activate(plan: &'static Plan, ready: &mut Ready) -> io::Result<()> {
    let build = plan
        .runtime_build()
        .ok_or_else(|| io::Error::other("Unverified game image"))?;
    let packages = packages::resolve(plan)?;
    let requirements = packages::operations(&packages);
    let content = packages.iter().collect::<Vec<_>>();
    let mut startup = bindings::Startup::new(bindings::Hub::for_plan(plan)?);
    let world = world::Provider::register(&startup.hub)?;
    let live = if let Some(provider) = &world {
        match storage::Live::open(plan, provider, &startup.hub) {
            Ok(saves) => Some(saves),
            Err(e) => {
                message(&plan.state, &format!("Save observations unavailable. {e}"));
                None
            }
        }
    } else {
        None
    };
    let capabilities = sdk::CAN_INPUT
        | sdk::CAN_LOCALIZE
        | if plan.startup.developer && world.is_some() {
            sdk::CAN_RESEARCH
        } else {
            0
        }
        | world.as_ref().map_or(0, |_| sdk::CAN_WORLD)
        | live.as_ref().map_or(0, |_| sdk::CAN_SAVE);
    let services = Arc::new(Services {
        build,
        storage: Arc::new(storage::Hub::open(&plan.state)),
        code: std::sync::RwLock::default(),
        routes: exchange::Routes::resolve(&requirements),
        equipment: equipment::Equipment::open(&plan.state)?,
        bindings: startup.hub.clone(),
        resources: OnceLock::new(),
        records: Default::default(),
        endpoints: OnceLock::new(),
        revision: AtomicU64::new(1),
        localization: if packages.iter().any(|p| p.manifest.entry.is_some()) {
            localization::Service::prepared(plan)?
        } else {
            localization::Service::default()
        },
    });
    if plan.exe.ends_with("bg3_dx11.exe") {
        use dx11::{IMAGE, KEY, OFFSET, adapter};
        let marker = plan
            .state
            .join(format!("Capture-{}", plan.session))
            .join("dx11.json");
        if marker.try_exists()? {
            let record: serde_json::Value = serde_json::from_reader(fs::File::open(marker)?)?;
            if record["session"] != plan.session || record["renderer"] != "dx11" {
                return Err(io::Error::other(
                    "Capture marker does not match Player plan",
                ));
            }
            if let Err(error) = services.bindings.register(
                "gatekit/capture",
                &[sdk::bindings::Binding::module(
                    KEY,
                    "renderer.dx11.present",
                    IMAGE,
                    OFFSET,
                    8,
                    "vtable-slot",
                    adapter,
                )
                .exclusive()],
            ) {
                ready
                    .errors
                    .push(format!("DX11 capture unavailable: {error}"));
            }
        }
    }
    let home = directory(&plan.state, packages::PACKAGE_DATA)?;
    let mut contexts = BTreeMap::new();
    for package in &packages {
        let m = &package.manifest;
        if let Some(reason) = requirements.blocked.get(&m.id) {
            ready.errors.push(format!("{}: {reason}", m.id));
            continue;
        }
        if let Some(dep) = m
            .required_packages(&requirements)
            .into_iter()
            .find(|k| !contexts.contains_key(*k))
        {
            ready.errors.push(format!("{} requires {dep}", m.id));
            continue;
        }
        match open_context(package, &home, services.clone(), capabilities) {
            Ok(ctx) => {
                contexts.insert(m.id.clone(), ctx);
            }
            Err(e) => ready.errors.push(format!("{}: {e}", m.id)),
        }
    }
    let publish = || {
        let enabled = content.iter().copied().filter(|p| {
            contexts
                .get(&p.manifest.id)
                .is_some_and(|ctx| ctx.active.load(Ordering::Acquire))
        });
        services
            .localization
            .publish(localization::Messages::load(&plan.locale, enabled)?)
    };
    publish()?;
    let mut active = BTreeSet::new();
    for package in &packages {
        if CLOSED.load(Ordering::Acquire) {
            return Err(io::Error::other("Session closed during activation"));
        }
        let m = &package.manifest;
        let Some(&ctx) = contexts.get(&m.id) else {
            continue;
        };
        if !ctx.active.load(Ordering::Acquire) {
            continue;
        }
        match start(package, ctx) {
            Ok(()) => {
                active.insert(&m.id);
                ready.loaded.push(m.id.clone());
                ready.sha256.push(package.sha256.clone());
                startup.plugins.push(ctx);
            }
            Err(e) => {
                ready.errors.push(format!("{}: {e}", m.id));
                // Initialization order is topological. Drop every transitive
                // dependent before another initializer can see its overrides.
                for p in &packages {
                    let Some(ctx) = contexts.get(&p.manifest.id) else {
                        continue;
                    };
                    if let Some(dep) = p
                        .manifest
                        .required_packages(&requirements)
                        .into_iter()
                        .find(|k| !contexts[*k].active.load(Ordering::Acquire))
                        && ctx.active.swap(false, Ordering::AcqRel)
                    {
                        ready
                            .errors
                            .push(format!("{} requires {dep}", p.manifest.id));
                    }
                }
                publish()?;
            }
        }
    }
    if CLOSED.load(Ordering::Acquire) {
        return Err(io::Error::other("Session closed during activation"));
    }
    let indexes = content
        .iter()
        .map(|p| packages::index(p))
        .collect::<io::Result<Vec<_>>>()?;
    let prepared = &plan.startup.resources;
    let mut indexes = if prepared.catalog.is_empty() {
        indexes
    } else {
        for package in &indexes {
            if !prepared
                .catalog
                .iter()
                .any(|i| i.package == package.package && i.build == package.build)
            {
                return Err(io::Error::other(
                    "Prepared index does not match the selected package",
                ));
            }
        }
        prepared.catalog.clone()
    };
    for (owner, ops) in &prepared.outputs {
        let index = indexes
            .iter_mut()
            .find(|i| &i.package == owner)
            .ok_or_else(|| io::Error::other("Missing Prepare owner"))?;
        index.operations.extend_from_slice(ops);
        index.validate()?;
    }
    let accepted = indexes
        .iter()
        .filter(|i| {
            active.contains(&i.package) || !plan.selected.iter().any(|(id, _)| id == &i.package)
        })
        .cloned()
        .collect::<Vec<_>>();
    let resolved = gatekit_packages::resources::resolve(&accepted, &prepared.choices)?;
    let snapshot = visitor::activated(plan, &content, &indexes, &active, &resolved, &requirements)?;
    services
        .records
        .activate(accepted, resolved, snapshot, plan.startup.developer)?;
    visitor::capture(services.records.clone())?;
    let mut available = Resources::new();
    for package in content {
        if active.contains(&package.manifest.id) {
            for (key, value) in &package.manifest.resources {
                available
                    .entry(key.clone())
                    .or_default()
                    .push(package.root.join(value));
            }
        }
    }
    let _ = services.resources.set(available);
    services
        .endpoints
        .set(startup.plugins.clone())
        .map_err(|_| io::Error::other("Duplicate endpoints"))?;
    let has_world = world.is_some();
    let mut session =
        storage::Session::new(startup.plugins.clone(), capabilities).with_world(world, live);
    // Reserve even packages whose startup failed, before Console can publish.
    session
        .scripts
        .reserve(packages.iter().map(|p| p.manifest.id.clone()));
    LIVE.set(session)
        .map_err(|_| io::Error::other("Duplicate initialization"))?;
    if has_world {
        if let Err(reason) = inapi::health_source::install(&startup.hub) {
            message(
                &plan.state,
                &format!("Health notifications unavailable. {reason}"),
            );
        }
        if let Err(reason) = inapi::routing::install(&startup.hub) {
            message(
                &plan.state,
                &format!("Container interaction unavailable. {reason}"),
            );
        }
    }
    startup.publish()?;
    if has_world
        && !CLOSED.load(Ordering::Acquire)
        && let Err(error) = world_tasks::start(&startup.plugins)
    {
        ready
            .errors
            .push(format!("Installed tasks unavailable: {error}"));
    }
    if !CLOSED.load(Ordering::Acquire)
        && let Err(e) = equipment::start(plan, services.clone())
    {
        ready
            .errors
            .push(format!("Conflict inspector unavailable: {e}"));
    }
    if let Some(session) = LIVE.get() {
        if CLOSED.load(Ordering::Acquire) {
            close_session();
        } else {
            session.ready();
        }
    }
    Ok(())
}
