//! Rust can embed the optional rust-src checkout in inlined panic locations.
//! Keep the same compiler revision prefix with or without that component.
use std::{env, io, path::PathBuf, process::Command};

pub const WINDOWS: &str = "x86_64-pc-windows-msvc";

pub fn native_flags() -> io::Result<String> {
    flags(&["-C", "target-feature=+crt-static"])
}

fn needs_redistributable(dll: &str) -> bool {
    let name = dll.to_ascii_lowercase();
    ["vcruntime", "msvcp", "msvcr", "concrt", "vcomp"]
        .iter()
        .any(|prefix| {
            name.strip_prefix(prefix)
                .is_some_and(|s| s.starts_with(char::is_numeric))
        })
}

pub fn portable_image(path: &std::path::Path) -> io::Result<gatekit_binary::pe::PeFile> {
    let mut image = gatekit_binary::pe::PeFile::open(path).map_err(io::Error::other)?;
    for import in image.imports().map_err(io::Error::other)? {
        if needs_redistributable(&import.dll) {
            return Err(io::Error::other(format!(
                "{} requires the Visual C++ Redistributable ({})",
                path.display(),
                import.dll
            )));
        }
    }
    Ok(image)
}

#[test]
fn portable_images_use_only_inbox_crt_components() {
    for name in [
        "VCRUNTIME140.dll",
        "vcruntime140_1.dll",
        "MSVCP140_ATOMIC_WAIT.dll",
        "msvcr120.dll",
        "concrt140.dll",
        "vcomp140.dll",
    ] {
        assert!(needs_redistributable(name), "{name}");
    }
    for name in [
        "msvcrt.dll",
        "msvcp_win.dll",
        "ucrtbase.dll",
        "api-ms-win-crt-runtime-l1-1-0.dll",
    ] {
        assert!(!needs_redistributable(name), "{name}");
    }
}

fn rustc(args: &[&str]) -> io::Result<String> {
    let result = Command::new(env::var_os("RUSTC").unwrap_or_else(|| "rustc".into()))
        .args(args)
        .output()?;
    if !result.status.success() {
        return Err(io::Error::other(String::from_utf8_lossy(&result.stderr)));
    }
    String::from_utf8(result.stdout).map_err(io::Error::other)
}

pub fn flags(extra: &[&str]) -> io::Result<String> {
    let version = rustc(&["-vV"])?;
    let revision = version
        .lines()
        .find_map(|line| line.strip_prefix("commit-hash: "))
        .filter(|s| s.len() == 40 && s.bytes().all(|b| b.is_ascii_hexdigit()))
        .ok_or_else(|| io::Error::other("Missing Rust compiler revision"))?;
    let sysroot = rustc(&["--print", "sysroot"])?;
    let cargo = env::var_os("CARGO_HOME")
        .map(PathBuf::from)
        .or_else(|| env::home_dir().map(|home| home.join(".cargo")))
        .ok_or_else(|| io::Error::other("Missing Cargo home"))?;
    let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .ancestors()
        .nth(2)
        .unwrap();
    let mut flags = vec![
        "-C".into(),
        "link-arg=/Brepro".into(),
        format!("--remap-path-prefix={}=cargo", cargo.display()),
        format!("--remap-path-prefix={}=gatekit", root.display()),
        format!(
            r"--remap-path-prefix={}\lib/rustlib/src/rust=/rustc/{revision}",
            sysroot.trim()
        ),
    ];
    flags.extend(extra.iter().copied().map(String::from));
    Ok(flags.join("\x1f"))
}
