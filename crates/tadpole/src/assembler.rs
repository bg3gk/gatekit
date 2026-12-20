//! Shell-free NASM adapter for arbitrary x64 assembly. Source/listing/diagnostics remain reviewable.
use crate::{Result, error};
use serde::{Deserialize, Serialize};
use std::{
    path::PathBuf,
    process::{Command, Stdio},
    time::{Duration, Instant},
};

pub fn packaged_nasm() -> Result<PathBuf> {
    let exe = std::env::current_exe()?;
    let root = exe
        .parent()
        .ok_or_else(|| error("Tadpole executable has no directory"))?;
    Ok(root.join("tools/nasm/nasm.exe"))
}

#[derive(Deserialize)]
pub struct Request {
    pub executable: PathBuf,
    pub directory: PathBuf,
    pub address: u64,
    pub source: String,
    #[serde(default = "timeout")]
    pub timeout_ms: u64,
    #[serde(default = "output_limit")]
    pub max_output: usize,
}
fn timeout() -> u64 {
    30000
}
fn output_limit() -> usize {
    1024 * 1024
}
#[derive(Serialize)]
pub struct Assembly {
    pub address: u64,
    pub bytes: Vec<u8>,
    pub hex: String,
    pub listing: PathBuf,
    pub diagnostics: PathBuf,
    pub instructions: Vec<crate::analysis::Instruction>,
    pub note: &'static str,
}
struct Child(std::process::Child);
impl Drop for Child {
    fn drop(&mut self) {
        if !matches!(self.0.try_wait(), Ok(Some(_))) {
            let _ = self.0.kill();
            let _ = self.0.wait();
        }
    }
}
pub fn assemble(request: &Request) -> Result<Assembly> {
    if !request.executable.is_absolute()
        || !request.executable.is_file()
        || request.source.len() > 1024 * 1024
        || request.timeout_ms == 0
        || request.timeout_ms > 60000
        || request.max_output == 0
        || request.max_output > 16 * 1024 * 1024
    {
        return Err(error(
            "assembler requires absolute NASM executable, source <=1MiB, timeout 1..60000, max_output 1..16MiB",
        ));
    }
    std::fs::create_dir(&request.directory)?;
    let directory = std::fs::canonicalize(&request.directory)?;
    let source = directory.join("source.asm");
    let output = directory.join("output.bin");
    let listing = directory.join("listing.txt");
    let diagnostics = directory.join("diagnostics.txt");
    std::fs::write(
        &source,
        format!("BITS 64\nORG 0x{:x}\n{}", request.address, request.source),
    )?;
    let log = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&diagnostics)?;
    let mut command = Command::new(&request.executable);
    command
        .current_dir(&directory)
        .env("TEMP", &directory)
        .env("TMP", &directory)
        .arg("-f")
        .arg("bin")
        .arg("-o")
        .arg(&output)
        .arg("-l")
        .arg(&listing)
        .arg(&source)
        .stdin(Stdio::null())
        .stdout(Stdio::from(log.try_clone()?))
        .stderr(Stdio::from(log));
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        command.creation_flags(0x08000000);
    }
    let mut child = Child(command.spawn()?);
    let start = Instant::now();
    let status = loop {
        if let Some(status) = child.0.try_wait()? {
            break status;
        }
        if start.elapsed() > Duration::from_millis(request.timeout_ms)
            || std::fs::metadata(&output).is_ok_and(|m| m.len() > request.max_output as u64)
            || std::fs::metadata(&listing).is_ok_and(|m| m.len() > 64 * 1024 * 1024)
        {
            child.0.kill()?;
            child.0.wait()?;
            return Err(error(format!(
                "assembler exceeded time/artifact budget; evidence in {}",
                directory.display()
            )));
        }
        std::thread::sleep(Duration::from_millis(10));
    };
    if !status.success() {
        return Err(error(format!(
            "NASM failed: {status}; diagnostics {}",
            diagnostics.display()
        )));
    }
    if std::fs::metadata(&output)?.len() > request.max_output as u64 {
        return Err(error("assembly exceeds max_output"));
    }
    let bytes = std::fs::read(output)?;
    request
        .address
        .checked_add(bytes.len() as u64)
        .ok_or_else(|| error("assembled extent overflow"))?;
    Ok(Assembly {
        address: request.address,
        hex: crate::analysis::hex(&bytes),
        instructions: crate::analysis::disassemble(&bytes, request.address),
        bytes,
        listing,
        diagnostics,
        note: "NASM flat binary; source can contain data/directives; linear disassembly does not establish code/data boundaries; artifacts only, no target writes",
    })
}
