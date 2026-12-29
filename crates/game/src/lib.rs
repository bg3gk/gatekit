//! BG3 installations, private profiles, session lifecycle and window observation.
//! Start with [`installation`] and [`profiles`] before using [`launch`].
//! [`project`] builds author inputs and [`packages`] deploys to a selected profile.

use std::{
    env,
    fs::File,
    io::{self, Write},
};
use windows_sys::Win32::{Foundation::*, Graphics::Gdi::*, UI::WindowsAndMessaging::*};

use std::fs;

pub use gatekit_session::{
    STOCK_BIN, STOCK_DATA, checked, digest, validate_private_handle, validate_tree,
    validate_writable_file,
};
pub(crate) use gatekit_session::{handle_allocation, private_allocation};
use std::path::Path;

use std::time::{SystemTime, UNIX_EPOCH};
pub mod appcontainer;
mod binaries;
pub mod capture;
mod cloud_guard;
pub mod content;
mod diagnostic_stdio;
pub mod firewall;
mod game_view;
mod inactive;
pub mod incidents;
pub mod inspector;
pub mod installation;
mod inventory;
pub mod launch;
pub mod mods;
pub mod packages;
pub mod photo_control;
pub mod photo_mode;
pub mod player;
mod portable;
pub mod prepare;
mod process_job;
pub mod profile;
pub mod profiles;
pub mod project;
pub mod release;
pub mod resources;
mod session_record;
pub mod session_window;
mod startup_trace;
pub mod storage;
mod trace_menu;

fn fail(message: &str) -> io::Error {
    io::Error::other(message)
}

fn trace_capture_policy(
    options: &[std::ffi::OsString],
) -> io::Result<startup_trace::CapturePolicy> {
    use startup_trace::CapturePolicy;
    match options {
        [] => Ok(CapturePolicy::KeepRunning),
        [flag] if flag == "--exit-after-capture" => Ok(CapturePolicy::ExitAfterCapture),
        [flag] if flag == "--runtime-only" => Ok(CapturePolicy::RuntimeOnly),
        _ => Err(fail(
            "Expected at most one of --exit-after-capture and --runtime-only",
        )),
    }
}

use gatekit_session::publication::move_new;

fn place_artifact(source: &Path, destination: &Path, expected: &str) -> io::Result<()> {
    let expected = expected.to_ascii_lowercase();
    checked(source)?;
    if !source.is_file() || digest(source)? != expected {
        return Err(fail("Artifact digest mismatch"));
    }
    let parent = destination
        .parent()
        .ok_or_else(|| fail("Missing artifact destination parent"))?;
    let time = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_err(io::Error::other)?
        .as_nanos();
    let temporary = parent.join(format!(
        ".gatekit-artifact-{}-{time:x}.tmp",
        std::process::id()
    ));
    let mut staged = File::create_new(&temporary)?;
    let publication = (|| {
        io::copy(&mut File::open(source)?, &mut staged)?;
        staged.sync_all()?;
        drop(staged);
        if digest(&temporary)? != expected {
            return Err(fail("Staged artifact digest mismatch"));
        }
        match move_new(&temporary, destination) {
            Ok(()) => Ok(true),
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {
                if checked(destination)?.is_file() && digest(destination)? == expected {
                    Ok(false)
                } else {
                    Err(fail("Foreign artifact occupies destination"))
                }
            }
            Err(e) => Err(e),
        }
    })();
    match publication {
        Ok(true) => Ok(()),
        Ok(false) => fs::remove_file(temporary),
        Err(error) => {
            let _ = fs::remove_file(temporary);
            Err(error)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn inert_artifact_exclusive_placement() -> io::Result<()> {
        let stamp = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let root = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../target")
            .join(format!("gatekit-placement-{}-{stamp}", std::process::id()));
        fs::create_dir_all(&root)?;
        let source = root.join("inert.fixture");
        let target = root.join("installed.fixture");
        fs::write(&source, b"fixture")?;
        let sha = digest(&source)?;
        place_artifact(&source, &target, &sha)?;
        place_artifact(&source, &target, &sha)?;
        crate::validate_writable_file(&target)?;
        assert_eq!(fs::read(&target)?, b"fixture");
        fs::write(&target, b"foreign")?;
        assert!(place_artifact(&source, &target, &sha).is_err());
        assert_eq!(fs::read(&target)?, b"foreign");
        assert_eq!(fs::read_dir(&root)?.count(), 2);
        let staged = root.join("completed-staging.fixture");
        fs::write(&staged, b"fixture")?;
        assert!(move_new(&staged, &target).is_err());
        assert_eq!(fs::read(&staged)?, b"fixture");
        let vacant = root.join("vacant.fixture");
        move_new(&staged, &vacant)?;
        assert!(!staged.try_exists()?);
        crate::validate_writable_file(&vacant)?;
        fs::remove_dir_all(root)
    }
}

mod capture_deadline;
mod code_window;
mod desktop_review;
mod inactive_capture;
mod loader_identity;
mod profile_shot;
mod research_memory;
pub use capture_deadline::{with_cli_capture_deadline, with_cli_observation_deadline};
pub use code_window::print_code_window;
pub use loader_identity::{captured_primary_text, stock_dll};
pub use profile_shot::{StockDllModule, Target};
pub use research_memory::{MemoryAddress, MemoryProgress, ResearchMemory, WriteObservation};
#[cfg(test)]
mod private_fixture;

pub fn research_mark(target: &Target, session: &str, label: &str) -> io::Result<String> {
    if label.trim().is_empty() || label.len() > 256 || label.chars().any(char::is_control) {
        return Err(io::Error::other("Expected a short single-line mark"));
    }
    let created = target.verify_loader_session(session)?;
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_err(io::Error::other)?
        .as_nanos();
    Ok(format!(
        "schema=gatekit-research-mark\nsession={session}\npid={}\nrenderer={}\nexecutable_sha256={}\nprocess_creation_filetime={created}\nunix_ns={now}\nlabel={label}\n",
        target.pid(),
        target.renderer(),
        target.image_sha256()
    ))
}

pub fn diagnostics() -> io::Result<()> {
    let args: Vec<_> = env::args().skip(2).collect();
    if let [pid, op, profile, session, location, path, tail @ ..] = args.as_slice()
        && matches!(op.as_str(), "memory-read" | "memory-write")
    {
        let target = Target::open(pid.parse().map_err(io::Error::other)?, profile.as_ref())?;
        return research_memory::run(&target, session, op, location, path.as_ref(), tail);
    }
    if let [pid, op, profile, session, label] = args.as_slice()
        && op == "mark"
    {
        let target = Target::open(pid.parse().map_err(io::Error::other)?, profile.as_ref())?;
        print!("{}", research_mark(&target, session, label)?);
        return Ok(());
    }
    if let [op, before, after] = args.as_slice()
        && op == "compare-image-snapshots"
    {
        return loader_identity::compare(before.as_ref(), after.as_ref());
    }
    if let [op, before, after] = args.as_slice()
        && op == "compare-image-ranges"
    {
        return loader_identity::compare_ranges(before.as_ref(), after.as_ref());
    }
    if let [pid, op, profile, session] = args.as_slice()
        && matches!(op.as_str(), "loader-identity" | "image-snapshot")
    {
        let target = Target::open(pid.parse().map_err(io::Error::other)?, profile.as_ref())?;
        return target.report_loader_identity(
            session,
            if op == "image-snapshot" {
                loader_identity::ReadRequest::DosHeader
            } else {
                loader_identity::ReadRequest::Identity
            },
        );
    }
    if let [pid, op, profile, session, location, len] = args.as_slice()
        && matches!(op.as_str(), "image-range" | "image-card")
    {
        let target = Target::open(pid.parse().map_err(io::Error::other)?, profile.as_ref())?;
        let len = len.parse().map_err(io::Error::other)?;
        if op == "image-card" {
            let (digest, rva) = location
                .strip_prefix("sampled-frame.")
                .and_then(|card| card.split_once('.'))
                .ok_or_else(|| io::Error::other("Expected a sampled-frame card ID"))?;
            let rva = u32::from_str_radix(rva, 16).map_err(io::Error::other)?;
            return target.report_image_card(session, digest, rva, len);
        }
        let rva = location
            .strip_prefix("0x")
            .map_or_else(|| location.parse(), |hex| u32::from_str_radix(hex, 16))
            .map_err(io::Error::other)?;
        return target
            .report_loader_identity(session, loader_identity::ReadRequest::Section { rva, len });
    }
    if let [op, trace, game_record, gap] = args.as_slice()
        && op == "review-session-input"
    {
        return desktop_review::session(
            trace.as_ref(),
            game_record.as_ref(),
            gap.parse().map_err(io::Error::other)?,
        );
    }
    if let [op, trace, game, minimum, gap] = args.as_slice()
        && op == "review-input"
    {
        return desktop_review::run(
            trace.as_ref(),
            game.parse().map_err(io::Error::other)?,
            minimum.parse().map_err(io::Error::other)?,
            gap.parse().map_err(io::Error::other)?,
        );
    }
    if let [pid, op, profile, session] = args.as_slice()
        && op == "private-shot"
    {
        let pid = pid.parse().map_err(io::Error::other)?;
        let target = Target::open(pid, profile.as_ref())?;
        let frame = with_cli_capture_deadline(|| {
            if session.starts_with("trace-") {
                let name = target.trace_desktop(session)?;
                let frame = inactive_capture::inspect_window(&name, true, || {
                    read_frame(pid, Some(&target))
                })?;
                println!(
                    "Inactive operation session={session} desktop={name} input_before=false input_after=false"
                );
                return Ok(frame);
            }
            target.on_inactive_desktop(session, || read_frame(pid, Some(&target)))
        })?;
        return save_profile_frame(&target, frame);
    }
    if !matches!(args.as_slice(), [_, a] if a == "inspect")
        && !matches!(args.as_slice(), [_, a, _] if a == "shot" || a == "profile-shot")
    {
        return Err(io::Error::other(
            "Expected PID inspect | shot FILE | profile-shot PROFILE | private-shot PROFILE SESSION | loader-identity PROFILE SESSION | image-snapshot PROFILE SESSION | image-range PROFILE SESSION RVA LENGTH | image-card PROFILE SESSION CARD LENGTH | mark PROFILE SESSION LABEL | memory-read PROFILE SESSION ADDRESS NEW_OUTPUT LENGTH | memory-write PROFILE SESSION ADDRESS INPUT, or compare-image-snapshots BEFORE AFTER | review-input TRACE PID MIN_MS MAX_GAP_MS | review-session-input TRACE GAME_RECORD MAX_GAP_MS",
        ));
    }
    let pid: u32 = args[0].parse().map_err(io::Error::other)?;
    let target = if args[1] == "profile-shot" {
        let [_, _, profile] = args.as_slice() else {
            return Err(io::Error::other("Expected PID profile-shot PROFILE"));
        };
        Some(profile_shot::Target::open(pid, profile.as_ref())?)
    } else {
        None
    };
    if args[1] == "inspect" {
        return with_window(pid, |_, rect, name| {
            println!("{pid} {name} {}x{}", rect.right, rect.bottom);
            Ok(())
        });
    }
    let frame = with_cli_capture_deadline(|| read_frame(pid, target.as_ref()))?;
    match target {
        Some(target) => save_profile_frame(&target, frame),
        None => {
            frame.report(pid);
            File::create_new(&args[2])?.write_all(&frame.bmp)
        }
    }
}

struct Frame {
    bmp: Vec<u8>,
    color: serde_json::Value,
    width: i32,
    height: i32,
    title: String,
}

impl Frame {
    fn report(&self, pid: u32) {
        println!("{pid} {} {}x{}", self.title, self.width, self.height);
        if let Some(warning) = self.color["warning"].as_str() {
            eprintln!("{warning}");
        }
    }
}

fn read_frame(pid: u32, target: Option<&Target>) -> io::Result<Frame> {
    capture::window_frame(pid, target)
}

fn save_profile_frame(target: &Target, frame: Frame) -> io::Result<()> {
    frame.report(target.pid());
    let path = target.save(&frame.bmp)?;
    println!(
        "window-readback pid={} width={} height={} bytes={} path={}",
        target.pid(),
        frame.width,
        frame.height,
        frame.bmp.len(),
        path.display()
    );
    Ok(())
}

impl Target {
    /// Observe the target's window while the process object and renderer image
    /// are pinned. The caller's desktop determines which windows can be found.
    pub fn window_frame(&self) -> io::Result<Vec<u8>> {
        Ok(read_frame(self.pid(), Some(self))?.bmp)
    }
}

fn with_window<T>(
    pid: u32,
    operation: impl FnOnce(HWND, RECT, String) -> io::Result<T>,
) -> io::Result<T> {
    // Capture, input and shutdown target the same renderer, even when hidden.
    unsafe {
        let _pixels = session_window::Pixels::enter();
        let hwnd = session_window::renderer(pid)?;
        let mut rect = RECT::default();
        if GetClientRect(hwnd, &mut rect) == 0 {
            return Err(io::Error::last_os_error());
        }
        operation(hwnd, rect, session_window::caption(hwnd))
    }
}

#[link(name = "user32")]
unsafe extern "system" {
    fn PrintWindow(hwnd: HWND, dc: HDC, flags: u32) -> i32;
}

fn bitmap(w: i32, h: i32) -> io::Result<Vec<u8>> {
    if !(1..=8192).contains(&w) || !(1..=8192).contains(&h) {
        return Err(io::Error::other("Unexpected dimensions"));
    }
    let mut image = vec![0u8; 54 + (w * h * 4) as usize];
    let (header, pixels) = image.split_at_mut(54);
    header[..2].copy_from_slice(b"BM");
    header[2..6].copy_from_slice(&(54 + pixels.len() as u32).to_le_bytes());
    header[10] = 54;
    header[14] = 40;
    header[18..22].copy_from_slice(&w.to_le_bytes());
    header[22..26].copy_from_slice(&h.to_le_bytes());
    header[26] = 1;
    header[28] = 32;
    Ok(image)
}

#[cfg(test)]
fn screenshot(hwnd: HWND, w: i32, h: i32) -> io::Result<Vec<u8>> {
    let mut image = bitmap(w, h)?;
    image[54..].copy_from_slice(capture::paint::Paint::new(w, h)?.read(hwnd)?);
    Ok(image)
}

/// Research helpers and child-process entry points, never selected from a mod manifest.
pub fn internal(args: &[std::ffi::OsString]) -> io::Result<()> {
    match args {
        [cmd, profile, renderer, tools, options @ ..] if cmd == "run-inactive-trace" => {
            let root = portable::trace_root(Path::new(profile))?;
            portable::launch_inactive_trace(
                &root,
                renderer,
                Path::new(tools),
                trace_capture_policy(options)?,
            )
        }
        [cmd, profile, tools, options @ ..] if cmd == "run-manual-trace" => {
            let root = portable::trace_root(Path::new(profile))?;
            let tools = std::path::absolute(tools)?;
            portable::launch_trace(
                &root,
                "dx11",
                options,
                None,
                &tools,
                startup_trace::CapturePolicy::Manual,
            )
        }
        [cmd, profile, pid, session, output, flags @ ..]
            if cmd == "qualify-external-trace-menu" =>
        {
            let root = portable::trace_root(Path::new(profile))?;
            let pid = pid
                .to_str()
                .and_then(|value| value.parse().ok())
                .ok_or_else(|| fail("Invalid PID"))?;
            let session = session
                .to_str()
                .ok_or_else(|| fail("Invalid session name"))?;
            let inactive = match flags {
                [] => false,
                [flag] if flag == "--inactive" => true,
                _ => return Err(fail("Expected optional --inactive")),
            };
            trace_menu::qualify_external_menu(&root, pid, session, Path::new(output), inactive)
        }
        [cmd, desktop, profile, renderer, tools, options @ ..]
            if cmd == "private-desktop-trace-worker" =>
        {
            let root = portable::trace_root(Path::new(profile))?;
            let desktop = inactive::Desktop::from_current_worker(
                desktop
                    .to_str()
                    .ok_or_else(|| fail("Invalid desktop name"))?,
            )?;
            portable::launch_trace(
                &root,
                renderer.to_str().ok_or_else(|| fail("Invalid renderer"))?,
                &[],
                Some(&desktop),
                Path::new(tools),
                trace_capture_policy(options)?,
            )
        }
        [cmd, path] if cmd == "__trace-folders" => {
            portable::verify_child(&portable::trace_root(Path::new(path))?)
        }
        [command, root, output] if command == "inventory" => {
            inventory::record(Path::new(root), Path::new(output))
        }
        _ => Err(fail("Invalid diagnostic or worker arguments")),
    }
}
#[cfg(feature = "portraits")]
pub mod portraits;
