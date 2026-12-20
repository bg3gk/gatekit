//! Independent archive reads using the pinned Windows LSLib distribution.
use sha2::{Digest, Sha256};
use std::{
    error::Error,
    fmt::Write as _,
    fs, io,
    os::windows::fs::OpenOptionsExt,
    path::{Path, PathBuf},
    process::Command,
};

type Result<T> = std::result::Result<T, Box<dyn Error>>;
const FILES: &[(&str, &str)] = &[
    (
        "Divine.exe",
        "65c47a5050e55f686b55484a901a01d0f1a1d5ba0e776f65fec71d3e1b2a16b7",
    ),
    (
        "Divine.dll",
        "13c631770e5fcee21915e4ccfa18f3a77e9223b767c9dab201a7f9dfbb48a004",
    ),
    (
        "LSLib.dll",
        "5dfe246b93cbc95531e011dbf18478c665a9de4f922f8b4a2b73da5a865c76d0",
    ),
    (
        "LSLibNative.dll",
        "4f70edad1bf5d080f845e3bd467659485d82780fcfbbf534ba86d4eb1dd5dffa",
    ),
];

pub fn digest(mut input: impl io::Read) -> Result<String> {
    let mut hash = Sha256::new();
    io::copy(&mut input, &mut hash)?;
    Ok(format!("{:x}", hash.finalize()))
}

/// Deny write and delete sharing for the lifetime of the handle.
pub fn locked(path: &Path) -> io::Result<fs::File> {
    fs::OpenOptions::new().read(true).share_mode(1).open(path)
}

pub struct Decoder {
    executable: PathBuf,
    pub identity: String,
    _files: Vec<fs::File>,
}

impl Decoder {
    pub fn open(directory: &Path) -> Result<Self> {
        let directory = directory.canonicalize()?;
        let mut identity = String::from("LSLib release 1.20.4");
        let mut files = Vec::new();
        for &(name, expected) in FILES {
            let file = locked(&directory.join(name))?;
            if digest(&file)? != expected {
                return Err(format!("Unqualified decoder {name}").into());
            }
            write!(identity, "\n{name} {expected}")?;
            files.push(file);
        }
        Ok(Self {
            executable: directory.join("Divine.exe"),
            identity,
            _files: files,
        })
    }

    fn create(&self, action: &str, input: &Path, output: &Path, flags: &[&str]) -> Result<()> {
        if output.try_exists()? {
            return Err("Expected a new build output path".into());
        }
        let result = Command::new(&self.executable)
            .env("DOTNET_ROLL_FORWARD", "Major")
            .env("DOTNET_CLI_TELEMETRY_OPTOUT", "1")
            .args(["-g", "bg3", "-a", action])
            .args(flags)
            .arg("-s")
            .arg(input)
            .arg("-d")
            .arg(output)
            .status()?;
        if !result.success() || !output.is_file() {
            return Err(format!("Divine {action} failed ({result})").into());
        }
        Ok(())
    }

    pub fn build_package(&self, input: &Path, output: &Path) -> Result<()> {
        self.create("create-package", input, output, &["-c", "none"])
    }

    pub fn compile_localization(&self, input: &Path, output: &Path) -> Result<()> {
        self.create("convert-loca", input, output, &[])
    }

    /// Select a known virtual resource into a fresh private work file.
    pub fn extract(&self, archive: &Path, member: &str, destination: &Path) -> Result<()> {
        if destination.try_exists()? {
            return Err("Expected a fresh extraction destination".into());
        }
        let result = Command::new(&self.executable)
            .env("DOTNET_ROLL_FORWARD", "Major")
            .env("DOTNET_CLI_TELEMETRY_OPTOUT", "1")
            .args(["-g", "bg3", "-a", "extract-single-file", "-s"])
            .arg(archive)
            .args(["-f", member, "-d"])
            .arg(destination)
            .status()?;
        if !result.success() || !destination.is_file() {
            return Err(format!("Failed to extract {member}").into());
        }
        Ok(())
    }

    pub fn decode(&self, archive: &Path, member: Member, destination: &Path) -> Result<()> {
        let source_name = member.lsf();
        let binary = destination.join(source_name);
        let xml = destination.join(member.lsx());
        if binary.try_exists()? || xml.try_exists()? {
            return Err("Decoder requires fresh output paths".into());
        }
        for (action, source, target) in [
            ("extract-single-file", archive, binary.as_path()),
            ("convert-resource", binary.as_path(), xml.as_path()),
        ] {
            let mut cmd = Command::new(&self.executable);
            cmd.env("DOTNET_ROLL_FORWARD", "Major")
                .env("DOTNET_CLI_TELEMETRY_OPTOUT", "1")
                .args(["-g", "bg3", "-a", action, "-s"])
                .arg(source);
            if action == "extract-single-file" {
                cmd.args(["-f", source_name]);
            }
            let result = cmd.arg("-d").arg(target).status()?;
            if !result.success() || !target.is_file() {
                return Err(format!("Divine {action} {source_name} failed (exit {result})").into());
            }
        }
        Ok(())
    }
}

#[derive(Copy, Clone)]
pub enum Member {
    Meta,
    Globals,
}
impl Member {
    pub fn lsf(self) -> &'static str {
        match self {
            Self::Meta => "meta.lsf",
            Self::Globals => "Globals.lsf",
        }
    }
    pub fn lsx(self) -> &'static str {
        match self {
            Self::Meta => "meta.lsx",
            Self::Globals => "Globals.lsx",
        }
    }
}
