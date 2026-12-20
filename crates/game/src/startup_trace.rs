use sha2::{Digest, Sha256};
use std::{
    ffi::OsString,
    fs::{self, File},
    io::{self, Read, Write},
    os::windows::{
        ffi::OsStringExt,
        fs::{MetadataExt, OpenOptionsExt},
        io::{AsRawHandle, FromRawHandle, OwnedHandle},
    },
    path::{Component, Path, PathBuf, Prefix},
    process::Command,
    thread,
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};
use windows_sys::Win32::{
    Foundation::{ERROR_NO_MORE_FILES, FILETIME, INVALID_HANDLE_VALUE, WAIT_TIMEOUT},
    Storage::FileSystem::*,
    System::{Diagnostics::ToolHelp::*, Threading::*},
};

const RUNNER: &str = "bin64/drrun.exe";
const NUDGER: &str = "bin64/drconfig.exe";
const CLIENT: &str = "tools/lib64/release/drmemtrace.dll";
const RUNTIME: &str = "lib64/release/dynamorio.dll";
const RUNNER_SHA: &str = "2db0fe2a7868ecebce10eb5b02a5672d85cbfbc78b98d0f0b24a36b568b644f1";
const CLIENT_SHA: &str = "63fe8a5a3cd3b54a489527c4894b673134fb0bb4aa231203ebb6e980811fab4b";
const RUNTIME_SHA: &str = "3d965a59504cf090cd56f5adebcff423d0342bc3a117a44a751de805248c6e88";
const NUDGE_SHA: &str = "31f77858a4590c995e296ec8275385e7d496bf49fd4e99446f04245062ab8a3a";
const CURRENT_RUNNER_SHA: &str = "702516beaf0b5b3e0450724797633747abe02fa66197b50b73fb616fc0f85bc8";
const CURRENT_RUNTIME_SHA: &str =
    "74c14a559033b722e25895c90bf155956cdcb553822b374c460678845ce0de6b";
const CURRENT_NUDGE_SHA: &str = "96cc19643557c162a2da39eaecd9e0050fd0431bbfea501d605f65f3e648fbca";
const STOCK: &str = include_str!("../../session/fixtures/stock-bin-27290467.sha256");
const EPOCH_FILETIME: u64 = 116_444_736_000_000_000;

#[derive(Clone, Copy)]
pub enum CapturePolicy {
    KeepRunning,
    ExitAfterCapture,
    RuntimeOnly,
    Manual,
}

impl CapturePolicy {
    pub fn flag(self) -> Option<&'static str> {
        match self {
            Self::KeepRunning | Self::Manual => None,
            Self::ExitAfterCapture => Some("--exit-after-capture"),
            Self::RuntimeOnly => Some("--runtime-only"),
        }
    }
}

pub(super) fn pin(path: &Path, directory: bool) -> io::Result<File> {
    let file = File::options()
        .read(true)
        .share_mode(FILE_SHARE_READ)
        .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT | FILE_FLAG_BACKUP_SEMANTICS)
        .open(path)?;
    let metadata = file.metadata()?;
    if metadata.is_dir() != directory
        || metadata.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0
    {
        return Err(io::Error::other(
            "Unexpected tracer path type or reparse point",
        ));
    }
    Ok(file)
}

fn pin_toolchain(root: &Path, manual: bool) -> io::Result<(Vec<File>, String, &'static str)> {
    if !matches!(root.components().next(), Some(Component::Prefix(prefix)) if matches!(prefix.kind(), Prefix::Disk(_)))
    {
        return Err(io::Error::other(
            "DynamoRIO requires an absolute local drive path",
        ));
    }
    let mut held = Vec::new();
    for path in root.ancestors().collect::<Vec<_>>().into_iter().rev() {
        held.push(pin(path, true)?);
    }
    for dir in [
        "bin64",
        "tools",
        "tools/lib64",
        "tools/lib64/release",
        "lib64",
        "lib64/release",
    ] {
        held.push(pin(&root.join(dir), true)?);
    }
    let mut runner = pin(&root.join(RUNNER), false)?;
    let mut digest = Sha256::new();
    io::copy(&mut runner, &mut digest)?;
    let runner_hash = format!("{:x}", digest.finalize());
    let (runtime_hash, nudger_hash) = match runner_hash.as_str() {
        RUNNER_SHA => (RUNTIME_SHA, NUDGE_SHA),
        CURRENT_RUNNER_SHA if manual => (CURRENT_RUNTIME_SHA, CURRENT_NUDGE_SHA),
        _ => {
            return Err(io::Error::other(
                "DynamoRIO runner differs from the pinned releases",
            ));
        }
    };
    held.push(runner);
    let dependencies = if manual {
        [(NUDGER, nudger_hash), (RUNTIME, runtime_hash)]
    } else {
        [(CLIENT, CLIENT_SHA), (RUNTIME, runtime_hash)]
    };
    for (file, expected) in dependencies {
        let mut file = pin(&root.join(file), false)?;
        let mut hash = Sha256::new();
        if file.metadata()?.len() > 64 * 1024 * 1024 {
            return Err(io::Error::other("DynamoRIO artifact too large"));
        }
        io::copy(&mut file, &mut hash)?;
        if format!("{:x}", hash.finalize()) != expected {
            return Err(io::Error::other(
                "DynamoRIO tool differs from pinned official archive",
            ));
        }
        held.push(file);
    }
    Ok((held, runner_hash, runtime_hash))
}

pub(super) fn ordinary_local_path(path: &Path) -> io::Result<PathBuf> {
    let text = path
        .to_str()
        .ok_or_else(|| io::Error::other("Trace path needs a Unicode spelling"))?;
    let ordinary = Path::new(text.strip_prefix(r"\\?\").unwrap_or(text));
    if !ordinary.is_absolute()
        || !matches!(ordinary.components().next(), Some(Component::Prefix(prefix)) if matches!(prefix.kind(), Prefix::Disk(_)))
        || !same_file::is_same_file(path, ordinary)?
    {
        return Err(io::Error::other(
            "Trace path does not have an equivalent ordinary local drive spelling",
        ));
    }
    Ok(ordinary.to_owned())
}

pub fn run(
    root: &Path,
    game: &Command,
    renderer: &str,
    build: &str,
    desktop: Option<&super::inactive::Desktop>,
    tools: &Path,
    mode: CapturePolicy,
) -> io::Result<()> {
    let manual = matches!(mode, CapturePolicy::Manual);
    if let Some(desktop) = desktop {
        desktop.verify()?;
        if desktop.input || !desktop.worker_inherited || manual {
            return Err(io::Error::other("Invalid desktop for startup trace"));
        }
    } else if !manual || renderer != "dx11" {
        return Err(io::Error::other(
            "A foreground trace requires manual DX11 mode",
        ));
    }
    let (_toolchain, runner_hash, runtime_hash) = pin_toolchain(tools, manual)?;
    let target_path = Path::new(game.get_program());
    let target_name = target_path.file_name().and_then(|name| name.to_str());
    if !STOCK
        .lines()
        .filter_map(|line| line.split_once(' '))
        .any(|(digest, name)| digest == build && Some(name) == target_name)
    {
        return Err(io::Error::other(
            "Trace renderer differs from the pinned stock build",
        ));
    }
    let mut target = pin(target_path, false)?;
    crate::validate_private_handle(&target, target_path)?;
    let mut hash = Sha256::new();
    io::copy(&mut target, &mut hash)?;
    if format!("{:x}", hash.finalize()) != build {
        return Err(io::Error::other("Prepared trace image digest changed"));
    }
    let stamp = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_err(io::Error::other)?
        .as_nanos();
    let output = root
        .join("Sessions")
        .join(format!("trace-{stamp}-{}", std::process::id()));
    fs::create_dir(&output)?;
    let _output = pin(&output, true)?;
    let pidfile = output.join("child.pid");
    let mut menu = if manual {
        Some(super::trace_menu::Menu::open(root, &output)?)
    } else {
        None
    };
    let dr_output = ordinary_local_path(&output)?;
    let dr_game = ordinary_local_path(target_path)?;
    let game_dir = game
        .get_current_dir()
        .ok_or_else(|| io::Error::other("Game directory is missing"))?;
    let dr_cwd = ordinary_local_path(game_dir)?;
    let mut command = Command::new(tools.join(RUNNER));
    for (key, value) in game.get_envs() {
        if let Some(value) = value {
            command.env(key, value);
        } else {
            command.env_remove(key);
        }
    }
    for (key, _) in std::env::vars_os() {
        if key
            .to_string_lossy()
            .to_ascii_uppercase()
            .starts_with("DYNAMORIO_")
        {
            command.env_remove(key);
        }
    }
    command
        .env("DYNAMORIO_CONFIGDIR", &dr_output)
        .current_dir(&dr_cwd);
    command
        .arg("-root")
        .arg(tools)
        .arg("-pidfile")
        .arg(dr_output.join("child.pid"));
    if manual {
        command.args(["-ops", "-no_follow_children -msgbox_mask 0 -stderr_mask 15"]);
    } else {
        command.arg("-no_follow_children");
    }
    let client = menu
        .as_ref()
        .map(|menu| menu.client.as_path())
        .unwrap_or_else(|| Path::new(CLIENT));
    if !matches!(mode, CapturePolicy::RuntimeOnly) {
        command.arg("-c").arg(tools.join(client));
        if !manual {
            command.arg("-offline");
        }
        command.arg("-outdir").arg(&dr_output);
    }
    if let Some(menu) = &menu {
        if menu.packed {
            command
                .args(["-encoding", "delta", "-max-bytes"])
                .arg(menu.byte_budget.to_string());
        } else {
            command
                .arg("-max-records")
                .arg(menu.record_budget.to_string());
        }
        for target in &menu.targets {
            command.arg("-target").arg(target);
        }
        command.stderr(menu.log_writer()?);
    }
    let policy = match mode {
        CapturePolicy::RuntimeOnly => {
            "capture_scope=runtime-only\ncapture_exit_policy=renderer-kept-running\n"
        }
        CapturePolicy::Manual => {
            "capture_scope=manual-user-mode\ncapture_exit_policy=renderer-kept-running\n"
        }
        CapturePolicy::ExitAfterCapture => {
            command.args(["-exit_after_tracing", "250000"]);
            "capture_scope=drmemtrace\ncapture_exit_policy=exit-after-references\ntrace_exit_reference_limit=250000\n"
        }
        CapturePolicy::KeepRunning => {
            command.args([
                "-trace_for_instrs",
                "300000",
                "-max_trace_size",
                "8M",
                "-max_global_trace_refs",
                "2000000",
            ]);
            "capture_scope=drmemtrace\ncapture_exit_policy=renderer-kept-running\ntrace_instruction_limit=300000\ntrace_refs_limit=2000000\ntrace_thread_max=8M\n"
        }
    };
    command.arg("--").arg(dr_game).args(game.get_args());
    let mut wrapper = command.spawn()?;
    let client = menu
        .as_ref()
        .map(|menu| menu.client_hash.as_str())
        .unwrap_or(if matches!(mode, CapturePolicy::RuntimeOnly) {
            "none"
        } else {
            CLIENT_SHA
        });
    let desktop = desktop
        .map(super::inactive::Desktop::full_name)
        .unwrap_or_else(|| "foreground".into());
    let mut context = format!(
        "schema=gatekit-startup-trace-v1\nrenderer={renderer}\nexecutable_sha256={build}\nstarted_unix_ns={stamp}\nlauncher_pid={}\nwrapper_pid={}\ndesktop={desktop}\nrunner_sha256={runner_hash}\nclient_sha256={client}\nruntime_sha256={runtime_hash}\n{policy}",
        std::process::id(),
        wrapper.id()
    );
    if let Some(menu) = &menu {
        let format = if menu.packed {
            "gatekit-instruction-delta-v2"
        } else {
            "gatekit-instruction-v1"
        };
        let scope = if menu.targets.is_empty() {
            "full"
        } else {
            "targeted"
        };
        context.push_str(&format!(
            "trace_format={format}\ntrace_scope={scope}\ntrace_byte_limit_per_window={}\n",
            menu.byte_budget
        ));
        if !menu.packed {
            context.push_str(&format!(
                "trace_record_limit_per_window={}\n",
                menu.record_budget
            ));
        }
        for target in &menu.targets {
            context.push_str(&format!("trace_target={target}\n"));
        }
    }
    publish(&output.join("start.txt"), &context)?;
    println!("Trace workspace {}", output.display());
    let result = renderer_identity(&mut wrapper, &pidfile, target_path, stamp);
    let (pid, creation, process) = match result {
        Ok(identity) => identity,
        Err(error) => {
            let status = wrapper
                .try_wait()?
                .map_or_else(|| "still-running".into(), |status| status.to_string());
            publish(
                &output.join("failure.txt"),
                &format!(
                    "{context}observed=renderer-identity-unavailable\nwrapper_exit={status}\ndiagnostic={error}\n"
                ),
            )?;
            return Err(error);
        }
    };
    publish(
        &output.join("renderer.txt"),
        &format!(
            "{context}renderer_pid={pid}\nprocess_creation_filetime={creation}\nobserved=renderer-identity\n"
        ),
    )?;
    let status = match menu.as_mut() {
        Some(menu) => menu.drive(&mut wrapper, &process, pid, &tools.join(NUDGER), &dr_output)?,
        None => wrapper.wait()?,
    };
    let mut renderer_status = 0;
    // The pinned renderer handle is independent of the wrapper's status.
    if unsafe { WaitForSingleObject(process.as_raw_handle(), 0) } != 0
        || unsafe { GetExitCodeProcess(process.as_raw_handle(), &mut renderer_status) } == 0
    {
        return Err(io::Error::other(
            "Trace wrapper exited before the verified renderer supplied an exit status",
        ));
    }
    publish(
        &output.join("exit.txt"),
        &format!(
            "{context}renderer_pid={pid}\nprocess_creation_filetime={creation}\nwrapper_exit={status}\nrenderer_exit_code={renderer_status}\n"
        ),
    )?;
    if status.success() && renderer_status == 0 {
        Ok(())
    } else {
        Err(io::Error::other(format!(
            "Trace process exited {status}; renderer code {renderer_status}"
        )))
    }
}

fn publish(path: &Path, text: &str) -> io::Result<()> {
    let mut file = File::options()
        .write(true)
        .create_new(true)
        .share_mode(0)
        .open(path)?;
    writeln!(file, "{text}record_complete=true")?;
    file.sync_all()
}

fn renderer_identity(
    wrapper: &mut std::process::Child,
    pidfile: &Path,
    expected: &Path,
    stamp: u128,
) -> io::Result<(u32, u64, OwnedHandle)> {
    let end = Instant::now() + Duration::from_secs(10);
    let mut text = String::new();
    let pid = loop {
        match pin(pidfile, false) {
            Ok(file) => {
                crate::validate_private_handle(&file, pidfile)?;
                text.clear();
                file.take(24).read_to_string(&mut text)?;
                if text.ends_with('\n') {
                    break text.trim_ascii().parse::<u32>().map_err(io::Error::other)?;
                }
            }
            Err(error)
                if matches!(
                    error.kind(),
                    io::ErrorKind::NotFound | io::ErrorKind::PermissionDenied
                ) || error.raw_os_error() == Some(32) => {}
            Err(error) => return Err(error),
        }
        if wrapper.try_wait()?.is_some() || Instant::now() >= end {
            return Err(io::Error::other("Trace renderer PID was not published"));
        }
        thread::sleep(Duration::from_millis(10));
    };
    if pid == 0 || pid == wrapper.id() {
        return Err(io::Error::other("Invalid renderer PID from trace launcher"));
    }
    // The held handle pins this target lifetime. It grants query and wait only.
    let raw = unsafe {
        OpenProcess(
            PROCESS_QUERY_LIMITED_INFORMATION | PROCESS_SYNCHRONIZE,
            0,
            pid,
        )
    };
    if raw.is_null() {
        return Err(io::Error::last_os_error());
    }
    let process = unsafe { OwnedHandle::from_raw_handle(raw) };
    if !super::process_job::contains(raw)? {
        return Err(io::Error::other(
            "Trace target is outside the private launcher job",
        ));
    }
    if !child_of(pid, wrapper.id())? {
        return Err(io::Error::other(
            "Trace target does not identify the trace wrapper as parent",
        ));
    }
    let mut name = [0u16; 32768];
    let mut length = name.len() as u32;
    let [mut created, mut exited, mut kernel, mut user] = [FILETIME::default(); 4];
    // Query buffers are live and sized for the Win32 APIs.
    if unsafe { QueryFullProcessImageNameW(raw, 0, name.as_mut_ptr(), &mut length) } == 0
        || unsafe { GetProcessTimes(raw, &mut created, &mut exited, &mut kernel, &mut user) } == 0
    {
        return Err(io::Error::last_os_error());
    }
    let path = std::path::PathBuf::from(OsString::from_wide(&name[..length as usize]));
    let creation = (u64::from(created.dwHighDateTime) << 32) | u64::from(created.dwLowDateTime);
    if path.canonicalize()? != expected.canonicalize()?
        || !creation
            .checked_sub(EPOCH_FILETIME)
            .is_some_and(|time| u128::from(time) * 100 + 99 >= stamp)
        || unsafe { WaitForSingleObject(raw, 0) } != WAIT_TIMEOUT
    {
        return Err(io::Error::other(
            "Trace target path or lifetime did not match the prepared renderer",
        ));
    }
    Ok((pid, creation, process))
}

fn child_of(pid: u32, parent: u32) -> io::Result<bool> {
    let raw = unsafe { CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0) };
    if raw == INVALID_HANDLE_VALUE {
        return Err(io::Error::last_os_error());
    }
    // Snapshot is owned here. The initialized record is live for both calls.
    let snapshot = unsafe { OwnedHandle::from_raw_handle(raw) };
    let mut row = PROCESSENTRY32W {
        dwSize: size_of::<PROCESSENTRY32W>() as u32,
        ..Default::default()
    };
    if unsafe { Process32FirstW(snapshot.as_raw_handle(), &mut row) } == 0 {
        return Err(io::Error::last_os_error());
    }
    loop {
        if row.th32ProcessID == pid {
            return Ok(row.th32ParentProcessID == parent);
        }
        if unsafe { Process32NextW(snapshot.as_raw_handle(), &mut row) } == 0 {
            let error = io::Error::last_os_error();
            return if error.raw_os_error() == Some(ERROR_NO_MORE_FILES as i32) {
                Ok(false)
            } else {
                Err(error)
            };
        }
    }
}
