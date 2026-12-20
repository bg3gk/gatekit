//! Rust can embed the optional rust-src checkout in inlined panic locations.
//! Keep the same compiler revision prefix with or without that component.
use std::{env, io, path::PathBuf, process::Command};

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
