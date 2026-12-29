use gatekit_session::inspector::tasks::MAX_WASM;
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::{
    collections::VecDeque,
    fs,
    io::{self, Read},
    os::windows::io::AsRawHandle,
    path::{Path, PathBuf},
    process::{Command, Stdio},
    sync::atomic::{AtomicU64, Ordering},
    time::Instant,
};
use wasmi::{Config, Engine, Linker, Module, Store, StoreLimitsBuilder};
use windows_sys::Win32::{
    Foundation::{WAIT_OBJECT_0, WAIT_TIMEOUT},
    System::Threading::WaitForSingleObject,
};

const FLAGS: &[&str] = &[
    "--edition=2024",
    "--crate-type=cdylib",
    "--target=wasm32-unknown-unknown",
    "-Cpanic=abort",
    "-Cstrip=debuginfo",
    "-Cincremental=cache",
    "--error-format=short",
];
// Inlining async and JSON helpers leaves fuel for user code at first poll.
// Retain checked arithmetic when optimizing a task.
const TASK_FLAGS: &[&str] = &["-Copt-level=1", "-Coverflow-checks=yes"];
const CELL_FLAGS: &[&str] = &["-Copt-level=0"];
const TRANSFER: usize = 1 << 20;
const TOOLCHAIN: &str = include_str!("../../../../../../rust-toolchain.toml");

fn error(e: impl std::fmt::Display) -> String {
    e.to_string()
}

fn physical(path: &Path) -> Result<fs::Metadata, String> {
    let metadata = path.symlink_metadata().map_err(error)?;
    #[cfg(windows)]
    let linked = {
        use std::os::windows::fs::MetadataExt;
        metadata.file_attributes() & 0x400 != 0
    };
    #[cfg(not(windows))]
    let linked = metadata.is_symlink();
    if linked {
        return Err(format!("Unexpected link at {}", path.display()));
    }
    Ok(metadata)
}

fn directory(path: &Path) -> Result<PathBuf, String> {
    let path = std::path::absolute(path).map_err(error)?;
    for part in path.ancestors() {
        if !physical(part)?.is_dir() {
            return Err(format!("Not a directory: {}", part.display()));
        }
    }
    path.canonicalize().map_err(error)
}

fn size(path: &Path) -> Result<u64, String> {
    let metadata = physical(path)?;
    if !metadata.is_dir() {
        return Ok(metadata.len());
    }
    let mut total = 0;
    for item in path.read_dir().map_err(error)? {
        total += size(&item.map_err(error)?.path())?;
    }
    Ok(total)
}

fn command(tool: &Path) -> Command {
    let mut cmd = Command::new(tool);
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        cmd.creation_flags(0x0800_0000); // CREATE_NO_WINDOW
    }
    cmd
}

fn diagnostics(mut pipe: impl Read) -> io::Result<Vec<u8>> {
    // Keep draining after the cap so a verbose compiler cannot stall on a
    // full pipe. The final editor message is smaller still.
    let mut bytes = Vec::new();
    pipe.by_ref().take(64 << 10).read_to_end(&mut bytes)?;
    io::copy(&mut pipe, &mut io::sink())?;
    Ok(bytes)
}

#[test]
fn verbose_compiler_is_drained_without_retaining_unbounded_diagnostics() {
    let mut pipe = io::Cursor::new(vec![42; 256 << 10]);
    assert_eq!(diagnostics(&mut pipe).unwrap(), vec![42; 64 << 10]);
    assert_eq!(pipe.position(), 256 << 10);
}

#[test]
#[ignore = "requires a built gatekit-cell library and the pinned Rust compiler"]
fn stalled_compiler_does_not_block_another_build() -> Result<(), String> {
    let mut cells = super::Session::new(std::env::current_exe().unwrap().parent().unwrap())?;
    let tool = Toolchain::discover(&cells.compiler.library)?;
    // Keep rustc's input open without sending source. The timeout may only
    // reject this build, never substitute a result for the next one.
    let mut cmd = command(&tool.rustc);
    cmd.arg("-")
        .current_dir(&cells.compiler.root)
        .stdin(Stdio::piped());
    assert_eq!(
        run_compiler(&mut cmd, 100),
        Err("Rust compilation exceeded 100 ms".into())
    );
    cells.compile_task(&super::Task::parse(":task\nemit(7);")?.unwrap(), true)?;
    Ok(())
}

fn run_compiler(cmd: &mut Command, budget_ms: u32) -> Result<(), String> {
    let mut child = cmd
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(error)?;
    let pipe = child.stderr.take().unwrap();
    let reader = std::thread::Builder::new().spawn(move || diagnostics(pipe));
    let reader = match reader {
        Ok(reader) => reader,
        Err(e) => {
            let _ = child.kill();
            let _ = child.wait();
            return Err(error(e));
        }
    };
    // The child owns the handle through wait(). This runs only in Tools.
    let wait = unsafe { WaitForSingleObject(child.as_raw_handle(), budget_ms) };
    if wait != WAIT_OBJECT_0 {
        let reason = if wait == WAIT_TIMEOUT {
            format!("Rust compilation exceeded {budget_ms} ms")
        } else {
            error(io::Error::last_os_error())
        };
        child.kill().map_err(error)?;
        child.wait().map_err(error)?;
        let _ = reader.join();
        return Err(reason);
    }
    let status = child.wait().map_err(error)?;
    let stderr = reader
        .join()
        .map_err(|_| "Compiler diagnostics unavailable")?
        .map_err(error)?;
    if status.success() {
        return Ok(());
    }
    let diagnostics = String::from_utf8_lossy(&stderr);
    let detail = diagnostics
        .lines()
        .filter(|line| {
            // rustc may append a help suggestion to a warning on the same line.
            // Only return errors, without the generated wrapper's warning count.
            line.contains(": error[")
                || line.contains(": error:")
                || (line.starts_with("error") && !line.starts_with("error: aborting"))
        })
        .take(8)
        .collect::<Vec<_>>()
        .join("\n");
    let detail = if detail.is_empty() {
        &diagnostics
    } else {
        detail.as_str()
    };
    Err(format!(
        "Rust compilation failed: {}",
        detail.chars().take(4096).collect::<String>()
    ))
}

struct Toolchain {
    rustc: PathBuf,
    library: PathBuf,
    inputs: Sha256,
    // Keep the compiler's inputs stable while cached code refers to them.
    _libraries: Vec<fs::File>,
}

impl Toolchain {
    fn discover(library: &Path) -> Result<Self, String> {
        let library = directory(library)
            .map_err(|e| format!("Missing workbench library at {}: {e}", library.display()))?;
        let pin = TOOLCHAIN
            .lines()
            .find_map(|line| line.strip_prefix("channel = "))
            .ok_or("Missing Rust toolchain pin")?
            .trim_matches('"');
        let rustc = command(Path::new("rustup"))
            .args(["which", "--toolchain", pin, "rustc"])
            .output()
            .map_err(|e| format!("rustup unavailable: {e}"))?;
        if !rustc.status.success() {
            return Err(format!(
                "Install Rust {pin} and its wasm32-unknown-unknown target"
            ));
        }
        let rustc = PathBuf::from(String::from_utf8(rustc.stdout).map_err(error)?.trim());
        let version = command(&rustc).arg("-vV").output().map_err(error)?;
        if !version.status.success()
            || !String::from_utf8_lossy(&version.stdout)
                .lines()
                .any(|line| line == format!("release: {pin}"))
        {
            return Err(format!("Expected rustc {pin}"));
        }
        let mut inputs = Sha256::new();
        inputs.update(version.stdout);
        inputs.update(FLAGS.join("\n"));
        let mut libraries = library
            .read_dir()
            .map_err(error)?
            .map(|e| e.map(|item| item.path()))
            .collect::<Result<Vec<_>, _>>()
            .map_err(error)?;
        libraries.sort();
        if !libraries.contains(&library.join("libgatekit_cell.rlib")) {
            return Err("Missing libgatekit_cell.rlib in the Tools cells directory".into());
        }
        let mut pinned = Vec::new();
        for path in libraries {
            if path.extension().is_none_or(|e| e != "rlib") {
                continue;
            }
            let meta = physical(&path)?;
            if !meta.is_file() || meta.len() > 64 << 20 {
                return Err(format!("Invalid library at {}", path.display()));
            }
            let mut open = fs::OpenOptions::new();
            open.read(true);
            #[cfg(windows)]
            {
                use std::os::windows::fs::OpenOptionsExt;
                open.share_mode(1); // FILE_SHARE_READ
            }
            let mut file = open.open(&path).map_err(error)?;
            let mut hash = Sha256::new();
            std::io::copy(&mut file, &mut hash).map_err(error)?;
            inputs.update(path.file_name().unwrap().as_encoded_bytes());
            inputs.update(hash.finalize());
            pinned.push(file);
        }
        Ok(Self {
            rustc,
            library,
            inputs,
            _libraries: pinned,
        })
    }
}

#[derive(Clone)]
enum Artifact {
    Cell(Module),
    Task(Vec<u8>),
}

pub(super) struct Compiler {
    root: PathBuf,
    library: PathBuf,
    tools: Option<Toolchain>,
    config: Config,
    cache: VecDeque<([u8; 32], Artifact)>,
    pub(super) compilations: u64,
    pub(super) hits: u64,
    pub(super) compile_us: u64,
}

impl Compiler {
    pub(super) fn new(workspace: &Path, library: &Path) -> Result<Self, String> {
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let workspace = directory(workspace)?;
        let id = NEXT.fetch_add(1, Ordering::Relaxed);
        let root = workspace.join(format!("cells-{}-{id}", std::process::id()));
        fs::create_dir(&root).map_err(error)?;
        let mut config = Config::default();
        config.consume_fuel(true);
        Ok(Self {
            root,
            library: library.to_owned(),
            tools: None,
            config,
            cache: VecDeque::new(),
            compilations: 0,
            hits: 0,
            compile_us: 0,
        })
    }

    #[cfg(test)]
    pub(super) fn newest(&self) -> &Module {
        let Artifact::Cell(module) = &self.cache.back().unwrap().1 else {
            panic!("Expected a cell")
        };
        module
    }

    pub(super) fn compile(&mut self, source: &str) -> Result<Module, String> {
        let Artifact::Cell(module) = self.artifact(source, false)? else {
            unreachable!()
        };
        Ok(module)
    }

    pub(super) fn task(&mut self, source: &str) -> Result<Vec<u8>, String> {
        let Artifact::Task(bytes) = self.artifact(source, true)? else {
            unreachable!()
        };
        Ok(bytes)
    }

    fn artifact(&mut self, source: &str, task: bool) -> Result<Artifact, String> {
        if self.tools.is_none() {
            self.tools = Some(Toolchain::discover(&self.library)?);
        }
        let tools = self.tools.as_ref().unwrap();
        let key: [u8; 32] = tools
            .inputs
            .clone()
            .chain_update(if task { TASK_FLAGS } else { CELL_FLAGS }.join("\n"))
            .chain_update(source)
            .finalize()
            .into();
        if let Some(index) = self.cache.iter().position(|(hash, _)| hash == &key) {
            let (_, module) = self.cache.remove(index).unwrap();
            self.cache.push_back((key, module.clone()));
            self.hits += 1;
            return Ok(module);
        }
        self.compilations += 1;
        let start = Instant::now();
        let module = self.build(tools, source, task);
        self.compile_us += start.elapsed().as_micros() as u64;
        let module = module?;
        if self.cache.len() == 8 {
            self.cache.pop_front();
        }
        self.cache.push_back((key, module.clone()));
        Ok(module)
    }

    fn build(&self, tools: &Toolchain, source: &str, task: bool) -> Result<Artifact, String> {
        let root = &self.root;
        if directory(root)? != *root {
            return Err("Cell output directory changed".into());
        }
        let cache = root.join("cache");
        if cache.try_exists().map_err(error)? && size(&cache)? > 128 << 20 {
            fs::remove_dir_all(&cache).map_err(error)?;
        }
        let input = root.join("cell.rs");
        let output = root.join(format!("cell-{}.wasm", self.compilations));
        std::io::Write::write_all(
            &mut fs::File::create_new(&input).map_err(error)?,
            source.as_bytes(),
        )
        .map_err(error)?;
        let run = run_compiler(
            command(&tools.rustc)
                .current_dir(root)
                .stdin(Stdio::null())
                .env("TEMP", root)
                .env("TMP", root)
                .args(FLAGS)
                .args(if task { TASK_FLAGS } else { CELL_FLAGS })
                .arg("--extern")
                .arg(format!(
                    "gatekit_cell={}",
                    tools.library.join("libgatekit_cell.rlib").display()
                ))
                .arg("-L")
                .arg(&tools.library)
                .arg("cell.rs")
                .arg("-o")
                .arg(&output),
            60_000,
        );
        fs::remove_file(input).map_err(error)?;
        run?;
        let mut bytes = Vec::new();
        let limit = if task { MAX_WASM } else { 8 << 20 };
        fs::File::open(&output)
            .map_err(error)?
            .take(limit as u64 + 1)
            .read_to_end(&mut bytes)
            .map_err(error)?;
        fs::remove_file(output).map_err(error)?;
        if bytes.len() > limit {
            return Err(format!("Wasm module exceeds {limit} bytes"));
        }
        // Wasmi keeps translated functions on the engine. Give each compiled
        // module its own engine so eviction really releases its code once
        // the last subscriber has retired.
        let module = Module::new(&Engine::new(&self.config), bytes.as_slice()).map_err(error)?;
        if module.imports().next().is_some() {
            return Err("Import-free Rust cell required".into());
        }
        // Only Host instantiates a task. Keep its validated bytes in the
        // same bounded LRU as ordinary cells, including preview builds.
        Ok(if task {
            Artifact::Task(bytes)
        } else {
            Artifact::Cell(module)
        })
    }
}

impl Drop for Compiler {
    fn drop(&mut self) {
        if directory(&self.root).as_ref() == Ok(&self.root) && size(&self.root).is_ok() {
            if let Err(e) = fs::remove_dir_all(&self.root) {
                eprintln!("Cannot retire {}: {e}", self.root.display());
            }
        } else {
            eprintln!("Cell directory changed, retained {}", self.root.display());
        }
    }
}

/// Every call gets a fresh memory and a fuel budget, including event delivery.
pub(super) fn call(module: &Module, packet: &Value) -> Result<Value, String> {
    let data = serde_json::to_vec(packet).map_err(error)?;
    if data.len() > TRANSFER {
        return Err("Cell input exceeds 1 MiB".into());
    }
    let engine = module.engine();
    let limits = StoreLimitsBuilder::new()
        .memory_size(32 << 20)
        .tables(1)
        .instances(1)
        .memories(1)
        .build();
    let mut store = Store::new(engine, limits);
    store.limiter(|limits| limits);
    store.set_fuel(400_000_000).map_err(error)?;
    let vm = Linker::new(engine)
        .instantiate_and_start(&mut store, module)
        .map_err(error)?;
    let memory = vm
        .get_memory(&store, "memory")
        .ok_or("Missing cell memory")?;
    let offset = vm
        .get_typed_func::<(), i32>(&store, "buffer")
        .map_err(error)?
        .call(&mut store, ())
        .map_err(error)? as usize;
    memory.write(&mut store, offset, &data).map_err(error)?;
    let n = vm
        .get_typed_func::<i32, i32>(&store, "run")
        .map_err(error)?
        .call(&mut store, data.len() as i32)
        .map_err(|e| format!("Cell failed before commit: {e}"))? as usize;
    if n > TRANSFER {
        return Err("Cell output exceeds 1 MiB".into());
    }
    let mut bytes = vec![0; n];
    memory.read(&store, offset, &mut bytes).map_err(error)?;
    serde_json::from_slice(&bytes).map_err(error)
}
