//! Native mod builds consume Cargo's artifact report and the same packer as the validator.
use crate::{Job, updates};
use gatekit_binary::{Result, pe::PeFile};
use gatekit_game::{
    self as game,
    project::{Build, Project},
};
use serde_json::{Value, json};
use std::{
    collections::BTreeSet,
    env, fs,
    io::{self, Cursor, Read, Write},
    path::{Path, PathBuf},
    process::Command,
};

#[derive(clap::Args, Default)]
pub struct Options {
    /// Use a local SDK release instead of downloading it.
    #[arg(long, requires = "sha256")]
    pub sdk_archive: Option<PathBuf>,
    #[arg(long, requires = "sdk_archive")]
    pub sha256: Option<String>,
    /// Select one diagnostic Cargo feature listed in gatekit.toml.
    #[arg(long)]
    pub feature: Option<String>,
}

pub(super) fn init(file: Option<&Path>, opt: &Options, job: &Job) -> Result<Value> {
    let path = std::path::absolute(file.unwrap_or(Path::new("gatekit.toml")))?;
    let root = path.parent().ok_or("Expected project file")?;
    if path.try_exists()?
        || [
            "Cargo.toml",
            "lib.rs",
            "package",
            "rust-toolchain.toml",
            "Cargo.lock",
        ]
        .iter()
        .any(|n| root.join(n).exists())
    {
        return Err("Choose an empty mod directory".into());
    }
    let version = env!("CARGO_PKG_VERSION");
    ensure(root, version, opt, job)?;
    let sdk = root.join(".gatekit");
    let template = sdk.join("sdk/template");
    let cargo = fs::read_to_string(template.join("Cargo.toml"))?
        .replace("\"../rust\"", "\".gatekit/sdk/rust\"");
    fs::create_dir(root.join("package"))?;
    for (src, dest) in [
        (template.join("lib.rs"), "lib.rs"),
        (template.join("manifest.toml"), "package/manifest.toml"),
        (sdk.join("rust-toolchain.toml"), "rust-toolchain.toml"),
    ] {
        fs::File::create_new(root.join(dest))?.write_all(&fs::read(src)?)?;
    }
    let mut manifest = fs::File::create_new(root.join("Cargo.toml"))?;
    writeln!(manifest, "{cargo}\n[workspace]\nexclude = [\".gatekit\"]")?;
    drop(manifest);
    if !root.join(".gitignore").exists() {
        fs::File::create_new(root.join(".gitignore"))?.write_all(b"/.gatekit\n/target\n/dist\n")?;
    }
    writeln!(
        fs::File::create_new(&path)?,
        "[build]\nsdk = \"{version}\"\npackage = \"my_plugin\""
    )?;
    output(root, "cargo", &["generate-lockfile"])?;
    Ok(json!({"created":path}))
}
fn scratch(root: &Path) -> io::Result<PathBuf> {
    let dir = root.join(format!(".gatekit-{}", game::profile::unique()?));
    fs::create_dir(&dir)?;
    Ok(dir)
}
fn unpack(path: &Path, dir: &Path, version: &str) -> Result<()> {
    let mut zip = zip::ZipArchive::new(fs::File::open(path)?)?;
    let mut remaining = 512 * 1024 * 1024u64;
    for i in 0..zip.len() {
        let mut item = zip.by_index(i)?;
        let name = item.name().trim_end_matches('/');
        if name.contains('\\') || item.is_symlink() {
            return Err("Invalid SDK entry".into());
        }
        for part in name.split('/') {
            game::project::component(part)?;
        }
        let out = dir.join(name);
        if item.is_dir() {
            fs::create_dir_all(out)?;
            continue;
        }
        fs::create_dir_all(out.parent().unwrap())?;
        let mut file = fs::File::create_new(out)?;
        let size = io::copy(&mut item.by_ref().take(remaining + 1), &mut file)?;
        remaining = remaining.checked_sub(size).ok_or("SDK too large")?;
    }
    let manifest = fs::read_to_string(dir.join("Cargo.toml"))?.parse::<toml::Table>()?;
    if manifest
        .get("workspace")
        .and_then(|w| w.get("package"))
        .and_then(|p| p.get("version"))
        .and_then(|v| v.as_str())
        != Some(version)
    {
        return Err("Incorrect SDK release version".into());
    }
    for file in ["sdk/rust/Cargo.toml", "gatekit-validate.exe", "LICENSE"] {
        game::checked(&dir.join(file))?;
    }
    Ok(())
}
fn ensure(root: &Path, version: &str, opt: &Options, job: &Job) -> Result<()> {
    semver::Version::parse(version)?;
    let sdk = root.join(".gatekit");
    let marker = sdk.join(".release");
    if sdk.try_exists()? {
        let meta = sdk.symlink_metadata()?;
        if std::os::windows::fs::MetadataExt::file_attributes(&meta) & 0x400 != 0 {
            if opt.sdk_archive.is_some() {
                return Err("Refusing to replace linked SDK".into());
            }
            job.step("Using linked development SDK")?;
            game::checked(&sdk.join("sdk/rust/Cargo.toml"))?;
            return Ok(());
        }
        let record = fs::read_to_string(marker).map_err(
            |_| "Unmanaged .gatekit directory. Move it aside before installing the SDK.",
        )?;
        let (installed, hash) = record.split_once(' ').ok_or("Invalid SDK record")?;
        if installed != version
            || opt
                .sha256
                .as_ref()
                .is_some_and(|s| !hash.eq_ignore_ascii_case(s))
        {
            return Err("SDK differs. Move .gatekit aside before switching releases.".into());
        }
        if hash.len() != 64 || !hash.bytes().all(|b| b.is_ascii_hexdigit()) {
            return Err("Invalid SDK digest record".into());
        }
        for part in ["sdk/rust/Cargo.toml", "gatekit-validate.exe", "LICENSE"] {
            game::checked(&sdk.join(part))?;
        }
        return Ok(());
    }
    let download;
    let path = if let Some(local) = &opt.sdk_archive {
        local
    } else {
        download = updates::sdk(version, job)?;
        &download.path
    };
    let _pin = gatekit_session::pin(path, false)?;
    let hash = game::digest(path)?;
    if opt
        .sha256
        .as_ref()
        .is_some_and(|s| !s.eq_ignore_ascii_case(&hash))
    {
        return Err("SDK checksum mismatch".into());
    }
    let dir = scratch(root)?;
    let result = (|| -> Result<()> {
        unpack(path, &dir, version)?;
        fs::File::create_new(dir.join(".release"))?
            .write_all(format!("{version} {hash}").as_bytes())?;
        fs::rename(&dir, sdk)?;
        Ok(())
    })();
    if result.is_err() && game::validate_tree(&dir, false).is_ok() {
        let _ = fs::remove_dir_all(dir);
    }
    result
}

fn output(root: &Path, program: &str, args: &[&str]) -> Result<String> {
    let output = Command::new(program)
        .current_dir(root)
        .args(args)
        .output()?;
    if !output.status.success() {
        return Err(String::from_utf8_lossy(&output.stderr).into_owned().into());
    }
    Ok(String::from_utf8(output.stdout)?)
}

fn build(root: &Path, cfg: &Build, feature: Option<&str>) -> Result<(PathBuf, String)> {
    let sdk = root.join(".gatekit/sdk/rust/Cargo.toml").canonicalize()?;
    let cargo_home = env::var_os("CARGO_HOME")
        .map(PathBuf::from)
        .or_else(|| env::home_dir().map(|h| h.join(".cargo")))
        .ok_or("Missing cargo home")?;
    // The optional rust-src component changes source locations embedded by
    // inlined library functions. Keep rustc's canonical commit-based prefix.
    let sysroot = output(root, "rustc", &["--print", "sysroot"])?;
    let rustc = output(root, "rustc", &["--version", "--verbose"])?;
    let commit = rustc
        .lines()
        .find_map(|line| line.strip_prefix("commit-hash: "))
        .filter(|hash| hash.len() == 40 && hash.bytes().all(|c| c.is_ascii_hexdigit()))
        .ok_or("Missing compiler revision")?;
    let args = [
        "-C".into(),
        "link-arg=/Brepro".into(),
        format!("--remap-path-prefix={}=cargo", cargo_home.display()),
        format!(
            "--remap-path-prefix={}=project",
            root.display().to_string().trim_start_matches(r"\\?\")
        ),
        format!(
            "--remap-path-prefix={}\\lib/rustlib/src/rust=/rustc/{commit}",
            sysroot.trim()
        ),
    ]
    .join("\x1f");
    let mut cargo = Command::new("cargo");
    cargo.current_dir(root).args([
        "build",
        "--release",
        "--locked",
        "-p",
        &cfg.package,
        "--lib",
        "--message-format=json-render-diagnostics",
    ]);
    if let Some(feature) = feature {
        cargo.args(["--features", feature]);
    }
    let result = cargo
        .env("CARGO_ENCODED_RUSTFLAGS", args)
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::inherit())
        .output()?;
    if !result.status.success() {
        return Err(format!(
            "Cargo build failed: {}",
            String::from_utf8_lossy(&result.stdout)
        )
        .into());
    }
    let mut compiled_sdk = false;
    for line in String::from_utf8(result.stdout)?.lines() {
        let report: serde_json::Value = serde_json::from_str(line)?;
        if report["reason"] != "compiler-artifact" {
            continue;
        }
        if report["target"]["name"] == "gatekit_sdk" {
            let manifest = report["manifest_path"]
                .as_str()
                .ok_or("Missing SDK manifest")?;
            if Path::new(manifest).canonicalize()? != sdk {
                return Err("Cargo did not use the configured SDK manifest".into());
            }
            compiled_sdk = true;
        }
        if report["target"]["name"] == cfg.package.replace('-', "_") {
            if !compiled_sdk {
                return Err("Missing SDK artifact".into());
            }
            let expected: Vec<_> = feature.into_iter().collect();
            if report["features"] != serde_json::json!(expected) {
                return Err("Unexpected diagnostic features on client DLL".into());
            }
            for item in report["filenames"].as_array().ok_or("Missing artifacts")? {
                if let Some(dll) = item.as_str().filter(|s| s.ends_with(".dll")) {
                    let id = report["package_id"]
                        .as_str()
                        .ok_or("Missing Cargo package ID")?;
                    let version = id
                        .rsplit(['@', '#'])
                        .next()
                        .ok_or("Missing Cargo version")?;
                    return Ok((dll.into(), semver::Version::parse(version)?.to_string()));
                }
            }
        }
    }
    Err("Missing client DLL".into())
}

fn checked_dll(path: &Path) -> Result<Vec<u8>> {
    let bytes = fs::read(path)?;
    let mut image = PeFile::from_reader(Cursor::new(&bytes))?;
    let exports = image.exports()?;
    let mut actual = BTreeSet::new();
    for symbol in &exports {
        if symbol.forwarded.is_some()
            || symbol.names.len() != 1
            || !actual.insert(symbol.names[0].as_str())
        {
            return Err("Forwarded, unnamed or duplicate plugin export".into());
        }
        image.raw_span(u64::from(symbol.rva))?;
    }
    if actual != BTreeSet::from(["GateKitPluginInit"]) {
        return Err(format!("Unexpected DLL exports: {actual:?}").into());
    }
    Ok(bytes)
}

fn stage(base: &Path, dir: &Path, out: &Path, files: &mut BTreeSet<String>) -> Result<()> {
    game::checked(dir)?;
    for entry in fs::read_dir(dir)? {
        let p = entry?.path();
        let meta = game::checked(&p)?;
        let rel = p.strip_prefix(base)?;
        let dest = out.join(rel);
        if meta.is_dir() {
            fs::create_dir(&dest)?;
            stage(base, &p, out, files)?;
        } else {
            if meta.len() == 0 {
                return Err(format!("Empty resource: {}", rel.display()).into());
            }
            files.insert(rel.to_str().ok_or("Non-Unicode path")?.replace('\\', "/"));
            io::copy(&mut fs::File::open(&p)?, &mut fs::File::create_new(dest)?)?;
        }
    }
    Ok(())
}
pub fn run(file: &Path, opt: &Options, pack: bool, job: &Job) -> Result<Value> {
    let project = Project::read(file)?;
    let cfg = project.build.ok_or("Missing [build] in gatekit.toml")?;
    let root = game::profile::resolve(std::path::absolute(file)?.parent().unwrap())?;
    if let Some(f) = &opt.feature
        && (!cfg.features.contains(f)
            || !f
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"_-".contains(&b))
            || f.is_empty())
    {
        return Err("Unknown build feature".into());
    }
    ensure(&root, &cfg.sdk, opt, job)?;
    job.step("Building native mod")?;
    let (path, version) = build(&root, &cfg, opt.feature.as_deref())?;
    let bytes = checked_dll(&path)?;
    if !pack {
        return Ok(json!({"dll":path}));
    }
    let base = root.join("package");
    let out = game::player::directory(&root, "dist")?;
    let dir = scratch(&out)?;
    let result = (|| -> Result<Value> {
        let mut files = BTreeSet::new();
        stage(&base, &base, &dir, &mut files)?;
        if !cfg.files.is_empty() && cfg.files != files {
            return Err(format!(
                "Package inventory mismatch: {:?}",
                cfg.files.symmetric_difference(&files).collect::<Vec<_>>()
            )
            .into());
        }
        let manifest = fs::read_to_string(dir.join("manifest.toml"))?.parse::<toml::Table>()?;
        let entry = manifest
            .get("entry")
            .and_then(|v| v.as_str())
            .ok_or("Missing entry")?;
        game::project::component(entry)?;
        fs::File::create_new(dir.join(entry))?.write_all(&bytes)?;
        if root.join("LICENSE").is_file() {
            fs::File::create_new(dir.join("LICENSE"))?
                .write_all(&fs::read(root.join("LICENSE"))?)?;
        }
        let pkg = game::packages::verify(&dir)?;
        if pkg.manifest.version != version {
            return Err("Package version differs from the compiled Cargo package".into());
        }
        let suffix = opt
            .feature
            .as_ref()
            .map(|f| format!("-{f}"))
            .unwrap_or_default();
        let name = format!(
            "{}-{}{suffix}.zip",
            pkg.recommended_name, pkg.manifest.version
        );
        game::project::component(&name)?;
        let dest = out.join(name);
        let temp = dir.with_extension("pending.zip");
        let checked = gatekit_session::packages::pack(&dir, &temp)?;
        let publish = (|| -> Result<()> {
            if dest.try_exists()? {
                game::validate_writable_file(&dest)?;
                let old = game::packages::verify(&dest)?;
                if old.manifest.id != checked.manifest.id {
                    return Err("Destination belongs to another mod".into());
                }
            }
            fs::rename(&temp, &dest)?;
            Ok(())
        })();
        if publish.is_err() {
            let _ = fs::remove_file(&temp);
        }
        publish?;
        Ok(json!({"archive":dest,"sha256":game::digest(&dest)?}))
    })();
    game::validate_tree(&dir, false)?;
    fs::remove_dir_all(dir)?;
    result
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn invalid_sdk_entries_cannot_escape_staging() -> Result<()> {
        use zip::{ZipWriter, write::SimpleFileOptions};
        let root = scratch(&env::temp_dir())?;
        let archive = root.join("bad.zip");
        let dir = scratch(&root)?;
        let mut zip = ZipWriter::new(fs::File::create_new(&archive)?);
        zip.start_file("../outside", SimpleFileOptions::default())?;
        zip.write_all(b"x")?;
        drop(zip.finish()?);
        assert!(unpack(&archive, &dir, "0.1.0").is_err());
        assert!(!root.join("outside").exists());
        fs::remove_file(archive)?;
        fs::remove_dir(dir)?;
        fs::remove_dir(root)?;
        Ok(())
    }

    #[test]
    fn invalid_dll_is_rejected_without_loading() {
        assert!(checked_dll(Path::new("Cargo.toml")).is_err());
    }
}
