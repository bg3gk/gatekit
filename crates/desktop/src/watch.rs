//! Directory notifications and window events are hints. All data (including
//! process identity) still comes from the manager. One completion port services
//! the default library and all attached profiles, including other volumes.
use super::*;
use async_channel::Sender;
use std::{
    cell::RefCell,
    collections::BTreeMap,
    fs::File,
    os::windows::{
        ffi::OsStringExt,
        fs::OpenOptionsExt,
        io::{AsRawHandle, FromRawHandle, OwnedHandle},
    },
    path::Path,
    ptr::null_mut,
    sync::Mutex,
    time::Duration,
};
use windows_sys::Win32::{
    Foundation::{HANDLE, INVALID_HANDLE_VALUE, WAIT_TIMEOUT},
    Storage::FileSystem::*,
    System::IO::*,
    UI::{Accessibility::*, WindowsAndMessaging::*},
};

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Kind {
    All,
    Preferences,
    Locales,
    Catalog,
    Icon,
    Inventory,
    Bg3Mods,
    Saves,
    Logs,
    App,
    Tools,
}
#[derive(Clone, Debug)]
struct Notice(Kind, Option<PathBuf>);

fn send(tx: &Sender<Notice>, notice: Notice) {
    if tx.try_send(notice).is_err() {
        // A burst can lose scope, never the fact that a reconciliation is due.
        let _ = tx.force_send(Notice(Kind::All, None));
    }
}

#[derive(Clone, PartialEq, Eq, Debug)]
enum Folder {
    Home,
    Settings,
    Library,
    Attached,
    Tools,
    Source,
    Data,
}

fn relevant(folder: &Folder, dir: &Path, relative: &Path) -> Option<Notice> {
    use Kind::*;
    let name = relative.file_name()?.to_str()?.to_ascii_lowercase();
    let change = |kind| Some(Notice(kind, None));
    match folder {
        Folder::Home => {
            return match name.as_str() {
                "profiles" | "settings" | "tools" => change(All),
                "gatekit-release.json" => change(App),
                _ => None,
            };
        }
        Folder::Settings => {
            return match name.as_str() {
                "desktop.json" => change(Preferences),
                "locales" => change(Locales),
                n if n.ends_with(".json")
                    && relative
                        .parent()
                        .is_some_and(|p| p.as_os_str().eq_ignore_ascii_case("locales")) =>
                {
                    change(Locales)
                }
                "profiles.json" | "sidebar.json" => change(Catalog),
                n if n.ends_with(".json") || n.ends_with(".toml") => change(App),
                _ => None,
            };
        }
        Folder::Tools => return change(Tools),
        Folder::Data => {
            return name.ends_with(".pak").then_some(Notice(Bg3Mods, None));
        }
        Folder::Source => return (!name.ends_with(".log")).then_some(Notice(Inventory, None)),
        _ => {}
    }
    let mut parts = relative.components();
    let root = if *folder == Folder::Library {
        let first = parts.next()?;
        if first.as_os_str().to_string_lossy().starts_with(".gatekit-") {
            return None;
        }
        if parts.as_path().as_os_str().is_empty() {
            return change(Catalog);
        }
        dir.join(first.as_os_str())
    } else {
        dir.to_owned()
    };
    let path = parts.as_path().to_str()?.to_ascii_lowercase();
    let kind = if path == "gatekit\\avatar.png" {
        Icon
    } else if matches!(
        path.as_str(),
        "profile.toml"
            | "gatekit\\launching"
            | "gatekit\\relink.json"
            | "gatekit\\player\\last-run.json"
            | "shared-install.txt"
            | "ac"
    ) {
        Catalog
    } else if path.contains("\\sessions\\") {
        match name.rsplit_once('.')?.1 {
            "saved" => Saves,
            "game" | "ready" | "exit" | "timeout" | "stopping" | "start" => Catalog,
            _ => return None,
        }
    } else if path.contains("\\savegames\\story\\") || path.ends_with("\\savegames\\story") {
        Saves
    } else if path.contains("\\incidents\\") || path.starts_with("incidents\\") {
        Logs
    } else if path.starts_with("gatekit\\bg3mods\\")
        || path.contains("\\mods\\")
        || name == "modsettings.lsx"
        || path == "gatekit\\bg3mods"
        || path.ends_with("\\mods")
    {
        Bg3Mods
    } else if path.starts_with("gatekitmods\\")
        || path.starts_with("gatekit\\player\\") && name.ends_with(".json")
        || path.contains("\\game\\bin\\") && (name.ends_with(".dll") || name.ends_with(".exe"))
        || path == "gatekitmods"
    {
        Inventory
    } else {
        return None;
    };
    Some(Notice(kind, Some(root)))
}

// The overlapped operation points into this allocation. Keep both the buffer
// and OVERLAPPED at stable addresses until the completion has been consumed.
struct Read {
    file: File,
    identity: [u32; 3],
    path: PathBuf,
    folder: Folder,
    // Windows retains writable pointers even when the worker only borrows
    // the surrounding record to check its directory or cancel the operation.
    buffer: std::cell::UnsafeCell<[u32; 4096]>,
    overlapped: std::cell::UnsafeCell<OVERLAPPED>,
}
impl Read {
    fn directory(path: &Path) -> io::Result<(File, [u32; 3])> {
        let file = File::options()
            .access_mode(FILE_LIST_DIRECTORY)
            .share_mode(FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE)
            .custom_flags(
                FILE_FLAG_OPEN_REPARSE_POINT | FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OVERLAPPED,
            )
            .open(path)?;
        let mut info = BY_HANDLE_FILE_INFORMATION::default();
        if unsafe { GetFileInformationByHandle(file.as_raw_handle(), &mut info) } == 0 {
            return Err(io::Error::last_os_error());
        }
        if info.dwFileAttributes & (FILE_ATTRIBUTE_DIRECTORY | FILE_ATTRIBUTE_REPARSE_POINT)
            != FILE_ATTRIBUTE_DIRECTORY
        {
            return Err(io::Error::other("Expected a physical directory"));
        }
        Ok((
            file,
            [
                info.dwVolumeSerialNumber,
                info.nFileIndexHigh,
                info.nFileIndexLow,
            ],
        ))
    }
    fn open(port: HANDLE, key: usize, path: PathBuf, folder: Folder) -> io::Result<Box<Self>> {
        let (file, identity) = Self::directory(&path)?;
        if unsafe { CreateIoCompletionPort(file.as_raw_handle(), port, key, 1) }.is_null() {
            return Err(io::Error::last_os_error());
        }
        let mut read = Box::new(Self {
            file,
            identity,
            path,
            folder,
            buffer: [0; 4096].into(),
            overlapped: OVERLAPPED::default().into(),
        });
        read.arm()?;
        Ok(read)
    }
    fn arm(&mut self) -> io::Result<()> {
        *self.overlapped.get_mut() = OVERLAPPED::default();
        let subtree = matches!(
            self.folder,
            Folder::Library | Folder::Attached | Folder::Tools | Folder::Settings
        );
        let ok = unsafe {
            ReadDirectoryChangesW(
                self.file.as_raw_handle(),
                self.buffer.get().cast(),
                size_of_val(&self.buffer) as u32,
                subtree as i32,
                FILE_NOTIFY_CHANGE_FILE_NAME
                    | FILE_NOTIFY_CHANGE_DIR_NAME
                    | FILE_NOTIFY_CHANGE_LAST_WRITE,
                null_mut(),
                self.overlapped.get(),
                None,
            )
        };
        if ok == 0 {
            Err(io::Error::last_os_error())
        } else {
            Ok(())
        }
    }
    fn report(&mut self, bytes: usize, tx: &Sender<Notice>) -> Option<()> {
        // ReadDirectoryChangesW may report success with an empty buffer on overflow.
        let mut words = self.buffer.get_mut().get(..bytes.div_ceil(4))?;
        loop {
            let next = *words.first()? as usize;
            let len = *words.get(2)? as usize;
            if len == 0 || !len.is_multiple_of(2) || len > size_of_val(words) - 12 {
                return None;
            }
            let wide =
                unsafe { std::slice::from_raw_parts(words.as_ptr().add(3).cast::<u16>(), len / 2) };
            let rel = std::ffi::OsString::from_wide(wide);
            // Publishing desktop.json also touches the Settings directory.
            // Its own watch handles file changes. Keep parent notifications
            // for directory creation, removal and replacement.
            let settings_write = self.folder == Folder::Home
                && words[1] == FILE_ACTION_MODIFIED
                && rel.eq_ignore_ascii_case("Settings");
            if !settings_write
                && let Some(notice) = relevant(&self.folder, &self.path, Path::new(&rel))
            {
                send(tx, notice)
            }
            if next == 0 {
                return Some(());
            }
            if !next.is_multiple_of(4) || next < 12 + len {
                return None;
            }
            words = words.get(next / 4..)?;
        }
    }
}

type Directories = BTreeMap<PathBuf, Folder>;
#[derive(Default, Clone)]
struct Config {
    paths: Directories,
    stop: bool,
}
struct Port {
    handle: OwnedHandle,
    config: Mutex<Config>,
}
impl Port {
    fn post(&self) {
        unsafe {
            PostQueuedCompletionStatus(self.handle.as_raw_handle(), 0, 0, null_mut());
        }
    }
    fn run(&self, tx: Sender<Notice>) {
        let port = self.handle.as_raw_handle();
        let mut reads = HashMap::<usize, Box<Read>>::new();
        let mut retiring = HashSet::new();
        let mut key = 0;
        let mut retry = None::<std::time::Instant>;
        let backoff = || std::time::Instant::now() + Duration::from_secs(3);
        let mut stop = false;
        loop {
            let (mut len, mut id, mut ptr) = (0, 0, null_mut());
            let ok = unsafe {
                GetQueuedCompletionStatus(
                    port,
                    &mut len,
                    &mut id,
                    &mut ptr,
                    retry.map_or(u32::MAX, |deadline| {
                        deadline
                            .saturating_duration_since(std::time::Instant::now())
                            .as_millis() as u32
                    }),
                )
            };
            if !ptr.is_null() {
                if let Some(mut read) = reads.remove(&id)
                    && !retiring.remove(&id)
                {
                    if ok == 0 || read.report(len as usize, &tx).is_none() {
                        send(&tx, Notice(Kind::All, None));
                    }
                    if ok != 0 && read.arm().is_ok() {
                        reads.insert(id, read);
                    } else {
                        retry.get_or_insert_with(backoff);
                    }
                }
                // A healthy profile can generate traffic continuously while
                // a different volume is offline. Do not wait for a quiet gap.
                if retry.is_some_and(|deadline| deadline <= std::time::Instant::now()) {
                    retry = None;
                    self.post();
                }
            } else {
                if ok == 0 && io::Error::last_os_error().raw_os_error() != Some(WAIT_TIMEOUT as i32)
                {
                    continue;
                }
                let cfg = self
                    .config
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .clone();
                stop = cfg.stop;
                retry = None;
                let mut replaced = false;
                for (&n, r) in &reads {
                    if retiring.contains(&n) {
                        continue;
                    }
                    if !stop && cfg.paths.get(&r.path) == Some(&r.folder) {
                        // A directory handle follows a rename. The same configured
                        // path can now name a different directory or be offline.
                        if Read::directory(&r.path).is_ok_and(|(_, id)| id == r.identity) {
                            continue;
                        }
                        replaced = true;
                    }
                    retiring.insert(n);
                    // A cancellation also posts a completion. Never drop its buffer early.
                    unsafe {
                        CancelIoEx(r.file.as_raw_handle(), r.overlapped.get());
                    }
                }
                if !stop {
                    let mut added = false;
                    let active = reads
                        .iter()
                        .filter(|(n, _)| !retiring.contains(n))
                        .map(|(_, r)| r.path.clone())
                        .collect::<HashSet<_>>();
                    for (path, folder) in &cfg.paths {
                        if active.contains(path) {
                            continue;
                        }
                        key += 1;
                        match Read::open(port, key, path.clone(), folder.clone()) {
                            Ok(r) => {
                                reads.insert(key, r);
                                added = true;
                            }
                            Err(e) => {
                                // The home directory reports creation of its optional children.
                                if !matches!(
                                    folder,
                                    Folder::Library | Folder::Tools | Folder::Settings
                                ) || e.kind() != io::ErrorKind::NotFound
                                {
                                    retry = Some(backoff());
                                }
                            }
                        }
                    }
                    // Close the race between catalog enumeration and registering a new watch.
                    if replaced {
                        send(&tx, Notice(Kind::All, None));
                    } else if added {
                        send(&tx, Notice(Kind::Catalog, None));
                    }
                }
            }
            if stop && reads.is_empty() {
                return;
            }
        }
    }
}

thread_local! {
    // Out-of-context events run on the installing GPUI thread.
    static WINDOW_EVENTS: RefCell<Option<Sender<Notice>>> = const {RefCell::new(None)};
}
unsafe extern "system" fn window_event(
    _: HWINEVENTHOOK,
    _: u32,
    hwnd: windows_sys::Win32::Foundation::HWND,
    object: i32,
    child: i32,
    _: u32,
    _: u32,
) {
    if object != OBJID_WINDOW || child != 0 {
        return;
    }
    let mut class = [0; 32];
    let n = unsafe { GetClassNameW(hwnd, class.as_mut_ptr(), class.len() as i32) };
    if class[..n as usize]
        .iter()
        .copied()
        .eq("SDL_app".encode_utf16())
    {
        WINDOW_EVENTS.with_borrow(|tx| {
            if let Some(tx) = tx {
                send(tx, Notice(Kind::Catalog, None))
            }
        });
    }
}

pub struct Monitor {
    port: Arc<Port>,
    hooks: HashMap<u32, Vec<HWINEVENTHOOK>>,
}
impl Drop for Monitor {
    fn drop(&mut self) {
        WINDOW_EVENTS.with_borrow_mut(|s| *s = None);
        for hooks in self.hooks.values() {
            for hook in hooks {
                unsafe {
                    UnhookWinEvent(*hook);
                }
            }
        }
        self.port
            .config
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .stop = true;
        self.port.post();
    }
}
impl Monitor {
    pub fn start(cx: &mut Context<Desktop>) -> io::Result<Self> {
        let handle = unsafe { CreateIoCompletionPort(INVALID_HANDLE_VALUE, null_mut(), 0, 1) };
        if handle.is_null() {
            return Err(io::Error::last_os_error());
        }
        let port = Arc::new(Port {
            handle: unsafe { OwnedHandle::from_raw_handle(handle) },
            config: Mutex::default(),
        });
        let worker = port.clone();
        let (tx, rx) = async_channel::bounded(128);
        let sender = tx.clone();
        std::thread::Builder::new()
            .name("GateKit changes".into())
            .spawn(move || worker.run(sender))?;
        WINDOW_EVENTS.with_borrow_mut(|s| *s = Some(tx));
        cx.spawn(async move |this, cx| {
            while let Ok(first) = rx.recv().await {
                let mut changes = vec![first];
                loop {
                    cx.background_executor()
                        .timer(Duration::from_millis(90))
                        .await;
                    while changes.len() < 128 {
                        let Ok(event) = rx.try_recv() else { break };
                        changes.push(event);
                    }
                    let Ok(done) = this.update(cx, |s, cx| {
                        if s.busy.is_some()
                            || s.reading.is_some()
                            || !matches!(s.overlay, Overlay::None)
                            || s.renderer_menu.is_some()
                            || cx.has_active_drag()
                        {
                            return false;
                        }
                        s.reconcile(&changes, cx);
                        true
                    }) else {
                        return;
                    };
                    if done {
                        break;
                    }
                }
            }
        })
        .detach();
        Ok(Self {
            port,
            hooks: HashMap::new(),
        })
    }
    pub fn configure(&mut self, home: &Path, profiles: &[Value], unavailable: &[PathBuf]) {
        let base = home.join("Profiles");
        let mut paths = Directories::from([
            (home.to_owned(), Folder::Home),
            (home.join("Settings"), Folder::Settings),
            (base.clone(), Folder::Library),
            (home.join("Tools"), Folder::Tools),
        ]);
        let mut pids = HashSet::new();
        for p in profiles {
            if !p.s("game").is_empty() {
                paths.insert(Path::new(p.s("game")).join("bin"), Folder::Source);
                paths.insert(Path::new(p.s("game")).join("Data"), Folder::Data);
            }
            let id = p["session"].n("pid") as u32;
            if id != 0 && !p["session"].b("inactive") {
                pids.insert(id);
            }
        }
        for root in profiles
            .iter()
            .map(|p| Path::new(p.s("root")))
            .chain(unavailable.iter().map(PathBuf::as_path))
        {
            if !root.starts_with(&base) && root.is_absolute() {
                paths.insert(root.to_owned(), Folder::Attached);
            }
        }
        let mut cfg = self.port.config.lock().unwrap_or_else(|e| e.into_inner());
        cfg.paths = paths;
        self.port.post();
        drop(cfg);
        self.hooks.retain(|pid, hooks| {
            if pids.remove(pid) {
                return true;
            }
            for hook in hooks {
                unsafe {
                    UnhookWinEvent(*hook);
                }
            }
            false
        });
        for pid in pids {
            let hooks = [
                (EVENT_OBJECT_CREATE, EVENT_OBJECT_HIDE),
                (EVENT_OBJECT_LOCATIONCHANGE, EVENT_OBJECT_LOCATIONCHANGE),
            ]
            .into_iter()
            .map(|(lo, hi)| unsafe {
                SetWinEventHook(
                    lo,
                    hi,
                    null_mut(),
                    Some(window_event),
                    pid,
                    0,
                    WINEVENT_OUTOFCONTEXT,
                )
            })
            .filter(|h| !h.is_null())
            .collect();
            self.hooks.insert(pid, hooks);
        }
    }
}

impl Desktop {
    fn reconcile(&mut self, changes: &[Notice], cx: &mut Context<Self>) {
        let (mut catalog, mut page, mut preferences, mut badges) = (false, false, false, false);
        let mut locales = false;
        let mut resources = false;
        let mut saves = false;
        for Notice(kind, root) in changes {
            let affected = |path: &str| {
                root.as_ref()
                    .is_none_or(|p| p.as_os_str().eq_ignore_ascii_case(path))
            };
            let selected = affected(self.root());
            match kind {
                Kind::Preferences => preferences = true,
                Kind::Locales => locales = true,
                Kind::Icon => {
                    for p in self.profiles.iter().filter(|p| affected(p.s("root"))) {
                        ImageSource::from(PathBuf::from(p.s("icon"))).remove_asset(cx);
                    }
                    catalog = true;
                }
                Kind::Catalog => catalog = true,
                Kind::All => {
                    catalog = true;
                    page = true;
                    preferences = true;
                    locales = true;
                }
                Kind::Inventory | Kind::Bg3Mods => {
                    page |= selected
                        && matches!(self.page, Page::Overview | Page::Mods | Page::Profile);
                    page |= selected && *kind == Kind::Bg3Mods && self.page == Page::Saves;
                }
                Kind::Saves => {
                    page |= selected && matches!(self.page, Page::Overview | Page::Saves)
                }
                Kind::Logs => page |= selected && matches!(self.page, Page::Logs | Page::Overview),
                Kind::App => page |= self.page == Page::App,
                Kind::Tools => page |= self.page == Page::Tools,
            }
            resources |= selected && matches!(kind, Kind::Bg3Mods | Kind::All | Kind::Inventory);
            saves |= selected && *kind == Kind::Saves;
            if matches!(
                kind,
                Kind::All | Kind::Inventory | Kind::Bg3Mods | Kind::Logs
            ) || (*kind == Kind::Catalog && root.is_some())
            {
                self.dirty_profiles.extend(
                    self.profiles
                        .iter()
                        .filter(|p| affected(p.s("root")))
                        .map(|p| p.s("id").to_owned()),
                );
                badges = true;
            }
        }
        if resources {
            let old = self.artwork.retire(cx);
            cx.background_executor()
                .spawn(async move { drop(old.release()) })
                .detach();
        } else if saves {
            self.artwork.saves_changed(cx);
        }
        if preferences {
            let old_locale = self.preferences.locale.clone();
            self.reload_preferences(cx);
            page |= self.page == Page::Mods && old_locale != self.preferences.locale;
        }
        if locales {
            self.switch_locale(&self.preferences.locale.clone(), cx);
            page |= self.pending_locale.is_some();
        }
        if catalog || page {
            self.read_changed(catalog, page, cx);
        } else if badges {
            self.enrich(cx);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[core::prelude::v1::test]
    fn saving_collapsed_campaigns_does_not_reset_portraits() -> io::Result<()> {
        use std::fs;
        let home =
            std::env::current_exe()?.with_file_name(format!("collapse-{}", std::process::id()));
        let settings = home.join("Settings");
        fs::create_dir(&home)?;
        fs::create_dir(&settings)?;
        let handle = unsafe { CreateIoCompletionPort(INVALID_HANDLE_VALUE, null_mut(), 0, 1) };
        assert!(!handle.is_null());
        let port = Arc::new(Port {
            handle: unsafe { OwnedHandle::from_raw_handle(handle) },
            config: Mutex::new(Config {
                paths: Directories::from([
                    (home.clone(), Folder::Home),
                    (settings.clone(), Folder::Settings),
                ]),
                stop: false,
            }),
        });
        let worker = port.clone();
        let (tx, rx) = async_channel::bounded(128);
        let thread = std::thread::spawn(move || worker.run(tx));
        port.post();
        assert_eq!(rx.recv_blocking().unwrap().0, Kind::Catalog);
        fs::write(
            settings.join("desktop.tmp"),
            br#"{"collapsed":{"profile":["campaign"]}}"#,
        )?;
        fs::rename(settings.join("desktop.tmp"), settings.join("desktop.json"))?;
        // A later event on the parent handle bounds its notifications independently
        // of when the Settings handle reports the rename.
        fs::write(home.join("gatekit-release.json"), b"{}")?;
        let mut notices = Vec::new();
        let start = std::time::Instant::now();
        while !notices.contains(&Kind::Preferences) || !notices.contains(&Kind::App) {
            if let Ok(n) = rx.try_recv() {
                notices.push(n.0);
            } else if start.elapsed() > Duration::from_secs(5) {
                break;
            } else {
                std::thread::sleep(Duration::from_millis(5));
            }
        }
        port.config.lock().unwrap().stop = true;
        port.post();
        thread.join().unwrap();
        fs::remove_file(home.join("gatekit-release.json"))?;
        fs::remove_file(settings.join("desktop.json"))?;
        fs::remove_dir(settings)?;
        fs::remove_dir(home)?;
        assert!(
            notices.contains(&Kind::Preferences)
                && notices.contains(&Kind::App)
                && !notices.contains(&Kind::All),
            "{notices:?}"
        );
        Ok(())
    }

    #[core::prelude::v1::test]
    fn watches_replacements_and_recovers_lost_scope() -> io::Result<()> {
        use std::fs;
        let path = std::env::current_exe()?.with_file_name(format!("watch-{}", std::process::id()));
        fs::create_dir(&path)?;
        let sessions = path.join(r"AC\Sessions");
        fs::create_dir_all(&sessions)?;
        let marker = sessions.join("run.saved");
        File::create(&marker)?;
        let settings = path.join("Settings");
        let locales = settings.join("Locales");
        fs::create_dir_all(&locales)?;
        let handle = unsafe { CreateIoCompletionPort(INVALID_HANDLE_VALUE, null_mut(), 0, 1) };
        assert!(!handle.is_null());
        let port = Arc::new(Port {
            handle: unsafe { OwnedHandle::from_raw_handle(handle) },
            config: Mutex::new(Config {
                paths: Directories::from([
                    (path.clone(), Folder::Attached),
                    (settings.clone(), Folder::Settings),
                    (path.join("reconnected"), Folder::Attached),
                ]),
                stop: false,
            }),
        });
        let worker = port.clone();
        let (tx, rx) = async_channel::bounded(4);
        let sender = tx.clone();
        let thread = std::thread::spawn(move || worker.run(sender));
        // A rename can also deliver a last-write notification. Wait for the
        // expected scope, not an assumed one-event-per-operation count.
        let wait = |kind: Kind, root: Option<&Path>| {
            let now = std::time::Instant::now();
            loop {
                if let Ok(msg) = rx.try_recv()
                    && msg.0 == kind
                    && msg.1.as_deref() == root
                {
                    return;
                }
                assert!(
                    now.elapsed() < Duration::from_secs(12),
                    "No directory completion for {kind:?} at {root:?}"
                );
                std::thread::sleep(Duration::from_millis(5));
            }
        };
        port.post();
        wait(Kind::Catalog, None);
        fs::write(locales.join("fr.tmp"), b"{}")?;
        fs::rename(locales.join("fr.tmp"), locales.join("fr.json"))?;
        wait(Kind::Locales, None);
        fs::write(path.join("new.tmp"), b"a")?;
        fs::rename(path.join("new.tmp"), path.join("profile.toml"))?;
        wait(Kind::Catalog, Some(&path));
        // The game monitor creates a single empty marker and touches it on
        // subsequent Save → Running transitions. Exercise native last-write notices.
        for seconds in [60, 30] {
            File::options()
                .write(true)
                .open(&marker)?
                .set_modified(std::time::SystemTime::now() - Duration::from_secs(seconds))?;
            wait(Kind::Saves, Some(&path));
        }
        // No notification for a volume appearing elsewhere. The retry must
        // install the missing watch and reconcile changes made in the gap.
        let other = path.join("reconnected");
        fs::create_dir(&other)?;
        wait(Kind::Catalog, None);
        fs::write(other.join("profile.toml"), b"new")?;
        wait(Kind::Catalog, Some(&other));
        // A directory swap must invalidate the previous handle even if the
        // set of paths hasn't changed. Ignore trailing file write notices.
        let previous = path.join("previous");
        fs::rename(&other, &previous)?;
        fs::create_dir(&other)?;
        port.post();
        wait(Kind::All, None);
        fs::write(other.join("profile.toml"), b"replacement")?;
        wait(Kind::Catalog, Some(&other));
        port.config.lock().unwrap().stop = true;
        port.post();
        thread.join().unwrap();
        for dir in [previous, other] {
            fs::remove_file(dir.join("profile.toml"))?;
            fs::remove_dir(dir)?;
        }
        fs::remove_file(locales.join("fr.json"))?;
        fs::remove_dir(locales)?;
        fs::remove_dir(settings)?;
        fs::remove_file(marker)?;
        fs::remove_dir(sessions)?;
        fs::remove_dir(path.join("AC"))?;
        fs::remove_file(path.join("profile.toml"))?;
        fs::remove_dir(path)?;
        for _ in 0..30 {
            send(&tx, Notice(Kind::Logs, None));
        }
        assert!(
            rx.len() <= 4
                && std::iter::from_fn(|| rx.try_recv().ok()).any(|msg| msg.0 == Kind::All)
        );
        Ok(())
    }
    #[core::prelude::v1::test]
    fn locale_files_are_direct_settings_children_and_use_the_catalog_extension() {
        let kind = |path: &str| {
            relevant(&Folder::Settings, Path::new("Settings"), Path::new(path)).map(|n| n.0)
        };
        assert_eq!(kind("Locales"), Some(Kind::Locales));
        assert_eq!(kind(r"Locales\fr-CA.json"), Some(Kind::Locales));
        assert_eq!(kind(r"LOCALES\ru.JSON"), Some(Kind::Locales));
        assert_eq!(kind(r"Locales\fr-CA.tmp"), None);
        assert_ne!(kind(r"Locales\subfolder\fr.json"), Some(Kind::Locales));
        assert_eq!(kind("desktop.json"), Some(Kind::Preferences));
    }

    #[core::prelude::v1::test]
    fn filters_frames_and_caches_but_not_committed_saves() {
        let root = Path::new(r"C:\Manager\Profiles");
        let kind = |p: &str| relevant(&Folder::Library, root, Path::new(p)).map(|n| n.0);
        assert_eq!(kind(r"A\AC\id\GameView\Workspace\Sessions\run.frame"), None);
        assert_eq!(kind(r"A\GateKit\Cache\Saves\preview.png"), None);
        assert_eq!(
            kind(r"A\AC\id\GameView\Workspace\Sessions\run.saved"),
            Some(Kind::Saves)
        );
        assert_eq!(kind(r"A\GateKit\launching"), Some(Kind::Catalog));
        assert_eq!(kind(r"A\GateKit\relink.json"), Some(Kind::Catalog));
        assert_eq!(kind(r"A\shared-install.txt"), Some(Kind::Catalog));
        assert_eq!(
            kind(r"A\AC\id\Home\Savegames\Story\slot\file.lsv"),
            Some(Kind::Saves)
        );
        assert_eq!(
            kind(r"A\GateKitMods\example\manifest.toml"),
            Some(Kind::Inventory)
        );
        for path in [
            r"A\GateKit\BG3Mods\example.pak",
            r"A\AC\id\Home\Mods\example.pak",
            r"A\AC\id\Home\Mods",
            r"A\AC\id\Home\PlayerProfiles\Public\modsettings.lsx",
        ] {
            assert_eq!(kind(path), Some(Kind::Bg3Mods));
        }
        assert_eq!(
            relevant(&Folder::Data, root, Path::new("Shared.PAK")).map(|n| n.0),
            Some(Kind::Bg3Mods)
        );
        for file in ["Textures.pak", "Textures_1.pak", "Models.pak"] {
            assert_eq!(
                relevant(&Folder::Data, root, Path::new(file)).map(|n| n.0),
                Some(Kind::Bg3Mods)
            );
        }
        assert!(relevant(&Folder::Data, root, Path::new("Textures.pak.tmp")).is_none());
        assert_eq!(kind(r"A\GateKit\Portraits\cached.layer"), None);
        assert_eq!(kind(r"A\GateKit\Portraits\cached.party"), None);
    }
}
