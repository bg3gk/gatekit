//! Shell-free Ghidra integration with isolated caches, preserved projects and actual C output.
mod names;
use crate::{Result, error};
use gatekit_candlekeep::Store;
pub use names::{Markup, Reference, Role};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{
    io::Write,
    path::{Path, PathBuf},
    process::{Command, Stdio},
    time::{Duration, Instant},
};

/// DLL and Rust clients use the Tadpole worker beside the owning module.
/// Only Tadpole itself accepts the private JVM invocation.
pub fn worker() -> Result<PathBuf> {
    use std::os::windows::ffi::OsStringExt;
    use windows_sys::Win32::System::LibraryLoader::*;
    let mut module = std::ptr::null_mut();
    let mut path = [0u16; 32768];
    // The address is in this loaded module. The unchanged reference count
    // leaves ownership with the caller for the duration of this operation.
    let len = unsafe {
        if GetModuleHandleExW(
            GET_MODULE_HANDLE_EX_FLAG_FROM_ADDRESS | GET_MODULE_HANDLE_EX_FLAG_UNCHANGED_REFCOUNT,
            worker as *const () as _,
            &mut module,
        ) == 0
        {
            return Err(std::io::Error::last_os_error().into());
        }
        GetModuleFileNameW(module, path.as_mut_ptr(), path.len() as u32) as usize
    };
    if len == 0 || len >= path.len() {
        return Err(error("Could not resolve the Tadpole module"));
    }
    Ok(worker_for(PathBuf::from(std::ffi::OsString::from_wide(
        &path[..len],
    ))))
}

fn worker_for(mut module: PathBuf) -> PathBuf {
    if !module
        .file_name()
        .is_some_and(|file| file.eq_ignore_ascii_case("tadpole.exe"))
    {
        module.set_file_name("tadpole.exe");
    }
    module
}

pub fn packaged_tools() -> Result<(PathBuf, PathBuf)> {
    let exe = worker()?;
    let root = exe
        .parent()
        .ok_or_else(|| error("Tadpole executable has no directory"))?;
    let tools = root.join("tools");
    Ok((tools.join("jdk/bin/java.exe"), tools.join("ghidra")))
}

/// Check the bundled backend without starting a worker or opening a process.
pub fn packaged_ready() -> bool {
    packaged_tools().is_ok_and(|(java, installation)| {
        jvm(&java).is_ok()
            && worker().is_ok_and(|exe| exe.is_file())
            && is_installation(&installation)
    })
}

// A DLL consumer can load Tadpole with a verbatim Windows path. The JVM
// derives its module image from the spelling passed to LoadLibrary. Resolve
// a DOS spelling for Java only when both names identify the same path.
fn java_path(path: &Path) -> Result<PathBuf> {
    use std::os::windows::ffi::{OsStrExt, OsStringExt};
    use std::path::{Component, Prefix};
    let full = std::path::absolute(path)?;
    if let Some(Component::Prefix(prefix)) = full.components().next()
        && matches!(prefix.kind(), Prefix::VerbatimDisk(_))
    {
        let units = full.as_os_str().encode_wide().skip(4).collect::<Vec<_>>();
        let ordinary = std::path::absolute(std::ffi::OsString::from_wide(&units))?;
        if ordinary.canonicalize()? != full.canonicalize()? {
            return Err(error(
                "The JVM path would identify a different filesystem entry",
            ));
        }
        return Ok(ordinary);
    }
    Ok(full)
}

pub fn is_installation(path: &Path) -> bool {
    path.join("Ghidra/Framework/Utility/lib/Utility.jar")
        .is_file()
}
pub fn jvm(java: &Path) -> Result<PathBuf> {
    let vm = java
        .parent()
        .ok_or_else(|| error("Missing JDK bin directory"))?
        .join("server/jvm.dll");
    if !java.is_file() || !vm.is_file() {
        return Err(error(
            "The selected JDK requires java.exe and server/jvm.dll",
        ));
    }
    Ok(vm)
}

#[derive(Clone, Deserialize, Serialize)]
pub struct DecompileRequest {
    pub java: PathBuf,
    pub installation: PathBuf,
    pub project_dir: PathBuf,
    pub project: String,
    pub binary: PathBuf,
    pub address: String,
    pub output: Option<PathBuf>,
    #[serde(default)]
    pub inline: bool,
    #[serde(default)]
    pub reuse: bool,
    #[serde(default)]
    pub reanalyze: bool,
    #[serde(default)]
    pub function_size: Option<u64>,
    #[serde(default = "default_heap")]
    pub heap_mb: u32,
    #[serde(default = "default_timeout")]
    pub timeout_ms: u64,
}
fn default_heap() -> u32 {
    2048
}
fn default_timeout() -> u64 {
    300_000
}
struct ChildGuard(std::process::Child);
impl Drop for ChildGuard {
    fn drop(&mut self) {
        if !matches!(self.0.try_wait(), Ok(Some(_))) {
            let _ = self.0.kill();
            let _ = self.0.wait();
        }
    }
}
pub fn decompile(r: &DecompileRequest, catalog: Option<&Store>) -> Result<Value> {
    run(r, catalog, None)
}

// Preserve references even when the original catalog had no matching name.
// Replaying a listing never imports anything into Ghidra or Candlekeep.
#[derive(Serialize, Deserialize)]
pub(crate) struct Listing {
    image_sha256: String,
    size: u64,
    code: String,
    markup: Markup,
}

impl Listing {
    pub(crate) fn refresh(&self, sha: &str, rva: u64, size: u64, store: &Store) -> Result<Value> {
        if self.image_sha256 != sha
            || self.size != size
            || u64::from(self.markup.entry) != rva
            || self.code.trim().is_empty()
        {
            return Err(error(
                "Saved listing does not match the image and function range",
            ));
        }
        let (code, report) = names::annotate(&self.code, &self.markup, sha, store)?;
        Ok(json!({"code":code, "candlekeep":report}))
    }
}

pub(crate) fn run(
    r: &DecompileRequest,
    catalog: Option<&Store>,
    save: Option<(&Path, u64)>,
) -> Result<Value> {
    if !(256..=32768).contains(&r.heap_mb)
        || r.function_size.is_some_and(|s| s == 0 || s > 1024 * 1024)
    {
        return Err(error(
            "Ghidra heap_mb 256..32768 and optional function_size 1..1MiB required",
        ));
    }
    if r.output.as_ref().is_some_and(|output| output.exists()) {
        return Err(error("decompiler output exists"));
    }
    jvm(&r.java)?;
    if !r.binary.is_file() || !is_installation(&r.installation) {
        return Err(error("The input binary and Ghidra installation must exist"));
    }
    if r.timeout_ms == 0 || r.timeout_ms > 3_600_000 {
        return Err(error("timeout_ms must be 1..3600000"));
    }
    if r.project.is_empty()
        || r.project.contains(['/', '\\', ':'])
        || r.project == "."
        || r.project == ".."
    {
        return Err(error("invalid project name"));
    }
    let mut pin_options = std::fs::OpenOptions::new();
    pin_options.read(true);
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        pin_options.share_mode(1);
    }
    let _input_pin = pin_options.open(&r.binary)?;
    std::fs::create_dir_all(&r.project_dir)?;
    let project_dir = java_path(&r.project_dir)?;
    let cache = project_dir.join("tadpole-ghidra-runtime");
    let temp = cache.join("temp");
    std::fs::create_dir_all(&temp)?;
    let image_hash = crate::analysis::file_sha256(&r.binary)?;
    let binary_name = r
        .binary
        .file_name()
        .ok_or_else(|| error("binary filename missing"))?
        .to_string_lossy();
    let identity = cache.join(format!("{}-{}.sha256", r.project, binary_name));
    if r.reuse
        && std::fs::read_to_string(&identity)
            .map(|s| s.trim() != image_hash)
            .unwrap_or(true)
    {
        return Err(error(
            "cached Ghidra project identity missing or image hash mismatch; import into a fresh project",
        ));
    }
    if !r.reuse {
        if identity.exists() {
            if std::fs::read_to_string(&identity)?.trim() != image_hash {
                return Err(error("project image identity mismatch"));
            }
        } else {
            let mut marker = std::fs::OpenOptions::new()
                .write(true)
                .create_new(true)
                .open(&identity)?;
            marker.write_all(image_hash.as_bytes())?;
            marker.sync_all()?;
        }
    }
    use std::{
        hash::{BuildHasher, RandomState},
        os::windows::fs::OpenOptionsExt,
    };
    let token = RandomState::new().hash_one(0_u64);
    const FILE_FLAG_DELETE_ON_CLOSE: u32 = 0x0400_0000;
    const FILE_ATTRIBUTE_TEMPORARY: u32 = 0x100;
    let scratch = |name: &str, extension: &str| {
        std::fs::File::options()
            .create_new(true)
            .read(true)
            .write(true)
            .attributes(FILE_ATTRIBUTE_TEMPORARY)
            .custom_flags(FILE_FLAG_DELETE_ON_CLOSE)
            .open(temp.join(format!("{name}-{token:016x}.{extension}")))
    };
    let log_path = r.output.as_ref().map(|p| p.with_extension("ghidra.log"));
    let mut log = match &log_path {
        Some(path) => std::fs::File::create_new(path)?,
        None => scratch("diagnostics", "log")?,
    };
    // The JVM returns a single-use listing. Keep it in the selected project
    // and close it before publication. No catalog path crosses this boundary.
    let listing = scratch("listing", "json")?;
    let request = DecompileRequest {
        java: java_path(&r.java)?,
        binary: java_path(&r.binary)?,
        installation: java_path(&r.installation)?,
        output: None,
        project_dir,
        ..r.clone()
    };
    let input = serde_json::to_vec(&(&request, &image_hash, catalog.is_some(), token))?;
    let bin = request
        .java
        .parent()
        .ok_or_else(|| error("Missing JDK bin directory"))?;
    let mut paths = vec![bin.to_path_buf()];
    if let Some(path) = std::env::var_os("PATH") {
        paths.extend(std::env::split_paths(&path));
    }
    let mut cmd = Command::new(worker()?);
    cmd.arg("--ghidra-worker")
        .current_dir(&request.installation)
        // Native JVM startup runs before application-specific settings exist.
        .env("TEMP", &temp)
        .env("TMP", &temp)
        .env("TMPDIR", &temp)
        .env("PATH", std::env::join_paths(paths)?)
        .env_remove("JAVA_TOOL_OPTIONS")
        .env_remove("_JAVA_OPTIONS")
        .env_remove("JDK_JAVA_OPTIONS")
        .stdin(Stdio::piped())
        .stdout(Stdio::from(log.try_clone()?))
        .stderr(Stdio::from(log.try_clone()?));
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        cmd.creation_flags(0x08000000);
    }
    let mut child = ChildGuard(cmd.spawn()?);
    let mut diagnostics = || {
        use std::io::{Read, Seek, SeekFrom};
        if let Some(path) = &log_path {
            return format!("Log {}", path.display());
        }
        // Inline queries retain no per-request logs. Include a bounded tail
        // of worker diagnostics on failure, never on a successful response.
        let start = log.metadata().map_or(0, |m| m.len().saturating_sub(4096));
        let mut tail = Vec::new();
        if log.seek(SeekFrom::Start(start)).is_ok() {
            let _ = (&mut log).take(4096).read_to_end(&mut tail);
        }
        String::from_utf8_lossy(&tail).trim().to_owned()
    };
    let start = Instant::now();
    child
        .0
        .stdin
        .take()
        .ok_or_else(|| error("Missing worker input"))?
        .write_all(&input)?;
    let status = loop {
        if let Some(status) = child.0.try_wait()? {
            break status;
        }
        if start.elapsed() >= Duration::from_millis(r.timeout_ms) {
            child.0.kill()?;
            child.0.wait()?;
            return Err(error(format!("Ghidra timed out. {}", diagnostics())));
        }
        std::thread::sleep(Duration::from_millis(20));
    };
    if !status.success() {
        return Err(error(format!(
            "Ghidra failed ({status}). {}",
            diagnostics()
        )));
    }
    if crate::analysis::file_sha256(&r.binary)? != image_hash {
        return Err(error("input binary changed during Ghidra analysis"));
    }
    let (mut code, markup): (String, Option<Markup>) =
        serde_json::from_reader(std::io::BufReader::new(listing))?;
    if code.trim().is_empty() || markup.is_some() != catalog.is_some() {
        return Err(error("Incomplete Ghidra worker response"));
    }
    let mut result = json!({});
    if let (Some(markup), Some(store)) = (markup, catalog) {
        if let Some((path, rva)) = save {
            let size = r
                .function_size
                .ok_or_else(|| error("Missing function size"))?;
            let snapshot = Listing {
                image_sha256: image_hash.clone(),
                size,
                code,
                markup,
            };
            let annotated = snapshot.refresh(&image_hash, rva, size, store)?;
            let data = serde_json::to_vec(&snapshot)?;
            let mut out = std::fs::File::create_new(path)?;
            out.write_all(&data)?;
            out.sync_all()?;
            return Ok(annotated);
        }
        match names::annotate(&code, &markup, &image_hash, store) {
            Ok((text, report)) => {
                result["candlekeep"] = report;
                code = text;
            }
            Err(e) => result["candlekeep_error"] = json!(e.to_string()),
        }
    }
    if let Some(path) = &r.output {
        let mut out = std::fs::File::create_new(path)?;
        out.write_all(code.as_bytes())?;
        out.sync_all()?;
        result["output"] = json!(path);
    }
    if r.output.is_none() || r.inline {
        result["code"] = Value::String(code);
    }
    Ok(result)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn jvm_receives_a_local_path_even_when_the_module_was_canonicalized() -> Result<()> {
        let exe = std::env::current_exe()?.canonicalize()?;
        let ordinary = java_path(&exe)?;
        assert!(!ordinary.as_os_str().to_string_lossy().starts_with(r"\\?\"));
        assert_eq!(ordinary.canonicalize()?, exe);
        Ok(())
    }

    #[test]
    fn worker_is_tadpole_even_in_a_rust_or_abi_consumer() {
        let dir = Path::new("C:/fixture Ω");
        for binary in ["gatekit-dev.exe", "gatekit_tadpole.dll", "other.exe"] {
            assert_eq!(worker_for(dir.join(binary)), dir.join("tadpole.exe"));
        }
        assert_eq!(worker_for(dir.join("TadPole.EXE")), dir.join("TadPole.EXE"));
    }
}
