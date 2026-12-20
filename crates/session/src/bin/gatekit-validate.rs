use clap::Parser;
use gatekit_session::packages;
use std::{io, path::PathBuf};

/// Verify a GateKit package or pack a project into a new archive.
#[derive(Parser)]
#[command(name = "gatekit-validate")]
struct Options {
    /// Build and verify a new archive. An existing file is never replaced.
    #[arg(long, requires = "output")]
    pack: bool,
    /// Package directory or ZIP file. Packing requires a directory.
    source: PathBuf,
    /// New ZIP file to write with --pack.
    #[arg(requires = "pack")]
    output: Option<PathBuf>,
}

fn main() -> io::Result<()> {
    let options = Options::parse();
    let package = match options.output {
        None => packages::verify(&options.source)?,
        Some(output) => packages::pack(&options.source, &output)?,
    };
    println!("{}", serde_json::to_string_pretty(&package)?);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{env, fs, path::Path};

    #[test]
    fn options_are_resolved_before_opening_any_package() {
        for flag in ["--help", "-h"] {
            let error = Options::try_parse_from(["validate", flag]).err().unwrap();
            assert_eq!(error.kind(), clap::error::ErrorKind::DisplayHelp);
        }
        for args in [
            vec!["--unknown"],
            vec!["--pack"],
            vec!["--pack", "mod"],
            vec!["mod", "mod.zip"],
            vec!["--pack", "mod", "--typo"],
        ] {
            assert!(Options::try_parse_from(["validate"].into_iter().chain(args)).is_err());
        }
        let options = Options::try_parse_from(["validate", "--pack", "mod", "mod.zip"]).unwrap();
        assert_eq!(options.output.as_deref(), Some(Path::new("mod.zip")));
        let options = Options::try_parse_from(["validate", "--", "--help"]).unwrap();
        assert_eq!(options.source, Path::new("--help"));
        assert!(options.output.is_none());
    }

    #[test]
    fn deterministic_archive_never_replaces_existing_files() -> io::Result<()> {
        let source = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../sdk/examples/data");
        let root = env::current_exe()?.with_file_name(format!("pack-{}", std::process::id()));
        fs::create_dir(&root)?;
        let first = root.join("Gatekit_Palette-1.0.0.zip");
        let second = root.join("copy.zip");
        let original = packages::verify(&source)?;
        let packed = packages::pack(&source, &first)?;
        assert!(packed.warnings.is_empty());
        assert_eq!(packed.sha256, original.sha256);
        assert_eq!(packed.manifest, original.manifest);
        let bytes = fs::read(&first)?;
        assert!(packages::pack(&source, &first).is_err());
        assert_eq!(fs::read(&first)?, bytes);
        packages::pack(&source, &second)?;
        assert_eq!(fs::read(&second)?, bytes);
        fs::remove_file(first)?;
        fs::remove_file(second)?;
        fs::remove_dir(root)
    }

    #[test]
    #[ignore = "set GATEKIT_VISIBILITY_PACKAGE to the compiled Dialogue Bow guest folder"]
    fn compiled_guest_retains_visibility_import_in_archive() -> io::Result<()> {
        let source = PathBuf::from(env::var_os("GATEKIT_VISIBILITY_PACKAGE").unwrap());
        let root = env::current_exe()?.with_file_name(format!("guest-{}", std::process::id()));
        fs::create_dir(&root)?;
        let zip = root.join("Example_DialogueBow-1.0.0.zip");
        let packed = packages::pack(&source, &zip)?;
        assert!(packed.warnings.is_empty());
        assert_eq!(
            packages::verify(&zip)?.manifest,
            packages::verify(&source)?.manifest
        );
        let imports = &packed.manifest.contracts.imports;
        assert_eq!(imports.len(), 1);
        assert_eq!(imports[0].operation, gatekit_sdk::visibility::OPERATION);
        assert_eq!(imports[0].generation, gatekit_sdk::visibility::GENERATION);
        fs::remove_file(zip)?;
        fs::remove_dir(root)
    }
}
