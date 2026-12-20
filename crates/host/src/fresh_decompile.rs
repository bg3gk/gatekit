//! Bounded offline analysis of bytes already captured by a qualified provider.
use sha2::{Digest, Sha256};
use std::{
    fs::{self, File},
    io::{self, Read, Write},
    path::{Path, PathBuf},
    process::{self, Command, Stdio},
    thread,
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

const TOOL_SHA: &str = "5441b6e8da5cca9fe03f1a6d9012d7c0795623e21d64075ed06cb5e03341c623";
const CRYPTO_SHA: &str = "f612645fd56900705ed6352ac6260c8956cbdc61a350a68482ca43a048361894";
const MAX_OUTPUT: u64 = 65536;

fn pin(path: &Path, expected: &str) -> io::Result<File> {
    let mut options = File::options();
    options.read(true);
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        options.share_mode(1);
    }
    let mut file = options.open(path)?;
    if !file.metadata()?.is_file() || file.metadata()?.len() > 32 * 1024 * 1024 {
        return Err(io::Error::other("Unexpected RetDec artifact size or type"));
    }
    let mut hash = Sha256::new();
    io::copy(&mut file, &mut hash)?;
    if format!("{:x}", hash.finalize()) != expected {
        return Err(io::Error::other(
            "RetDec or its OpenSSL dependency differs from the qualified release",
        ));
    }
    Ok(file)
}

pub struct RetDec {
    tool: PathBuf,
    work: PathBuf,
    _tool: File,
    _crypto: File,
}

impl RetDec {
    pub fn open(tool: &Path, work: &Path) -> io::Result<Self> {
        let tool = tool.canonicalize()?;
        let work = work.canonicalize()?;
        let parent = tool
            .parent()
            .ok_or_else(|| io::Error::other("RetDec has no dependency directory"))?;
        let crypto = pin(&parent.join("libcrypto-1_1-x64.dll"), CRYPTO_SHA)?;
        let held = pin(&tool, TOOL_SHA)?;
        Ok(Self {
            tool,
            work,
            _tool: held,
            _crypto: crypto,
        })
    }

    /// Analyze captured bytes only. RVA-based offsets preserve relative targets.
    /// The supplied entry, function boundary, calling convention and types are inferred.
    pub fn render(&self, rva: u32, bytes: &[u8]) -> io::Result<String> {
        if !(1..=512).contains(&bytes.len()) || rva.checked_add(bytes.len() as u32).is_none() {
            return Err(io::Error::other(
                "Need one complete observed span of 1–512 bytes",
            ));
        }
        let unique = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_err(io::Error::other)?
            .as_nanos();
        let directory = self
            .work
            .join(format!("gatekit-retdec-{}-{unique}", process::id()));
        fs::create_dir(&directory)?;
        let directory = directory.canonicalize()?;
        let input = directory.join("captured.bin");
        let output = directory.join("inferred.c");
        File::options()
            .create_new(true)
            .write(true)
            .open(&input)?
            .write_all(bytes)?;
        let location = format!("{rva:#x}");
        let mut child = Command::new(&self.tool)
            .current_dir(&directory)
            .args([
                "--mode",
                "raw",
                "--arch",
                "x86-64",
                "--endian",
                "little",
                "--bit-size",
                "64",
                "--raw-section-vma",
                &location,
                "--raw-entry-point",
                &location,
                "--timeout",
                "20",
                "--disable-static-code-detection",
                "--cleanup",
                "-o",
                "inferred.c",
                "captured.bin",
            ])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()?;
        let stop = Instant::now() + Duration::from_secs(22);
        let status = loop {
            if let Some(status) = child.try_wait()? {
                break status;
            }
            let timeout = Instant::now() >= stop;
            if timeout || fs::metadata(&output).is_ok_and(|info| info.len() > MAX_OUTPUT) {
                let _ = child.kill();
                let _ = child.wait();
                let kind = if timeout {
                    io::ErrorKind::TimedOut
                } else {
                    io::ErrorKind::InvalidData
                };
                return Err(io::Error::new(
                    kind,
                    "RetDec exceeded the analysis time or output limit",
                ));
            }
            thread::sleep(Duration::from_millis(20));
        };
        if !status.success() {
            return Err(io::Error::other(format!("RetDec exited {status}")));
        }
        let mut c = String::new();
        let length = File::open(output)?
            .take(MAX_OUTPUT + 1)
            .read_to_string(&mut c)?;
        if length == 0 || length as u64 > MAX_OUTPUT {
            return Err(io::Error::other(
                "Fresh inferred output is empty or oversized",
            ));
        }
        let sha = Sha256::digest(bytes);
        Ok(format!(
            "view=fresh-inferred-c\nmethod=retdec-v5.0-raw-x86-64\ninput_sha256={sha:x}\ntool_sha256={TOOL_SHA}\ncrypto_sha256={CRYPTO_SHA}\ninput_rva={rva:#x}\ninput_length={}\nentry_and_extent=unqualified-assumptions\ncalling_and_variable_types=inferred\nexternal_dependencies=unresolved\n{c}",
            bytes.len()
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    #[ignore = "requires pinned portable RetDec, its workspace dependency and a retained raw capture"]
    fn qualified_tool_analyzes_a_retained_raw_capture() -> io::Result<()> {
        let from_env = |key| {
            std::env::var_os(key)
                .map(PathBuf::from)
                .ok_or_else(|| io::Error::other(key))
        };
        let tool = RetDec::open(
            &from_env("GATEKIT_RETDEC_TEST_TOOL")?,
            &from_env("GATEKIT_RETDEC_TEST_WORK")?,
        )?;
        let raw = fs::read(from_env("GATEKIT_RETDEC_TEST_RAW")?)?;
        let report = tool.render(0x2109030, &raw)?;
        assert!(report.contains("input_length=278"));
        assert!(report.contains(
            "input_sha256=2c4bc3a46cc6a2588388c58ffd59d97b426085ca9317362edead54676c5112f6"
        ));
        assert!(report.contains("calling_and_variable_types=inferred"));
        assert!(report.contains("int64_t entry_point("));
        Ok(())
    }
}
