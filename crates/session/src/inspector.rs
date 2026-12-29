//! A single bounded request slot in a session-owned anonymous mapping.
//! The exact renderer owns all handles. Only a descriptor reaches disk.
pub mod tasks;
use crate::{BUILD, Plan, creation_time, hold_route, renderer_digest, resolve, verify_renderer};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{
    fs::File,
    io::{self, Read, Write},
    marker::PhantomData,
    os::windows::{
        fs::OpenOptionsExt,
        io::{AsRawHandle, FromRawHandle, OwnedHandle},
    },
    path::{Path, PathBuf},
    ptr,
    rc::Rc,
    sync::{
        Arc, Mutex,
        atomic::{AtomicU8, AtomicU64, Ordering::*},
    },
    time::{Duration, Instant},
};
use windows_sys::Win32::{
    Foundation::*,
    Storage::FileSystem::*,
    System::{Memory::*, Threading::*},
};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Channel {
    Developer,
    Composition,
}

impl Channel {
    fn extension(self) -> &'static str {
        match self {
            Self::Developer => "developer",
            Self::Composition => "composition",
        }
    }
    fn magic(self) -> u64 {
        u64::from_le_bytes(match self {
            Self::Developer => *b"GKDEV003",
            Self::Composition => *b"GKCOM003",
        })
    }
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct Identity {
    pub profile: String,
    pub session: String,
    pub pid: u32,
    pub created: u64,
    pub image: String,
    pub renderer: String,
    pub build: u32,
}

impl Identity {
    pub fn current(
        profile: String,
        session: String,
        image: String,
        renderer: String,
        build: u32,
    ) -> io::Result<Self> {
        Ok(Self {
            profile,
            session,
            image,
            renderer,
            build,
            created: creation_time(unsafe { GetCurrentProcess() })?,
            pid: std::process::id(),
        })
    }
    fn digest(&self) -> [u8; 32] {
        Sha256::digest(serde_json::to_vec(self).expect("identity fields serialize infallibly"))
            .into()
    }
}

/// Maximum bytes for a serialized inspector request or reply, including its envelope.
pub const LIMIT: usize = 64 << 10;

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Descriptor {
    channel: Channel,
    #[serde(default)]
    protocol: u64,
    identity: Identity,
    section: usize,
}

#[repr(C, align(64))]
struct Page {
    magic: AtomicU64,
    created: AtomicU64,
    binding: [AtomicU8; 32],
    gate: AtomicU64,
    claimed: AtomicU64,
    lease: AtomicU64,
    author: AtomicU64,
    wake: AtomicU64,
    done: AtomicU64,
    changed: AtomicU64,
    pending_lease: AtomicU64,
    submitted: AtomicU64,
    completed: AtomicU64,
    len: AtomicU64,
    bytes: [AtomicU8; LIMIT],
}

fn owned(handle: HANDLE) -> io::Result<OwnedHandle> {
    if handle.is_null() || handle == INVALID_HANDLE_VALUE {
        return Err(io::Error::last_os_error());
    }
    // The caller transfers a freshly created, non-inherited handle.
    Ok(unsafe { OwnedHandle::from_raw_handle(handle) })
}

fn signal(event: &OwnedHandle) -> io::Result<()> {
    if unsafe { SetEvent(event.as_raw_handle()) } == 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

struct View(MEMORY_MAPPED_VIEW_ADDRESS);
impl Drop for View {
    fn drop(&mut self) {
        unsafe {
            UnmapViewOfFile(self.0);
        }
    }
}

impl View {
    fn open(section: &OwnedHandle) -> io::Result<Self> {
        let mem = unsafe {
            MapViewOfFile(
                section.as_raw_handle(),
                FILE_MAP_READ | FILE_MAP_WRITE,
                0,
                0,
                size_of::<Page>(),
            )
        };
        if mem.Value.is_null() {
            return Err(io::Error::last_os_error());
        }
        Ok(Self(mem))
    }
    fn page(&self) -> &Page {
        // The view contains an aligned, zero-filled Page. Every field accepts
        // all bit patterns. Both processes access only atomic storage.
        unsafe { &*self.0.Value.cast::<Page>() }
    }
    fn read(&self) -> io::Result<Value> {
        let page = self.page();
        let data = page
            .bytes
            .get(..page.len.load(Acquire) as usize)
            .ok_or_else(|| io::Error::other("Oversized message"))?;
        let bytes = data.iter().map(|b| b.load(Relaxed)).collect::<Vec<_>>();
        Ok(serde_json::from_slice(&bytes)?)
    }
    fn write(&self, request: &Value) -> io::Result<()> {
        let bytes = serde_json::to_vec(request)?;
        if bytes.len() > LIMIT {
            return Err(io::Error::other("Message exceeds 64 KiB"));
        }
        let page = self.page();
        for (dst, &value) in page.bytes.iter().zip(&bytes) {
            dst.store(value, Relaxed);
        }
        page.len.store(bytes.len() as u64, Release);
        Ok(())
    }
}

#[derive(Clone)]
pub struct Wake(Arc<OwnedHandle>);
impl Wake {
    pub fn new() -> io::Result<Self> {
        owned(unsafe { CreateEventW(ptr::null(), 0, 0, ptr::null()) }).map(|h| Self(Arc::new(h)))
    }
    pub fn notify(&self) {
        unsafe {
            SetEvent(self.0.as_raw_handle());
        }
    }
    fn timeout(deadline: Option<Instant>) -> u32 {
        deadline.map_or(INFINITE, |end| {
            end.saturating_duration_since(Instant::now())
                .as_nanos()
                .div_ceil(1_000_000)
                .min(u128::from(INFINITE - 1)) as u32
        })
    }
    pub fn wait(&self, deadline: Option<Instant>) -> io::Result<()> {
        match unsafe { WaitForSingleObject(self.0.as_raw_handle(), Self::timeout(deadline)) } {
            WAIT_OBJECT_0 | WAIT_TIMEOUT => Ok(()),
            _ => Err(io::Error::last_os_error()),
        }
    }
}

pub struct Server {
    view: View,
    done: OwnedHandle,
    changed: Option<OwnedHandle>,
    gate: OwnedHandle,
    _section: OwnedHandle,
    _descriptor: File,
    _route: Vec<File>,
}

pub fn identify(plan: &Plan, channel: Channel) -> io::Result<Identity> {
    if (channel == Channel::Developer && !plan.startup.developer)
        || plan.startup.profile_id.is_empty()
    {
        return Err(io::Error::other("Inspector channel is disabled"));
    }
    let renderer = match plan.exe.file_name().and_then(|n| n.to_str()) {
        Some("bg3_dx11.exe") => "dx11",
        Some("bg3.exe") => "vulkan",
        _ => return Err(io::Error::other("Unsupported inspector renderer")),
    };
    // The Player validated and pinned this exact renderer in Plan::read.
    Identity::current(
        plan.startup.profile_id.clone(),
        plan.session.clone(),
        renderer_digest(&plan.exe)?.to_owned(),
        renderer.into(),
        plan.runtime_build()
            .ok_or_else(|| io::Error::other("Unverified inspector image"))?,
    )
}

impl Server {
    pub fn open(
        state: &Path,
        identity: &Identity,
        wake: &Wake,
        channel: Channel,
    ) -> io::Result<Self> {
        if !valid_session(&identity.session) {
            return Err(io::Error::other("Invalid inspector session"));
        }
        if identity.pid != std::process::id()
            || identity.created != creation_time(unsafe { GetCurrentProcess() })?
        {
            return Err(io::Error::other(
                "Inspector identity belongs to another process",
            ));
        }
        let route = hold_route(state)?;
        let section = owned(unsafe {
            CreateFileMappingW(
                INVALID_HANDLE_VALUE,
                ptr::null(),
                PAGE_READWRITE,
                0,
                size_of::<Page>() as u32,
                ptr::null(),
            )
        })?;
        let view = View::open(&section)?;
        let gate = owned(unsafe { CreateMutexW(ptr::null(), 0, ptr::null()) })?;
        let done = owned(unsafe { CreateEventW(ptr::null(), 0, 0, ptr::null()) })?;
        let changed = (channel == Channel::Developer)
            .then(|| owned(unsafe { CreateEventW(ptr::null(), 0, 0, ptr::null()) }))
            .transpose()?;
        let page = view.page();
        for (dst, src) in page.binding.iter().zip(identity.digest()) {
            dst.store(src, Relaxed);
        }
        page.created.store(identity.created, Relaxed);
        page.gate.store(gate.as_raw_handle() as u64, Relaxed);
        page.wake.store(wake.0.as_raw_handle() as u64, Relaxed);
        page.done.store(done.as_raw_handle() as u64, Relaxed);
        if let Some(event) = &changed {
            page.changed.store(event.as_raw_handle() as u64, Relaxed);
        }
        page.magic.store(channel.magic(), Release);
        let path = state.join(format!("{}.{}", identity.session, channel.extension()));
        let mut file = File::options()
            .write(true)
            .create_new(true)
            .share_mode(FILE_SHARE_READ | FILE_SHARE_DELETE)
            .custom_flags(FILE_FLAG_DELETE_ON_CLOSE | FILE_FLAG_OPEN_REPARSE_POINT)
            .open(path)?;
        file.write_all(&serde_json::to_vec(&Descriptor {
            channel,
            protocol: channel.magic(),
            identity: identity.clone(),
            section: section.as_raw_handle() as usize,
        })?)?;
        file.flush()?;
        Ok(Self {
            view,
            done,
            changed,
            gate,
            _section: section,
            _descriptor: file,
            _route: route,
        })
    }

    pub fn client(&self) -> Option<u64> {
        let owner = self.view.page().claimed.load(Acquire);
        (owner != 0).then_some(owner)
    }

    /// A hint to read current results. Multiple updates can share a wake.
    /// A new lease must inspect its own starting state on connection.
    pub fn notify(&self) -> io::Result<()> {
        let event = self.changed.as_ref().ok_or_else(no_notifications)?;
        if let Some(lease) = self.client() {
            self.view.page().pending_lease.store(lease, Release);
            signal(event)?;
        }
        Ok(())
    }

    /// A client holds the mutex for its entire connection. An abandoned
    /// mutex wakes the worker even when a crashed client cannot signal.
    pub fn wait(&self, wake: &Wake, deadline: Option<Instant>) -> io::Result<()> {
        if self.client().is_none() {
            return wake.wait(deadline);
        }
        let handles = [self.gate.as_raw_handle(), wake.0.as_raw_handle()];
        match unsafe { WaitForMultipleObjects(2, handles.as_ptr(), 0, Wake::timeout(deadline)) } {
            WAIT_OBJECT_0 | WAIT_ABANDONED => {
                self.view.page().claimed.store(0, Release);
                if let Some(event) = &self.changed {
                    let _ = signal(event);
                }
                unsafe {
                    ReleaseMutex(handles[0]);
                }
                Ok(())
            }
            WAIT_TIMEOUT => Ok(()),
            other if other == WAIT_OBJECT_0 + 1 => Ok(()),
            _ => Err(io::Error::last_os_error()),
        }
    }

    pub fn dispatch(&self, run: impl FnOnce(Value) -> Result<Value, String>) {
        self.dispatch_for(|_, request| run(request));
    }

    pub fn dispatch_for(&self, run: impl FnOnce(u64, Value) -> Result<Value, String>) {
        let page = self.view.page();
        let request = page.submitted.load(Acquire);
        if request == page.completed.load(Acquire) {
            return;
        }
        let owner = page.author.load(Acquire);
        let outcome = if Some(owner) != self.client() {
            Err("Inspector request owner has disconnected".into())
        } else {
            self.view
                .read()
                .map_err(|e| e.to_string())
                .and_then(|request| run(owner, request))
        };
        let response = match outcome {
            Ok(value) => json!({"result":value}),
            Err(error) => json!({"error":error}),
        };
        if self.view.write(&response).is_err() {
            let _ = self
                .view
                .write(&json!({"error":"Oversized inspector reply"}));
        }
        page.completed.store(request, Release);
        unsafe {
            SetEvent(self.done.as_raw_handle());
        }
    }
}

impl Drop for Server {
    fn drop(&mut self) {
        self.view.page().magic.store(0, Release);
        if let Some(event) = &self.changed {
            let _ = signal(event);
        }
        unsafe {
            SetEvent(self.done.as_raw_handle());
        }
    }
}

fn valid_session(session: &str) -> bool {
    session.len() == 32 && session.bytes().all(|c| c.is_ascii_hexdigit())
}

fn read_descriptor(path: &Path) -> io::Result<Descriptor> {
    let file = File::options()
        .read(true)
        .share_mode(FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE)
        .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT)
        .open(path)?;
    crate::validate_private_handle(&file, path)?;
    decode_descriptor(&file)
}

fn decode_descriptor(file: &File) -> io::Result<Descriptor> {
    let mut bytes = Vec::new();
    file.take(4097).read_to_end(&mut bytes)?;
    if bytes.len() > 4096 {
        return Err(io::Error::other("Oversized inspector descriptor"));
    }
    let descriptor: Descriptor = serde_json::from_slice(&bytes)?;
    if descriptor.protocol != descriptor.channel.magic() {
        return Err(protocol_error());
    }
    Ok(descriptor)
}

/// Parse only well-formed channel filenames before attempting a private open.
pub fn descriptor_name(path: &Path) -> Option<(Channel, &str)> {
    let session = path.file_stem()?.to_str().filter(|s| valid_session(s))?;
    let suffix = path.extension()?;
    let channel = [Channel::Composition, Channel::Developer]
        .into_iter()
        .find(|c| suffix == c.extension())?;
    Some((channel, session))
}

/// Read the recorded owner without exposing a process-local handle.
pub fn descriptor_identity(file: &File) -> io::Result<(Channel, Identity)> {
    let record = decode_descriptor(file)?;
    Ok((record.channel, record.identity))
}

fn session_descriptor(state: &Path, channel: Channel, target: &Identity) -> io::Result<Descriptor> {
    if !valid_session(&target.session) {
        return Err(io::Error::other("Invalid inspector session"));
    }
    let path = state.join(format!("{}.{}", target.session, channel.extension()));
    let descriptor = read_descriptor(&path).map_err(|error| {
        if error.kind() == io::ErrorKind::NotFound {
            io::Error::other(format!(
                "No active {} channel for this launch",
                channel.extension()
            ))
        } else {
            error
        }
    })?;
    if descriptor.channel != channel || descriptor.identity != *target {
        return Err(io::Error::other("Inspector identity mismatch"));
    }
    Ok(descriptor)
}

fn protocol_error() -> io::Error {
    io::Error::other(
        "Incompatible inspector protocol. Use matching builds of GateKit Host and the client, then restart the selected game session.",
    )
}

fn no_notifications() -> io::Error {
    io::Error::other("Notifications require the developer channel")
}

struct Subscription {
    section: OwnedHandle,
    changed: OwnedHandle,
    cancelled: OwnedHandle,
    process: OwnedHandle,
    lease: u64,
    binding: [u8; 32],
    reader: Mutex<()>,
}

impl Subscription {
    fn take_pending(&self, page: &Page) -> bool {
        page.pending_lease
            .compare_exchange(self.lease, 0, AcqRel, Acquire)
            .is_ok()
    }
}

/// One reader per connection. The client and its request mutex remain on
/// their owning thread. A waiter can outlive either end of the connection.
pub struct Notifications(Arc<Subscription>);

impl Notifications {
    /// Wait for new results, cancellation, disconnect or renderer exit.
    /// Check the returned results' own sequence for omissions and duplicates.
    pub fn wait(&self) -> io::Result<bool> {
        self.wait_armed(|| {})
    }

    fn wait_armed(&self, armed: impl FnOnce()) -> io::Result<bool> {
        let sub = &self.0;
        let Ok(_reader) = sub.reader.try_lock() else {
            // Disconnect can take the reader lock before the worker starts.
            if unsafe { WaitForSingleObject(sub.cancelled.as_raw_handle(), 0) } == WAIT_OBJECT_0 {
                return Ok(false);
            }
            return Err(io::Error::other("A notification reader is already waiting"));
        };
        let view = View::open(&sub.section)?;
        let page = view.page();
        let active = || {
            page.magic.load(Acquire) == Channel::Developer.magic()
                && page.claimed.load(Acquire) == sub.lease
                && page.binding.iter().map(|b| b.load(Relaxed)).eq(sub.binding)
        };
        let handles = [
            sub.cancelled.as_raw_handle(),
            sub.process.as_raw_handle(),
            sub.changed.as_raw_handle(),
        ];
        if !active() {
            return Ok(false);
        }
        armed();
        loop {
            match unsafe { WaitForMultipleObjects(3, handles.as_ptr(), 0, INFINITE) } {
                WAIT_OBJECT_0 => break,
                other if other == WAIT_OBJECT_0 + 1 => break,
                other if other == WAIT_OBJECT_0 + 2 => {
                    // An unconsumed auto-reset event can belong to the previous
                    // lease. Only consume the pending bit for our own lease.
                    if sub.take_pending(page) {
                        return Ok(active());
                    }
                    if !active() {
                        break;
                    }
                }
                _ => return Err(io::Error::last_os_error()),
            }
        }
        Ok(false)
    }

    /// Cancel this connection's wait permanently, including a future wait.
    pub fn cancel(&self) -> io::Result<()> {
        signal(&self.0.cancelled)
    }
}

pub struct Client {
    pub identity: Identity,
    pub state: PathBuf,
    executable: PathBuf,
    channel: Channel,
    view: View,
    gate: OwnedHandle,
    wake: OwnedHandle,
    done: OwnedHandle,
    process: OwnedHandle,
    subscription: Option<Arc<Subscription>>,
    _thread: PhantomData<Rc<()>>,
}

impl Drop for Client {
    fn drop(&mut self) {
        // On the Tools thread only, drain the cancelled wait before allowing
        // the next lease to acquire the gate. A stale waiter must never take
        // the new lease's only auto-reset signal, even if it rejects the tag.
        let _drained = self.subscription.as_ref().and_then(|sub| {
            signal(&sub.cancelled).ok()?;
            Some(sub.reader.lock().unwrap_or_else(|e| e.into_inner()))
        });
        self.view.page().claimed.store(0, Release);
        unsafe {
            ReleaseMutex(self.gate.as_raw_handle());
            SetEvent(self.wake.as_raw_handle());
        }
    }
}

impl Client {
    /// File selected at attachment after matching the process and launch image.
    /// Pin it and recheck its digest before a later offline inspection.
    pub fn executable(&self) -> &Path {
        &self.executable
    }

    pub fn notifications(&self) -> io::Result<Notifications> {
        self.subscription
            .as_ref()
            .cloned()
            .map(Notifications)
            .ok_or_else(no_notifications)
    }

    pub fn is_running(&self) -> bool {
        self.view.page().magic.load(Acquire) == self.channel.magic()
            && unsafe { WaitForSingleObject(self.process.as_raw_handle(), 0) } == WAIT_TIMEOUT
    }

    /// The controller supplies the identity from its live launch record.
    /// A descriptor alone cannot select a process or establish its identity.
    pub fn open(workspace: &Path, channel: Channel, target: &Identity) -> io::Result<Self> {
        if target.build != BUILD || target.profile.is_empty() {
            return Err(io::Error::other("Invalid inspector target"));
        }
        let state = workspace.join("GateKit/Player");
        let _state = hold_route(&state)?;
        let descriptor = session_descriptor(&state, channel, target)?;
        let filename = match target.renderer.as_str() {
            "vulkan" => "bg3.exe",
            "dx11" => "bg3_dx11.exe",
            _ => return Err(io::Error::other("Unknown inspector renderer")),
        };
        let bin = workspace.join("Game/bin");
        let _bin = hold_route(&bin)?;
        let exe = bin.join(filename);
        let _image = crate::pin(&exe, false)?;
        let _sdl = crate::pin(&bin.join("SDL2.dll"), false)?;
        verify_renderer(&exe)?;
        Self::attach(descriptor, &exe, renderer_digest(&exe)?, &state)
    }

    fn attach(
        descriptor: Descriptor,
        exe: &Path,
        verified_sha256: &str,
        state: &Path,
    ) -> io::Result<Self> {
        let identity = descriptor.identity;
        let process = owned(unsafe {
            OpenProcess(
                PROCESS_QUERY_LIMITED_INFORMATION | PROCESS_DUP_HANDLE | PROCESS_SYNCHRONIZE,
                0,
                identity.pid,
            )
        })?;
        let handle = process.as_raw_handle();
        let mut path = vec![0u16; 32768];
        let mut len = path.len() as u32;
        if unsafe { QueryFullProcessImageNameW(handle, 0, path.as_mut_ptr(), &mut len) } == 0 {
            return Err(io::Error::last_os_error());
        }
        let actual =
            PathBuf::from(String::from_utf16(&path[..len as usize]).map_err(io::Error::other)?);
        if creation_time(handle)? != identity.created
            || resolve(&actual)? != resolve(exe)?
            || verified_sha256 != identity.image
            || unsafe { WaitForSingleObject(handle, 0) } != WAIT_TIMEOUT
        {
            return Err(io::Error::other("Inspector process or image changed"));
        }
        let duplicate = |raw: usize, rights: u32| {
            if raw == 0 || raw > u32::MAX as usize {
                return Err(io::Error::other("Invalid channel handle"));
            }
            let mut out = ptr::null_mut();
            if unsafe {
                DuplicateHandle(
                    handle,
                    raw as HANDLE,
                    GetCurrentProcess(),
                    &mut out,
                    rights,
                    0,
                    0,
                )
            } == 0
            {
                return Err(io::Error::last_os_error());
            }
            owned(out)
        };
        let section = duplicate(descriptor.section, SECTION_MAP_READ | SECTION_MAP_WRITE)?;
        let view = View::open(&section)?;
        let page = view.page();
        if page.magic.load(Acquire) != descriptor.channel.magic() {
            return Err(protocol_error());
        }
        if page.created.load(Relaxed) != identity.created
            || page
                .binding
                .iter()
                .map(|c| c.load(Relaxed))
                .ne(identity.digest())
        {
            return Err(io::Error::other(
                "Inspector mapping belongs to another session or process lifetime",
            ));
        }
        let wake = duplicate(page.wake.load(Relaxed) as usize, EVENT_MODIFY_STATE)?;
        let done = duplicate(
            page.done.load(Relaxed) as usize,
            SYNCHRONIZATION_SYNCHRONIZE,
        )?;
        let gate = duplicate(
            page.gate.load(Relaxed) as usize,
            SYNCHRONIZATION_SYNCHRONIZE | MUTEX_MODIFY_STATE,
        )?;
        let notifications = if descriptor.channel == Channel::Developer {
            Some((
                duplicate(
                    page.changed.load(Relaxed) as usize,
                    SYNCHRONIZATION_SYNCHRONIZE,
                )?,
                owned(unsafe { CreateEventW(ptr::null(), 1, 0, ptr::null()) })?,
                process.try_clone()?,
            ))
        } else {
            None
        };
        // Win32 permits recursive mutex acquisition by one thread. Each
        // request slot must have only one client even on the same thread.
        let busy = || io::Error::other("Another inspector client is active");
        match unsafe { WaitForSingleObject(gate.as_raw_handle(), 0) } {
            WAIT_ABANDONED => {}
            WAIT_OBJECT_0 if page.claimed.load(Acquire) == 0 => {}
            WAIT_OBJECT_0 => {
                unsafe {
                    ReleaseMutex(gate.as_raw_handle());
                }
                return Err(busy());
            }
            _ => return Err(busy()),
        }
        let Some(lease) = page.lease.load(Acquire).checked_add(1) else {
            unsafe {
                ReleaseMutex(gate.as_raw_handle());
            }
            return Err(io::Error::other("Inspector lease exhausted"));
        };
        // The gate serializes lease allocation, including abandoned owners.
        let subscription = notifications.map(|(changed, cancelled, process)| {
            Arc::new(Subscription {
                section,
                changed,
                cancelled,
                process,
                lease,
                binding: identity.digest(),
                reader: Mutex::new(()),
            })
        });
        page.lease.store(lease, Release);
        page.claimed.store(lease, Release);
        unsafe {
            SetEvent(wake.as_raw_handle());
        }
        Ok(Self {
            identity,
            state: state.to_owned(),
            executable: actual,
            channel: descriptor.channel,
            view,
            gate,
            wake,
            done,
            process,
            subscription,
            _thread: PhantomData,
        })
    }

    pub fn request(&mut self, command: &Value) -> io::Result<Value> {
        let page = self.view.page();
        let current = page.submitted.load(Acquire);
        if page.magic.load(Acquire) != self.channel.magic()
            || page.completed.load(Acquire) != current
        {
            return Err(io::Error::other(
                "Inspector request unfinished or session closed",
            ));
        }
        let next = current
            .checked_add(1)
            .ok_or_else(|| io::Error::other("Request sequence exhausted"))?;
        self.view.write(command)?;
        page.author.store(page.claimed.load(Acquire), Release);
        page.submitted.store(next, Release);
        if unsafe { SetEvent(self.wake.as_raw_handle()) } == 0 {
            return Err(io::Error::last_os_error());
        }
        let deadline = Instant::now() + Duration::from_secs(5);
        let events = [self.done.as_raw_handle(), self.process.as_raw_handle()];
        while page.completed.load(Acquire) != next {
            let remaining = deadline
                .saturating_duration_since(Instant::now())
                .as_millis() as u32;
            if (remaining == 0
                || page.magic.load(Acquire) != self.channel.magic()
                || unsafe { WaitForMultipleObjects(2, events.as_ptr(), 0, remaining) }
                    != WAIT_OBJECT_0)
                && page.completed.load(Acquire) != next
            {
                return Err(io::Error::other(
                    "Inspector session unavailable. Request completion unknown.",
                ));
            }
        }
        let response = self.view.read()?;
        if let Some(error) = response["error"].as_str() {
            return Err(io::Error::other(error.to_owned()));
        }
        Ok(response["result"].clone())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::publication::unique;
    use std::{fs, sync::mpsc, thread};

    #[test]
    fn developer_access_belongs_to_one_verified_launch() -> io::Result<()> {
        let dir = std::env::current_exe()?.with_file_name(format!("identity-{}", unique()?));
        fs::create_dir(&dir)?;
        for renderer in ["bg3_dx11.exe", "bg3.exe"] {
            let mut previous = None;
            for enabled in [true, false] {
                let mut plan = Plan::new(
                    dir.join(renderer),
                    dir.clone(),
                    dir.clone(),
                    Default::default(),
                    vec![],
                    vec![],
                    None,
                )?;
                assert!(!plan.startup.developer);
                plan.startup.profile_id = "fixture".into();
                plan.startup.developer = enabled;
                assert!(identify(&plan, Channel::Composition).is_err());
                plan.runtime_build = Some(BUILD);
                let composition = identify(&plan, Channel::Composition)?;
                assert_ne!(previous.as_ref(), Some(&composition.session));
                previous = Some(composition.session);
                assert_eq!(identify(&plan, Channel::Developer).is_ok(), enabled);
                let copy: Plan = serde_json::from_value(serde_json::to_value(&plan)?)?;
                assert!(identify(&copy, Channel::Developer).is_err());
                assert!(plan.verify_image().is_err());
                assert!(plan.runtime_build().is_none());
            }
        }
        fs::remove_dir(dir)
    }

    fn waiting(notice: Notifications) -> io::Result<thread::JoinHandle<io::Result<bool>>> {
        let (ready, armed) = mpsc::channel();
        let task = thread::spawn(move || notice.wait_armed(|| ready.send(()).unwrap()));
        armed.recv().map_err(io::Error::other)?;
        Ok(task)
    }

    #[test]
    fn publishing_requires_the_current_process_and_birth_time() -> io::Result<()> {
        let state = std::env::current_exe()?.with_file_name(format!("owner-{}", unique()?));
        fs::create_dir(&state)?;
        let wake = Wake::new()?;
        let mut id = Identity::current(
            "fixture".into(),
            "a".repeat(32),
            String::new(),
            "fixture".into(),
            BUILD,
        )?;
        id.pid = 0;
        assert!(Server::open(&state, &id, &wake, Channel::Developer).is_err());
        id.pid = std::process::id();
        id.created ^= 1;
        assert!(Server::open(&state, &id, &wake, Channel::Composition).is_err());
        assert!(state.read_dir()?.next().is_none());
        fs::remove_dir(state)
    }

    #[test]
    #[ignore = "requires a separately built inspector_fixture in GATEKIT_INSPECTOR_FIXTURE and its SHA256"]
    fn separate_host_and_client_reject_mismatched_descriptors() -> io::Result<()> {
        use std::{
            env,
            io::{BufRead, BufReader},
            os::windows::process::CommandExt,
            process::{Command, Stdio},
        };
        let path =
            PathBuf::from(env::var_os("GATEKIT_INSPECTOR_FIXTURE").expect("Missing fixture path"));
        let exe = resolve(&path)?;
        let expected = env::var("GATEKIT_INSPECTOR_SHA256")
            .expect("Missing fixture digest")
            .to_ascii_lowercase();
        let _held = File::options()
            .read(true)
            .share_mode(FILE_SHARE_READ)
            .open(&exe)?;
        assert_eq!(crate::digest(&exe)?, expected);
        let state = env::current_exe()?.with_file_name(format!("channel-{}", unique()?));
        fs::create_dir(&state)?;
        let mut child = Command::new(&exe)
            .creation_flags(CREATE_NO_WINDOW)
            .arg(&state)
            .stdout(Stdio::piped())
            .spawn()?;
        let mut verify = || -> io::Result<()> {
            let mut announcement = String::new();
            BufReader::new(child.stdout.take().unwrap()).read_line(&mut announcement)?;
            let id: Identity = serde_json::from_str(&announcement)?;
            assert_eq!(id.pid, child.id());
            assert!(valid_session(&id.session));
            let file = state.join(format!("{}.composition", id.session));
            let descriptor = read_descriptor(&file)?;
            assert_eq!(id, descriptor.identity);
            let mut invalid = json!(descriptor);
            invalid.as_object_mut().unwrap().remove("protocol");
            let malformed = state.join("incompatible.fixture");
            File::create_new(&malformed)?.write_all(&serde_json::to_vec(&invalid)?)?;
            let error = read_descriptor(&malformed)
                .err()
                .expect("An incompatible channel was accepted");
            fs::remove_file(malformed)?;
            assert!(
                error
                    .to_string()
                    .contains("Incompatible inspector protocol")
            );
            let mut client = Client::attach(descriptor, &exe, &expected, &state)?;
            assert!(client.notifications().is_err());
            assert_eq!(client.request(&json!({"op":"identity"}))?, json!(id));
            assert_eq!(client.request(&json!({"op":"stop"}))?, true);
            assert_eq!(resolve(client.executable())?, exe);
            assert_eq!(crate::digest(client.executable())?, client.identity.image);
            Ok(())
        };
        let result = verify();
        let status = child.wait()?;
        fs::remove_dir(state)?;
        result?;
        assert!(status.success());
        Ok(())
    }

    #[test]
    fn developer_notifications_follow_one_lease_and_close_without_a_request() -> io::Result<()> {
        let exe = std::env::current_exe()?;
        let state = exe.with_file_name(format!("notifications-{}", unique()?));
        fs::create_dir(&state)?;
        let id = Identity::current(
            "fixture".into(),
            "c".repeat(32),
            crate::digest(&exe)?,
            "fixture".into(),
            BUILD,
        )?;
        let wake = Wake::new()?;
        let server = Server::open(&state, &id, &wake, Channel::Developer)?;
        let connect = || {
            Client::attach(
                session_descriptor(&state, Channel::Developer, &id)?,
                &exe,
                &id.image,
                &state,
            )
        };
        server.notify()?;
        let first = connect()?;
        let old = first.notifications()?;
        let submitted = server.view.page().submitted.load(Acquire);
        server.notify()?;
        server.notify()?;
        assert!(old.wait()?);
        assert!(!old.0.take_pending(server.view.page()));
        // A recurring reader can sleep again after consuming a coalesced
        // notification. Neither arming nor waking submits an IPC request.
        let armed = waiting(first.notifications()?)?;
        assert_eq!(server.view.page().submitted.load(Acquire), submitted);
        server.notify()?;
        assert!(armed.join().unwrap()?);
        assert_eq!(server.view.page().submitted.load(Acquire), submitted);
        // Leave a signalled event queued across a fast reconnect.
        server.notify()?;
        drop(first);
        let second = connect()?;
        let current = Arc::new(second.notifications()?);
        assert_ne!(old.0.lease, current.0.lease);
        assert!(!current.0.take_pending(server.view.page()));
        server.notify()?;
        assert!(!old.wait()?);
        assert!(current.wait()?);
        let waiter = current.clone();
        let task = thread::spawn(move || waiter.wait());
        current.cancel()?;
        assert!(!task.join().unwrap()?);
        assert!(!second.notifications()?.wait()?);
        drop(second);
        let third = connect()?;
        let retiring = waiting(third.notifications()?)?;
        assert!(third.notifications()?.wait().is_err());
        drop(third);
        let fourth = connect()?;
        server.notify()?;
        assert!(!retiring.join().unwrap()?);
        assert!(fourth.notifications()?.wait()?);
        let closed = waiting(fourth.notifications()?)?;
        drop(server);
        assert!(!closed.join().unwrap()?);
        drop(fourth);
        fs::remove_dir(state)
    }

    #[test]
    fn developer_notifications_wake_on_renderer_exit() -> io::Result<()> {
        use std::{
            env,
            io::{BufRead, BufReader},
            os::windows::process::CommandExt,
            process::{Command, Stdio},
        };
        const WORKER: &str = "GATEKIT_NOTIFICATION_TEST";
        let exe = env::current_exe()?;
        let digest = crate::digest(&exe)?;
        if let Ok(key) = env::var(WORKER) {
            assert!(!key.is_empty() && key.bytes().all(|b| b.is_ascii_hexdigit() || b == b'-'));
            let state = exe.with_file_name(format!("renderer-{key}"));
            assert!(state.read_dir()?.next().is_none());
            let wake = Wake::new()?;
            let id = Identity::current(
                "fixture".into(),
                format!("{:032x}", std::process::id()),
                digest,
                "fixture".into(),
                BUILD,
            )?;
            let server = Server::open(&state, &id, &wake, Channel::Developer)?;
            println!("\nREADY {}", json!(id));
            io::stdout().flush()?;
            let deadline = Instant::now() + Duration::from_secs(20);
            let mut exit = false;
            while !exit {
                server.wait(&wake, Some(deadline))?;
                if Instant::now() >= deadline {
                    return Err(io::Error::other("Renderer fixture timed out"));
                }
                server.dispatch(|request| {
                    match request.as_str() {
                        Some("notify") => server.notify().map_err(|e| e.to_string())?,
                        Some("exit") => exit = true,
                        _ => return Err("Unknown fixture request".into()),
                    }
                    Ok(json!(true))
                });
            }
            // Let process exit close the handles without sending a final
            // event or clearing the mapped header as Server::drop would.
            std::mem::forget(server);
            return Ok(());
        }
        let key = unique()?;
        let state = exe.with_file_name(format!("renderer-{key}"));
        fs::create_dir(&state)?;
        let mut child = Command::new(&exe)
            .creation_flags(CREATE_NO_WINDOW)
            .args(["--exact", thread::current().name().unwrap(), "--nocapture"])
            .env(WORKER, key)
            .stdout(Stdio::piped())
            .spawn()?;
        let outcome = (|| -> io::Result<()> {
            let mut stream = BufReader::new(child.stdout.take().unwrap());
            let mut announcement = String::new();
            let identity: Identity = loop {
                announcement.clear();
                if stream.read_line(&mut announcement)? == 0 {
                    return Err(io::Error::other("Missing renderer announcement"));
                }
                if let Some(id) = announcement.strip_prefix("READY ") {
                    break serde_json::from_str(id)?;
                }
            };
            assert_eq!(identity.pid, child.id());
            let descriptor = session_descriptor(&state, Channel::Developer, &identity)?;
            let mut client = Client::attach(descriptor, &exe, &digest, &state)?;
            let notice = waiting(client.notifications()?)?;
            assert_eq!(client.request(&json!("notify"))?, true);
            assert!(notice.join().unwrap()?);
            let exiting = waiting(client.notifications()?)?;
            assert_eq!(client.request(&json!("exit"))?, true);
            assert!(!exiting.join().unwrap()?);
            assert!(!client.is_running());
            Ok(())
        })();
        let status = child.wait()?;
        fs::remove_dir(state)?;
        outcome?;
        assert!(status.success());
        Ok(())
    }

    #[test]
    fn bounded_session_exchange_rejects_recycled_handles_and_disconnects() -> io::Result<()> {
        let exe = std::env::current_exe()?;
        let id = Identity {
            profile: "fixture".into(),
            session: "a".repeat(32),
            pid: std::process::id(),
            created: creation_time(unsafe { GetCurrentProcess() })?,
            image: crate::digest(&exe)?,
            renderer: "fixture".into(),
            build: BUILD,
        };
        let state = exe.with_file_name(format!("inspector-{}", unique()?));
        fs::create_dir(&state)?;
        let path = state.join(format!("{}.developer", id.session));
        let root = state.clone();
        let (ready, wait) = mpsc::channel();
        let (closed, disconnected) = mpsc::channel();
        let (active, connected) = mpsc::channel();
        let worker = thread::spawn(move || -> io::Result<()> {
            let wake = Wake::new()?;
            let server = Server::open(&root, &id, &wake, Channel::Developer)?;
            ready.send(()).unwrap();
            let end = Instant::now() + Duration::from_secs(30);
            let mut count = 0;
            let mut previous = None;
            while count < 3 {
                server.wait(&wake, Some(end))?;
                if Instant::now() >= end {
                    return Err(io::Error::other("Fixture timed out"));
                }
                if let Some(lease) = previous
                    && server.client().is_none()
                {
                    closed.send(lease).unwrap();
                }
                if previous.is_none()
                    && let Some(owner) = server.client()
                {
                    let _ = active.send(owner);
                }
                previous = server.client();
                server.dispatch(|cmd| {
                    count += 1;
                    match cmd["op"].as_str() {
                        Some("echo") => Ok(cmd.clone()),
                        Some("large") => Ok(json!("x".repeat(LIMIT + 1))),
                        Some("stop") => Ok(json!("stopped")),
                        _ => Err("Invalid command".into()),
                    }
                });
            }
            Ok(())
        });
        wait.recv().map_err(io::Error::other)?;
        let verified = crate::digest(&exe)?;
        for field in [
            "created", "channel", "session", "image", "profile", "build", "renderer",
        ] {
            let mut desc = read_descriptor(&path)?;
            match field {
                "created" => desc.identity.created += 1,
                "channel" => desc.channel = Channel::Composition,
                "session" => desc.identity.session = "b".repeat(32),
                "profile" => desc.identity.profile = "other".into(),
                "build" => desc.identity.build += 1,
                "renderer" => desc.identity.renderer = "dx11".into(),
                _ => desc.identity.image = "a".repeat(64),
            }
            assert!(
                Client::attach(desc, &exe, &verified, &state).is_err(),
                "{field}"
            );
        }
        let stale = state.join(format!("{}.developer", "b".repeat(32)));
        fs::write(&stale, b"interrupted")?;
        assert!(Client::attach(read_descriptor(&path)?, &stale, &verified, &state).is_err());
        let active = read_descriptor(&path)?.identity;
        let mut recycled = active.clone();
        recycled.created += 1;
        assert!(session_descriptor(&state, Channel::Developer, &recycled).is_err());
        assert!(session_descriptor(&state, Channel::Composition, &active).is_err());
        let current = session_descriptor(&state, Channel::Developer, &active)?;
        fs::remove_file(stale)?;
        let mut client = Client::attach(current, &exe, &verified, &state)?;
        assert!(Client::attach(read_descriptor(&path)?, &exe, &verified, &state).is_err());
        assert!(client.is_running());
        assert!(client.request(&json!("x".repeat(LIMIT + 1))).is_err());
        let cmd = json!({"op":"echo","value":u64::MAX});
        assert_eq!(client.request(&cmd)?, cmd);
        assert!(
            client
                .request(&json!({"op":"large"}))
                .unwrap_err()
                .to_string()
                .contains("Oversized")
        );
        drop(client);
        let lease = disconnected.recv().map_err(io::Error::other)?;
        assert_eq!(lease, connected.recv().map_err(io::Error::other)?);
        let descriptor = read_descriptor(&path)?;
        // This fixture owns both ends in one process. Duplicate the section
        // while the server holds it and simulate a thread dying mid-lease.
        let section = unsafe {
            std::os::windows::io::BorrowedHandle::borrow_raw(descriptor.section as HANDLE)
        }
        .try_clone_to_owned()?;
        thread::spawn(move || -> io::Result<()> {
            let view = View::open(&section)?;
            let page = view.page();
            let gate = page.gate.load(Acquire) as HANDLE;
            assert_eq!(unsafe { WaitForSingleObject(gate, 0) }, WAIT_OBJECT_0);
            let owner = page.lease.fetch_add(1, AcqRel) + 1;
            page.claimed.store(owner, Release);
            assert_ne!(unsafe { SetEvent(page.wake.load(Acquire) as HANDLE) }, 0);
            assert_eq!(connected.recv().map_err(io::Error::other)?, owner);
            Ok(())
        })
        .join()
        .unwrap()?;
        assert_ne!(lease, disconnected.recv().map_err(io::Error::other)?);
        let mut client = Client::attach(read_descriptor(&path)?, &exe, &verified, &state)?;
        assert_eq!(client.request(&json!({"op":"stop"}))?, "stopped");
        worker.join().unwrap()?;
        assert!(!client.is_running());
        assert!(client.request(&cmd).is_err());
        drop(client);
        assert!(!path.try_exists()?);
        fs::remove_dir(state)
    }
}
