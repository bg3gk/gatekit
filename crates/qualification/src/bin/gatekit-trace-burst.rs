#![allow(unexpected_cfgs)]

#[cfg(not(all(windows, target_arch = "x86_64")))]
fn main() {
    eprintln!("gatekit-trace-burst requires Windows x64");
    std::process::exit(1);
}

#[cfg(all(windows, target_arch = "x86_64"))]
fn main() -> std::io::Result<()> {
    windows::run()
}

#[cfg(all(windows, target_arch = "x86_64"))]
mod windows {
    use std::io;
    use std::path::Path;
    use std::process::Command;

    #[cfg(not(gatekit_dynamorio_static))]
    use std::{
        ffi::{OsStr, c_void},
        os::windows::ffi::OsStrExt,
    };

    #[cfg(not(gatekit_dynamorio_static))]
    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn LoadLibraryW(path: *const u16) -> *mut c_void;
        fn GetProcAddress(module: *mut c_void, name: *const u8) -> *mut c_void;
    }

    #[cfg(gatekit_dynamorio_static)]
    unsafe extern "C" {
        fn dr_app_setup_and_start() -> i32;
        fn dr_app_stop_and_cleanup();
        fn dr_app_running_under_dynamorio() -> bool;
    }

    type AppApi = (
        unsafe extern "C" fn() -> i32,
        unsafe extern "C" fn(),
        unsafe extern "C" fn() -> bool,
    );

    #[inline(never)]
    fn workload(cell: &mut u64) {
        let cell = std::ptr::from_mut(cell);
        for _ in 0..32 {
            // The caller uniquely owns this aligned initialized cell.
            unsafe { cell.write_volatile(cell.read_volatile().wrapping_add(1)) };
        }
    }

    pub(super) fn run() -> io::Result<()> {
        let args: Vec<_> = std::env::args_os().skip(1).collect();
        let [root, out] = args.as_slice() else {
            return Err(io::Error::other(
                "Expected DYNAMORIO_ROOT NEW_OUTPUT_DIRECTORY",
            ));
        };
        if root == "--worker" {
            return worker(Path::new(out));
        }
        let root = Path::new(root).canonicalize()?;
        let core = root.join("lib64/release/dynamorio.dll");
        let client = root.join("tools/lib64/release/drmemtrace.dll");
        if !core.is_file() || !client.is_file() {
            return Err(io::Error::other("DynamoRIO core or tracer DLL missing"));
        }
        std::fs::create_dir(out)?;
        let out = Path::new(out).canonicalize()?;
        let client = if cfg!(gatekit_dynamorio_static) {
            String::new()
        } else {
            format!("\"{}\"", simple_path(&client)?)
        };
        let output = simple_path(&out)?;
        let options =
            format!("-stderr_mask 0xc -client_lib '{client};;-offline -outdir \"{output}\"'");
        let status = Command::new(std::env::current_exe()?)
            .arg("--worker")
            .arg(&core)
            .env("DYNAMORIO_OPTIONS", options)
            .status()?;
        if !status.success() {
            return Err(io::Error::other(format!(
                "DynamoRIO worker exited with {status}"
            )));
        }
        if !std::fs::read_dir(out)?.any(|entry| {
            entry.is_ok_and(|entry| {
                entry
                    .file_name()
                    .to_string_lossy()
                    .starts_with("drmemtrace.")
            })
        }) {
            return Err(io::Error::other(
                "Worker completed but produced no tracer directory",
            ));
        }
        Ok(())
    }

    fn simple_path(path: &Path) -> io::Result<&str> {
        path.to_str()
            .map(|path| path.strip_prefix("\\\\?\\").unwrap_or(path))
            .filter(|path| !path.contains(['\'', '"', ';']))
            .ok_or_else(|| io::Error::other("Path cannot be embedded in DynamoRIO options"))
    }

    #[cfg(gatekit_dynamorio_static)]
    fn app_api(_: &Path) -> io::Result<AppApi> {
        Ok((
            dr_app_setup_and_start,
            dr_app_stop_and_cleanup,
            dr_app_running_under_dynamorio,
        ))
    }

    #[cfg(not(gatekit_dynamorio_static))]
    fn app_api(core: &Path) -> io::Result<AppApi> {
        let path: Vec<_> = OsStr::new(simple_path(core)?)
            .encode_wide()
            .chain([0])
            .collect();
        // The fixture loads only its supplied local release DLL. The path is NUL-terminated.
        let module = unsafe { LoadLibraryW(path.as_ptr()) };
        if module.is_null() {
            return Err(io::Error::last_os_error());
        }
        let resolve = |name: &std::ffi::CStr| -> io::Result<*mut c_void> {
            // Module remains loaded throughout the fixture and each name is NUL-terminated.
            let address = unsafe { GetProcAddress(module, name.as_ptr().cast()) };
            if address.is_null() {
                Err(io::Error::last_os_error())
            } else {
                Ok(address)
            }
        };
        // These exact signatures match the bundled x64 dr_app.h application ABI.
        Ok(unsafe {
            (
                std::mem::transmute::<*mut c_void, unsafe extern "C" fn() -> i32>(resolve(
                    c"dr_app_setup_and_start",
                )?),
                std::mem::transmute::<*mut c_void, unsafe extern "C" fn()>(resolve(
                    c"dr_app_stop_and_cleanup",
                )?),
                std::mem::transmute::<*mut c_void, unsafe extern "C" fn() -> bool>(resolve(
                    c"dr_app_running_under_dynamorio",
                )?),
            )
        })
    }

    fn worker(core: &Path) -> io::Result<()> {
        let (start, stop, running) = app_api(core)?;
        let (mut before_cell, mut inside_cell, mut after_cell) = (0_u64, 0_u64, 0_u64);
        workload(&mut before_cell);
        println!(
            "pid={} before_cell={:p} inside_cell={:p} after_cell={:p}",
            std::process::id(),
            &before_cell,
            &inside_cell,
            &after_cell
        );
        // All control calls are on the same worker thread, with no app-owned concurrency.
        let before = unsafe { running() };
        eprintln!("running_before_start={before}");
        let result = unsafe { start() };
        if result != 0 {
            return Err(io::Error::other(format!(
                "dr_app_setup_and_start returned {result}"
            )));
        }
        let inside = unsafe { running() };
        workload(&mut inside_cell);
        unsafe { stop() };
        let after = unsafe { running() };
        workload(&mut after_cell);
        println!(
            "running={before}/{inside}/{after} results={before_cell}/{inside_cell}/{after_cell}"
        );
        if before || !inside || after || [before_cell, inside_cell, after_cell] != [32; 3] {
            return Err(io::Error::other(
                "App API did not produce the expected bounded transition",
            ));
        }
        Ok(())
    }
}
