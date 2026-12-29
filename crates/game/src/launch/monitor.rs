//! Only the newly created engine log belongs to this launch. A queued state,
//! the server becoming ready or a request alone are insufficient evidence.
use super::{Options, Reply, Request, audio::Audio, signals::Directory};
use crate::capture::Observer;
use crate::inactive::Renderer as Child;
use crate::player::Ready;
#[cfg(test)]
use serde_json::Value;
#[cfg(test)]
use serde_json::json;
use std::{
    collections::HashSet,
    ffi::OsString,
    fs::{self, File},
    io::{self, Read, Seek},
    os::windows::io::AsRawHandle,
    path::{Path, PathBuf},
    process::ExitStatus,
    time::{Duration, Instant},
};
#[cfg(test)]
use windows_sys::Win32::System::{StationsAndDesktops::*, Threading::GetCurrentThreadId};
use windows_sys::Win32::{Foundation::HWND, UI::WindowsAndMessaging::*};

#[cfg(test)]
mod quicksave;

// An archive can be closed while both sides still process Save. Track each
// actual transition, including multiple transitions in one read of the log.
#[derive(Default, Clone, Copy, PartialEq, Eq)]
enum Step {
    #[default]
    Pending,
    Saving,
    Resumed,
}

impl Step {
    fn transition(&mut self, from: &str, to: &str) {
        *self = match (*self, from, to) {
            (_, "Running", "Save") => Self::Saving,
            (Self::Saving, "Save", "Running") => Self::Resumed,
            _ => Self::Pending,
        }
    }
}

#[derive(Default)]
struct Cycle {
    server: Step,
    client: Step,
}

impl Cycle {
    fn complete(&self) -> bool {
        self.server == Step::Resumed && self.client == Step::Resumed
    }
}

// One zero-length marker per session. An update is a hint to re-read finished
// slots. It grants no access to a game-owned file and carries no save path.
fn notify_save(session: &Path) -> io::Result<()> {
    use std::os::windows::fs::OpenOptionsExt;
    use windows_sys::Win32::Storage::FileSystem::{FILE_FLAG_OPEN_REPARSE_POINT, FILE_SHARE_READ};
    let path = session.with_extension("saved");
    let marker = File::options()
        .write(true)
        .create(true)
        .truncate(false)
        .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT)
        .share_mode(FILE_SHARE_READ)
        .open(&path)?;
    crate::validate_private_handle(&marker, &path)?;
    if marker.metadata()?.len() != 0 {
        return Err(io::Error::other("Unexpected save marker contents"));
    }
    marker.set_modified(std::time::SystemTime::now())
}

// The launcher verifies the desktop identity before entering this worker.
// Refuse input and readback if its desktop is receiving interactive input.
#[cfg(test)]
fn inactive_desktop() -> io::Result<usize> {
    let mut active = 1_i32;
    // GetThreadDesktop returns a borrowed desktop. The BOOL output is valid
    // for the duration of this synchronous user object query.
    let handle = unsafe { GetThreadDesktop(GetCurrentThreadId()) };
    if handle.is_null()
        || unsafe {
            GetUserObjectInformationW(
                handle,
                UOI_IO,
                (&raw mut active).cast(),
                size_of_val(&active) as u32,
                std::ptr::null_mut(),
            )
        } == 0
    {
        return Err(io::Error::last_os_error());
    }
    if active != 0 {
        return Err(io::Error::other(
            "Hidden checks require an inactive desktop",
        ));
    }
    Ok(handle as usize)
}

/// A stalled window capture must not block the normal close request. The worker
/// can only return its observation and never sends input or writes files.
#[cfg(test)]
fn read_on_desktop<T: Send + 'static>(
    hidden: bool,
    read: impl FnOnce() -> io::Result<T> + Send + 'static,
) -> io::Result<T> {
    let desktop = hidden.then(inactive_desktop).transpose()?;
    let (attached, ready) = std::sync::mpsc::sync_channel(0);
    let (tx, rx) = std::sync::mpsc::sync_channel(1);
    std::thread::Builder::new()
        .name("test-window".into())
        .spawn(move || {
            if let Some(desktop) = desktop {
                // Desktop::create_with grants DESKTOP_CREATEWINDOW for WinRT.
                // Attach before initializing the capture apartment. The caller
                // keeps this desktop alive until the handshake.
                if unsafe { SetThreadDesktop(desktop as HDESK) } == 0 {
                    let _ = attached.send(Err(io::Error::last_os_error()));
                    return;
                }
                if let Err(e) = inactive_desktop() {
                    let _ = attached.send(Err(e));
                    return;
                }
            }
            if attached.send(Ok(())).is_ok() {
                let _ = tx.send(read());
            }
        })?;
    ready.recv().map_err(io::Error::other)??;
    rx.recv_timeout(Duration::from_secs(5))
        .map_err(|e| io::Error::other(format!("Window readback failed: {e}")))?
}

#[cfg(test)]
fn preview(mut frame: crate::Frame, file: &str, stage: &str) -> io::Result<(Vec<u8>, Value)> {
    let source_size = [frame.width, frame.height];
    let color = std::mem::take(&mut frame.color);
    let options = crate::capture::Options {
        width: Some(1280),
        height: Some(720),
        ..Default::default()
    };
    let image = options.resize(frame)?;
    let png = crate::capture::Format::Png.encode(&image, None)?;
    let info = json!({"stage":stage,"file":file,"source_size":source_size,"color":color,
        "width":image.width(),"height":image.height(),"bytes":png.len()});
    Ok((png, info))
}

#[derive(Clone, Default, PartialEq, Eq, serde::Serialize)]
struct Network {
    requested_port: Option<u16>,
    client_idle_after_start: bool,
    local_connection_accepted: bool,
    server_phase: Option<String>,
}

#[derive(Default)]
struct Progress {
    phase: String,
    client_running: bool,
    server_running: bool,
    saw_menu: bool,
    save: Option<String>,
    level: Option<String>,
    loaded: Option<String>,
    network: Network,
    save_cycle: Cycle,
    saved: bool,
}

impl Options {
    pub(crate) fn menu(&self) -> bool {
        self.save.is_none() && self.level.is_none() && !self.continue_game
    }

    pub(super) fn startup_path(&self) -> &'static str {
        if self.menu() {
            "menu"
        } else if self.level.is_some() {
            "level"
        } else {
            // The worker resolves Continue to one exact slot before launching.
            "direct_save"
        }
    }
}

impl Progress {
    fn begin_load(&mut self) {
        // A second load in one log cannot inherit a running pair, level
        // acknowledgement or half of a save cycle from its predecessor.
        self.client_running = false;
        self.server_running = false;
        self.loaded = None;
        self.save_cycle = Cycle::default();
    }

    fn line(&mut self, line: &str) {
        // A bind request does not establish success. Keep the subsequent
        // local handshake and real server transitions as independent evidence.
        if let Some((_, bind)) = line.split_once("Binding socket to port ") {
            self.network.requested_port = bind
                .split_once(" ...")
                .and_then(|(port, _)| port.parse().ok())
                .filter(|p| *p != 0);
            self.network.client_idle_after_start = false;
            self.network.local_connection_accepted = false;
        }
        if line.contains("Connecting to local server ... SUCCESS") {
            self.network.local_connection_accepted = true;
        }
        if let Some((_, state)) = line.split_once("SERVER STATE SWAP - from: ")
            && let Some((from, to)) = state.split_once(", to: ")
        {
            self.save_cycle.server.transition(from, to.trim());
            self.saved |= self.save_cycle.complete();
            self.network.server_phase = Some(to.trim().to_owned());
            self.server_running = to.trim() == "Running";
        }
        if let Some((_, state)) = line.split_once("CLIENT STATE SWAP - from: ")
            && let Some((from, to)) = state.split_once(", to: ")
        {
            self.save_cycle.client.transition(from, to.trim());
            self.saved |= self.save_cycle.complete();
            self.phase = to.trim().to_owned();
            self.client_running = self.phase == "Running";
            self.saw_menu |= matches!(self.phase.as_str(), "LoadMenu" | "Menu");
            if from == "StartServer" && self.phase == "Idle" {
                self.network.client_idle_after_start = true;
            }
        }
        if let Some((_, slot)) = line.split_once("ServerLoadProtocol: Load savegame request: ") {
            self.begin_load();
            self.save = Some(slot.trim_end().to_owned());
            self.level = None;
        }
        if let Some((_, value)) =
            line.split_once("ServerLoadProtocol: Load mod and level request: ")
            && let Some((module, level)) = value.trim_end().split_once(", ")
        {
            self.begin_load();
            self.level = Some(format!("{module}:{level}"));
            self.save = None;
        }
        if let Some((_, value)) = line.split_once("ServerLoadProtocol: Received level loaded (")
            && let Some((level, _)) = value.split_once(')')
            && !level.is_empty()
        {
            self.loaded = Some(level.to_owned());
        }
    }

    fn ready(&self, opts: &Options) -> bool {
        if opts.menu() {
            return self.phase == "Menu";
        }
        if !self.client_running || !self.server_running {
            return false;
        }
        if let Some(level) = &opts.level {
            return self.level.as_ref() == Some(level)
                && self.loaded.as_deref() == level.split_once(':').map(|(_, name)| name);
        }
        if let Some(save) = &opts.save {
            return !self.saw_menu && self.save.as_ref() == Some(save) && self.loaded.is_some();
        }
        self.save.is_some() && self.loaded.is_some()
    }
}

pub struct Log {
    pub(crate) network: serde_json::Value,
    bin: PathBuf,
    existing: HashSet<OsString>,
    file: Option<File>,
    pending: Vec<u8>,
    progress: Progress,
    player: Option<PlayerReceipt>,
    failure: Option<String>,
    pub(crate) evidence: crate::incidents::Evidence,
}

struct PlayerReceipt {
    report: PathBuf,
    image: (Option<u32>, String),
    session: String,
    selected: Vec<(String, String)>,
    profile_id: String,
    last_run: PathBuf,
    confirmed: Option<Ready>,
}

impl Log {
    /// The engine log and DLL receipt can arrive in either order. Keep the
    /// validated receipt in memory rather than reopening it on process exit.
    pub(crate) fn expect_player(
        &mut self,
        report: PathBuf,
        image: (Option<u32>, String),
        session: &str,
        selected: &[(String, String)],
        profile_id: &str,
        last_run: PathBuf,
    ) {
        self.player = Some(PlayerReceipt {
            report,
            image,
            session: session.to_owned(),
            selected: selected.to_vec(),
            profile_id: profile_id.into(),
            last_run,
            confirmed: None,
        });
    }

    #[cfg(test)]
    pub(crate) fn take_ready(&mut self) -> Option<Ready> {
        self.player.take()?.confirmed
    }

    fn poll_player(&mut self, pid: u32, launch: &str, renderer: &str) -> io::Result<bool> {
        let Some(player) = &mut self.player else {
            return Ok(true);
        };
        if player.confirmed.is_some() {
            return Ok(true);
        }
        // The host publishes by rename. A missing file is pending, while an
        // invalid published report cannot become proof of this launch.
        use std::os::windows::fs::OpenOptionsExt;
        use windows_sys::Win32::Storage::FileSystem::FILE_FLAG_OPEN_REPARSE_POINT;
        // The completed document can become visible before the publisher
        // releases its staging handle. Its contents are final at rename.
        let input = match File::options()
            .read(true)
            .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT)
            .open(&player.report)
        {
            Ok(file) => file,
            Err(e) if e.kind() == io::ErrorKind::NotFound => {
                return Ok(false);
            }
            Err(e) => return Err(e),
        };
        crate::validate_private_handle(&input, &player.report)?;
        if input.metadata()?.len() > 4 << 20 {
            return Err(io::Error::other("Oversized GateKit readiness report"));
        }
        let ready: Ready = serde_json::from_reader(io::BufReader::new(input))?;
        // Never attribute a foreign report to this profile. A rejection from
        // this host is useful to the user even when startup cannot proceed.
        if ready.pid != pid || ready.session != player.session {
            return Err(io::Error::other(
                "GateKit reported a different process or session.",
            ));
        }
        let result = ready.verify(pid, &player.session, &player.selected);
        let record = crate::profiles::Activation::new(
            ready,
            &player.image,
            launch,
            renderer,
            &player.profile_id,
            &player.selected,
            result.as_ref().err(),
        )?;
        let state = player
            .last_run
            .parent()
            .ok_or_else(|| io::Error::other("Missing Player state directory"))?;
        crate::profile::resolve(state)?;
        crate::profiles::write_json(&player.last_run, &record)?;
        result?;
        player.confirmed = Some(record.ready);
        Ok(true)
    }

    fn fail_launch(&mut self, request: &Request, message: String) {
        if self.failure.is_none() {
            if let Err(e) = request.reply(Reply::Error {
                error: message.clone(),
            }) {
                eprintln!("Cannot report launch failure: {e}");
            }
            self.failure = Some(message);
        }
    }

    pub(crate) fn launch_result(&mut self) -> io::Result<()> {
        match self.failure.take() {
            Some(error) => Err(io::Error::other(error)),
            None => Ok(()),
        }
    }

    pub fn reached(&mut self, opts: &Options) -> io::Result<bool> {
        self.poll()?;
        Ok(self.progress.ready(opts))
    }

    pub fn before(root: &Path) -> io::Result<Self> {
        let bin = root.join("Game/bin");
        let existing = fs::read_dir(&bin)?
            .map(|e| e.map(|v| v.file_name()))
            .collect::<io::Result<_>>()?;
        Ok(Self {
            network: serde_json::Value::Null,
            bin,
            existing,
            file: None,
            pending: vec![],
            progress: Progress::default(),
            player: None,
            failure: None,
            evidence: Default::default(),
        })
    }

    pub(crate) fn append_log_paths(&mut self, record: &mut String) -> io::Result<()> {
        for item in fs::read_dir(&self.bin)? {
            let entry = item?;
            let name = entry.file_name();
            if self.existing.contains(&name) || !entry.file_type()?.is_file() {
                continue;
            }
            let Some(name) = name.to_str() else { continue };
            if crate::incidents::is_game_dump(name) {
                self.evidence.dumps.push(entry.path());
            }
            if let Some(kind) = ["network", "gold"]
                .into_iter()
                .find(|k| crate::profiles::engine_log(k, name))
            {
                record.push_str(&format!("{kind}_log={name}\n"));
            }
        }
        Ok(())
    }
    fn poll(&mut self) -> io::Result<()> {
        if self.file.is_none() {
            for item in fs::read_dir(&self.bin)? {
                let entry = item?;
                let name = entry.file_name();
                if !self.existing.contains(&name)
                    && name
                        .to_str()
                        .is_some_and(|s| s.starts_with("network.") && s.ends_with(".log"))
                    && crate::checked(&entry.path())?.is_file()
                {
                    self.file = Some(File::open(entry.path())?);
                    break;
                }
            }
        }
        if let Some(file) = self.file.as_mut() {
            // One notification may cover several writes. Process this snapshot
            // in bounded chunks, leaving subsequent writes for their own wake.
            let mut remaining = file
                .metadata()?
                .len()
                .saturating_sub(file.stream_position()?);
            while remaining > 0 {
                let read = file
                    .take(remaining.min(256 * 1024))
                    .read_to_end(&mut self.pending)?;
                if read == 0 {
                    return Err(io::Error::other("Network log changed during read"));
                }
                remaining -= read as u64;
                if let Some(pos) = self.pending.iter().rposition(|b| *b == b'\n') {
                    for line in String::from_utf8_lossy(&self.pending[..=pos]).lines() {
                        self.progress.line(line);
                    }
                    self.pending.drain(..=pos);
                }
                if self.pending.len() > 64 * 1024 {
                    self.pending.clear()
                }
            }
        }
        Ok(())
    }
}

pub(crate) fn close_check(child: &mut Child) -> io::Result<()> {
    request_close(child, None)
}

fn request_close(child: &mut Child, expected: Option<HWND>) -> io::Result<()> {
    // Only the BG3 window on this worker's desktop. Successful posting does
    // not imply termination; the owning launcher still waits for the child.
    let pid = child.id();
    crate::with_window(pid, |hwnd, _, _| {
        let mut owner = 0;
        if expected.is_some_and(|target| target != hwnd)
            || child.try_wait()?.is_some()
            || unsafe { GetWindowThreadProcessId(hwnd, &mut owner) } == 0
            || owner != pid
        {
            return Err(io::Error::other(format!(
                "BG3 window for PID {pid} changed before WM_CLOSE"
            )));
        }
        if unsafe { PostMessageW(hwnd, WM_CLOSE, 0, 0) } == 0 {
            return Err(io::Error::other(format!(
                "Failed to post WM_CLOSE to PID {pid}: {}",
                io::Error::last_os_error()
            )));
        }
        Ok(())
    })
}

pub(crate) fn watch(
    root: &Path,
    id: &str,
    child: &mut Child,
    request: &Request,
    log: &mut Log,
) -> io::Result<ExitStatus> {
    let audio = Audio::init()
        .map_err(|e| eprintln!("Audio unavailable: {e}"))
        .ok();
    watch_session(root, id, child, request, log, audio)
}

pub(super) fn watch_session(
    root: &Path,
    id: &str,
    child: &mut Child,
    request: &Request,
    log: &mut Log,
    audio: Option<Audio>,
) -> io::Result<ExitStatus> {
    let session = root.join("Sessions").join(id);
    let opts = &request.opts;
    let logs = Directory::watch(&log.bin, true)?;
    let commands = Directory::watch(&root.join("Sessions"), false)?;
    let mut receipts = log
        .player
        .as_ref()
        .and_then(|p| p.report.parent())
        .map(|path| Directory::watch(path, false))
        .transpose()?;
    let mut confirmed = log.player.is_none();
    let mut first = true;
    let mut window = crate::session_window::Controller::new(
        child.id(),
        &opts.profile_name,
        opts.backend(),
        opts.icon.as_deref(),
        opts.hidden && !opts.inactive,
    );
    let observer = Observer::start(root, id, child.id())
        .inspect_err(|e| {
            eprintln!("Crash preview unavailable: {e}");
            log.evidence.preview.error = Some(e.to_string());
        })
        .ok();
    let start = Instant::now();
    let mut ready = false;
    let deadline = start + Duration::from_secs(opts.timeout);
    let stop = session.with_extension("stop");
    let mut next_service = start;
    let mut found_audio = false;
    let mut fault = log.player.as_ref().and_then(|p| {
        Some(crate::incidents::Notice::new(
            p.report.parent()?,
            &p.session,
        ))
    });
    let mut check_fault = true;
    loop {
        if let Some(exit) = child.try_wait()? {
            log.evidence.observed_exit();
            if let Some(observer) = observer {
                log.evidence.preview = observer.finish();
            }
            if let Err(e) = log.poll() {
                eprintln!("Cannot read the final game state: {e}");
            }
            log.evidence.phase.clone_from(&log.progress.phase);
            if !ready && log.failure.is_none() {
                let error = format!(
                    "Game exited before reaching its destination ({exit}, session {id}). See {}",
                    root.join("Incidents").display()
                );
                log.fail_launch(request, error);
            }
            return Ok(exit);
        }
        if let Some(notice) = &mut fault
            && (std::mem::take(&mut check_fault) || notice.pending())
        {
            match notice.collect(
                child.as_raw_handle(),
                &session.with_extension("dmp"),
                &mut log.evidence,
                observer.as_ref(),
            ) {
                Ok(()) => fault = None,
                Err(e) if e.kind() == io::ErrorKind::NotFound => {}
                // Creation can signal before the faulting thread finishes
                // writing. Retry even if the close notification is coalesced.
                Err(e) if e.raw_os_error() == Some(32) => check_fault = true,
                Err(e) => {
                    eprintln!("Cannot capture renderer minidump: {e}");
                    log.evidence.dump_error = Some(e.to_string());
                    fault = None;
                }
            }
        }
        window.update();
        let initial = std::mem::take(&mut first);
        let check_commands = commands.changed()? || initial;
        if !ready
            && log.failure.is_none()
            && let Err(error) = request.check_cancelled()
        {
            if let Err(e) = request_close(child, None) {
                eprintln!("Cancellation could not close the game: {e}");
            }
            log.fail_launch(request, error.to_string());
        }
        if check_commands && stop.try_exists()? {
            // An unresponsive renderer or an unsaved-game prompt is left
            // untouched. Only the caller times out, never the owning job.
            if let Err(e) = request_close(child, None) {
                eprintln!("Close request failed: {e}");
            } else {
                let _ = File::create_new(session.with_extension("stopping"));
            }
            if let Err(e) = fs::remove_file(&stop) {
                eprintln!("Cannot acknowledge close request: {e}");
            }
        }
        let service = Instant::now() >= next_service;
        if service {
            if let Some(audio) = &audio
                && let Ok(found) = audio.apply(child.id(), !opts.sound)
            {
                found_audio = found;
            }
            next_service = Instant::now() + super::audio::interval(request.replied.get());
        }
        let timeout = Instant::now() >= deadline;
        // Cached writes may reach an open network log without a directory
        // notification until its writer closes. At an existing service wake,
        // read only the new bytes from this launch's open file. Readiness
        // always requires complete engine transitions and the matching receipt.
        if (logs.changed()? || initial || (service && log.file.is_some()))
            && let Err(e) = log.poll()
        {
            eprintln!("Cannot read the game state: {e}");
        }
        if std::mem::take(&mut log.progress.saved) {
            log.progress.save_cycle = Cycle::default();
            if let Err(e) = notify_save(&session) {
                eprintln!("Cannot report the completed save: {e}");
            }
        }
        if log.evidence.phase != log.progress.phase {
            log.evidence.phase.clone_from(&log.progress.phase);
            log.evidence.snapshot(child.id());
        }
        if !ready && log.failure.is_none() {
            if let Some(expected) = &opts.save {
                if log.progress.saw_menu {
                    log.fail_launch(request, "BG3 entered the main menu during direct save startup. Check the save and its required mods.".into());
                    continue;
                }
                if let Some(actual) = &log.progress.save
                    && actual != expected
                {
                    let error = format!("BG3 requested {actual} instead of {expected}.");
                    log.fail_launch(request, error);
                    continue;
                }
            }
            if let Some(changes) = &receipts
                && (changes.changed()? || initial)
            {
                match log.poll_player(child.id(), id, opts.backend()) {
                    Ok(value) => confirmed = value,
                    Err(e) => {
                        log.fail_launch(request, format!("GateKit readiness failed: {e}"));
                        continue;
                    }
                }
            }
            // World entry does not establish that the loading overlay has
            // faded from a particular camera or captured frame.
            if log.progress.ready(opts) && confirmed && !timeout {
                if child.try_wait()?.is_some() {
                    continue;
                }
                if let Err(e) = File::create_new(session.with_extension("ready")) {
                    log.fail_launch(request, format!("Cannot publish readiness: {e}"));
                    continue;
                }
                let state = if opts.menu() { "menu" } else { "running" };
                let player = log.player.as_ref().and_then(|p| p.confirmed.as_ref());
                let info = super::Session {
                    network: log.network.clone(),
                    startup_path: opts.startup_path().into(),
                    intro_skipped: player.is_some() && !opts.intro,
                    session: id.to_owned(),
                    pid: child.id(),
                    renderer: opts.backend().to_owned(),
                    state: state.to_owned(),
                    hidden: opts.inactive || opts.hidden,
                    muted: found_audio.then_some(!opts.sound),
                    save: log.progress.save.clone(),
                    level: log.progress.loaded.clone(),
                    loaded: player.map(|r| r.loaded.clone()).unwrap_or_default(),
                    errors: player.map(|r| r.errors.clone()).unwrap_or_default(),
                };
                match request.reply(Reply::Ready(Box::new(info))) {
                    Ok(()) => ready = true,
                    Err(e) => log.fail_launch(request, format!("Cannot report readiness: {e}")),
                }
            } else if timeout {
                log.evidence.observed_timeout();
                if let Err(e) = File::create_new(session.with_extension("timeout")) {
                    eprintln!("Cannot publish timeout marker: {e}");
                }
                let expected = if confirmed {
                    "the requested destination"
                } else if opts.vanilla {
                    "GateKitMedia.dll readiness"
                } else {
                    "GateKit.dll readiness"
                };
                let dialog =
                    if crate::session_window::dialogs(child.id()).is_ok_and(|d| !d.is_empty()) {
                        " A native game dialog is open. Use Show game to inspect it."
                    } else {
                        ""
                    };
                let error = format!(
                    "Timed out waiting for {expected}.{dialog} Client state: {}. Session {id} is still open for inspection. See {}.",
                    if log.progress.phase.is_empty() {
                        "unknown"
                    } else {
                        &log.progress.phase
                    },
                    root.join("Incidents")
                        .join(format!("{id}-timeout/report.txt"))
                        .display()
                );
                log.fail_launch(request, error);
                if let Some(observer) = &observer {
                    log.evidence.preview = observer.snapshot();
                }
                if let Err(e) = log.evidence.timeout(root, id) {
                    eprintln!("Cannot publish timeout report: {e}");
                }
            }
        }
        let starting = !ready && log.failure.is_none();
        if confirmed || !starting {
            receipts = None;
        }
        let mut handles = [child.as_raw_handle(); 6];
        handles[1] = commands.handle();
        handles[2] = logs.handle();
        let mut count = 3;
        for handle in [
            fault.as_ref().and_then(|n| n.handle()),
            request.cancel_event(),
            receipts.as_ref().map(Directory::handle),
        ]
        .into_iter()
        .flatten()
        {
            handles[count] = handle;
            count += 1;
        }
        let next = if starting {
            deadline.min(next_service)
        } else {
            next_service
        };
        window.wait(&handles[..count], next)?;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn readback_thread_uses_the_same_inactive_desktop() -> io::Result<()> {
        use std::ptr::{null, null_mut};
        use windows::Win32::System::WinRT::{RO_INIT_MULTITHREADED, RoInitialize, RoUninitialize};
        let desk = crate::inactive::Desktop::create()?;
        let name = desk.name().to_owned();
        desk.on_thread(move || {
            read_on_desktop(true, move || {
                crate::inactive::Desktop::verify_thread(&name)?;
                // Auto may initialize WinRT and create a message-only window.
                // Check both rights on the actual readback thread without
                // touching the active desktop or requiring a capture device.
                unsafe {
                    RoInitialize(RO_INIT_MULTITHREADED)?;
                    let window = CreateWindowExW(
                        0,
                        windows_sys::core::w!("STATIC"),
                        null(),
                        0,
                        0,
                        0,
                        1,
                        1,
                        HWND_MESSAGE,
                        null_mut(),
                        null_mut(),
                        null(),
                    );
                    let result = if window.is_null() || DestroyWindow(window) == 0 {
                        Err(io::Error::last_os_error())
                    } else {
                        Ok(())
                    };
                    RoUninitialize();
                    result
                }
            })
        })?;
        desk.verify()
    }

    #[test]
    fn preview_preserves_sdr_pixels_and_per_frame_color_evidence() -> io::Result<()> {
        for color in [
            json!({"source":"FP16","curve":"test curve","output":"sRGB"}),
            json!({"source":"PrintWindow BGRX8","fallback":"capture unavailable","clipping_possible":true}),
        ] {
            let mut bmp = crate::bitmap(2, 2)?;
            bmp[54..].as_chunks_mut::<4>().0.fill([48, 32, 16, 0]);
            let frame = crate::Frame {
                width: 2,
                height: 2,
                title: String::new(),
                bmp,
                color: color.clone(),
            };
            let (png, metadata) = preview(frame, "check-dx11-world.png", "world")?;
            let reader = png::Decoder::new(io::Cursor::new(&png))
                .read_info()
                .map_err(io::Error::other)?;
            assert_eq!(
                reader.info().srgb,
                Some(png::SrgbRenderingIntent::Perceptual)
            );
            let image = image::load_from_memory(&png)
                .map_err(io::Error::other)?
                .into_rgb8();
            assert_eq!(image.dimensions(), (2, 2));
            assert_eq!(image.get_pixel(0, 0).0, [16, 32, 48]);
            assert_eq!(metadata["file"], "check-dx11-world.png");
            assert_eq!(metadata["color"], color);
            assert_eq!(metadata["bytes"], png.len());
        }
        Ok(())
    }

    #[test]
    fn close_posts_only_to_the_verified_window_on_the_test_desktop() -> io::Result<()> {
        use std::{
            os::windows::io::{FromRawHandle, OwnedHandle},
            ptr::{null, null_mut},
        };
        use windows_sys::Win32::System::Threading::{OpenProcess, PROCESS_SYNCHRONIZE};
        crate::session_window::sdl::on_desktop(|class| {
            // Only this test process can match, on a newly created inactive
            // desktop. The window is destroyed by its thread on exit.
            let pid = std::process::id();
            let handle = unsafe { OpenProcess(PROCESS_SYNCHRONIZE, 0, pid) };
            if handle.is_null() {
                return Err(io::Error::last_os_error());
            }
            let mut child = Child::Private {
                pid,
                process: unsafe { OwnedHandle::from_raw_handle(handle) },
            };
            assert!(request_close(&mut child, None).is_err());
            let window = unsafe {
                CreateWindowExW(
                    WS_EX_NOACTIVATE | WS_EX_TOOLWINDOW,
                    class.lpszClassName,
                    windows_sys::core::w!("Baldur test window"),
                    WS_POPUP | WS_VISIBLE,
                    0,
                    0,
                    32,
                    32,
                    null_mut(),
                    null_mut(),
                    class.hInstance,
                    null(),
                )
            };
            if window.is_null() {
                return Err(io::Error::last_os_error());
            }
            let posted = || unsafe {
                PeekMessageW(&mut MSG::default(), window, WM_CLOSE, WM_CLOSE, PM_REMOVE) != 0
            };
            assert!(request_close(&mut child, Some(null_mut())).is_err());
            assert!(!posted());
            request_close(&mut child, Some(window))?;
            assert!(posted() && !posted());
            unsafe { DestroyWindow(window) };
            Ok(())
        })
    }

    #[test]
    fn network_evidence_distinguishes_requests_and_local_connection() {
        let mut progress = Progress::default();
        progress.line("net::AbstractPeer::BindSocket]: Binding socket to port 23253 ... ");
        progress.line("esv::GameStateQueued: Running");
        progress.line("ecl::GameStateQueued: Idle");
        assert_eq!(progress.network.requested_port, Some(23253));
        assert!(progress.network.server_phase.is_none());
        assert!(!progress.network.client_idle_after_start);
        assert!(!progress.network.local_connection_accepted);
        progress.line("CLIENT STATE SWAP - from: StartServer, to: Idle");
        progress.line("Connecting to local server ... SUCCESS [MTU: 0]");
        progress.line("SERVER STATE SWAP - from: Sync, to: Running");
        assert!(
            progress.network.local_connection_accepted && progress.network.client_idle_after_start
        );
        assert_eq!(progress.network.server_phase.as_deref(), Some("Running"));
        assert_eq!(progress.phase, "Idle");
        progress.line("Binding socket to port 23254 ... ");
        assert_eq!(progress.network.requested_port, Some(23254));
        assert!(!progress.network.local_connection_accepted);
    }

    #[test]
    fn coalesced_log_consumes_all_available_chunks_with_an_open_writer() -> io::Result<()> {
        use std::io::Write;
        let root =
            std::env::temp_dir().join(format!("gatekit-append-{}", crate::profile::unique()?));
        let bin = root.join("Game/bin");
        fs::create_dir_all(&bin)?;
        let mut log = Log::before(&root)?;
        let mut file = File::create_new(bin.join("network.fresh.log"))?;
        writeln!(file, "CLIENT STATE SWAP - from: Unknown, to: InitMenu")?;
        log.poll()?;
        assert!(!log.progress.ready(&Options::default()));
        file.write_all(&vec![b'\n'; 260 * 1024])?;
        writeln!(file, "CLIENT STATE SWAP - from: LoadMenu, to: Menu")?;
        log.poll()?;
        assert!(log.progress.ready(&Options::default()));
        drop(file);
        drop(log);
        fs::remove_dir_all(root)
    }

    #[test]
    fn ignores_stale_logs_and_partial_or_wrong_loads() -> io::Result<()> {
        let root = std::env::temp_dir().join(format!("gatekit-log-{}", crate::profile::unique()?));
        let bin = root.join("Game/bin");
        fs::create_dir_all(&bin)?;
        let running = "CLIENT STATE SWAP - from: PrepareRunning, to: Running\n";
        let slot = "Astarion Ω-123__QuickSave 0";
        let opts = Options {
            save: Some(slot.into()),
            ..Options::default()
        };
        let request = format!("ServerLoadProtocol: Load savegame request: {slot}\n");
        fs::write(bin.join("network.old.log"), format!("{request}{running}"))?;
        let mut log = Log::before(&root)?;
        log.poll()?;
        assert!(!log.progress.ready(&opts));
        use std::io::Write;
        let mut fresh = File::create_new(bin.join("network.fresh.log"))?;
        write!(
            fresh,
            "ServerLoadProtocol: Load savegame request: Other\n{running}"
        )?;
        log.poll()?;
        assert!(!log.progress.ready(&opts));
        write!(
            fresh,
            "CLIENT STATE SWAP - from: Running, to: Menu\n{request}{}",
            running.trim()
        )?;
        log.poll()?;
        assert!(log.progress.ready(&Options::default()));
        assert!(!log.progress.ready(&opts));
        writeln!(fresh)?;
        log.poll()?;
        assert!(!log.progress.ready(&opts));
        let mut direct = Progress::default();
        direct.line("CLIENT STATE SWAP - from: Unknown, to: InitMenu");
        direct.line(&request);
        direct.line(running);
        assert!(!direct.ready(&opts));
        direct.line("ServerLoadProtocol: Received level loaded (TUT_Avernus_C) from 1");
        assert!(!direct.ready(&opts));
        direct.line("SERVER STATE SWAP - from: Sync, to: Running");
        assert!(direct.ready(&opts));
        direct.line(&request);
        direct.line("ServerLoadProtocol: Received level loaded (TUT_Avernus_C) from 1");
        assert!(!direct.ready(&opts));
        direct.line("SERVER STATE SWAP - from: Sync, to: Running");
        assert!(!direct.ready(&opts));
        direct.line(running);
        assert!(direct.ready(&opts));
        direct.line("CLIENT STATE SWAP - from: LoadModule, to: LoadMenu");
        direct.line(running);
        assert!(!direct.ready(&opts));
        drop(log);
        drop(fresh);
        fs::remove_dir_all(root)
    }

    #[test]
    fn a_level_needs_an_exact_request_and_a_running_client() {
        let opts = Options {
            level: Some("GustavX:Basic_Level_A".into()),
            ..Options::default()
        };
        let mut progress = Progress::default();
        progress.line("ServerLoadProtocol: Load mod and level request: GustavX, Basic_Level_A");
        progress.line("ServerLoadProtocol: Received level loaded (Basic_Level_A) from 1");
        progress.line("SERVER STATE SWAP - from: LoadLevel, to: Running");
        assert!(!progress.ready(&opts));
        progress.line("CLIENT STATE SWAP - from: PrepareRunning, to: Running");
        assert!(progress.ready(&opts));
    }
}
