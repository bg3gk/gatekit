use crate::{inactive::Renderer, launch::Log};
use std::fs::{self, File};
use std::io::{self, Read, Write};
use std::os::windows::fs::{MetadataExt, OpenOptionsExt};
use std::os::windows::io::AsRawHandle;
use std::path::{Path, PathBuf};
use std::process::{self, ExitStatus};
use std::time::{SystemTime, UNIX_EPOCH};
use windows_sys::Win32::Storage::FileSystem::{
    BY_HANDLE_FILE_INFORMATION, FILE_ATTRIBUTE_REPARSE_POINT, FILE_FLAG_BACKUP_SEMANTICS,
    FILE_FLAG_OPEN_REPARSE_POINT, FILE_SHARE_READ, GetFileInformationByHandle,
};

/// A copied executable can have the same name and hash, but cannot stand in
/// for the pinned image that started this session.
pub(crate) fn image_identity(path: &Path) -> io::Result<String> {
    let image = crate::profile_shot::pin(path, false)?;
    let mut info = BY_HANDLE_FILE_INFORMATION::default();
    // The owned file handle and fixed-size output live through the query.
    if unsafe { GetFileInformationByHandle(image.as_raw_handle(), &mut info) } == 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(format!(
        "{:08x}-{:08x}{:08x}",
        info.dwVolumeSerialNumber, info.nFileIndexHigh, info.nFileIndexLow
    ))
}

fn time_ns() -> io::Result<u128> {
    Ok(SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_err(io::Error::other)?
        .as_nanos())
}

fn hold_directory(path: &Path) -> io::Result<File> {
    let file = File::options()
        .read(true)
        .share_mode(FILE_SHARE_READ)
        .custom_flags(FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT)
        .open(path)?;
    let meta = file.metadata()?;
    if !meta.is_dir() || meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0 {
        return Err(io::Error::other(format!(
            "Unsafe session directory: {}",
            path.display()
        )));
    }
    Ok(file)
}

const COMPLETE: &str = "record_complete=true\n";

/// A completed record must describe the process we waited for. The writer
/// can observe a fault or a dump even when the renderer returns zero.
fn matches_exit(record: &str, game: &str, status: ExitStatus) -> bool {
    let Some(tail) = game
        .strip_suffix(COMPLETE)
        .and_then(|prefix| record.strip_prefix(prefix))
        .and_then(|tail| tail.strip_suffix(COMPLETE))
    else {
        return false;
    };
    let mut fields = tail.lines().rev();
    let Some(kind) = fields.next().and_then(|line| line.strip_prefix("kind=")) else {
        return false;
    };
    if kind != "crash" && kind != crate::incidents::Evidence::default().outcome(status) {
        return false;
    }
    let code = fields
        .next()
        .and_then(|line| line.strip_prefix("exit_code="))
        .and_then(|value| value.parse::<i32>().ok());
    code.is_some()
        && code == status.code()
        && fields
            .next()
            .and_then(|line| line.strip_prefix("ended_unix_ns="))
            .is_some_and(|value| value.parse::<u128>().is_ok())
        && fields.all(|line| {
            line == "recovered=true"
                || line.starts_with("gold_log=")
                || line.starts_with("network_log=")
        })
}

pub(crate) fn verify_exit(path: &Path, game: &str, status: ExitStatus) -> io::Result<()> {
    let file = crate::profile_shot::pin(path, false)?;
    crate::validate_private_handle(&file, path)?;
    let mut record = String::new();
    file.take(16385).read_to_string(&mut record)?;
    if record.len() > 16384 || !matches_exit(&record, game, status) {
        return Err(io::Error::other(
            "Incomplete or mismatched renderer exit record",
        ));
    }
    Ok(())
}

/// Open an exclusive new file so a peer never observes an in-progress write.
/// After an interrupted write, readers ignore documents missing the final line.
fn publish(path: &Path, text: &str) -> io::Result<()> {
    let mut record = File::options()
        .create_new(true)
        .write(true)
        .share_mode(0)
        .open(path)?;
    record.write_all(text.as_bytes())?;
    record.write_all(COMPLETE.as_bytes())?;
    // Automatic NTFS write times can lag the process FILETIME by a clock
    // tick. Timestamp the complete record before releasing the exclusive
    // handle so capture can enforce the exact process admission interval.
    record.set_modified(SystemTime::now())?;
    record.sync_all()
}

fn finished(path: &Path, id: &str) -> io::Result<bool> {
    let meta = match super::checked(path) {
        Ok(meta) => meta,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(false),
        Err(e) => return Err(e),
    };
    if !meta.is_file() || meta.len() > 4096 {
        return Ok(false);
    }
    let data = fs::read(path)?;
    Ok(
        data.starts_with(format!("schema=gatekit.session\nsession={id}\n").as_bytes())
            && data.ends_with(COMPLETE.as_bytes()),
    )
}

pub struct Records {
    root: PathBuf,
    // Deny rename, deletion and reparse changes while publishing by path.
    _directories: [File; 3],
}

struct Session {
    id: String,
    path: PathBuf,
    context: String,
    cache: Option<LevelCache>,
}

// LevelCache names are decimal PIDs. Windows reuses them, and recovery
// can run long after the game exits. Keep the original handle's time bounds.
struct LevelCache {
    pid: u32,
    lifetime: std::ops::RangeInclusive<u64>,
}

impl LevelCache {
    fn closed(child: &Renderer) -> Option<Self> {
        use windows_sys::Win32::{Foundation::FILETIME, System::Threading::GetProcessTimes};
        let [mut created, mut exit, mut kernel, mut user] = [FILETIME::default(); 4];
        if unsafe {
            GetProcessTimes(
                child.as_raw_handle(),
                &mut created,
                &mut exit,
                &mut kernel,
                &mut user,
            )
        } == 0
        {
            return None;
        }
        let ticks = |t: FILETIME| u64::from(t.dwHighDateTime) << 32 | u64::from(t.dwLowDateTime);
        let lifetime = ticks(created)..=ticks(exit);
        (!lifetime.is_empty() && ticks(created) > 0).then_some(Self {
            pid: child.id(),
            lifetime,
        })
    }

    fn fresh(&self, meta: &fs::Metadata) -> bool {
        self.lifetime.contains(&meta.creation_time())
            && self.lifetime.contains(&meta.last_write_time())
    }
}

fn level_resource(file: &mut File) -> io::Result<bool> {
    // A version 7 resource needs the 64-byte LSOF header and a payload.
    if file.metadata()?.len() <= 64 {
        return Ok(false);
    }
    let mut prefix = [0; 8];
    file.read_exact(&mut prefix)?;
    Ok(&prefix == b"LSOF\x07\0\0\0")
}

fn retire_level_cache(view: &Path, owner: &LevelCache, graceful: bool) -> io::Result<()> {
    use windows_sys::Win32::{
        Foundation::ERROR_DIR_NOT_EMPTY,
        Storage::FileSystem::{
            DELETE, FILE_DISPOSITION_INFO, FILE_READ_ATTRIBUTES, FileDispositionInfo,
            SetFileInformationByHandle,
        },
    };
    if !crate::process_job::can_restore() {
        return Ok(());
    }
    let Some(container) = crate::appcontainer::Container::from_view(view)? else {
        return Ok(());
    };
    let cache = container.player().join("LevelCache");
    let _route = crate::player::hold_route(&cache)?;
    let folder = cache.join(owner.pid.to_string());
    let dir = match File::options()
        .access_mode(DELETE | FILE_READ_ATTRIBUTES)
        .share_mode(FILE_SHARE_READ)
        .custom_flags(FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT)
        .open(&folder)
    {
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(()),
        result => result?,
    };
    let meta = dir.metadata()?;
    if !meta.is_dir()
        || meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0
        || !owner.fresh(&meta)
    {
        return Ok(());
    }
    if graceful {
        for item in fs::read_dir(&folder)? {
            let path = item?.path();
            if path
                .extension()
                .is_some_and(|ext| ext.eq_ignore_ascii_case("lsf"))
                && let Some(mut file) = crate::profiles::closed_artifact(&path)
                && owner.fresh(&file.metadata()?)
                && level_resource(&mut file)?
            {
                crate::profiles::remove_artifact(file)?;
            }
        }
    }
    // The kernel only removes the pinned directory if nothing else remains.
    let info = FILE_DISPOSITION_INFO { DeleteFile: true };
    if unsafe {
        SetFileInformationByHandle(
            dir.as_raw_handle(),
            FileDispositionInfo,
            (&raw const info).cast(),
            size_of_val(&info) as u32,
        )
    } == 0
    {
        let error = io::Error::last_os_error();
        if error.raw_os_error() != Some(ERROR_DIR_NOT_EMPTY as i32) {
            return Err(error);
        }
    }
    Ok(())
}

impl Session {
    fn new(root: &Path, image: &Path, renderer: &str, build: &str) -> io::Result<Self> {
        let stamp = time_ns()?;
        let pid = process::id();
        let created = crate::launch::creation_time(unsafe {
            windows_sys::Win32::System::Threading::GetCurrentProcess()
        })?;
        let id = format!("gatekit-run-{stamp}-{pid}");
        let path = root.join("Sessions").join(&id);
        let mut context = format!(
            "schema=gatekit.session\nsession={id}\nrenderer={renderer}\nexecutable_sha256={build}\nlauncher_pid={pid}\nlauncher_creation_filetime={created}\nstarted_unix_ns={stamp}\n"
        );
        if let Some((keeper, time)) = crate::process_job::keeper() {
            context.push_str(&format!(
                "keeper_pid={keeper}\nkeeper_creation_filetime={time}\n"
            ));
        }
        context.push_str(&format!(
            "workspace_sha256={}\ninstallation_sha256={}\nimage_identity={}\n",
            crate::digest(&root.join("workspace.id"))?,
            crate::digest(&root.join("shared-install.txt"))?,
            image_identity(image)?,
        ));
        Ok(Self {
            id,
            path,
            context,
            cache: None,
        })
    }

    fn start(&self) -> io::Result<()> {
        publish(&self.path.with_extension("start"), &self.context)
    }

    fn spawned(&mut self, result: io::Result<Renderer>) -> io::Result<Renderer> {
        let child = match result {
            Ok(child) => child,
            Err(e) => {
                publish(
                    &self.path.with_extension("spawn-error"),
                    &format!(
                        "{}spawn_error={}\n",
                        self.context,
                        e.to_string().replace(['\n', '\r'], " ")
                    ),
                )?;
                return Err(e);
            }
        };
        let created = crate::launch::creation_time(child.as_raw_handle())?;
        self.context.push_str(&format!(
            "game_pid={}\nprocess_creation_filetime={created}\n",
            child.id()
        ));
        publish(&self.path.with_extension("game"), &self.context)?;
        Ok(child)
    }

    fn finish(
        self,
        root: &Path,
        status: ExitStatus,
        mut evidence: crate::incidents::Evidence,
    ) -> io::Result<()> {
        evidence.collect_dumps(&self.context);
        let outcome = evidence.outcome(status);
        let result = format!(
            "{}ended_unix_ns={}\nexit_code={}\nkind={outcome}\n",
            self.context,
            time_ns()?,
            status
                .code()
                .map(|code| code.to_string())
                .unwrap_or_else(|| "unknown".into())
        );
        let exit_publication = publish(&self.path.with_extension("exit"), &result);
        if exit_publication.is_ok()
            && let Some(cache) = &self.cache
            && let Err(e) = retire_level_cache(root, cache, outcome == "graceful")
        {
            eprintln!("Private level cache retained: {e}");
        }
        if outcome != "graceful" {
            evidence.publish(root, &self.id, &result, outcome)?;
        }
        exit_publication
    }
}

/// The caller holds the verified installation view and its profile lease
/// throughout the launch. Never account for logs in the original installation.
pub(crate) struct PlayerRun {
    records: Records,
    session: Session,
    pub(crate) log: Log,
}

impl PlayerRun {
    #[cfg(test)]
    fn before(view: &Path, exe: &Path, player: Option<&str>) -> io::Result<Self> {
        Self::start(view, exe, player, None, None, &Default::default())
    }
    pub(crate) fn start(
        view: &Path,
        exe: &Path,
        player: Option<&str>,
        desktop: Option<&crate::inactive::Desktop>,
        port: Option<u16>,
        options: &crate::launch::Options,
    ) -> io::Result<Self> {
        let game = view.join("Game");
        let name = exe.file_name().and_then(|s| s.to_str()).unwrap_or_default();
        let renderer = match name {
            "bg3.exe" => "vulkan",
            "bg3_dx11.exe" => "dx11",
            _ => return Err(io::Error::other("Unknown view renderer")),
        };
        if exe != game.join("bin").join(name) {
            return Err(io::Error::other("Renderer outside the installation view"));
        }
        // The launcher has already checked and pinned these images.
        let base = crate::installation::Base::read(&game)?;
        let records = Records::open(view)?;
        let mut session = Session::new(view, exe, renderer, &base.bin[name])?;
        if let Some(build) = base.build {
            session.context.push_str(&format!("game_build={build}\n"));
        }
        session.context.push_str(if options.menu() {
            "destination=menu\n"
        } else {
            "destination=running\n"
        });
        if options.gamepad {
            session
                .context
                .push_str("requested_initial_layout=gamepad\n");
        }
        if let Some(id) = player {
            if id.len() != 32 || !id.bytes().all(|b| b.is_ascii_hexdigit()) {
                return Err(io::Error::other("Invalid Player session ID"));
            }
            session.context.push_str(&format!("player_session={id}\n"));
        }
        if let Some(desk) = desktop {
            desk.verify()?;
            session.context.push_str(&format!(
                "desktop={}\ndesktop_input_at_launch=false\n",
                desk.full_name()
            ));
        }
        if let Some(port) = port {
            session
                .context
                .push_str(&format!("configured_port={port}\n"));
        }
        crate::profiles::prune(view, false)?;
        let mut log = Log::before(view)?;
        log.evidence.name.clone_from(&options.profile_name);
        log.evidence.settings = serde_json::to_value(options)?;
        session.start()?;
        Ok(Self {
            records,
            session,
            log,
        })
    }

    pub(crate) fn describe(
        &mut self,
        network: serde_json::Value,
        name: &str,
        icon: Option<&Path>,
        mods: serde_json::Value,
        command: &process::Command,
    ) {
        self.session
            .context
            .push_str(&format!("network={network}\n"));
        self.log.network = network;
        let evidence = &mut self.log.evidence;
        evidence.name = name.to_owned();
        evidence.settings["icon"] = serde_json::json!(icon);
        evidence.mods = mods;
        evidence.arguments = command
            .get_args()
            .map(|arg| arg.to_string_lossy().into_owned())
            .collect();
    }

    pub(crate) fn spawned(&mut self, result: io::Result<Renderer>) -> io::Result<Renderer> {
        let failed = result.is_err();
        let child = self.session.spawned(result);
        if failed {
            crate::profiles::prune(&self.records.root, false)?;
        }
        child
    }

    pub(crate) fn watch(
        &mut self,
        child: &mut Renderer,
        opts: &crate::launch::Options,
        worker: Option<&crate::launch::Request>,
    ) -> io::Result<ExitStatus> {
        let local;
        let request = if let Some(request) = worker {
            request
        } else {
            local = crate::launch::Request::local(opts)?;
            &local
        };
        let result = crate::launch::watch(
            &self.records.root,
            &self.session.id,
            child,
            request,
            &mut self.log,
        );
        if result.is_ok() {
            self.session.cache = LevelCache::closed(child);
        }
        self.log.launch_result()?;
        result
    }

    pub(crate) fn finish(mut self, status: ExitStatus) -> io::Result<()> {
        if let Err(e) = self.log.append_log_paths(&mut self.session.context) {
            eprintln!("Cannot enumerate the session's game logs: {e}");
        }
        let evidence = std::mem::take(&mut self.log.evidence);
        drop(self.log);
        self.session.finish(&self.records.root, status, evidence)?;
        crate::profiles::prune(&self.records.root, false)?;
        Ok(())
    }
}

impl Records {
    /// The caller holds the recovered profile lock and observed this exact
    /// renderer's exit through its original, verified process handle.
    pub(crate) fn recover_exit(
        &self,
        id: &str,
        record: &str,
        child: &Renderer,
        status: ExitStatus,
    ) -> io::Result<()> {
        let path = self.root.join("Sessions").join(id);
        let game = path.with_extension("game");
        if !record.starts_with(&format!("schema=gatekit.session\nsession={id}\n"))
            || !record.ends_with(COMPLETE)
            || super::checked(&game)?.len() != record.len() as u64
            || fs::read_to_string(&game)? != record
        {
            return Err(io::Error::other(
                "Game receipt changed before exit recovery",
            ));
        }
        let session = Session {
            id: id.to_owned(),
            path,
            context: format!("{}recovered=true\n", record.trim_end_matches(COMPLETE)),
            cache: LevelCache::closed(child),
        };
        session.finish(&self.root, status, Default::default())
    }

    pub fn open(root: &Path) -> io::Result<Self> {
        let profile = hold_directory(root)?;
        let sessions = hold_directory(&root.join("Sessions"))?;
        let incidents_path = root.join("Incidents");
        match fs::create_dir(&incidents_path) {
            Err(e) if e.kind() != io::ErrorKind::AlreadyExists => return Err(e),
            _ => {}
        }
        let incidents = hold_directory(&incidents_path)?;
        Ok(Self {
            root: root.to_owned(),
            _directories: [profile, sessions, incidents],
        })
    }

    fn interrupted(&self) -> io::Result<Vec<PathBuf>> {
        let mut pending = Vec::new();
        for entry in fs::read_dir(self.root.join("Sessions"))? {
            let path = entry?.path();
            if path.extension().is_none_or(|s| s != "start")
                || !path
                    .file_stem()
                    .is_some_and(|s| s.to_string_lossy().starts_with("gatekit-run-"))
            {
                continue;
            }
            if !super::checked(&path)?.is_file() {
                return Err(io::Error::other("Invalid session start record"));
            }
            let id = path.file_stem().unwrap().to_string_lossy();
            if !finished(&path.with_extension("exit"), &id)?
                && !finished(&path.with_extension("spawn-error"), &id)?
            {
                pending.push(path);
            }
        }
        pending.sort();
        Ok(pending)
    }

    pub fn report_interrupted(&self) -> io::Result<()> {
        for path in self.interrupted()? {
            eprintln!(
                "Interrupted prior session (exit result unknown): {}",
                path.display()
            );
        }
        Ok(())
    }

    #[cfg(test)]
    pub(crate) fn run_fixture(
        &self,
        command: &mut process::Command,
        renderer: &str,
        request: Option<&crate::launch::Request>,
    ) -> io::Result<ExitStatus> {
        let mut session = Session::new(
            &self.root,
            Path::new(command.get_program()),
            renderer,
            "fixture",
        )?;
        let log = request.map(|_| Log::before(&self.root)).transpose()?;
        session.start()?;
        let mut child = session.spawned(command.spawn().map(Renderer::Ordinary))?;
        let status = if let Some((request, mut log)) = request.zip(log) {
            crate::launch::watch(&self.root, &session.id, &mut child, request, &mut log)?
        } else {
            child.wait()?
        };
        session.cache = LevelCache::closed(&child);
        session.finish(&self.root, status, Default::default())?;
        Ok(status)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::launch::TestDirectory;
    use std::{
        env,
        process::{Command, Stdio},
        time::Duration,
    };

    #[test]
    fn exit_matches_the_generation_and_observed_process_status() {
        use std::os::windows::process::ExitStatusExt;
        let game = "session=test\ngame_pid=27\nprocess_creation_filetime=134421408000000003\nrecord_complete=true\n";
        let prefix = game.strip_suffix(COMPLETE).unwrap();
        let record = format!(
            "{prefix}network_log=network.log\nended_unix_ns=1797666861888624000\nexit_code=0\nkind=graceful\n{COMPLETE}"
        );
        let success = ExitStatus::from_raw(0);
        let fault = ExitStatus::from_raw(0xc0000005);
        assert!(matches_exit(&record, game, success));
        let crashed = record.replace("graceful", "crash");
        assert!(matches_exit(&crashed, game, success));
        assert!(matches_exit(
            &crashed.replace("code=0", "code=-1073741819"),
            game,
            fault
        ));
        assert!(!matches_exit(&record, game, fault));
        for invalid in [
            record.replace("000003", "000004"),
            record.replace("pid=27", "pid=28"),
            record.replace("network_log=network.log", "exit_code=23"),
            record.replace("kind=graceful", "kind=forced"),
            record.replace(COMPLETE, ""),
        ] {
            assert!(!matches_exit(&invalid, game, success));
        }
    }

    fn fixture(root: &Path, role: &str) -> io::Result<Command> {
        let mut command = Command::new(env::current_exe()?);
        command
            .args(["--exact", "session_record::tests::session_fixture"])
            .env("GATEKIT_RECORD_FIXTURE", role)
            .env("GATEKIT_RECORD_ROOT", root)
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        Ok(command)
    }

    fn cached_level() -> [u8; 65] {
        let mut data = [0; 65];
        data[..8].copy_from_slice(b"LSOF\x07\0\0\0");
        data
    }

    #[test]
    fn session_fixture() -> io::Result<()> {
        let Ok(role) = env::var("GATEKIT_RECORD_FIXTURE") else {
            return Ok(());
        };
        match role.as_str() {
            "fail" => process::exit(23),
            "cache" => {
                let cache = PathBuf::from(env::var_os("GATEKIT_RECORD_ROOT").unwrap());
                let target = crate::profile::resolve(env::current_exe()?.parent().unwrap())?;
                assert!(cache.starts_with(target) && cache.ends_with("LevelCache"));
                let dir = cache.join(process::id().to_string());
                fs::create_dir(&dir)?;
                fs::write(dir.join("Custom Level Ω.LSF"), cached_level())?;
            }
            "wait" => {
                let root = PathBuf::from(env::var_os("GATEKIT_RECORD_ROOT").unwrap());
                TestDirectory::watch(&root, false)?.until(|| root.join("release").try_exists())?;
            }
            "controller" => {
                let root = PathBuf::from(env::var_os("GATEKIT_RECORD_ROOT").unwrap());
                super::super::process_job::bind_launcher(&root, &[])?;
                Records::open(&root)?.run_fixture(&mut fixture(&root, "wait")?, "dx11", None)?;
            }
            _ => unreachable!(),
        }
        Ok(())
    }

    fn private_fixture() -> io::Result<(PathBuf, PathBuf, PathBuf)> {
        let parent = crate::profile::resolve(env::current_exe()?.parent().unwrap())?;
        let root = parent.join(format!(
            "gatekit-session-test-{}",
            crate::profile::unique()?
        ));
        fs::create_dir(&root)?;
        let source = root.join("Source");
        fs::create_dir_all(source.join("bin"))?;
        fs::create_dir(source.join("Data"))?;
        fs::write(source.join("Data/Game.pak"), b"shared")?;
        for name in ["bg3.exe", "bg3_dx11.exe"] {
            fs::write(source.join("bin").join(name), name)?;
        }
        let workspace = root.join("Profile");
        crate::profile::create_workspace(&source, &workspace)?;
        let container = crate::appcontainer::Container::open(&workspace)?;
        container.create_directory(&container.base().join("GameView"), true)?;
        let view = container.base().join("GameView/Workspace");
        crate::installation::create(&source, &view, true)?;
        Ok((root, view, container.player().join("LevelCache")))
    }

    #[test]
    #[ignore = "read-only verification of retained LevelCache samples from BG3"]
    fn recorded_level_resources() -> io::Result<()> {
        let cache = PathBuf::from(env::var_os("GATEKIT_TEST_LEVEL_CACHE").unwrap());
        let mut checked = 0;
        for item in fs::read_dir(crate::profile::resolve(&cache)?)? {
            let dir = item?.path();
            if !crate::checked(&dir)?.is_dir() {
                continue;
            }
            for level in fs::read_dir(dir)? {
                let path = level?.path();
                if path
                    .extension()
                    .is_some_and(|ext| ext.eq_ignore_ascii_case("lsf"))
                {
                    let mut sample = crate::profile_shot::pin(&path, false)?;
                    assert!(level_resource(&mut sample)?, "{}", path.display());
                    checked += 1;
                }
            }
        }
        assert!(checked > 0);
        eprintln!("{checked} retained BG3 level resources matched");
        Ok(())
    }

    #[test]
    fn recovered_exit_retires_the_original_renderers_level_cache() -> io::Result<()> {
        let (root, view, cache) = private_fixture()?;
        let lock = crate::profile::lock(&view)?;
        let records = Records::open(&view)?;
        let mut session = Session::new(&view, &view.join("Game/bin/bg3.exe"), "vulkan", "fixture")?;
        session.start()?;
        let mut child =
            session.spawned(fixture(&cache, "cache")?.spawn().map(Renderer::Ordinary))?;
        let status = child.wait()?;
        let folder = cache.join(child.id().to_string());
        assert!(status.success() && folder.join("Custom Level Ω.LSF").is_file());
        let receipt = fs::read_to_string(session.path.with_extension("game"))?;
        records.recover_exit(&session.id, &receipt, &child, status)?;
        assert!(!folder.try_exists()?);
        drop((records, lock));
        assert_eq!(crate::profile::resolve(&root)?, root);
        crate::validate_tree(&root, false)?;
        fs::remove_dir_all(root)
    }

    #[test]
    fn private_level_cache_preserves_unknown_stale_busy_and_foreign_files() -> io::Result<()> {
        let (root, view, cache) = private_fixture()?;
        let current = cache.join("42");
        let other = cache.join("41");
        fs::create_dir(&current)?;
        fs::create_dir(&other)?;
        let born = fs::metadata(&current)?.creation_time();
        let owner = |time| LevelCache {
            pid: 42,
            lifetime: time..=u64::MAX,
        };
        retire_level_cache(&view, &owner(born + 1), true)?;
        assert!(current.is_dir());
        let level = current.join("Basic_Level_A.lsf");
        fs::write(&level, b"keep")?;
        retire_level_cache(&view, &owner(born), true)?;
        assert_eq!(fs::read(&level)?, b"keep");
        let data = cached_level();
        fs::write(&level, data)?;
        let alt = other.join("Basic_Level_A.lsf");
        fs::write(&alt, data)?;
        let held = File::open(&level)?;
        retire_level_cache(&view, &owner(born), true)?;
        assert!(level.exists());
        drop(held);
        retire_level_cache(&view, &owner(born), false)?;
        assert!(level.exists());
        let research = current.join("research.lsv");
        fs::write(&research, data)?;
        let changed = current.join("Custom.lsf");
        fs::write(&changed, [0; 65])?;
        let bad = current.join("SYS_CC_I.lsf");
        fs::write(&bad, &data[..data.len() - 1])?;
        let stale = current.join("TUT_Avernus_C.lsf");
        fs::write(&stale, data)?;
        File::options()
            .write(true)
            .open(&stale)?
            .set_modified(SystemTime::now() + Duration::from_secs(180))?;
        retire_level_cache(
            &view,
            &LevelCache {
                pid: 42,
                lifetime: born..=fs::metadata(&stale)?.last_write_time() - 1,
            },
            true,
        )?;
        assert!(!level.exists());
        assert!(bad.exists() && stale.exists() && research.exists() && alt.exists());
        assert!(changed.exists());
        fs::remove_file(&changed)?;
        fs::remove_file(&research)?;
        fs::write(&bad, data)?;
        retire_level_cache(&view, &owner(born), true)?;
        assert!(!current.try_exists()? && other.is_dir());
        assert_eq!(crate::profile::resolve(&root)?, root);
        crate::validate_tree(&root, false)?;
        fs::remove_dir_all(root)
    }

    #[test]
    fn player_view_limits_stock_failures_and_generated_logs_only() -> io::Result<()> {
        let (root, view, _) = private_fixture()?;
        crate::profiles::Retention {
            sessions: 1,
            mib: 1,
        }
        .set(&root.join("Profile"))?;
        let lock = crate::profile::lock(&view)?;
        let pins = crate::game_view::protect(&view)?;
        let bin = view.join("Game/bin");
        let vulkan = bin.join("bg3.exe");
        let dx11 = bin.join("bg3_dx11.exe");
        assert!(PlayerRun::before(&view, &root.join("Source/bin/bg3.exe"), None).is_err());
        let old = bin.join("network.2026-12-16T20-46-44-1.log");
        let foreign = bin.join("network.personal.log");
        fs::write(&old, b"keep")?;
        let pending = PlayerRun::before(&view, &vulkan, None)?;
        let interrupted = pending.session.path.with_extension("start");
        drop(pending);

        let options = crate::launch::Options {
            gamepad: true,
            ..Default::default()
        };
        let mut stock = PlayerRun::start(&view, &dx11, None, None, None, &options)?;
        let mut child = stock.spawned(fixture(&root, "fail")?.spawn().map(Renderer::Ordinary))?;
        let game = stock.session.path.with_extension("game");
        let report = fs::read_to_string(&game)?;
        assert!(
            report.contains("renderer=dx11\n")
                && report.contains("requested_initial_layout=gamepad\n")
                && report.contains(&format!("game_pid={}\n", child.id()))
        );
        let log = bin.join("network.2026-12-16T20-46-45-2.log");
        fs::write(&log, b"generated")?;
        fs::write(&foreign, b"keep")?;
        stock.finish(child.wait()?)?;
        let exit = fs::read_to_string(game.with_extension("exit"))?;
        assert!(exit.contains("exit_code=23\n") && exit.contains("network_log=network."));

        let token = "1234567890abcdef1234567890abcdef";
        let flushing = File::options().append(true).open(&log)?;
        let mut failed = PlayerRun::before(&view, &vulkan, Some(token))?;
        let error = failed.session.path.with_extension("spawn-error");
        assert!(failed.spawned(Err(io::Error::other("failed"))).is_err());
        assert!(fs::read_to_string(&error)?.contains(&format!("player_session={token}\n")));
        drop(failed);
        assert!(game.exists() && log.exists());
        drop(flushing);

        let mut player = PlayerRun::before(&view, &vulkan, Some(token))?;
        assert!(!log.exists() && !game.exists());
        assert_eq!(fs::read_dir(view.join("Incidents"))?.count(), 0);
        let mut child = player.spawned(fixture(&root, "fail")?.spawn().map(Renderer::Ordinary))?;
        let oversized = bin.join("gold.2026-12-16T20-46-46-3.log");
        File::create_new(&oversized)?.set_len(1 << 20)?;
        player.finish(child.wait()?)?;
        assert!(!oversized.exists() && !error.exists());
        assert!(interrupted.exists());
        assert_eq!(fs::read(old)?, b"keep");
        assert_eq!(fs::read(foreign)?, b"keep");
        drop(pins);
        drop(lock);
        crate::validate_tree(&root, false)?;
        fs::remove_dir_all(root)
    }

    #[test]
    fn published_timestamp_covers_the_observation() -> io::Result<()> {
        let root = env::temp_dir().join(format!("gatekit-record-clock-{}", time_ns()?));
        fs::create_dir(&root)?;
        let path = root.join("probe.game");
        for _ in 0..16 {
            let observed = SystemTime::now();
            publish(&path, "schema=gatekit.session\n")?;
            let written = fs::metadata(&path)?.modified()?;
            fs::remove_file(&path)?;
            assert!(written >= observed, "session record predates its contents");
        }
        fs::remove_dir(root)
    }

    #[test]
    fn abnormal_and_interrupted_sessions() -> io::Result<()> {
        let root = env::current_exe()?
            .parent()
            .unwrap()
            .join(format!("gatekit-session-test-{}", time_ns()?));
        fs::create_dir_all(&root)?;
        fs::create_dir(root.join("Sessions"))?;
        fs::write(root.join("workspace.id"), root.to_string_lossy().as_bytes())?;
        fs::write(root.join("shared-install.txt"), b"fixture")?;
        let records = Records::open(&root)?;
        let status = records.run_fixture(&mut fixture(&root, "fail")?, "vulkan", None)?;
        assert_eq!(status.code(), Some(23));
        let incident = fs::read_dir(root.join("Incidents"))?
            .next()
            .unwrap()?
            .path();
        let report =
            crate::incidents::read(&root, incident.file_name().unwrap().to_str().unwrap())?;
        assert_eq!(report["exit_code"], 23);
        assert_eq!(report["renderer"], "vulkan");
        assert_eq!(report["kind"], "abnormal_exit");
        assert!(report["pid"].is_number());
        assert_eq!(report["reason"], "before-first-frame");
        assert!(report["dump_reason"].is_string() && report["stack_reason"].is_string());
        let text = report["text"].as_str().unwrap();
        assert!(text.contains("unexpectedly"));
        assert!(records.interrupted()?.is_empty());
        assert!(publish(&incident.join("report.txt"), "replacement").is_err());
        assert_eq!(text, fs::read_to_string(incident.join("report.txt"))?);
        drop(records);
        let mut controller = fixture(&root, "controller")?.spawn()?;
        let sessions = root.join("Sessions");
        TestDirectory::watch(&sessions, false)?.until(|| {
            Ok(fs::read_dir(&sessions)?
                .filter_map(Result::ok)
                .filter(|f| f.path().extension().is_some_and(|s| s == "game"))
                .count()
                == 2)
        })?;
        let records = Records::open(&root)?;
        let interrupted = records.interrupted()?;
        assert_eq!(interrupted.len(), 1);
        let interrupted_text = fs::read_to_string(&interrupted[0])?;
        let field = |key: &str| {
            interrupted_text
                .lines()
                .find_map(|line| line.strip_prefix(key))
                .unwrap()
        };
        let keeper = crate::launch::test_controller((
            field("keeper_pid=").parse().unwrap(),
            field("keeper_creation_filetime=").parse().unwrap(),
        ))?
        .unwrap();
        drop(records);
        controller.kill()?;
        controller.wait()?;
        File::create_new(root.join("release"))?;
        assert_eq!(
            unsafe {
                windows_sys::Win32::System::Threading::WaitForSingleObject(
                    keeper.as_raw_handle(),
                    8000,
                )
            },
            windows_sys::Win32::Foundation::WAIT_OBJECT_0
        );
        assert!(!crate::process_job::occupied(&root)?);
        let records = Records::open(&root)?;
        assert_eq!(records.interrupted()?, interrupted);
        assert!(interrupted_text.contains("renderer=dx11\n"));
        assert!(interrupted_text.contains(&format!("launcher_pid={}\n", controller.id())));
        assert!(!interrupted_text.contains("exit_code="));
        let partial = interrupted[0].with_extension("exit");
        fs::write(&partial, "schema=gatekit.session\nsession=")?;
        assert_eq!(records.interrupted()?, interrupted);
        assert!(publish(&partial, "replacement").is_err());
        assert_eq!(
            fs::read_to_string(partial)?,
            "schema=gatekit.session\nsession="
        );
        drop(records);
        fs::remove_dir_all(root)
    }

    #[test]
    fn rejects_session_junction_before_writing() -> io::Result<()> {
        let root = env::current_exe()?
            .parent()
            .unwrap()
            .join(format!("gatekit-session-link-test-{}", time_ns()?));
        fs::create_dir_all(&root)?;
        let other = root.join("foreign");
        fs::create_dir(&other)?;
        let sessions = root.join("Sessions");
        junction::create(&other, &sessions)?;
        assert!(Records::open(&root).is_err());
        assert_eq!(fs::read_dir(&other)?.count(), 0);
        assert!(!root.join("Incidents").try_exists()?);
        junction::delete(&sessions)?;
        fs::remove_dir_all(root)
    }
}
