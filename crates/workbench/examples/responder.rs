//! Prepare native Host exchange fixtures without loading plugin code.
use gatekit_packages::responder_image;
use gatekit_session::{
    hold_route,
    packages::{self, Package, directory},
    pin, publication, validate_private_handle, validate_tree, write_new,
};
use sha2::{Digest, Sha256};
use std::{
    env, fs,
    io::{self, Cursor, Write},
    path::{Path, PathBuf},
    process::Command,
};

fn output(name: &str) -> io::Result<PathBuf> {
    let value = env::var_os(name)
        .filter(|v| !v.is_empty())
        .ok_or_else(|| io::Error::other(format!("Set {name} to a test directory")))?;
    let path = gatekit_session::drive_path(Path::new(&value))?;
    let Some((parent, leaf)) = path.parent().zip(path.file_name().and_then(|n| n.to_str())) else {
        return Err(io::Error::other(format!(
            "Invalid test directory for {name}"
        )));
    };
    directory(parent, leaf)
}

fn run(command: &mut Command) -> io::Result<()> {
    let status = command.status()?;
    if !status.success() {
        return Err(io::Error::other(format!("{command:?} returned {status}")));
    }
    Ok(())
}

const LAMP: &str = "sdk/tests/responder.rs";
const CATALOG: &str = "crates/workbench/examples/responder/catalog.rs";

struct Compiler<'a> {
    workspace: &'a Path,
    sdk: PathBuf,
    out: &'a Path,
}

fn build<T>(
    workspace: &Path,
    target: &Path,
    samples: bool,
    task: impl FnOnce(&Compiler<'_>) -> io::Result<T>,
) -> io::Result<T> {
    let mut cargo = Command::new(env!("CARGO"));
    cargo
        .current_dir(workspace)
        .env("CARGO_PROFILE_RELEASE_LTO", "true")
        .args([
            "build",
            "--locked",
            "--offline",
            "--release",
            "-p",
            "gatekit-sdk",
        ])
        .arg("--target-dir")
        .arg(target);
    if samples {
        cargo.args(["-p", "first", "-p", "second"]);
    }
    run(&mut cargo)?;
    // MSVC increments the PDB age embedded in a DLL if the previous PDB exists.
    // Keep Cargo's SDK cache but give each link a fresh output directory.
    let out = target.join(publication::unique()?);
    fs::create_dir(&out)?;
    let route = hold_route(&out)?;
    let result = task(&Compiler {
        workspace,
        sdk: target.join("release/libgatekit_sdk.rlib"),
        out: &out,
    });
    drop(route);
    validate_tree(&out, true)?;
    fs::remove_dir_all(out)?;
    result
}

impl Compiler<'_> {
    fn rustc(&self, source: impl AsRef<Path>, name: &str) -> Command {
        let source = source.as_ref();
        let mut rustc = Command::new("rustc");
        rustc
            .current_dir(self.workspace)
            .args(["--edition=2024", "--crate-name", name])
            .arg("--extern")
            .arg(format!("gatekit_sdk={}", self.sdk.display()))
            .args(["-Clink-arg=/Brepro", "-Dwarnings"])
            .arg("--out-dir")
            .arg(self.out)
            .arg(source);
        if matches!(name, "resident" | "provider") {
            rustc.args(["--cfg", name]);
        }
        rustc
    }

    fn link(&self, source: &str, name: &str) -> io::Result<Vec<u8>> {
        run(self.rustc(source, name).args([
            "--crate-type=cdylib",
            "-Copt-level=s",
            "-Clto=fat",
            "-Cpanic=abort",
        ]))?;
        fs::read(self.out.join(format!("{name}.dll")))
    }

    fn pair(&self, source: &str) -> io::Result<(Vec<u8>, Vec<u8>)> {
        let resident = self.link(source, "resident")?;
        let adjust = self.link(source, "adjust")?;
        let (_, contract) = responder_image(Cursor::new(&resident), true)?;
        if contract.is_empty() || contract != responder_image(Cursor::new(&adjust), false)?.1 {
            return Err(io::Error::other("Responder layouts do not match"));
        }
        Ok((resident, adjust))
    }
}

fn publish(path: &Path, bytes: &[u8]) -> io::Result<()> {
    let _route = hold_route(path.parent().unwrap())?;
    if let Err(e) = write_new(path, |file| file.write_all(bytes))
        && e.kind() != io::ErrorKind::AlreadyExists
    {
        return Err(e);
    }
    let file = pin(path, false)?;
    validate_private_handle(&file, path)?;
    if file.metadata()?.len() != bytes.len() as u64 || fs::read(path)? != bytes {
        return Err(io::Error::other(format!(
            "Conflicting fixture at {}",
            path.display()
        )));
    }
    Ok(())
}

fn package(base: &Path, name: &str, manifest: &[u8], dll: &[u8]) -> io::Result<Package> {
    let folder = directory(base, name)?;
    publish(&folder.join("manifest.toml"), manifest)?;
    publish(&folder.join(format!("{name}.dll")), dll)?;
    packages::verify(&folder)
}

fn staging(root: &Path, branch: &str, id: &str) -> io::Result<PathBuf> {
    id.split('/')
        .try_fold(directory(root, branch)?, |parent, name| {
            directory(&parent, name)
        })
}

fn candidate(root: &Path, id: &str, label: &str, dll: &[u8]) -> io::Result<()> {
    let staging = staging(root, "Reload", id)?;
    let hash = format!("{:x}", Sha256::digest(dll));
    publish(&staging.join(format!("{hash}.dll")), dll)?;
    println!("{label:<8} {hash}");
    Ok(())
}

fn catalog(root: &Path, compiler: &Compiler<'_>) -> io::Result<()> {
    let (resident, adjust) = compiler.pair(CATALOG)?;
    let provider = compiler.link(CATALOG, "provider")?;
    let probe = |folder: PathBuf, preview: &str| {
        let locale = serde_json::json!({
            "mod": {
                "title":"Catalog preview",
                "description":"Logs one preview per catalog publication in an active developer world."
            },
            "preview":preview
        });
        let locales = directory(&folder, "Locales")?;
        publish(
            &locales.join("en.json"),
            &serde_json::to_vec_pretty(&locale)?,
        )?;
        publish(
            &folder.join("manifest.toml"),
            include_bytes!("responder/probe.toml"),
        )?;
        publish(&folder.join("Example_CatalogProbe.dll"), &provider)?;
        packages::verify(&folder)
    };
    let source = probe(directory(root, "Example_CatalogProbe")?, "Installed")?;
    let rule = package(
        root,
        "Example_CatalogRule",
        include_bytes!("responder/rule.toml"),
        &resident,
    )?;
    let staged = probe(
        staging(root, "ReloadCatalog", &source.manifest.id)?,
        "Published",
    )?;
    if staged.manifest != source.manifest {
        return Err(io::Error::other("Staging changed the probe manifest"));
    }
    let report = packages::operations(&[source.clone(), rule.clone()]);
    if !report.blocked.is_empty()
        || !matches!(report.links.as_slice(), [link]
            if link.status == packages::contracts::Status::Available
                && link.consumer == rule.manifest.id
                && link.provider.as_deref() == Some(&source.manifest.id))
    {
        return Err(io::Error::other(format!(
            "Incompatible preview packages: {report:?}"
        )));
    }
    println!(
        "provider {:x}\nresident {:x}",
        Sha256::digest(&provider),
        Sha256::digest(&resident)
    );
    candidate(root, &rule.manifest.id, "adjust", &adjust)
}

fn main() -> io::Result<()> {
    let args: Vec<_> = env::args_os().skip(1).collect();
    let output_var = match args.as_slice() {
        [] => "GATEKIT_RESPONDER",
        [flag] if flag == "--catalog" => "GATEKIT_CATALOG_PREVIEW",
        _ => return Err(io::Error::other("Usage: responder [--catalog]")),
    };
    let responder = output(output_var)?;
    let _responder = hold_route(&responder)?;
    let workspace = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    let exe = env::current_exe()?;
    let target = directory(exe.parent().unwrap(), "responder-build")?;
    let _target = hold_route(&target)?;
    if !args.is_empty() {
        return build(&workspace, &target, false, |compiler| {
            catalog(&responder, compiler)
        });
    }
    let samples = output("GATEKIT_NATIVE_PACKAGES")?;
    let _samples = hold_route(&samples)?;
    let a = samples.canonicalize()?;
    let b = responder.canonicalize()?;
    if a.starts_with(&b) || b.starts_with(&a) {
        return Err(io::Error::other(
            "Use separate sample and responder directories",
        ));
    }
    let make_samples = !samples.join("GateKit_First").try_exists()?
        && !samples.join("GateKit_Second").try_exists()?;
    let (resident, adjust) = build(&workspace, &target, make_samples, |compiler| {
        compiler.pair(LAMP)
    })?;
    let sample = |name: &str, source: &str| {
        if !make_samples {
            return packages::verify(&samples.join(name));
        }
        package(
            &samples,
            name,
            &gatekit_game::project::author::manifest_bytes(
                &workspace.join(format!("sdk/examples/{source}/gatekit.toml")),
            )?,
            &fs::read(target.join(format!("release/{source}.dll")))?,
        )
    };
    let first = sample("GateKit_First", "first")?;
    let second = sample("GateKit_Second", "second")?;
    let installed = package(
        &responder,
        "GateKit_Second",
        &gatekit_game::project::author::manifest_bytes(
            &workspace.join("sdk/examples/second/gatekit.toml"),
        )?,
        &resident,
    )?;
    for listener in [second, installed] {
        let report = packages::operations(&[first.clone(), listener]);
        if !report.blocked.is_empty()
            || !matches!(report.links.as_slice(), [link]
                if link.status == packages::contracts::Status::Available
                    && link.consumer == "gatekit/second"
                    && link.provider.as_deref() == Some("gatekit/first"))
        {
            return Err(io::Error::other(format!(
                "Incompatible SDK examples: {report:?}"
            )));
        }
    }
    publish(&responder.join("adjust.dll"), &adjust)?;
    println!("resident {:x}", Sha256::digest(&resident));
    candidate(&samples, "gatekit/second", "adjust", &adjust)
}

#[test]
fn catalog_handlers_and_receipts() -> io::Result<()> {
    let source = CATALOG;
    let workspace = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    let exe = env::current_exe()?;
    let folder = "catalog-build";
    let target = directory(exe.parent().unwrap(), folder)?;
    let _target = hold_route(&target)?;
    build(&workspace, &target, false, |compiler| {
        for name in ["resident", "adjust"] {
            run(compiler
                .rustc(source, name)
                .args(["--test", "-Clto=fat", "-Copt-level=s"]))?;
            run(&mut Command::new(compiler.out.join(format!("{name}.exe"))))?;
        }
        Ok(())
    })
}
