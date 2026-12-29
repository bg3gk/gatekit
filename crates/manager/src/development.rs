//! Rust mod builds consume Cargo's artifact report and the same packer as the validator.
use crate::{Job, updates};
use gatekit_binary::{Result, pe::PeFile};
use gatekit_game::{
    self as game,
    project::{
        Build, Project,
        author::{self, Target},
    },
};
mod exchange;
pub(super) use exchange::{import_pak, unpack_project};
mod targets;
#[cfg(test)]
mod workflow;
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
    #[command(flatten)]
    sdk: SdkInput,
    /// Check external patch fields against the specified owner projects or packages.
    #[arg(long, value_name = "OWNER")]
    pub schema: Vec<PathBuf>,
    /// Choose the distribution format, overriding content.targets.
    #[arg(long, value_enum)]
    pub target: Option<Output>,
    /// Select one diagnostic Cargo feature listed in gatekit.toml.
    #[arg(long)]
    pub feature: Option<String>,
}

#[derive(clap::Args, Default)]
pub struct SdkInput {
    /// Use a local SDK release instead of downloading it.
    #[arg(long, requires = "sha256")]
    sdk_archive: Option<PathBuf>,
    #[arg(long, requires = "sdk_archive")]
    sha256: Option<String>,
}

#[derive(clap::ValueEnum, Clone, Copy)]
pub enum Output {
    Pak,
    Gkm,
    Both,
}
/// Both run and deploy require the whole package, including prebuilt entries.
pub(super) fn runtime_archive(file: &Path, job: &Job) -> io::Result<PathBuf> {
    let options = Options {
        target: Some(Output::Gkm),
        ..Default::default()
    };
    let result = run(file, &options, true, job).map_err(io::Error::other)?;
    result["gkm"]
        .as_str()
        .map(PathBuf::from)
        .ok_or_else(|| io::Error::other("Project produced no GKM"))
}

pub(super) fn init_data(file: Option<&Path>, id: &str) -> io::Result<Value> {
    let text = author::data_template(id)?;
    let path = std::path::absolute(file.unwrap_or(Path::new("gatekit.toml")))?;
    if !path.ends_with("gatekit.toml") {
        return Err(io::Error::other("Expected a gatekit.toml file"));
    }
    let root = game::profile::resolve(path.parent().unwrap())?;
    let _hold = gatekit_session::hold_route(&root)?;
    let path = root.join("gatekit.toml");
    fs::File::create_new(&path)?.write_all(text.as_bytes())?;
    Ok(json!({"created":path,"package":id}))
}

pub(super) fn init(file: Option<&Path>, opt: &SdkInput, job: &Job) -> Result<Value> {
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
    // Probe the SDK's pinned toolchain before creating files that block a retry.
    output(&sdk, "cargo", &["--version"]).map_err(|error| {
        format!("Cargo unavailable. Run gatekit setup and open a new terminal. {error}")
    })?;
    let template = sdk.join("sdk/template");
    let cargo = fs::read_to_string(template.join("Cargo.toml"))?
        .replace("\"../rust\"", "\".gatekit/sdk/rust\"");
    fs::create_dir(root.join("package"))?;
    for (src, dest) in [
        (template.join("lib.rs"), "lib.rs"),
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
    let mut project = fs::read_to_string(template.join("gatekit.toml"))?.parse::<toml::Table>()?;
    let build = project
        .get_mut("build")
        .and_then(toml::Value::as_table_mut)
        .ok_or("Missing SDK template build")?;
    build.insert("sdk".into(), version.into());
    fs::File::create_new(&path)?.write_all(toml::to_string_pretty(&project)?.as_bytes())?;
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
fn ensure(root: &Path, version: &str, opt: &SdkInput, job: &Job) -> Result<()> {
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

fn build(
    root: &Path,
    sdk: &Path,
    cfg: &Build,
    feature: Option<&str>,
    wasm: bool,
) -> Result<(PathBuf, String)> {
    let sdk = sdk.canonicalize()?;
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
    let mut args = Vec::new();
    let (target, suffix) = if wasm {
        ("wasm32-unknown-unknown", ".wasm")
    } else {
        args.extend(
            ["-C", "link-arg=/Brepro", "-C", "target-feature=+crt-static"].map(String::from),
        );
        ("x86_64-pc-windows-msvc", ".dll")
    };
    args.extend([
        format!("--remap-path-prefix={}=cargo", cargo_home.display()),
        format!(
            "--remap-path-prefix={}=project",
            root.display().to_string().trim_start_matches(r"\\?\")
        ),
        format!(
            "--remap-path-prefix={}\\lib/rustlib/src/rust=/rustc/{commit}",
            sysroot.trim()
        ),
    ]);
    let mut cargo = Command::new("cargo");
    cargo.current_dir(root).args([
        "build",
        "--target",
        target,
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
        .env("CARGO_ENCODED_RUSTFLAGS", args.join("\x1f"))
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
                return Err("Unexpected diagnostic features on mod entry".into());
            }
            for item in report["filenames"].as_array().ok_or("Missing artifacts")? {
                if let Some(entry) = item.as_str().filter(|s| s.ends_with(suffix)) {
                    let id = report["package_id"]
                        .as_str()
                        .ok_or("Missing Cargo package ID")?;
                    let version = id
                        .rsplit(['@', '#'])
                        .next()
                        .ok_or("Missing Cargo version")?;
                    return Ok((entry.into(), semver::Version::parse(version)?.to_string()));
                }
            }
        }
    }
    Err(format!("Missing {suffix} mod entry").into())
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

pub fn run(file: &Path, opt: &Options, pack: bool, job: &Job) -> Result<Value> {
    let mut project = Project::read(file)?;
    let mut manifest = project.package.ok_or("Missing [package] in gatekit.toml")?;
    let cfg = project.build;
    let root = game::profile::resolve(std::path::absolute(file)?.parent().unwrap())?;
    let targets = match opt.target {
        Some(Output::Pak) => BTreeSet::from([Target::Pak]),
        Some(Output::Gkm) => BTreeSet::from([Target::Gkm]),
        Some(Output::Both) => BTreeSet::from([Target::Gkm, Target::Pak]),
        None if project.content.targets.is_empty() => BTreeSet::from([Target::Gkm]),
        None => project.content.targets.clone(),
    };
    let optional = project.content.pak_optional.clone();
    if let Some(f) = &opt.feature
        && (!cfg.as_ref().is_some_and(|b| b.features.contains(f))
            || !f
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"_-".contains(&b))
            || f.is_empty())
    {
        return Err("Unknown build feature".into());
    }
    let entry = if let Some(cfg) = &cfg {
        if let Some(feature) = &opt.feature {
            if !project.content.variant.is_empty() && project.content.variant != *feature {
                return Err("Build feature conflicts with the declared package variant".into());
            }
            project.content.variant.clone_from(feature);
        }
        let bundled = root
            .parent()
            .filter(|p| p.ends_with("sdk/examples"))
            .and_then(Path::parent)
            .map(|p| p.join("rust/Cargo.toml"));
        let sdk = if let Some(local) = bundled.filter(|p| {
            p.is_file() && opt.sdk.sdk_archive.is_none() && cfg.sdk == env!("CARGO_PKG_VERSION")
        }) {
            job.step("Building with the enclosing SDK")?;
            local
        } else {
            ensure(&root, &cfg.sdk, &opt.sdk, job)?;
            root.join(".gatekit/sdk/rust/Cargo.toml")
        };
        let wasm = manifest.is_wasm();
        job.step(if wasm {
            "Building Wasm mod"
        } else {
            "Building native mod"
        })?;
        let (path, version) = build(&root, &sdk, cfg, opt.feature.as_deref(), wasm)?;
        let bytes = if wasm {
            let bytes = fs::read(&path)?;
            gatekit_session::packages::validate::wasm_entry(&bytes, &manifest.id)?;
            bytes
        } else {
            checked_dll(&path)?
        };
        if manifest.version != version {
            return Err("Package version differs from the compiled Cargo package".into());
        }
        if !pack && opt.target.is_none() {
            let mut report = if wasm {
                json!({"wasm":path})
            } else {
                json!({"dll":path})
            };
            if !opt.schema.is_empty() {
                let index = project.content.assemble(
                    &root,
                    None,
                    &mut manifest,
                    Some(cfg),
                    Some(&bytes),
                )?;
                report["external_schemas"] = check_schemas(&index, &opt.schema)?;
            }
            return Ok(report);
        }
        Some(bytes)
    } else {
        None
    };
    let out = game::player::directory(&root, "dist")?;
    let dir = scratch(&out)?;
    let result = (|| -> Result<Value> {
        let index = project.content.assemble(
            &root,
            Some(&dir),
            &mut manifest,
            cfg.as_ref(),
            entry.as_deref(),
        )?;
        let schemas = check_schemas(&index, &opt.schema)?;
        let mut published = targets::publish(&dir, &out, targets, optional)?;
        if !index.requires.is_empty() {
            published["external_schemas"] = schemas;
        }
        Ok(published)
    })();
    game::validate_tree(&dir, false)?;
    fs::remove_dir_all(dir)?;
    result
}

pub fn inspect(path: &Path) -> io::Result<Value> {
    inspect_with(path, &[])
}

pub(super) fn inspect_with(path: &Path, owners: &[PathBuf]) -> io::Result<Value> {
    if path
        .extension()
        .is_some_and(|e| e.eq_ignore_ascii_case("pak"))
    {
        if !owners.is_empty() {
            return Err(io::Error::other(
                "Standalone PAKs have no GateKit resource schemas",
            ));
        }
        return author::inspect_pak(&game::profile::resolve(path)?);
    }
    let (mut result, index) = inspect_index(path)?;
    let external = check_schemas(&index, owners)?;
    if !index.requires.is_empty() {
        result["external_schemas"] = external;
    }
    for schema in &index.schemas {
        result["schemas"][&schema.id] = json!(schema.digest()?);
    }
    result["index"] = serde_json::to_value(index)?;
    Ok(result)
}

fn check_schemas(index: &game::resources::Index, owners: &[PathBuf]) -> io::Result<Value> {
    let mut supplied = std::collections::BTreeMap::new();
    for path in owners {
        let (_, owner) = inspect_index(path)?;
        let mut used = false;
        for schema in owner.schemas {
            let Some(digest) = index.requires.get(&schema.id) else {
                continue;
            };
            if schema.digest()? != *digest {
                return Err(io::Error::other(format!(
                    "Incompatible owner schema {}",
                    schema.id
                )));
            }
            if supplied.insert(schema.id.clone(), schema).is_some() {
                return Err(io::Error::other(format!(
                    "Duplicate schema owner {}",
                    owner.package
                )));
            }
            used = true;
        }
        if !used {
            return Err(io::Error::other(format!(
                "No required schema supplied by {}",
                owner.package
            )));
        }
    }
    for op in &index.operations {
        if let Some(schema) = supplied.get(&op.record.schema) {
            schema.check(op).map_err(|e| {
                io::Error::other(format!(
                    "{} · {} #{}: {e}",
                    schema.id, op.record.id, op.ordinal
                ))
            })?;
        }
    }
    let unchecked = index
        .requires
        .keys()
        .filter(|id| !supplied.contains_key(*id))
        .collect::<Vec<_>>();
    Ok(json!({"checked":supplied.keys().collect::<Vec<_>>(),"unchecked":unchecked}))
}

fn inspect_index(path: &Path) -> io::Result<(Value, game::resources::Index)> {
    if path.ends_with("gatekit.toml") {
        let file = game::profile::resolve(path)?;
        let project = Project::read(&file)?;
        let mut manifest = project
            .package
            .ok_or_else(|| io::Error::other("Missing [package]"))?;
        let pak = project.content.targets.contains(&Target::Pak);
        let optional = project.content.pak_optional.clone();
        let root = file.parent().unwrap();
        let index =
            project
                .content
                .assemble(root, None, &mut manifest, project.build.as_ref(), None)?;
        let mut result =
            json!({"manifest":manifest,"project":file,"requires_build":project.build.is_some()});
        if pak {
            result["omitted"] = json!(targets::check(&manifest, &index, &optional)?);
        }
        Ok((result, index))
    } else {
        let package = game::packages::verify(path)?;
        let index = gatekit_session::packages::index(&package)?;
        Ok((serde_json::to_value(package)?, index))
    }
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
