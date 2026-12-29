//! Build the optional developer tools independently of the manager and public SDK.
#[path = "bundle/guides.rs"]
mod guides;
#[path = "bundle/notices.rs"]
mod notices;
#[path = "bundle/paths.rs"]
mod paths;
#[path = "bundle/sources.rs"]
mod sources;
use clap::{Parser, ValueEnum};
use gatekit_game::{
    checked, digest, profile, project::component, validate_tree, validate_writable_file,
};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{
    collections::{BTreeMap, BTreeSet},
    env,
    fs::{self, File},
    io::{self, BufReader, BufWriter, Read, Write},
    path::{Path, PathBuf},
    process::Command,
};
use zip::{ZipArchive, ZipWriter, write::SimpleFileOptions};

const CORE_HEADER: &str = "b4a69a061f8029efbc95d2fdecd823c1bc27ef02a0daaea47937d7352a185150";
const GUM_HEADER: &str = "cc816de16cc195a391798b3a58a8358823f93a9e6d9ea8c0912b2a900ea785ad";
const ARCHIVE: &str = "GateKit-Tools.zip";
const SUMS: &str = "GateKit-Tools.sha256";
const RECORD: &str = "gatekit-release.json";
const VERSION: &str = env!("CARGO_PKG_VERSION");
const COMMENT: &str = "GateKit developer tools / deflate-1";

#[derive(Debug, Parser)]
#[command(about = "Build and verify the standalone GateKit-Tools.zip")]
struct Options {
    /// Use only verified archives already present in the Tools cache.
    #[arg(long)]
    offline: bool,
    /// Directory containing INTEGRITY.json, the JDK and Ghidra.
    #[arg(long)]
    tool_bundle: Option<PathBuf>,
    /// GitHub owner/repository for opt-in updates. No files are published.
    #[arg(long, value_parser = repository)]
    repository: Option<String>,
    /// Reuse verified compressed members of the previous ZIP.
    #[arg(long)]
    quick: bool,
    /// Check local installation, tool catalogs, offline replay, repair and removal.
    #[arg(long)]
    check_install: bool,
    /// Only build, test or lint Tadpole with its optional DBI feature.
    #[arg(long, conflicts_with_all = ["tool_bundle", "repository", "quick", "check_install"])]
    dbi_only: Option<Dbi>,
    /// Use the release profile for a standalone DBI command. Packaging always uses release.
    #[arg(long, requires = "dbi_only")]
    release: bool,
    /// Frida Core 17.9.5 x64 devkit directory.
    #[arg(long)]
    devkit: Option<PathBuf>,
    /// Frida Gum 17.9.5 x64 devkit directory for the Rust agent.
    #[arg(long)]
    gum_devkit: Option<PathBuf>,
    /// Directory containing libclang.dll.
    #[arg(long)]
    lib_clang: Option<PathBuf>,
}

#[derive(Debug, Clone, Copy, ValueEnum)]
enum Dbi {
    Build,
    Test,
    Lint,
}

fn repository(input: &str) -> Result<String, String> {
    if input.split('/').count() != 2
        || input.split('/').any(|part| {
            matches!(part, "" | "." | "..")
                || !part
                    .bytes()
                    .all(|c| c.is_ascii_alphanumeric() || b"-_.".contains(&c))
        })
    {
        return Err("Expected a GitHub owner/repository".to_owned());
    }
    Ok(input.to_owned())
}

fn pinned(path: &Path, sha: &str) -> io::Result<()> {
    if digest(path).map_err(|e| io::Error::other(format!("{}: {e}", path.display())))? != sha {
        return Err(io::Error::other(format!(
            "SHA-256 mismatch for {}",
            path.display()
        )));
    }
    Ok(())
}

fn output(root: &Path) -> PathBuf {
    root.join(env::var_os("CARGO_TARGET_DIR").unwrap_or_else(|| "target".into()))
}

fn cargo(root: &Path, target: &str, command: &str) -> Command {
    let mut cmd = Command::new(env::var_os("CARGO").unwrap_or_else(|| "cargo".into()));
    cmd.current_dir(root)
        .args([command, "--locked", "--offline", "--target-dir"])
        .arg(output(root).join(target));
    cmd
}

fn run(cmd: &mut Command) -> io::Result<()> {
    let status = cmd.status()?;
    if !status.success() {
        return Err(io::Error::other(format!(
            "{} failed ({status})",
            cmd.get_program().to_string_lossy()
        )));
    }
    Ok(())
}

fn compile(command: &mut Command, artifacts: Option<&mut notices::Artifacts>) -> io::Result<()> {
    let Some(artifacts) = artifacts else {
        return run(command);
    };
    let result = command
        .arg("--message-format=json-render-diagnostics")
        .stderr(std::process::Stdio::inherit())
        .output()?;
    if !result.status.success() {
        return Err(io::Error::other(format!(
            "Cargo build failed ({})",
            result.status
        )));
    }
    artifacts.record(workspace(), paths::WINDOWS, &result.stdout)
}

fn dbi_agent(
    root: &Path,
    target: &str,
    action: Dbi,
    release: bool,
    gum: &Path,
    artifacts: Option<&mut notices::Artifacts>,
) -> io::Result<PathBuf> {
    pinned(&gum.join("frida-gum.h"), GUM_HEADER)?;
    pinned(
        &gum.join("frida-gum.lib"),
        "63db92222d415c3f7746119d2db9f4530ee8c0359a219a8bb441e01f765c1a24",
    )?;
    let dir = gum
        .to_str()
        .ok_or_else(|| io::Error::other("Expected a Unicode Gum path"))?;
    let flags = paths::flags(&[
        "-C",
        "target-feature=+crt-static",
        "-L",
        &format!("native={dir}"),
    ])?;
    let command = |verb| {
        let mut cmd = cargo(root, target, verb);
        cmd.args(["-p", "gatekit-tadpole-agent", "--features", "gum"])
            .env("CARGO_ENCODED_RUSTFLAGS", &flags);
        if release {
            cmd.args([
                "--release",
                "--config",
                "profile.release.package.gatekit-tadpole-agent.codegen-units=1",
            ]);
        }
        cmd
    };
    // The controller embeds the DLL even for tests and Clippy, which do not
    // themselves produce a loadable cdylib at the profile root.
    compile(&mut command("build"), artifacts)?;
    let dll = std::path::absolute(output(root).join(target))?
        .join(if release { "release" } else { "debug" })
        .join("gatekit_tadpole_agent.dll");
    paths::portable_image(&dll)?;
    match action {
        Dbi::Lint => {
            run(command("clippy").args(["--all-targets", "--no-deps", "--", "-D", "warnings"]))?
        }
        Dbi::Test => run(&mut command("test"))?,
        Dbi::Build => {}
    }
    Ok(dll)
}

fn dbi(
    root: &Path,
    options: &Options,
    action: Dbi,
    release: bool,
    sources: &sources::Sources,
    mut artifacts: Option<&mut notices::Artifacts>,
) -> io::Result<()> {
    let devkit = sources.devkit(options.devkit.as_deref())?;
    let clang = sources.clang(options.lib_clang.as_deref())?;
    pinned(&devkit.join("frida-core.h"), CORE_HEADER)?;
    pinned(
        &devkit.join("frida-core.lib"),
        "1a71eddd3551448c5cf4dd07e4d22af867b76ecbe4b119fdf61848c5201eb749",
    )?;
    checked(&clang.join("libclang.dll"))?;
    let devkit = devkit
        .to_str()
        .ok_or_else(|| io::Error::other("Expected a Unicode devkit path"))?
        .replace('\\', "/");
    let (name, target) = match action {
        Dbi::Build => ("build", "tadpole-sdk"),
        Dbi::Test => ("test", "tadpole-sdk"),
        Dbi::Lint => ("clippy", "tadpole-sdk-lint"),
    };
    let gum = sources.gum_devkit(options.gum_devkit.as_deref())?;
    let agent = dbi_agent(
        root,
        &format!("{target}-agent"),
        action,
        release,
        &gum,
        artifacts.as_deref_mut(),
    )?;
    let mut cmd = cargo(root, target, name);
    cmd.args(["-p", "gatekit-tadpole", "--features", "dbi"])
        .env("TADPOLE_AGENT", agent)
        .env("LIBCLANG_PATH", clang)
        .env("BINDGEN_EXTRA_CLANG_ARGS", format!("-I\"{devkit}\""))
        .env(
            "CARGO_ENCODED_RUSTFLAGS",
            paths::flags(&[
                "-C",
                "target-feature=+crt-static",
                "-L",
                &format!("native={devkit}"),
            ])?,
        )
        .env("RUSTDOCFLAGS", "-C target-feature=+crt-static");
    if release {
        // Rust can emit __rust_panic_type_info in different codegen units.
        // Its position relative to dbi::INIT changes the DLL layout even with /Brepro.
        cmd.args([
            "--release",
            "--config",
            "profile.release.package.gatekit-tadpole.codegen-units=1",
        ]);
    }
    if matches!(action, Dbi::Lint) {
        cmd.args(["--all-targets", "--no-deps", "--", "-D", "warnings"]);
    }
    compile(&mut cmd, artifacts)
}

fn main() -> io::Result<()> {
    let options = Options::parse();
    let root = workspace();
    sources::with_cache(&output(root), options.offline, |sources| {
        build(root, &options, sources)
    })
}

fn build(root: &Path, options: &Options, sources: &sources::Sources) -> io::Result<()> {
    if let Some(action) = options.dbi_only {
        return dbi(root, options, action, options.release, sources, None);
    }
    let mut artifacts = notices::Artifacts::default();
    dbi(
        root,
        options,
        Dbi::Build,
        true,
        sources,
        Some(&mut artifacts),
    )?;
    compile(
        cargo(root, "portable", "build")
            .env("CARGO_ENCODED_RUSTFLAGS", paths::native_flags()?)
            .args([
                "--target",
                paths::WINDOWS,
                "--release",
                "-p",
                "gatekit-candlekeep",
                "-p",
                "gatekit-game",
                "-p",
                "gatekit-workbench",
                "--bin",
                "gatekit-dev",
                "--bin",
                "candlekeep",
                "--bin",
                "gatekit-i18n",
            ]),
        Some(&mut artifacts),
    )?;
    package(root, options, sources, artifacts)
}

fn workspace() -> &'static Path {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .unwrap()
        .parent()
        .unwrap()
}

#[derive(Deserialize)]
struct Bundle {
    entries: Vec<Entry>,
}

#[derive(Deserialize)]
struct Entry {
    path: String,
    sha256: String,
}

type Hashes = BTreeMap<String, String>;

#[derive(Deserialize, Serialize)]
struct Manifest {
    version: String,
    repository: Option<String>,
    files: Hashes,
}

fn selected(path: &str) -> io::Result<bool> {
    if !["tools/jdk/", "tools/ghidra/"]
        .iter()
        .any(|prefix| path.starts_with(prefix))
    {
        return Ok(false);
    }
    for part in path.split('/') {
        component(part)?;
    }
    Ok(true)
}

// Resolve this build's exact dependency set from Cargo. A target directory
// may also contain obsolete versions and unrelated native dependencies.
fn cell_libraries(
    root: &Path,
    artifacts: &mut notices::Artifacts,
) -> io::Result<BTreeMap<String, PathBuf>> {
    const TARGET: &str = "wasm32-unknown-unknown";
    // serde includes generated source from OUT_DIR. Its path survives in
    // the shipped rlibs even when the target is outside the checkout.
    let cells = std::path::absolute(output(root).join("cells"))?;
    let flags = paths::flags(&[&format!(
        "--remap-path-prefix={}=gatekit/target/cells",
        cells.display()
    )])?;
    let result = cargo(root, "cells", "build")
        .env(
            "CARGO_ENCODED_RUSTFLAGS",
            flags.trim_start_matches("-C\x1flink-arg=/Brepro\x1f"),
        )
        .args([
            "--release",
            "--manifest-path",
            "crates/cell/Cargo.toml",
            "--target",
            TARGET,
            "--message-format=json-render-diagnostics",
        ])
        .output()?;
    if !result.status.success() {
        return Err(io::Error::other(
            String::from_utf8_lossy(&result.stderr).into_owned(),
        ));
    }
    artifacts.record(&root.join("crates/cell"), TARGET, &result.stdout)?;
    let base = cells.join(TARGET).join("release");
    let mut libraries = BTreeMap::new();
    for line in result
        .stdout
        .split(|b| *b == b'\n')
        .filter(|line| !line.is_empty())
    {
        let record: serde_json::Value = serde_json::from_slice(line)?;
        if record["reason"] != "compiler-artifact" {
            continue;
        }
        let files: Vec<PathBuf> = serde_json::from_value(record["filenames"].clone())?;
        for file in files {
            if !file.starts_with(&base) || file.extension().is_none_or(|e| e != "rlib") {
                continue;
            }
            checked(&file)?;
            let name = file
                .file_name()
                .and_then(|n| n.to_str())
                .ok_or_else(|| io::Error::other("Invalid Rust library name"))?;
            if libraries.insert(format!("cells/{name}"), file).is_some() {
                return Err(io::Error::other("Duplicate Rust library"));
            }
        }
    }
    if !libraries.contains_key("cells/libgatekit_cell.rlib") {
        return Err(io::Error::other("Missing Rust console guest"));
    }
    Ok(libraries)
}

fn inputs(
    root: &Path,
    scratch: &Path,
    options: &Options,
    sources: &sources::Sources,
    mut artifacts: notices::Artifacts,
) -> io::Result<(BTreeMap<String, PathBuf>, Hashes)> {
    let (bundle, entries) = sources.bundle(options.tool_bundle.as_deref())?;
    let mut names = BTreeSet::new();
    let mut directories = BTreeSet::new();
    let mut files = BTreeMap::new();
    let mut hashes = Hashes::new();
    for Entry { path, sha256 } in entries {
        if !selected(&path)? {
            continue;
        }
        if !names.insert(path.to_lowercase()) {
            return Err(io::Error::other(format!("Duplicate tool path: {path}")));
        }
        let source = bundle.join(&path);
        for parent in source.ancestors().skip(1) {
            if parent == bundle || !directories.insert(parent.to_owned()) {
                break;
            }
            checked(parent)?;
        }
        checked(&source)?;
        pinned(&source, &sha256)?;
        files.insert(path.clone(), source);
        hashes.insert(path, sha256);
    }
    for name in [
        "tools/ghidra/Ghidra/Framework/Utility/lib/Utility.jar",
        "tools/jdk/bin/java.exe",
    ] {
        if !files.contains_key(name) {
            return Err(io::Error::other(format!(
                "Missing Tadpole bundle member: {name}"
            )));
        }
    }

    let nasm = env::split_paths(&env::var_os("PATH").unwrap_or_default())
        .find(|dir| dir.is_absolute() && dir.join("nasm.exe").is_file())
        .ok_or_else(|| io::Error::other("Expected WinLibs NASM 3.01 on PATH"))?;
    // Inspect the selected distribution without running an arbitrary executable on PATH.
    for (name, source, sha) in [
        (
            "tools/nasm/nasm.exe",
            nasm.join("nasm.exe"),
            "63173b4bcb04b3e1cadeec556455fc696b096e69a9cbe2bb23030c8a1ab414a7",
        ),
        (
            "tools/nasm/zlib1.dll",
            nasm.join("zlib1.dll"),
            "84bd7628d3c14aea881b7ec2197035b7c0a5f64ad6884e01f8d1fcff0021070f",
        ),
    ] {
        pinned(&source, sha)?;
        files.insert(name.into(), source);
        hashes.insert(name.into(), sha.into());
    }
    // These binary inputs do not include the notices in their installed layout.
    let mut extra = sources.header_notices(options)?;
    for name in [
        "nasm-3.01-LICENSE.txt",
        "zlib-1.3.2-LICENSE.txt",
        "frida-core-17.9.5-COPYING.txt",
        "frida-gum-17.9.5-COPYING.txt",
        "frida-17.9.5-COPYING.LIB.txt",
    ] {
        let path = format!("notices/{name}");
        let source = root.join("scripts").join(&path);
        checked(&source)?;
        extra.insert(name.into(), fs::read(source)?);
    }
    #[derive(Deserialize)]
    struct Notice {
        file: String,
        sha256: String,
    }
    let notices: BTreeMap<String, Notice> =
        serde_json::from_reader(File::open(root.join("scripts/notices/frida/index.json"))?)?;
    for (url, Notice { file, sha256 }) in notices {
        component(&file)?;
        let path = format!("notices/frida/{file}");
        let source = root.join("scripts").join(&path);
        checked(&source)?;
        extra.insert(url, notices::verified(&source, &sha256)?);
    }
    // Ship the same instructions as the source tree, with links resolved from
    // the standalone tools layout instead of the repository.
    let readme = scratch.join("README.md");
    let guide = fs::read_to_string(root.join("scripts/README.md"))?
        .replace("../crates/tadpole/README.md", "docs/Tadpole.md")
        .replace("../crates/host/DEVELOPER.md", "docs/DEVELOPER.md")
        .replace(
            "../crates/workbench/examples/inspect.jsonl",
            "examples/inspect.jsonl",
        )
        .replace("../crates/candlekeep/README.md", "docs/Candlekeep.md");
    fs::write(&readme, guide)?;
    let tadpole = scratch.join("Tadpole.md");
    let guide = fs::read_to_string(root.join("crates/tadpole/README.md"))?
        .replace("(api.json)", "(../api.json)")
        .replace("(include/tadpole.h)", "(../include/tadpole.h)")
        .replace("(../../scripts/README.md)", "(../README.md)");
    fs::write(&tadpole, guide)?;
    for (name, source) in [("README.md", readme), ("docs/Tadpole.md", tadpole)] {
        hashes.insert(name.into(), digest(&source)?);
        files.insert(name.into(), source);
    }
    let target = output(root);
    let portable = target.join("portable").join(paths::WINDOWS).join("release");
    for (name, source) in [
        (
            "tadpole.exe",
            target.join("tadpole-sdk/release/tadpole.exe"),
        ),
        (
            "gatekit_tadpole.dll",
            target.join("tadpole-sdk/release/gatekit_tadpole.dll"),
        ),
        ("candlekeep.exe", portable.join("candlekeep.exe")),
        ("gatekit-dev.exe", portable.join("gatekit-dev.exe")),
        ("gatekit-i18n.exe", portable.join("gatekit-i18n.exe")),
        (
            "include/tadpole.h",
            root.join("crates/tadpole/include/tadpole.h"),
        ),
        ("api.json", root.join("crates/tadpole/api.json")),
        (
            "examples/inspect.jsonl",
            root.join("crates/workbench/examples/inspect.jsonl"),
        ),
        ("LICENSE", root.join("LICENSE")),
        ("docs/Localization.md", root.join("crates/i18n/README.md")),
        (
            "data/catalog.jsonl",
            root.join("crates/candlekeep/data/catalog.jsonl"),
        ),
    ] {
        checked(&source)?;
        if name.ends_with(".exe") || name.ends_with(".dll") {
            paths::portable_image(&source)?;
        }
        hashes.insert(name.into(), digest(&source)?);
        files.insert(name.into(), source);
    }
    for (name, text) in guides::collect(root)? {
        let path = scratch.join(name);
        fs::create_dir_all(path.parent().unwrap())?;
        fs::write(&path, text)?;
        hashes.insert(name.into(), digest(&path)?);
        files.insert(name.into(), path);
    }
    for (name, source) in cell_libraries(root, &mut artifacts)? {
        hashes.insert(name.clone(), digest(&source)?);
        files.insert(name, source);
    }
    for (name, bytes) in artifacts.collect(root, "Tools", extra)? {
        let path = scratch.join(&name);
        fs::create_dir_all(path.parent().unwrap())?;
        fs::write(&path, bytes)?;
        hashes.insert(name.clone(), digest(&path)?);
        files.insert(name, path);
    }
    let record = scratch.join(RECORD);
    let manifest = Manifest {
        version: VERSION.into(),
        repository: options.repository.clone(),
        files: hashes,
    };
    fs::write(&record, serde_json::to_vec(&manifest)?)?;
    let mut hashes = manifest.files;
    hashes.insert(RECORD.into(), digest(&record)?);
    files.insert(RECORD.into(), record);
    Ok((files, hashes))
}

fn stream_hash(mut input: impl Read) -> io::Result<String> {
    let mut h = Sha256::new();
    io::copy(&mut input, &mut h)?;
    Ok(format!("{:x}", h.finalize()))
}

fn make_zip(
    dist: &Path,
    scratch: &Path,
    files: &BTreeMap<String, PathBuf>,
    hashes: &Hashes,
    quick: bool,
) -> io::Result<String> {
    let path = scratch.join(ARCHIVE);
    let mut archive = ZipWriter::new(BufWriter::new(File::create_new(&path)?));
    archive.set_comment(COMMENT);
    let opts = SimpleFileOptions::default()
        .compression_method(zip::CompressionMethod::Deflated)
        .compression_level(Some(1))
        .last_modified_time(zip::DateTime::default());
    let mut previous = None;
    let old = dist.join(ARCHIVE);
    if quick && old.try_exists()? && dist.join(SUMS).try_exists()? {
        let sums = fs::read_to_string(dist.join(SUMS))?;
        let sha = sums
            .lines()
            .find_map(|s| s.strip_suffix(&format!("  {ARCHIVE}")))
            .ok_or_else(|| io::Error::other("Missing developer bundle checksum"))?;
        pinned(&old, sha)?;
        let mut zip = ZipArchive::new(BufReader::new(File::open(&old)?))?;
        if zip.comment() == COMMENT.as_bytes() {
            let prior: Manifest = serde_json::from_reader(zip.by_name(RECORD)?.take(8 << 20))?;
            previous = Some((zip, prior.files));
        }
    }
    let mut reused = 0;
    for (name, source) in files {
        if let Some((zip, prior)) = &mut previous
            && prior.get(name) == Some(&hashes[name])
        {
            archive.raw_copy_file(zip.by_name(name)?)?;
            reused += 1;
        } else {
            archive.start_file(name, opts)?;
            io::copy(&mut File::open(source)?, &mut archive)?;
        }
    }
    archive.finish()?.flush()?;
    println!("Verifying {} ZIP members ({reused} reused)", files.len());
    let mut zip = ZipArchive::new(BufReader::new(File::open(&path)?))?;
    if zip.len() != hashes.len() {
        return Err(io::Error::other("Unexpected developer ZIP member count"));
    }
    for (name, sha) in hashes {
        if &stream_hash(zip.by_name(name)?)? != sha {
            return Err(io::Error::other(format!("Invalid ZIP member: {name}")));
        }
    }
    digest(&path)
}

fn verify_tadpole_api(
    expected: &serde_json::Value,
    mut reply: serde_json::Value,
) -> io::Result<usize> {
    if reply["ok"] != true {
        return Err(io::Error::other(format!(
            "Tadpole API request failed: {}",
            reply["error"]
        )));
    }
    // Only the installed executable knows its compiled features.
    let features = reply
        .get_mut("result")
        .and_then(serde_json::Value::as_object_mut)
        .and_then(|api| api.remove("features"));
    if !features.is_some_and(|flags| flags["dbi"] == true) {
        return Err(io::Error::other(
            "Installed Tadpole does not report DBI support",
        ));
    }
    if reply["result"] != *expected {
        return Err(io::Error::other(
            "Installed Tadpole API differs from api.json",
        ));
    }
    let operations = expected["operations"]
        .as_object()
        .filter(|ops| {
            ops.get("dbi_trace")
                .is_some_and(|op| op["feature"] == "dbi")
        })
        .ok_or_else(|| io::Error::other("Missing DBI operation in api.json"))?;
    Ok(operations.len())
}

fn check_tadpole_api(tools: &Path) -> io::Result<()> {
    let expected = serde_json::from_slice(&fs::read(tools.join("api.json"))?)?;
    let output = Command::new(tools.join("tadpole.exe"))
        .current_dir(tools)
        .env("PATH", "")
        .args(["api", "--full"])
        .output()?;
    if !output.status.success() {
        return Err(io::Error::other(format!(
            "tadpole api --full failed ({}): {}",
            output.status,
            String::from_utf8_lossy(&output.stderr)
        )));
    }
    let count = verify_tadpole_api(&expected, serde_json::from_slice(&output.stdout)?)?;
    println!("Verified {count} Tadpole operation descriptors and the DBI feature flag");
    Ok(())
}

fn check_catalog(tools: &Path, scratch: &Path) -> io::Result<()> {
    let db = scratch.join("research.sqlite");
    let source = tools.join("data/catalog.jsonl");
    let run = |args: &[&str]| -> io::Result<Vec<u8>> {
        let result = Command::new(tools.join("candlekeep.exe"))
            .current_dir(tools)
            .env("PATH", "")
            .arg("--db")
            .arg(&db)
            .args(args)
            .output()?;
        if !result.status.success() {
            return Err(io::Error::other(format!(
                "Candlekeep {} failed: {}",
                args[0],
                String::from_utf8_lossy(&result.stderr)
            )));
        }
        Ok(result.stdout)
    };
    let import = ["import-portable", "data/catalog.jsonl"];
    run(&import)?;
    run(&import)?;
    if run(&["export-portable"])? != fs::read(source)? {
        return Err(io::Error::other("Restored catalog differs from Tools data"));
    }
    Ok(())
}

fn check_install(scratch: &Path, hashes: &Hashes) -> io::Result<()> {
    use gatekit_game::release::{apply_bundle, bundle_info};
    let dest = scratch.join("Local bundle Ω");
    fs::create_dir(&dest)?;
    let marker = dest.join("user.txt");
    fs::write(&marker, b"keep")?;
    let archive = scratch.join(ARCHIVE);
    apply_bundle(&dest, Some(&archive), false, |_| {})?;
    for (name, sha) in hashes {
        if name != RECORD {
            pinned(&dest.join(name), sha)?;
        }
    }
    if dest.join("gatekit.exe").try_exists()?
        || dest.join("SDK").try_exists()?
        || bundle_info(&dest, false)?["ready"] != true
    {
        return Err(io::Error::other("Invalid tools installation"));
    }
    check_tadpole_api(&dest)?;
    check_catalog(&dest, scratch)?;
    let replay = Command::new(dest.join("gatekit-dev.exe"))
        .current_dir(&dest)
        .env_remove("GATEKIT_HOME")
        .env("PATH", "")
        .args(["--offline", "examples/inspect.jsonl"])
        .output()?;
    if !replay.status.success() {
        return Err(io::Error::other(format!(
            "Developer replay failed ({}): {}",
            replay.status,
            String::from_utf8_lossy(&replay.stderr)
        )));
    }
    let rows: Vec<serde_json::Value> = std::str::from_utf8(&replay.stdout)
        .map_err(io::Error::other)?
        .lines()
        .map(serde_json::from_str)
        .collect::<serde_json::Result<_>>()?;
    if rows.iter().any(|v| v["offline"] != true)
        || rows
            .get(1)
            .is_none_or(|v| v["result"]["generation"] != u64::MAX)
        || rows.last().is_none_or(|v| {
            v["result"]["events"].as_array().is_none_or(|events| {
                !events.iter().any(|event| {
                    event["event"] == "diff"
                        && event["details"]["changes"]
                            == serde_json::json!([{"field":"drawn","before":false,"after":true}])
                })
            })
        })
    {
        return Err(io::Error::other("Invalid offline draw transition"));
    }
    println!("Verified gatekit-dev offline replay without SDK or tools on PATH");
    // An ordinary local update also repairs missing toolkit files.
    let coordinator = dest.join("gatekit-dev.exe");
    fs::remove_file(&coordinator)?;
    if bundle_info(&dest, false)?["ready"] != false {
        return Err(io::Error::other("Undetected missing toolkit file"));
    }
    apply_bundle(&dest, Some(&archive), false, |_| {})?;
    pinned(&coordinator, &hashes["gatekit-dev.exe"])?;
    apply_bundle(&dest, None, false, |_| {})?;
    if fs::read(&marker)? != b"keep" {
        return Err(io::Error::other("User file changed while installing tools"));
    }
    fs::remove_file(marker)?;
    fs::remove_dir(dest)?;
    println!("Verified developer tool install, repair and removal");
    Ok(())
}

fn publish(dist: &Path, scratch: &Path) -> io::Result<()> {
    let staged = [ARCHIVE, SUMS];
    let rollback = scratch.join("previous");
    let mut moved = vec![];
    let result = (|| {
        for name in &staged {
            let dest = dist.join(name);
            let source = scratch.join(name);
            fs::create_dir_all(dest.parent().unwrap())?;
            if dest.try_exists()? {
                validate_writable_file(&dest)?;
                let old = rollback.join(name);
                fs::create_dir_all(old.parent().unwrap())?;
                fs::rename(&dest, &old)?;
                moved.push((old, dest.clone()));
            }
            fs::rename(&source, &dest)?;
            moved.push((dest, source));
        }
        Ok::<_, io::Error>(())
    })();
    if let Err(error) = &result {
        for (from, to) in moved.into_iter().rev() {
            fs::rename(from, to).map_err(|e| {
                io::Error::other(format!(
                    "Publish failed ({error}) and rollback failed ({e}). Retain {}",
                    scratch.display()
                ))
            })?;
        }
    }
    if rollback.try_exists()? {
        validate_tree(&rollback, true)?;
        fs::remove_dir_all(rollback)?;
    }
    result
}

fn package(
    root: &Path,
    options: &Options,
    sources: &sources::Sources,
    artifacts: notices::Artifacts,
) -> io::Result<()> {
    let target = profile::resolve(&output(root))?;
    let dist = target.join("dist");
    if !dist.try_exists()? {
        fs::create_dir(&dist)?;
    }
    checked(&dist)?;
    for output in [ARCHIVE, SUMS] {
        let path = dist.join(output);
        if path.try_exists()? {
            validate_writable_file(&path)?;
        }
    }
    // A writer that died during installation QA may have left an incomplete
    // test install. Preserve it for inspection. Never advance over rollback
    // data or let multiple publishers update the same distribution.
    let lock = dist.join(".package.lock");
    let owner = File::options()
        .create(true)
        .truncate(false)
        .write(true)
        .open(&lock)?;
    validate_writable_file(&lock)?;
    owner
        .try_lock()
        .map_err(|_| io::Error::other("Another package build is active"))?;
    let primary = dist.join(".tools-package");
    let backup = dist.join(".tools-package-retry");
    for root in [&primary, &backup] {
        if root.try_exists()? {
            checked(root)?;
            if root.join("previous").try_exists()? {
                return Err(io::Error::other(format!(
                    "Recover the interrupted distribution in {} first",
                    root.display()
                )));
            }
        }
    }
    let scratch = if primary.try_exists()? {
        eprintln!(
            "Keeping incomplete staging data for inspection at {}",
            primary.display()
        );
        backup
    } else {
        primary
    };
    fs::create_dir(&scratch)
        .map_err(|e| io::Error::other(format!("Cannot create {}: {e}", scratch.display())))?;
    let result = (|| {
        println!("Checking release inputs for GateKit {VERSION}");
        let (files, hashes) = inputs(root, &scratch, options, sources, artifacts)?;
        let zip_sha = make_zip(&dist, &scratch, &files, &hashes, options.quick)?;
        if options.check_install {
            check_install(&scratch, &hashes)?;
        }
        let sums = format!("{zip_sha}  {ARCHIVE}\n");
        fs::write(scratch.join(SUMS), &sums)?;
        publish(&dist, &scratch)?;
        print!("{sums}");
        Ok::<_, io::Error>(())
    })();
    if !scratch.join("previous").try_exists()? {
        validate_tree(&scratch, true)?;
        fs::remove_dir_all(&scratch)?;
    }
    result
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    #[ignore = "requires the pinned Rust wasm32 target and cached guest dependencies"]
    fn rust_console_libraries() -> io::Result<()> {
        let mut artifacts = notices::Artifacts::default();
        let libs = cell_libraries(workspace(), &mut artifacts)?;
        let notices = artifacts.collect(workspace(), "Tools", BTreeMap::new())?;
        let inventory = String::from_utf8_lossy(&notices["THIRD_PARTY.md"]);
        for name in libs
            .keys()
            .filter(|name| !name.starts_with("cells/libgatekit_"))
        {
            assert!(
                inventory.contains(name.strip_prefix("cells/").unwrap()),
                "{name}"
            );
        }
        assert_eq!(libs.len(), 8);
        assert!(
            libs.keys()
                .any(|name| name.starts_with("cells/libgatekit_sdk-"))
        );
        assert!(
            libs.keys()
                .all(|name| name.starts_with("cells/lib") && name.ends_with(".rlib"))
        );
        let cells = std::path::absolute(output(workspace()).join("cells"))?;
        let prefix = cells.as_os_str().as_encoded_bytes();
        for (name, path) in libs {
            assert!(
                !fs::read(path)?.windows(prefix.len()).any(|s| s == prefix),
                "{name} embeds the local build directory"
            );
        }
        Ok(())
    }

    pub(super) fn fixture(
        name: &str,
        test: impl FnOnce(&Path, &Path) -> io::Result<()>,
    ) -> io::Result<()> {
        let root = profile::resolve(&output(workspace()))?
            .join(format!("tools-package-{name}-{}", std::process::id()));
        fs::create_dir(&root)?;
        let scratch = root.join("new");
        fs::create_dir(&scratch)?;
        let result = test(&root, &scratch);
        validate_tree(&root, true)?;
        fs::remove_dir_all(root)?;
        result
    }

    #[test]
    fn tadpole_api_requires_exact_descriptors_and_compiled_dbi() {
        use serde_json::json;
        let catalog = json!({"operations":{"dbi_trace":{"feature":"dbi"}}});
        let mut reply = json!({"id":null,"ok":true,"result":catalog});
        reply["result"]["features"] = json!({"dbi":true});
        assert_eq!(verify_tadpole_api(&catalog, reply.clone()).unwrap(), 1);
        for flags in [json!({}), json!({"dbi":false}), json!({"dbi":"true"})] {
            let mut unavailable = reply.clone();
            unavailable["result"]["features"] = flags;
            assert!(verify_tadpole_api(&catalog, unavailable).is_err());
        }
        let mut changed = reply.clone();
        changed["result"]["operations"]["dbi_trace"]["required"] = json!("mode");
        assert!(verify_tadpole_api(&catalog, changed).is_err());
        let mut extra = reply.clone();
        extra["result"]["operations"]["another"] = json!({});
        assert!(verify_tadpole_api(&catalog, extra).is_err());
        let missing = json!({"operations":{}});
        let mut incomplete = json!({"ok":true,"result":missing});
        incomplete["result"]["features"] = json!({"dbi":true});
        assert!(verify_tadpole_api(&missing, incomplete).is_err());
        reply["ok"] = json!(false);
        assert!(verify_tadpole_api(&catalog, reply).is_err());
    }

    #[test]
    #[ignore = "set GATEKIT_TEST_CANDLEKEEP to the built candlekeep.exe"]
    fn restore_bundled_catalog_offline() -> io::Result<()> {
        let cli = env::var_os("GATEKIT_TEST_CANDLEKEEP")
            .ok_or_else(|| io::Error::other("Missing GATEKIT_TEST_CANDLEKEEP"))?;
        fixture("catalog", |tools, scratch| {
            fs::copy(cli, tools.join("candlekeep.exe"))?;
            fs::create_dir(tools.join("data"))?;
            fs::copy(
                workspace().join("crates/candlekeep/data/catalog.jsonl"),
                tools.join("data/catalog.jsonl"),
            )?;
            check_catalog(tools, scratch)
        })
    }

    #[test]
    #[ignore = "set GATEKIT_TEST_CLI to the built gatekit.exe"]
    fn local_tools_upgrade_through_manager_cli() -> io::Result<()> {
        let cli = profile::resolve(&PathBuf::from(
            env::var_os("GATEKIT_TEST_CLI")
                .ok_or_else(|| io::Error::other("Missing GATEKIT_TEST_CLI"))?,
        ))?;
        fixture("upgrade", |home, scratch| {
            let archive = |version: &str, omit: &str| -> io::Result<PathBuf> {
                let path = scratch.join(format!("{version}.zip"));
                let mut zip = ZipWriter::new(File::create_new(&path)?);
                let mut files = Hashes::new();
                for key in [
                    "candlekeep.exe",
                    "tadpole.exe",
                    "gatekit-dev.exe",
                    "gatekit-i18n.exe",
                ] {
                    if key == omit {
                        continue;
                    }
                    // Inert markers exercise the installer without executing payload code.
                    let bytes = format!("{key} {version}");
                    zip.start_file(key, SimpleFileOptions::default())?;
                    zip.write_all(bytes.as_bytes())?;
                    files.insert(
                        key.into(),
                        format!("{:x}", Sha256::digest(bytes.as_bytes())),
                    );
                }
                zip.start_file(RECORD, SimpleFileOptions::default())?;
                serde_json::to_writer(
                    &mut zip,
                    &Manifest {
                        version: version.into(),
                        repository: None,
                        files,
                    },
                )?;
                zip.finish()?;
                Ok(path)
            };
            let run = |args: &[&str]| -> io::Result<serde_json::Value> {
                let out = Command::new(&cli)
                    .env("GATEKIT_HOME", home)
                    .args(["--json", "tools"])
                    .args(args)
                    .output()?;
                if !out.status.success() {
                    return Err(io::Error::other(format!(
                        "{} {}",
                        String::from_utf8_lossy(&out.stdout),
                        String::from_utf8_lossy(&out.stderr)
                    )));
                }
                Ok(serde_json::from_slice(&out.stdout)?)
            };
            let marker = home.join("Tools/user.txt");
            let old = archive("1.0.0", "")?;
            let new = archive("1.1.0", "")?;
            assert_eq!(
                run(&["install", "--from", old.to_str().unwrap()])?["version"],
                "1.0.0"
            );
            fs::write(&marker, b"private")?;
            let broken = archive("1.0.1", "gatekit-dev.exe")?;
            let error = run(&["update", "--from", broken.to_str().unwrap()]).unwrap_err();
            assert!(error.to_string().contains("gatekit-dev.exe"), "{error}");
            assert_eq!(run(&["verify"])?["version"], "1.0.0");
            assert_eq!(
                run(&["update", "--from", new.to_str().unwrap()])?["version"],
                "1.1.0"
            );
            assert_eq!(run(&["verify"])?["ready"], true);
            assert_eq!(
                fs::read(home.join("Tools/tadpole.exe"))?,
                b"tadpole.exe 1.1.0"
            );
            run(&["remove", "--confirm"])?;
            assert_eq!(run(&["status"])?["installed"], false);
            assert_eq!(fs::read(marker)?, b"private");
            Ok(())
        })
    }

    #[test]
    fn quick_reuses_compressed_bytes_and_detects_corruption() -> io::Result<()> {
        fixture("quick", |dist, scratch| {
            let exe = dist.join("tadpole.exe");
            let record = dist.join(RECORD);
            fs::write(&exe, b"fixture executable")?;
            let mut hashes = Hashes::from([("tadpole.exe".into(), digest(&exe)?)]);
            let manifest = Manifest {
                version: VERSION.into(),
                repository: None,
                files: hashes.clone(),
            };
            fs::write(&record, serde_json::to_vec(&manifest)?)?;
            hashes.insert(RECORD.into(), digest(&record)?);
            let sources = BTreeMap::from([("tadpole.exe".into(), exe), (RECORD.into(), record)]);
            let full = make_zip(dist, scratch, &sources, &hashes, false)?;
            fs::write(scratch.join(SUMS), format!("{full}  {ARCHIVE}\n"))?;
            publish(dist, scratch)?;
            assert_eq!(full, make_zip(dist, scratch, &sources, &hashes, true)?);
            fs::remove_file(scratch.join(ARCHIVE))?;
            fs::write(dist.join(ARCHIVE), b"changed")?;
            assert!(make_zip(dist, scratch, &sources, &hashes, true).is_err());
            Ok(())
        })
    }

    #[test]
    fn incomplete_transaction_restores_previous_artifacts() -> io::Result<()> {
        fixture("rollback", |dist, scratch| {
            for name in [ARCHIVE, SUMS] {
                fs::write(dist.join(name), b"previous")?;
            }
            fs::write(scratch.join(ARCHIVE), b"current")?;
            assert!(publish(dist, scratch).is_err());
            for name in [ARCHIVE, SUMS] {
                assert_eq!(fs::read(dist.join(name))?, b"previous");
            }
            assert_eq!(fs::read(scratch.join(ARCHIVE))?, b"current");
            Ok(())
        })
    }

    #[test]
    fn scope_only_includes_redistributable_tool_paths() {
        for name in ["tools/jdk/bin/java.exe", "tools/ghidra/ghidraRun"] {
            assert!(selected(name).unwrap());
        }
        for name in [
            "gatekit.exe",
            "README.md",
            "tools/jdk-saved/java.exe",
            "profiles/example",
        ] {
            assert!(!selected(name).unwrap());
        }
        for name in [
            "tools/jdk/../profile",
            "tools/ghidra/a:stream",
            "tools/jdk/CON.txt",
            "tools/jdk//sub",
            "tools/ghidra/a\\b",
        ] {
            assert!(selected(name).is_err(), "{name}");
        }
    }

    #[test]
    fn options_distinguish_packaging_from_standalone_dbi() {
        assert!(Options::try_parse_from(["tool", "--quick", "--repository", "a/b"]).is_ok());
        assert!(Options::try_parse_from(["tool", "--dbi-only", "test", "--release"]).is_ok());
        assert!(
            Options::try_parse_from(["tool", "--dbi-only", "lint", "--check-install"]).is_err()
        );
        for repo in [
            "..",
            "../project",
            "user/sub/project",
            "https://host",
            "a/.",
            "a/",
        ] {
            assert!(repository(repo).is_err());
        }
    }
}
