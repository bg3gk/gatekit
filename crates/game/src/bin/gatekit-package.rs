//! Build and check both redistributable archives independently of the developer kit.
#[path = "../../../../sdk/rust/doc_build.rs"]
mod doc_build;
#[path = "bundle/docs.rs"]
mod docs;
#[path = "bundle/inapi.rs"]
mod inapi;
#[path = "bundle/notices.rs"]
mod notices;
#[path = "bundle/paths.rs"]
mod paths;
#[path = "bundle/site.rs"]
mod site;
use gatekit_game::{digest, packages, profile, validate_tree, validate_writable_file};
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::{
    collections::BTreeMap,
    env,
    ffi::OsStr,
    fs,
    io::{self, Cursor, Write},
    path::{Path, PathBuf},
    process::{Command, Stdio},
};
use zip::{ZipArchive, ZipWriter, write::SimpleFileOptions};

const MANAGER: &str = "GateKit-Manager.zip";
const SDK: &str = "GateKit-SDK.zip";
const SUMS: &str = "GateKit-Bundles.sha256";
const WORKSPACE: &str = r#"[workspace]
resolver = "3"
members = ["sdk/rust", "sdk/capture", "sdk/examples/first", "sdk/examples/second", "sdk/template", "crates/binary", "crates/i18n"]
"#;
const INDEPENDENT: &[(&str, &str)] = &[
    ("examples/reputation", "reputation.wasm"),
    ("examples/courier", "courier.wasm"),
    ("examples/lookout", "lookout.wasm"),
    ("examples/bonus", "bonus.wasm"),
    ("examples/observer", "observer.dll"),
    ("examples/favor", "favor.dll"),
    ("examples/penalty", "penalty.dll"),
    ("examples/health-watch", "health_watch.dll"),
    ("examples/party-world", "party_world.dll"),
    ("examples/character-creation", "character_creation.dll"),
    ("examples/trade", "trade.dll"),
    ("examples/controls", "controls.dll"),
    ("examples/visibility", "visibility.dll"),
    ("examples/focus-frame", "focus_frame.dll"),
    ("examples/item-labels", "item_labels.dll"),
    ("examples/split-journal", "split_journal.dll"),
    ("examples/runtime-status", "runtime_status.dll"),
    ("examples/reaction-stream", "reaction_stream.dll"),
    ("examples/storage-counts", "storage_counts.dll"),
    ("examples/binding-check", "binding_check.dll"),
    ("examples/save-probe", "save_probe.dll"),
    ("examples/play-clock", "play_clock.dll"),
];
const WORKSPACE_NATIVE: [(&str, &str); 3] = [
    ("examples/first", "first.dll"),
    ("examples/second", "second.dll"),
    ("template", "my_plugin.dll"),
];

fn compiled_examples() -> impl Iterator<Item = (&'static str, &'static str)> {
    INDEPENDENT
        .iter()
        .copied()
        .chain(WORKSPACE_NATIVE)
        .chain([("examples/guest", "lamp_guest.wasm")])
}
type Tree = BTreeMap<String, Vec<u8>>;

fn cargo_target(path: &Path) -> io::Result<PathBuf> {
    use std::path::{Component, Prefix};
    // nasm-rs appends "/" to OUT_DIR for its include path. Windows verbatim
    // paths reject that separator, so use the same drive path in DOS form.
    match path.components().next() {
        Some(Component::Prefix(p)) if matches!(p.kind(), Prefix::VerbatimDisk(_)) => {
            gatekit_session::drive_path(path)
        }
        _ => Ok(path.to_owned()),
    }
}

fn cargo(root: &Path, target: impl AsRef<Path>, args: &[&str]) -> io::Result<Vec<u8>> {
    // The MSVC linker option in the native flags does not apply to wasm-ld.
    let flags = if args.contains(&"wasm32-unknown-unknown") {
        String::new()
    } else if args.contains(&paths::WINDOWS) {
        paths::native_flags()?
    } else {
        paths::flags(&[])?
    };
    let mut command = Command::new(env::var_os("CARGO").unwrap_or_else(|| "cargo".into()));
    if args.first() == Some(&"doc") {
        // A broken intra-doc link must fail the SDK build on either target.
        command.env("CARGO_ENCODED_RUSTDOCFLAGS", "-Dwarnings");
    }
    let output = command
        .current_dir(root)
        // Let Cargo resolve the target relative to the working directory.
        .env("CARGO_TARGET_DIR", cargo_target(target.as_ref())?)
        .env("CARGO_ENCODED_RUSTFLAGS", flags)
        .args(args)
        .stderr(Stdio::inherit())
        .output()?;
    if !output.status.success() {
        if !args.contains(&"--message-format=json-render-diagnostics") {
            io::stderr().write_all(&output.stdout)?;
        }
        return Err(io::Error::other(format!(
            "cargo {} failed in {}",
            args.join(" "),
            root.display()
        )));
    }
    Ok(output.stdout)
}

struct Build {
    manager: Option<Tree>,
    validator: Vec<u8>,
    sdk_notices: Tree,
}

fn build(root: &Path, portable: &Path, sdk_only: bool) -> io::Result<Build> {
    // Resolve the validator separately so desktop features cannot change
    // the SDK or bring the desktop image codecs into a mod author's build.
    let release = [
        "build",
        "--target",
        paths::WINDOWS,
        "--release",
        "--locked",
        "--offline",
        "--message-format=json-render-diagnostics",
    ];
    let mut args = release.to_vec();
    args.extend([
        "-p",
        "gatekit-session",
        "--features",
        "packages,cli",
        "--bin",
        "gatekit-validate",
    ]);
    let mut messages = cargo(root, portable, &args)?;
    let mut sdk = notices::Artifacts::default();
    sdk.record(root, paths::WINDOWS, &messages)?;
    let mut player = notices::Artifacts::default();
    if !sdk_only {
        let mut args = release.to_vec();
        args.extend([
            "-p",
            "gatekit-host",
            "-p",
            "gatekit-desktop",
            "-p",
            "gatekit-manager",
            "-p",
            "gatekit-media",
            "--lib",
            "--bin",
            "GateKit-Manager",
            "--bin",
            "gatekit",
        ]);
        let desktop = cargo(root, portable, &args)?;
        player.record(root, paths::WINDOWS, &desktop)?;
        messages.push(b'\n');
        messages.extend(desktop);
        let mut args = release.to_vec();
        args.extend(["-p", "gatekit-game", "--bin", "gatekit-network"]);
        let network = cargo(root, portable, &args)?;
        player.record(root, paths::WINDOWS, &network)?;
        messages.push(b'\n');
        messages.extend(network);
    }
    let mut manager = Tree::new();
    let mut validator = None;
    for line in messages.split(|b| *b == b'\n').filter(|l| !l.is_empty()) {
        let message: Value = serde_json::from_slice(line)?;
        if message["reason"] != "compiler-artifact" {
            continue;
        }
        for file in message["filenames"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(Value::as_str)
        {
            let path = Path::new(file);
            let Some(name) = path.file_name().and_then(|n| n.to_str()) else {
                continue;
            };
            match name {
                "GateKit-Manager.exe" => {
                    manager.insert("GateKit Manager.exe".into(), fs::read(path)?);
                }
                "gatekit.exe" | "gatekit-network.exe" => {
                    manager.insert(name.into(), fs::read(path)?);
                }
                "gatekit_host.dll" => {
                    manager.insert("Runtime/GateKit.dll".into(), fs::read(path)?);
                }
                "gatekit_media.dll" => {
                    manager.insert("Runtime/GateKitMedia.dll".into(), fs::read(path)?);
                }
                "gatekit-validate.exe" => validator = Some(fs::read(path)?),
                _ => {}
            }
        }
    }
    let mut built = Build {
        manager: None,
        validator: validator.ok_or_else(|| io::Error::other("Missing package validator"))?,
        sdk_notices: sdk.collect(root, "SDK", Tree::new())?,
    };
    if sdk_only {
        return Ok(built);
    }
    if manager.len() != 5 {
        return Err(io::Error::other("Incomplete Manager bundle"));
    }
    manager.insert("LICENSE".into(), fs::read(root.join("LICENSE"))?);
    manager.extend(player.collect(root, "Manager", desktop_notices(root)?)?);
    let files = manager
        .iter()
        .map(|(name, data)| (name, format!("{:x}", Sha256::digest(data))))
        .collect::<BTreeMap<_, _>>();
    let manifest = serde_json::to_vec_pretty(
        &serde_json::json!({"version":env!("CARGO_PKG_VERSION"),"repository":env::var("GATEKIT_REPOSITORY").ok(),"files":files}),
    )?;
    manager.insert("gatekit-release.json".into(), manifest);
    built.manager = Some(manager);
    Ok(built)
}

fn desktop_notices(root: &Path) -> io::Result<Tree> {
    #[derive(serde::Deserialize)]
    struct Inventory {
        files: BTreeMap<String, String>,
        assets: BTreeMap<String, String>,
    }
    let folder = root.join("scripts/notices/desktop");
    let index = fs::read(folder.join("index.json"))?;
    let inventory: Inventory = serde_json::from_slice(&index)?;
    let mut files = Tree::new();
    for (path, hash) in inventory.assets {
        gatekit_packages::path::relative(&path)?;
        notices::verified(&root.join("crates/desktop").join(path), &hash)?;
    }
    for (name, hash) in inventory.files {
        gatekit_game::project::component(&name)?;
        files.insert(
            format!("desktop/{name}"),
            notices::verified(&folder.join(name), &hash)?,
        );
    }
    Ok(files)
}

fn sdk(root: &Path, scratch: &Path, validator: Vec<u8>) -> io::Result<Tree> {
    let mut files = Tree::new();
    files.insert(
        "Localization.md".into(),
        fs::read(root.join("crates/i18n/README.md"))?,
    );
    let mut guide =
        fs::read_to_string(root.join("crates/game/PACKAGES.md"))?.replace("](../../sdk/", "](");
    // The standalone kit does not contain the Manager sources or research programs.
    for (link, path) in [
        ("src/portraits/mod.rs", "crates/game/src/portraits/mod.rs"),
        (
            "../../scripts/README.md#build-manager-and-the-sdk",
            "scripts/README.md",
        ),
        (
            "../candlekeep/examples/portraits.rs",
            "crates/candlekeep/examples/portraits.rs",
        ),
        (
            "src/content/portraits/hud.rs",
            "crates/game/src/content/portraits/hud.rs",
        ),
        (
            "../tadpole/examples/portrait_trace.rs",
            "crates/tadpole/examples/portrait_trace.rs",
        ),
    ] {
        if let Some((start, end)) = guide.split_once(&format!("]({link})"))
            && let Some((before, text)) = start.rsplit_once('[')
        {
            guide = format!("{before}{text} (`{path}`){end}");
        }
    }
    files.insert("PACKAGES.md".into(), guide.into_bytes());
    let source = root.join("sdk");
    for path in [
        "README.md",
        "INAPI.md",
        "EXTENSIONS.md",
        "PROJECTS.md",
        "PLUGINS.md",
        "UI.md",
        "WORLD.md",
        "include/gatekit.h",
        "capture/Cargo.toml",
        "capture/lib.rs",
        "capture/avx2.rs",
        "capture/surface.rs",
        "capture/scene.rs",
        "rust/lib.rs",
        "rust/doc_build.rs",
        "rust/examples/reference.rs",
        "rust/reference.rs",
        "rust/inapi.rs",
        "rust/inapi/attack.rs",
        "rust/inapi/attack/tests.rs",
        "rust/inapi/attack_roll.rs",
        "rust/inapi/cower.rs",
        "rust/inapi/check.rs",
        "rust/inapi/property.rs",
        "rust/inapi/input.rs",
        "rust/inapi/input_catalog.rs",
        "rust/inapi/input/keyboard.rs",
        "rust/inapi/input/mouse.rs",
        "rust/inapi/input/pad.rs",
        "rust/inapi/keyboard.rs",
        "rust/inapi/split.rs",
        "rust/inapi/creation.rs",
        "rust/inapi/creation/tests.rs",
        "rust/inapi/creation/wire.rs",
        "rust/inapi/trade.rs",
        "rust/inapi/trade/tests.rs",
        "rust/inapi/trade/wire.rs",
        "rust/inapi/dialogue.rs",
        "rust/inapi/dialogue/tests.rs",
        "rust/inapi/dialogue/wire.rs",
        "rust/inapi/party_world.rs",
        "rust/inapi/party_world/tests.rs",
        "rust/inapi/server_watch.rs",
        "rust/inapi/status_change.rs",
        "rust/inapi/status_request.rs",
        "rust/inapi/status_request/tests/delivery.rs",
        "rust/inapi/story_flag.rs",
        "rust/inapi/story_flag/tests.rs",
        "rust/inapi/guest.rs",
        "rust/inapi/guest/input.rs",
        "rust/inapi/task.rs",
        "rust/inapi/task/driver.rs",
        "rust/inapi/shared.rs",
        "rust/inapi/lists.rs",
        "rust/inapi/summary.rs",
        "rust/inapi/summary/inspect.rs",
        "rust/inapi/summary/page.rs",
        "rust/inapi/summary/sections.rs",
        "rust/inapi/summary/tests.rs",
        "rust/inapi/open.rs",
        "rust/inapi/reaction.rs",
        "rust/inapi/reaction/events.rs",
        "rust/inapi/view.rs",
        "rust/inapi/ui.rs",
        "rust/inapi/ui/items.rs",
        "rust/inapi/ui/tests/controls.rs",
        "rust/inapi/ui/tests/items.rs",
        "rust/inapi/ui/wire/items.rs",
        "rust/inapi/ui/wire.rs",
        "rust/inapi/ui/tests.rs",
        "rust/inapi/activation.rs",
        "rust/inapi/health.rs",
        "rust/inapi/spatial.rs",
        "rust/inapi/spatial/wire.rs",
        "rust/inapi/wait.rs",
        "rust/inapi/wait/tests.rs",
        "rust/storage.rs",
        "rust/resources.rs",
        "rust/i18n.rs",
        "rust/formatter.rs",
        "rust/exchange.rs",
        "rust/exchange/unit.rs",
        "rust/exchange/tests.rs",
        "rust/extensions.rs",
        "rust/extensions/consumer.rs",
        "rust/extensions/provider.rs",
        "rust/extensions/provider/guest.rs",
        "rust/extensions/provider/tests.rs",
        "rust/extensions/abi.rs",
        "rust/extensions/wire.rs",
        "rust/extensions/streams.rs",
        "rust/extensions/summary.rs",
        "rust/extensions/tests.rs",
        "rust/equipment.rs",
        "rust/ui.rs",
        "rust/bindings.rs",
        "rust/fields.rs",
        "rust/services.rs",
        "rust/services/generate.rs",
        "rust/services/tests.rs",
        "rust/services/wasm.rs",
        "rust/tests/abi.rs",
        "rust/Cargo.toml",
        "examples/first/build.rs",
        "examples/first/lamp.rs",
        "examples/reputation/README.md",
        "examples/reputation/console.txt",
        "examples/reputation/transform.txt",
        "examples/reputation/contracts.rs",
        "examples/reputation/adjust.rs",
        "examples/reputation/vote.rs",
        "examples/party-world/flow.rs",
        "examples/character-creation/flow.rs",
        "examples/trade/flow.rs",
        "examples/runtime-status/flow.rs",
        "examples/reputation/state.rs",
        "examples/reputation/state/tests.rs",
        "examples/observer/streams.rs",
        "examples/lookout/tests.rs",
        "examples/favor/participant.rs",
        "examples/binding-check/README.md",
        "examples/binding-check/package/mode.txt",
        "examples/storage-counts/README.md",
        "examples/save-probe/README.md",
        "examples/guest/Cargo.lock",
        "examples/prepare/Cargo.toml",
        "examples/prepare/Cargo.lock",
        "examples/prepare/lib.rs",
        "examples/prepare/gatekit.toml",
        "examples/prepare/README.md",
        "examples/prepare/Data/Supplies/stock.toml",
        "examples/translation/gatekit.toml",
        "examples/translation/package/Locales/ru.json",
        "examples/resources/gatekit.toml",
        "examples/resources/package/Locales/en.json",
        "examples/resources/package/Locales/ru.json",
        "examples/resources/package/Changes.toml",
        "examples/overrides/gatekit.toml",
        "examples/overrides/package/Locales/ru.json",
        "examples/overrides/package/Changes.toml",
        "examples/data/gatekit.toml",
        "examples/data/package/Colors/default.toml",
        "examples/native-project/gatekit.toml",
        "examples/native-project/README.md",
        "examples/native-project/Data/BG3/Public/ExampleLanterns_4b88fbcd-f5ba-409d-b05e-c352a97e8e91/Stats/Generated/Data/Status_Lanterns.txt",
        "examples/spell-patch/gatekit.toml",
        "examples/spell-patch/README.md",
        "examples/spell-patch/Data/Spells/radius.toml",
        "examples/spell-patch/Data/BG3/Public/ExamplePulse_5ac63772-ad02-4bb8-afec-8d40838f91e3/Stats/Generated/Data/Spell_ExamplePulse.txt",
    ] {
        files.insert(
            path.into(),
            fs::read(source.join(path))
                .map_err(|e| io::Error::other(format!("sdk/{path}: {e}")))?,
        );
    }
    for &(folder, _) in INDEPENDENT {
        let path = format!("{folder}/Cargo.lock");
        files.insert(path.clone(), fs::read(source.join(path))?);
    }
    for (folder, _) in compiled_examples() {
        for name in ["gatekit.toml", "Cargo.toml", "lib.rs"] {
            let path = format!("{folder}/{name}");
            files.insert(path.clone(), fs::read(source.join(path))?);
        }
    }
    // Freeze examples to this SDK even when the author later upgrades Manager.
    for (name, bytes) in &mut files {
        if name.ends_with("/gatekit.toml") {
            let mut doc: toml::Table =
                toml::from_str(std::str::from_utf8(bytes).map_err(io::Error::other)?)
                    .map_err(io::Error::other)?;
            if gatekit_game::project::Project::pin_reference_build(&mut doc) {
                *bytes = toml::to_string_pretty(&doc)
                    .map_err(io::Error::other)?
                    .into_bytes();
            }
        }
    }
    let mut files: Tree = files
        .into_iter()
        .map(|(name, bytes)| (format!("sdk/{name}"), bytes))
        .collect();
    let manifest = fs::read_to_string(root.join("Cargo.toml"))?;
    let workspace: toml::Value = toml::from_str(&manifest).map_err(io::Error::other)?;
    let defaults = workspace
        .get("workspace")
        .and_then(|v| v.get("package"))
        .ok_or_else(|| io::Error::other("Missing shared crate metadata"))?;
    let cargo_manifest = format!(
        "{WORKSPACE}\n[workspace.package]\n{}",
        toml::to_string(defaults).map_err(io::Error::other)?
    );
    files.insert("Cargo.toml".into(), cargo_manifest.into_bytes());
    for path in ["LICENSE", "rust-toolchain.toml", ".cargo/config.toml"] {
        files.insert(path.into(), fs::read(root.join(path))?);
    }
    // The validator and native author tools share PE and localization readers.
    for name in ["binary", "i18n"] {
        let folder = root.join("crates").join(name);
        files.insert(
            format!("crates/{name}/Cargo.toml"),
            fs::read(folder.join("Cargo.toml"))?,
        );
        let mut pending = vec![folder.join("src")];
        while let Some(dir) = pending.pop() {
            for entry in fs::read_dir(dir)? {
                let path = entry?.path();
                let meta = gatekit_game::checked(&path)?;
                if meta.is_dir() {
                    pending.push(path);
                } else if path.extension().is_some_and(|ext| ext == "rs") {
                    let key = path
                        .strip_prefix(root)
                        .map_err(io::Error::other)?
                        .to_str()
                        .ok_or_else(|| io::Error::other("Non-Unicode SDK path"))?
                        .replace('\\', "/");
                    files.insert(key, fs::read(&path)?);
                }
            }
        }
    }
    // Start from the tested versions. Cargo prunes packages outside the kit.
    let lock = scratch.join("lock");
    for (path, bytes) in &files {
        let destination = lock.join(path);
        fs::create_dir_all(destination.parent().unwrap())?;
        fs::write(destination, bytes)?;
    }
    let pinned = fs::read_to_string(root.join("Cargo.lock"))?;
    fs::write(lock.join("Cargo.lock"), &pinned)?;
    cargo(
        &lock,
        "target",
        &["tree", "--workspace", "--offline", "--depth", "0"],
    )?;
    let resolved = fs::read_to_string(lock.join("Cargo.lock"))?;
    check_pins(&pinned, &resolved)?;
    files.insert("Cargo.lock".into(), resolved.into_bytes());
    files.insert("sdk/inapi.json".into(), sdk_catalog(&lock)?);
    files.insert("gatekit-validate.exe".into(), validator);
    Ok(files)
}

fn sdk_catalog(dir: &Path) -> io::Result<Vec<u8>> {
    inapi_catalog(dir, &dir.join("target"), "../target/")
}

// Generate both references from the exact kit sources. Check the route from
// each crate landing page to the first query before indexing the methods.
fn inapi_catalog(dir: &Path, target: &Path, link_prefix: &str) -> io::Result<Vec<u8>> {
    doc_build::references(target, |args| cargo(dir, target, args).map(|_| ()))?;
    inapi::catalog(target, link_prefix)
}

fn check_pins(pinned: &str, resolved: &str) -> io::Result<()> {
    #[derive(serde::Deserialize)]
    struct Lock {
        package: Vec<Package>,
    }
    #[derive(serde::Deserialize, PartialEq)]
    struct Package {
        name: String,
        version: String,
        source: Option<String>,
        checksum: Option<String>,
    }
    let parse = |text: &str| toml::from_str::<Lock>(text).map_err(io::Error::other);
    let pins = parse(pinned)?;
    for package in parse(resolved)?.package {
        if !pins.package.contains(&package) {
            return Err(io::Error::other(format!(
                "Unpinned SDK package {} {}",
                package.name, package.version
            )));
        }
    }
    Ok(())
}

fn archive(files: &Tree) -> io::Result<Vec<u8>> {
    let mut zip = ZipWriter::new(Cursor::new(Vec::new()));
    let options = SimpleFileOptions::default()
        .last_modified_time(zip::DateTime::default())
        .compression_method(zip::CompressionMethod::Deflated);
    for (name, bytes) in files {
        if name.ends_with('/') {
            zip.add_directory(name, options)?;
        } else {
            zip.start_file(name, options)?;
            zip.write_all(bytes)?;
        }
    }
    Ok(zip.finish()?.into_inner())
}

// The kit guides use plain English Markdown headings.
fn has_heading(markdown: &str, anchor: &str) -> bool {
    markdown.lines().any(|line| {
        let Some(text) = line
            .strip_prefix('#')
            .and_then(|s| s.trim_start_matches('#').strip_prefix(' '))
        else {
            return false;
        };
        text.trim()
            .chars()
            .filter(|c| c.is_ascii_alphanumeric() || matches!(c, ' ' | '-' | '_'))
            .map(|c| {
                if c == ' ' {
                    '-'
                } else {
                    c.to_ascii_lowercase()
                }
            })
            .eq(anchor.chars())
    })
}

fn unpack(files: &Tree, destination: &Path) -> io::Result<Vec<u8>> {
    let bytes = archive(files)?;
    let mut zip = ZipArchive::new(Cursor::new(&bytes))?;
    if zip.len() != files.len() {
        return Err(io::Error::other("Incomplete archive"));
    }
    fs::create_dir(destination)?;
    zip.extract(destination)?;
    for (name, expected) in files {
        let path = destination.join(name);
        let valid = if name.ends_with('/') {
            path.is_dir()
        } else {
            fs::read(path)? == *expected
        };
        if !valid {
            return Err(io::Error::other(format!("Archive did not preserve {name}")));
        }
    }
    // Guides move when packaged. Resolve relative links in the extracted layout.
    let root = destination.canonicalize()?;
    for name in files.keys().filter(|name| name.ends_with(".md")) {
        let guide = destination.join(name);
        let text = fs::read_to_string(&guide)?;
        let links = if name == "THIRD_PARTY.md" {
            text.split_once("\n## Appendix\n")
                .ok_or_else(|| io::Error::other("Missing notice appendix"))?
                .0
        } else {
            &text
        };
        for tail in links.split("](").skip(1) {
            let Some((link, _)) = tail.split_once(')') else {
                continue;
            };
            if link.starts_with("https://") || link.starts_with("http://") {
                continue;
            }
            let (file, anchor) = link.split_once('#').unwrap_or((link, ""));
            let target = if file.is_empty() {
                guide.clone()
            } else {
                guide.parent().unwrap().join(file)
            };
            if !target
                .canonicalize()
                .is_ok_and(|path| path.starts_with(&root))
                || (!anchor.is_empty()
                    && target.extension().is_some_and(|ext| ext == "md")
                    && !has_heading(&fs::read_to_string(&target)?, anchor))
            {
                return Err(io::Error::other(format!(
                    "Missing packaged link in {name}: {link}"
                )));
            }
        }
    }
    Ok(bytes)
}

fn check_manager(dir: &Path) -> io::Result<()> {
    gatekit_game::player::verify_runtime(&dir.join("Runtime/GateKit.dll"))?;
    for image in [
        "GateKit Manager.exe",
        "gatekit.exe",
        "gatekit-network.exe",
        "Runtime/GateKit.dll",
        "Runtime/GateKitMedia.dll",
    ] {
        let mut pe = paths::portable_image(&dir.join(image))?;
        if image == "gatekit-network.exe" {
            for import in pe.imports().map_err(io::Error::other)? {
                let dll = import.dll.to_ascii_lowercase();
                if !dll.starts_with("api-ms-win-")
                    && !matches!(
                        dll.as_str(),
                        "combase.dll"
                            | "kernel32.dll"
                            | "ole32.dll"
                            | "advapi32.dll"
                            | "shell32.dll"
                            | "oleaut32.dll"
                            | "userenv.dll"
                            | "ntdll.dll"
                    )
                {
                    return Err(io::Error::other(format!(
                        "Unexpected service dependency: {dll}"
                    )));
                }
            }
        }
    }
    let status = gatekit_game::release::bundle_info(dir, true)?;
    if status["ready"] != true {
        return Err(io::Error::other("Manager inventory mismatch"));
    }
    for args in [["profile", "list"], ["tools", "status"]] {
        let result = Command::new(dir.join("gatekit.exe"))
            .args(args)
            .arg("--json")
            .env_remove("GATEKIT_HOME")
            .env_remove("GATEKIT_PROFILE")
            .env_remove("LOCALAPPDATA")
            .current_dir(dir)
            .output()?;
        let value: Value = serde_json::from_slice(&result.stdout)?;
        if !result.status.success()
            || (args[0] == "profile" && value["profiles"] != serde_json::json!([]))
            || (args[0] == "tools" && value["installed"] != false)
        {
            return Err(io::Error::other(format!("Portable check failed: {value}")));
        }
    }
    Ok(())
}

fn standalone_project(dir: &Path) -> io::Result<PathBuf> {
    let native = dir.with_file_name("Native");
    fs::create_dir(&native)?;
    for name in ["lib.rs", "gatekit.toml"] {
        fs::copy(dir.join("sdk/template").join(name), native.join(name))?;
    }
    fs::copy(
        dir.join("rust-toolchain.toml"),
        native.join("rust-toolchain.toml"),
    )?;
    let template = fs::read_to_string(dir.join("sdk/template/Cargo.toml"))?;
    let manifest = template.replace("\"../rust\"", "\"../SDK/sdk/rust\"");
    fs::write(
        native.join("Cargo.toml"),
        format!("{manifest}\n[workspace]\n"),
    )?;
    cargo(&native, "target", &["generate-lockfile", "--offline"])?;
    cargo(
        &native,
        "target",
        &["build", "--offline", "--locked", "--release"],
    )?;
    Ok(native)
}

fn should_check_msvc_layout(compiler: Option<&OsStr>, path: Option<&OsStr>) -> bool {
    // Let the ABI test report an invalid explicit override as an error.
    compiler.is_some()
        || path.is_some_and(|path| env::split_paths(path).any(|dir| dir.join("cl.exe").is_file()))
}

fn check_sdk(dir: &Path) -> io::Result<()> {
    paths::portable_image(&dir.join("gatekit-validate.exe"))?;
    if fs::read(dir.join("sdk/inapi.json"))? != sdk_catalog(dir)? {
        return Err(io::Error::other(
            "The unpacked SDK does not reproduce the InAPI catalog",
        ));
    }
    println!("Verified native and Wasm rustdoc and InAPI links from the extracted SDK");
    let native = standalone_project(dir)?;
    let built = cargo(
        dir,
        "target",
        &[
            "build",
            "--workspace",
            "--release",
            "--locked",
            "--offline",
            "--message-format=json-render-diagnostics",
        ],
    )?;
    let mut generated = false;
    for line in built.split(|b| *b == b'\n').filter(|l| !l.is_empty()) {
        let message: Value = serde_json::from_slice(line)?;
        if message["reason"] == "build-script-executed"
            && let Some(path) = message["out_dir"].as_str()
        {
            let path = Path::new(path);
            if !path.join("service.md").is_file() {
                continue;
            }
            for name in ["service.md", "service.h", "exports.toml"] {
                if !fs::read_to_string(path.join(name))?.contains("gatekit/first/lamp.adjust") {
                    return Err(io::Error::other(format!(
                        "Incorrect First Light artifact: {name}"
                    )));
                }
            }
            generated = true;
        }
    }
    if !generated {
        return Err(io::Error::other("Missing First Light service bindings"));
    }
    cargo(
        dir,
        "target",
        &[
            "test",
            "--locked",
            "--offline",
            "-p",
            "gatekit-sdk",
            "--features",
            "gatekit-sdk/guest,gatekit-sdk/provider",
            "-p",
            "gatekit-capture",
            "--features",
            "gatekit-capture/scene",
        ],
    )?;
    if should_check_msvc_layout(
        env::var_os("GATEKIT_CL").as_deref(),
        env::var_os("PATH").as_deref(),
    ) {
        cargo(
            dir,
            "target",
            &[
                "test",
                "--locked",
                "--offline",
                "-p",
                "gatekit-sdk",
                "--test",
                "abi",
                "--",
                "--ignored",
            ],
        )?;
        println!("Verified SDK header layout with MSVC");
    } else {
        eprintln!(
            "Skipped SDK header layout check: cl.exe not on PATH. Run from an x64 MSVC developer prompt or set GATEKIT_CL and INCLUDE."
        );
    }
    // World tasks and Console share the opt-in guest API. Build it from
    // the unpacked SDK alongside the provider and callback interfaces.
    cargo(
        dir,
        "target",
        &[
            "build",
            "--locked",
            "--offline",
            "--release",
            "-p",
            "gatekit-sdk",
            "--features",
            "gatekit-sdk/guest,gatekit-sdk/provider",
            "--target",
            "wasm32-unknown-unknown",
        ],
    )?;
    for example in ["guest", "prepare"] {
        cargo(
            dir,
            "target",
            &[
                "build",
                "--locked",
                "--offline",
                "--release",
                "--manifest-path",
                &format!("sdk/examples/{example}/Cargo.toml"),
                "--target",
                "wasm32-unknown-unknown",
            ],
        )?;
    }
    let prepare_assets = dir.join("sdk/examples/prepare/package");
    fs::create_dir(&prepare_assets)?;
    fs::copy(
        dir.join("target/wasm32-unknown-unknown/release/supply_total.wasm"),
        prepare_assets.join("supply_total.wasm"),
    )?;
    for &(example, file) in INDEPENDENT {
        for action in ["test", "build"] {
            let manifest = format!("sdk/{example}/Cargo.toml");
            let mut args = vec![
                action,
                "--locked",
                "--offline",
                "--release",
                "--manifest-path",
                &manifest,
            ];
            if action == "build" && file.ends_with(".wasm") {
                args.extend(["--target", "wasm32-unknown-unknown"]);
            }
            cargo(dir, "target", &args)?;
        }
    }
    let staging = dir.join("target/packages");
    fs::create_dir(&staging)?;
    fs::create_dir(staging.join("examples"))?;
    let mut examples = Vec::new();
    for (folder, file) in compiled_examples() {
        let entry = if file.ends_with(".wasm") {
            dir.join("target/wasm32-unknown-unknown/release").join(file)
        } else if folder == "template" {
            native.join("target/release").join(file)
        } else {
            dir.join("target/release").join(file)
        };
        let target = staging.join(folder);
        gatekit_game::project::author::stage(&dir.join("sdk").join(folder), &target, Some(&entry))?;
        examples.push(target);
    }
    for name in [
        "data",
        "resources",
        "translation",
        "overrides",
        "native-project",
        "spell-patch",
        "prepare",
    ] {
        let target = staging.join("examples").join(name);
        gatekit_game::project::author::stage(&dir.join("sdk/examples").join(name), &target, None)?;
        examples.push(target);
    }
    let library = staging.join("GateKitMods");
    let state = staging.join("profile");
    fs::create_dir(&state)?;
    let count = examples.len();
    for folder in examples {
        let verified = packages::verify(&folder)?;
        let package = staging.join(format!(
            "{}-{}.gkm",
            verified.recommended_name, verified.manifest.version
        ));
        for pack in [true, false] {
            let mut command = Command::new(dir.join("gatekit-validate.exe"));
            if pack {
                command.arg("--pack").arg(&folder);
            }
            let output = command
                .current_dir(&staging)
                .arg(&package)
                .stderr(Stdio::inherit())
                .output()?;
            if !output.status.success() {
                return Err(io::Error::other(format!(
                    "Standalone validator rejected {}",
                    folder.display()
                )));
            }
            let checked: packages::Package = serde_json::from_slice(&output.stdout)?;
            if checked.sha256 != verified.sha256
                || checked.manifest != verified.manifest
                || !checked.warnings.is_empty()
            {
                return Err(io::Error::other(format!(
                    "Standalone validator disagrees on {}: {:?}",
                    folder.display(),
                    checked.warnings
                )));
            }
        }
        let installed = packages::install(&library, &package, false)?;
        if installed.sha256 != verified.sha256 || installed.manifest != verified.manifest {
            return Err(io::Error::other(format!(
                "Installing {} changed the package",
                package.display()
            )));
        }
        packages::set_enabled(&library, &state, &verified.manifest.id, true)?;
        println!("Verified {}", verified.manifest.id);
    }
    let catalog = packages::catalog(&library, &state, gatekit_game::player::BUILD)?;
    if !catalog.disabled.is_empty() || catalog.packages.len() != count {
        return Err(io::Error::other(format!(
            "SDK example catalog mismatch: {:?}",
            catalog.disabled
        )));
    }
    let links = catalog
        .contracts
        .reverse("gatekit/first/lamp.adjust")
        .map(|link| (link.consumer.as_str(), link))
        .collect::<BTreeMap<_, _>>();
    if links.len() != 2
        || !links.contains_key("gatekit/lamp-guest")
        || links
            .get("gatekit/second")
            .is_none_or(|link| link.import.feature != "Startup brightness")
        || links.values().any(|link| {
            link.provider.as_deref() != Some("gatekit/first")
                || link.status != packages::contracts::Status::Available
                || link.import.source.is_none()
        })
    {
        return Err(io::Error::other(
            "Compiled SDK service references do not match",
        ));
    }
    let adjust = catalog
        .contracts
        .reverse("gatekit/reputation/adjust")
        .map(|link| (link.consumer.as_str(), link))
        .collect::<BTreeMap<_, _>>();
    if adjust.keys().copied().collect::<Vec<_>>()
        != ["gatekit/bonus", "gatekit/favor", "gatekit/penalty"]
        || adjust.values().any(|link| {
            link.provider.as_deref() != Some("gatekit/reputation")
                || link.status != packages::contracts::Status::Available
                || link.import.optional != (link.consumer != "gatekit/bonus")
        })
        || !catalog.packages.iter().any(|package| {
            let manifest = &package.manifest;
            manifest.id == "gatekit/reputation"
                && manifest.is_wasm()
                && manifest.contracts.exports.len() == 7
        })
    {
        return Err(io::Error::other(
            "InAPI provider or participant links missing",
        ));
    }
    use packages::contracts::Status::{Available, IncompatibleGeneration, MissingOperation};
    let requests = catalog
        .contracts
        .links
        .iter()
        .filter(|link| link.consumer == "gatekit/courier")
        .map(|link| {
            (
                (link.import.operation.as_str(), link.import.generation),
                (link.import.optional, link.status),
            )
        })
        .collect::<BTreeMap<_, _>>();
    if requests
        != BTreeMap::from([
            (("gatekit/reputation/read", 1), (true, Available)),
            (("gatekit/reputation/change", 1), (true, Available)),
            (("gatekit/reputation/result", 1), (true, Available)),
            (("gatekit/reputation/missing", 1), (true, MissingOperation)),
            (
                ("gatekit/reputation/read", 2),
                (true, IncompatibleGeneration),
            ),
        ])
    {
        return Err(io::Error::other(format!(
            "Wasm operation lookup mismatch: {requests:?}"
        )));
    }
    let streams = catalog
        .contracts
        .links
        .iter()
        .filter(|link| link.consumer == "gatekit/lookout")
        .map(|link| {
            (
                (link.import.operation.as_str(), link.import.generation),
                (link.provider.as_deref(), link.import.optional, link.status),
            )
        })
        .collect::<BTreeMap<_, _>>();
    let reputation = (Some("gatekit/reputation"), true, Available);
    if streams
        != BTreeMap::from([
            (("gatekit/reputation/score", 1), reputation),
            (("gatekit/reputation/written", 1), reputation),
        ])
    {
        return Err(io::Error::other(format!(
            "Wasm stream imports mismatch: {streams:?}"
        )));
    }
    // Console supplies this owner after startup. Only Bonus needs the
    // installed provider. Keep every other consumer in the launch plan.
    packages::uninstall(&library, "gatekit/bonus")?;
    packages::uninstall(&library, "gatekit/reputation")?;
    let clients = packages::catalog(&library, &state, gatekit_game::player::BUILD)?;
    if !clients.disabled.is_empty() || clients.packages.len() != count - 2 {
        return Err(io::Error::other(format!(
            "Optional consumers blocked without Reputation: {:?}",
            clients.disabled
        )));
    }
    println!("Verified the SDK clients without an installed Reputation provider");
    for package in clients.packages {
        packages::uninstall(&library, &package.manifest.id)?;
    }
    Ok(())
}

fn write_bundles(target: &Path, manager: Option<Vec<u8>>, sdk: Vec<u8>) -> io::Result<()> {
    let mut dist = gatekit_game::player::directory(target, "dist")?;
    let mut archives = Vec::new();
    if let Some(manager) = manager {
        archives.push((MANAGER, manager));
    } else {
        // An SDK check must never invalidate a previously verified pair.
        dist = gatekit_game::player::directory(&dist, "sdk")?;
    }
    archives.push((SDK, sdk));
    let sums = dist.join(SUMS);
    let has_sums = sums.try_exists()?;
    let previous = if has_sums {
        validate_writable_file(&sums)?;
        fs::read_to_string(&sums)?
    } else {
        String::new()
    };
    let mut updated = String::new();
    for (name, bytes) in &archives {
        let path = dist.join(name);
        if path.try_exists()? {
            validate_writable_file(&path)?;
            let record = format!("{}  {name}", digest(&path)?);
            if !previous.lines().any(|l| l == record) && fs::read(&path)? != *bytes {
                return Err(io::Error::other(format!(
                    "Preserved unrecognized output {}",
                    path.display()
                )));
            }
        }
        updated.push_str(&format!("{:x}  {name}\n", Sha256::digest(bytes)));
    }
    if has_sums
        && (previous.lines().count() != archives.len()
            || !previous.lines().zip(&archives).all(|(line, (name, _))| {
                line.split_once("  ").is_some_and(|(hash, n)| {
                    n == *name && hash.len() == 64 && hash.bytes().all(|b| b.is_ascii_hexdigit())
                })
            }))
    {
        return Err(io::Error::other("Preserved unrecognized bundle checksums"));
    }
    for (name, bytes) in archives
        .into_iter()
        .chain([(SUMS, updated.as_bytes().to_vec())])
    {
        let target = dist.join(name);
        if target.try_exists()? && fs::read(&target)? == bytes {
            continue;
        }
        gatekit_game::profiles::write_private(&target, &bytes)?;
    }
    print!("{updated}");
    Ok(())
}

fn main() -> io::Result<()> {
    let root = profile::resolve(&Path::new(env!("CARGO_MANIFEST_DIR")).join("../.."))?;
    let args = env::args_os().skip(1).collect::<Vec<_>>();
    let target = root.join(env::var_os("CARGO_TARGET_DIR").unwrap_or_else(|| "target".into()));
    let sdk_only = match args.as_slice() {
        [] => false,
        [option] if option == "--docs" => return docs::build(&root, &target.join("manual"), false),
        [option, out] if option == "--site" => return site::build(&root, Path::new(out)),
        [option] if option == "--sdk-only" => true,
        [option] if option == "--inapi-catalog" => {
            return io::stdout().write_all(&inapi_catalog(&root, &target, "")?);
        }
        _ => {
            return Err(io::Error::other(
                "Usage: gatekit-package [--docs | --site NEW_DIRECTORY | --sdk-only | --inapi-catalog]",
            ));
        }
    };
    let Build {
        manager,
        validator,
        sdk_notices,
    } = build(&root, &target.join("portable"), sdk_only)?;
    let target = profile::resolve(&target)?;
    // Both SDK smoke builds own a workspace and a lockfile independent of the checkout.
    let scratch = target.join(format!("GateKit-check-{}", profile::unique()?));
    fs::create_dir(&scratch)?;
    let result = (|| {
        let mut sdk = sdk(&root, &scratch, validator)?;
        sdk.extend(sdk_notices);
        let manager = if let Some(files) = manager {
            let player_dir = scratch.join("Manager");
            let bytes = unpack(&files, &player_dir)?;
            check_manager(&player_dir)?;
            Some(bytes)
        } else {
            None
        };
        let sdk_dir = scratch.join("SDK");
        let sdk = unpack(&sdk, &sdk_dir)?;
        check_sdk(&sdk_dir)?;
        write_bundles(&target, manager, sdk)
    })();
    validate_tree(&scratch, false)?;
    fs::remove_dir_all(&scratch)?;
    result
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cargo_targets_accept_nasm_separators_and_preserve_relative_paths() -> io::Result<()> {
        let root = Path::new(env!("CARGO_MANIFEST_DIR")).canonicalize()?;
        let target = cargo_target(&root)?;
        assert!(!target.as_os_str().as_encoded_bytes().starts_with(br"\\?\"));
        assert_eq!(target.canonicalize()?, root);
        assert_eq!(cargo_target(Path::new("target"))?, Path::new("target"));
        Ok(())
    }

    #[test]
    fn fonts_and_symbols_have_pinned_notices() -> io::Result<()> {
        let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
        let files = desktop_notices(&root)?;
        let index: Value =
            serde_json::from_slice(&fs::read(root.join("scripts/notices/desktop/index.json"))?)?;
        for folder in ["fonts", "icons"] {
            for file in fs::read_dir(root.join("crates/desktop").join(folder))? {
                let key = format!("{folder}/{}", file?.file_name().to_string_lossy());
                assert!(index["assets"][&key].is_string(), "{key}");
            }
        }
        for source in index["sources"].as_array().unwrap() {
            for name in source["notices"].as_object().unwrap().keys() {
                assert!(files.contains_key(&format!("desktop/{name}")));
            }
        }
        Ok(())
    }

    #[test]
    fn msvc_layout_check_uses_override_or_developer_prompt() -> io::Result<()> {
        assert!(should_check_msvc_layout(
            Some("custom-cl.exe".as_ref()),
            None
        ));
        assert!(!should_check_msvc_layout(None, None));
        let root = env::temp_dir().join(format!("bundle-{}", profile::unique()?));
        fs::create_dir(&root)?;
        let path = env::join_paths([root.join("other"), root.clone()]).unwrap();
        assert!(!should_check_msvc_layout(None, Some(&path)));
        let cl = root.join("cl.exe");
        fs::write(&cl, [])?;
        assert!(should_check_msvc_layout(None, Some(&path)));
        fs::remove_file(cl)?;
        fs::remove_dir(root)
    }

    #[test]
    fn guide_links_follow_headings_in_the_distributed_files() {
        let body = "Read this first.\n## Read, request, confirm\n#### InAPI extensions";
        assert!(has_heading(body, "read-request-confirm"));
        assert!(has_heading(body, "inapi-extensions"));
        assert!(!has_heading(body, "read-this-first"));
        assert!(!has_heading(body, "read-request"));
    }

    #[test]
    fn sdk_lock_can_drop_unused_packages_but_keeps_each_source_and_checksum() {
        let sdk = r#"[[package]]
name = "reader"
version = "1.0.0"
source = "registry+https://example.org/index"
checksum = "aa"
"#;
        let root = format!("{sdk}[[package]]\nname = 'app'\nversion = '0.1.0'\n");
        check_pins(&root, sdk).unwrap();
        for (field, change) in [
            ("1.0.0", "1.0.1"),
            ("example.org", "example.net"),
            ("aa", "ab"),
        ] {
            assert!(check_pins(&root, &sdk.replace(field, change)).is_err());
        }
    }

    #[test]
    fn sdk_only_and_paired_outputs_have_independent_inventories() -> io::Result<()> {
        let root = env::temp_dir()
            .canonicalize()?
            .join(format!("bundle-{}", profile::unique()?));
        fs::create_dir(&root)?;
        write_bundles(&root, Some(b"player".to_vec()), b"paired".to_vec())?;
        let dist = root.join("dist");
        let standalone = dist.join("sdk");
        let pair = fs::read(dist.join(SUMS))?;
        write_bundles(&root, None, b"standalone".to_vec())?;
        assert_eq!(fs::read(dist.join(SUMS))?, pair);
        assert_eq!(fs::read(dist.join(MANAGER))?, b"player");
        assert_eq!(fs::read(dist.join(SDK))?, b"paired");
        assert_eq!(
            fs::read_to_string(standalone.join(SUMS))?,
            format!("{}  {SDK}\n", digest(&standalone.join(SDK))?)
        );
        write_bundles(&root, None, b"new".to_vec())?;
        assert_eq!(fs::read(standalone.join(SDK))?, b"new");
        fs::write(standalone.join(SDK), "foreign")?;
        assert!(write_bundles(&root, None, b"ours".to_vec()).is_err());
        assert_eq!(fs::read(standalone.join(SDK))?, b"foreign");
        for dir in [&standalone, &dist] {
            for file in [SDK, SUMS] {
                fs::remove_file(dir.join(file))?;
            }
        }
        fs::remove_file(dist.join(MANAGER))?;
        fs::remove_dir(standalone)?;
        fs::remove_dir(dist)?;
        fs::remove_dir(root)
    }

    #[test]
    #[ignore = "set GATEKIT_CATALOG_GKM and GATEKIT_CATALOG_SOURCE to a complete GKM and its source locale folder"]
    fn packaged_catalogs_preserve_all_game_languages() -> io::Result<()> {
        use gatekit_i18n::{
            BG3_LANGUAGES, Catalog, Entry, Source, loca, locale_files, stable_handle, xml,
        };
        let path = PathBuf::from(env::var_os("GATEKIT_CATALOG_GKM").expect("Specify GKM"));
        let source =
            PathBuf::from(env::var_os("GATEKIT_CATALOG_SOURCE").expect("Specify locale directory"));
        let package = packages::verify(&path)?;
        let owner = &package.manifest.id;
        let locales = package
            .manifest
            .resources
            .get("locales")
            .expect("Missing locales");
        let mut archive = gatekit_session::packages::source::Source::open(&path)?;
        assert!(archive.is_archive());
        let files = locale_files(&source).map_err(io::Error::other)?;
        let master = Source::parse(&fs::read_to_string(&files["en"])?).map_err(io::Error::other)?;
        assert!(!master.keys().collect::<Vec<_>>().is_empty());
        assert_eq!(files.len(), BG3_LANGUAGES.len());
        let prefix = format!("{locales}/");
        assert_eq!(
            archive.files().filter(|n| n.starts_with(&prefix)).count(),
            files.len()
        );
        for (language, tag) in BG3_LANGUAGES {
            let body = String::from_utf8(archive.bytes(
                &format!("{prefix}{tag}.json"),
                gatekit_i18n::SOURCE_LIMIT as u64,
            )?)
            .map_err(io::Error::other)?;
            assert_eq!(body, fs::read_to_string(&files[tag])?, "{tag}");
            let translated = Source::parse(&body).map_err(io::Error::other)?;
            assert!(master.keys().eq(translated.keys()), "{tag}");
            let preview = Catalog::inspect(tag, [(owner.as_str(), source.as_path())])
                .map_err(io::Error::other)?;
            assert!(
                preview.diagnostics().is_empty(),
                "{tag}: {:?}",
                preview.diagnostics()
            );
            let mut rows = Vec::new();
            for key in master.keys() {
                assert_eq!(
                    master.parameters(key),
                    translated.parameters(key),
                    "{tag}/{key}"
                );
                if let Some(text) = translated.literal(key) {
                    assert!(!text.trim().is_empty(), "{tag}/{key}");
                    // Exercise the native codecs on the real translations
                    // without adding game handle declarations to the mod.
                    rows.push(Entry {
                        handle: stable_handle(owner, key),
                        version: 1,
                        text: text.to_owned(),
                    });
                }
            }
            assert_eq!(loca::read(&loca::write(&rows).unwrap()).unwrap(), rows);
            assert_eq!(xml::read(&xml::write(&rows).unwrap()).unwrap(), rows);
            println!(
                "{language} ({tag}): {} keys, {} native round trips per format",
                translated.keys().count(),
                rows.len()
            );
        }
        Ok(())
    }

    #[test]
    #[ignore = "requires GATEKIT_SDK_BIN with validator and wasm32-unknown-unknown"]
    fn unpacked_sdk_builds_and_validates_all_examples() -> io::Result<()> {
        let root = profile::resolve(&Path::new(env!("CARGO_MANIFEST_DIR")).join("../.."))?;
        let binaries = profile::resolve(Path::new(
            &env::var_os("GATEKIT_SDK_BIN").expect("Set GATEKIT_SDK_BIN"),
        ))?;
        if !binaries.starts_with(root.join("target")) {
            return Err(io::Error::other("Expected a local build under target"));
        }
        let scratch = binaries.join(format!("SDK-check-{}", profile::unique()?));
        fs::create_dir(&scratch)?;
        let result = (|| {
            let files = sdk(
                &root,
                &scratch,
                fs::read(binaries.join("gatekit-validate.exe"))?,
            )?;
            let dir = scratch.join("SDK");
            unpack(&files, &dir)?;
            check_sdk(&dir)
        })();
        validate_tree(&scratch, false)?;
        fs::remove_dir_all(scratch)?;
        result
    }
    #[test]
    fn zip_bytes_are_stable_and_keep_empty_directories() -> io::Result<()> {
        let tree = Tree::from([
            ("GateKitMods/".into(), Vec::new()),
            ("bin/example".into(), vec![1, 2, 3]),
        ]);
        let bytes = archive(&tree)?;
        assert_eq!(bytes, archive(&tree)?);
        let mut zip = ZipArchive::new(Cursor::new(&bytes))?;
        assert!(zip.by_name("GateKitMods/")?.is_dir());
        Ok(())
    }
}
