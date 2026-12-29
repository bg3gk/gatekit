//! Build the fixed workloads once. Prepare distinct package IDs on disk
//! before each measurement process starts.
use super::*;
use gatekit_game::{packages as library, project::Project};
use gatekit_session::packages;
use std::process::Command;

fn compile(
    dir: &Path,
    source: &Path,
    output: &str,
    guest: bool,
    mode: Option<&str>,
) -> io::Result<()> {
    let mut rustc = Command::new(env::var_os("RUSTC").unwrap_or_else(|| "rustc".into()));
    rustc.args([
        "--edition=2024",
        "-Copt-level=3",
        "-Cpanic=abort",
        "-Cstrip=debuginfo",
    ]);
    let sdk = if guest {
        "libguest.rlib"
    } else {
        "libnative.rlib"
    };
    if guest {
        rustc.arg("--target=wasm32-unknown-unknown");
    }
    if output.ends_with(".rlib") {
        rustc.args(["--crate-name=gatekit_sdk", "--crate-type=rlib"]);
        if guest {
            rustc.args(["--cfg", "feature=\"guest\""]);
        }
    } else {
        rustc
            .args(["--crate-type=cdylib", "--extern"])
            .arg(format!("gatekit_sdk={}", dir.join(sdk).display()));
        if let Some(name) = mode {
            rustc.args(["--cfg", name]);
        }
    }
    let status = rustc.arg(source).arg("-o").arg(dir.join(output)).status()?;
    if !status.success() {
        return Err(io::Error::other(format!("Failed to build {output}")));
    }
    Ok(())
}

pub(super) fn build(dir: &Path) -> io::Result<()> {
    let root = Path::new(env!("CARGO_MANIFEST_DIR"));
    let sdk = root.join("../../sdk/rust/lib.rs");
    let source = root.join("src/player/inapi/ui/property/scale");
    compile(dir, &sdk, "libnative.rlib", false, None)?;
    compile(dir, &source.join("native.rs"), "native.dll", false, None)?;
    compile(dir, &sdk, "libguest.rlib", true, None)?;
    for (name, mode) in [
        ("guest.wasm", None),
        ("slow.wasm", Some("slow")),
        ("trap.wasm", Some("trap")),
    ] {
        compile(dir, &source.join("guest.rs"), name, true, mode)?;
    }
    Ok(())
}

pub(super) fn install(dir: &Path, case: &Path, mode: &str, n: usize) -> io::Result<()> {
    let base = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../sdk/examples/data/gatekit.toml");
    let template = Project::read(&base)?.package.unwrap();
    fs::create_dir(case)?;
    let mut installed = Vec::new();
    for i in 0..n {
        let mut manifest = template.clone();
        manifest.id = format!("scale/p{i:03}");
        let name = gatekit_sdk::package_name(&manifest.id).unwrap();
        let folder = case.join(&name);
        fs::create_dir(&folder)?;
        fs::write(folder.join("Colors"), [0x42u8; 256])?;
        let binary = match (mode, i) {
            ("data", _) => None,
            ("native", _) => Some("native.dll"),
            ("fault", 0) => Some("slow.wasm"),
            ("fault", 1) => Some("trap.wasm"),
            _ => Some("guest.wasm"),
        };
        if let Some(binary) = binary {
            let entry = format!("{name}.{}", binary.split_once('.').unwrap().1);
            fs::copy(dir.join(binary), folder.join(&entry))?;
            manifest.entry = Some(entry);
        }
        fs::write(
            folder.join("manifest.toml"),
            toml::to_string(&manifest).unwrap(),
        )?;
        let path = case.join(format!("{name}-{}.gkm", manifest.version));
        let packed = packages::pack(&folder, &path)?;
        let pkg = library::install_reviewed(
            &case.join("GateKitMods"),
            &path,
            false,
            Some(&packed.sha256),
            None,
        )?;
        installed.push((pkg.root, packed.sha256));
    }
    fs::write(case.join("installed.json"), serde_json::to_vec(&installed)?)
}

pub(super) fn load(case: &Path) -> io::Result<Vec<&'static Context>> {
    let installed: Vec<(PathBuf, String)> =
        serde_json::from_reader(fs::File::open(case.join("installed.json"))?)?;
    let mut packages = Vec::new();
    for (root, sha256) in installed {
        let package = packages::verify(&root)?;
        assert_eq!(package.sha256, sha256);
        packages.push(package);
    }
    let services = Arc::new(player::Services::fixture());
    let home = case.join("home");
    fs::create_dir(&home)?;
    let contexts = packages
        .iter()
        .map(|package| {
            player::open_context(package, &home, services.clone(), gatekit_sdk::CAN_WORLD)
        })
        .collect::<io::Result<Vec<_>>>()?;
    for (package, &ctx) in packages.iter().zip(&contexts) {
        player::start(package, ctx)?;
    }
    assert!(services.endpoints.set(contexts.clone()).is_ok());
    Ok(contexts)
}
