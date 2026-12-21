//! Ship one deterministic index for the workspace's Windows dependency set.
//! It also covers build dependencies, without implying every crate is linked.
use serde::Deserialize;
use sha2::{Digest, Sha256};
use std::{
    collections::{BTreeMap, BTreeSet},
    env, fs, io,
    path::{Path, PathBuf},
    process::Command,
};

#[derive(Deserialize)]
struct Graph {
    packages: Vec<Package>,
}

#[derive(Deserialize)]
struct Package {
    name: String,
    version: String,
    source: Option<String>,
    manifest_path: PathBuf,
    license: Option<String>,
}

fn graph(root: &Path, target: &str, features: &[&str]) -> io::Result<Vec<Package>> {
    let result = Command::new(env::var_os("CARGO").unwrap_or_else(|| "cargo".into()))
        .current_dir(root)
        .args([
            "metadata",
            "--offline",
            "--locked",
            "--format-version",
            "1",
            "--filter-platform",
            target,
        ])
        .args(features)
        .output()?;
    if !result.status.success() {
        return Err(io::Error::other(
            String::from_utf8_lossy(&result.stderr).into_owned(),
        ));
    }
    Ok(serde_json::from_slice::<Graph>(&result.stdout)?.packages)
}

fn text(path: &Path) -> io::Result<String> {
    let body = fs::read_to_string(path)?.replace("\r\n", "\n");
    if body.trim().is_empty() {
        return Err(io::Error::other("Empty third-party notice"));
    }
    Ok(body)
}

fn terms(root: &Path, package: &Package, license: &str) -> io::Result<Vec<String>> {
    let dir = package.manifest_path.parent().unwrap();
    let mut texts = Vec::new();
    for entry in fs::read_dir(dir)? {
        let entry = entry?;
        let name = entry.file_name().to_string_lossy().to_ascii_uppercase();
        if matches!(
            name.split(['.', '-']).next().unwrap(),
            "LICENSE" | "LICENCE" | "COPYING" | "COPYRIGHT" | "UNLICENSE" | "NOTICE"
        ) && entry.file_type()?.is_file()
        {
            texts.push(text(&entry.path())?);
        }
    }
    match package.name.as_str() {
        "regex-syntax" => texts.push(text(&dir.join("src/unicode_tables/LICENSE-UNICODE"))?),
        "zstd-sys" => {
            texts.push(text(&dir.join("zstd/COPYING"))?);
            texts.push(text(&dir.join("zstd/LICENSE"))?);
        }
        _ => {}
    }
    if texts.is_empty() {
        // Some crates omit the repository's license when publishing a subdirectory.
        texts.push(match (package.name.as_str(), package.version.as_str()) {
            ("frida-sys", "0.17.2") if license == "wxWindows" => {
                text(&root.join("scripts/licenses/frida-core-COPYING.txt"))?
            }
            ("bcdec_rs", "0.2.1") | ("iced-x86", "1.22.0") | ("taffy", "0.16.1") => {
                text(&root.join(format!("scripts/licenses/{}-{}.txt", package.name, package.version)))?
            }
            ("seahash", "4.1.0") => {
                // The published manifest names both authors and declares MIT.
                let mit = text(&root.join("LICENSE"))?;
                let (_, terms) = mit.split_once("Permission is hereby granted")
                    .ok_or_else(|| io::Error::other("Missing MIT license text"))?;
                format!("MIT License\n\nAuthors listed by seahash: ticki and Tom Almeida\n\nPermission is hereby granted{terms}")
            }
            _ if license.replace('/', " OR ").split(" OR ").any(|s| s == "Apache-2.0") => {
                text(&root.join("crates/desktop/icons/LICENSE"))?
            }
            _ => return Err(io::Error::other(format!("Missing notice for {} {}", package.name, package.version))),
        });
    }
    Ok(texts)
}

fn verify(data: &[u8], expected: &str, label: &str) -> io::Result<()> {
    let actual = format!("{:x}", Sha256::digest(data));
    if actual != expected {
        return Err(io::Error::other(format!(
            "{label} notices changed ({actual}). Review the sources before updating the digest."
        )));
    }
    Ok(())
}

pub fn collect(root: &Path, tools: bool) -> io::Result<BTreeMap<String, Vec<u8>>> {
    let mut features = vec!["--features", "gatekit-session/packages,gatekit-session/cli"];
    if tools {
        features.push("--features");
        features.push("gatekit-tadpole/dbi");
    }
    let mut packages = graph(root, "x86_64-pc-windows-msvc", &features)?;
    if tools {
        packages.extend(graph(
            &root.join("crates/cell"),
            "wasm32-unknown-unknown",
            &[],
        )?);
    }
    let mut groups = BTreeMap::<String, BTreeSet<String>>::new();
    let mut index = BTreeSet::new();
    for p in packages.iter().filter(|p| p.source.is_some()) {
        let license = p
            .license
            .as_deref()
            .ok_or_else(|| io::Error::other(format!("No license declared by {}", p.name)))?;
        let id = format!("{} {}", p.name, p.version);
        index.insert(format!("{id} ({license})"));
        for body in terms(root, p, license)? {
            groups.entry(body).or_default().insert(id.clone());
        }
    }
    let mut cargo = String::from(
        "GateKit workspace dependencies for Windows, including build tools\nLicense identifiers come from the package manifests. Shared texts appear once.\n\n",
    );
    for id in &index {
        cargo.push_str(id);
        cargo.push('\n');
    }
    for (body, names) in groups {
        cargo.push_str("\n----------------------------------------\n");
        cargo.push_str(&names.into_iter().collect::<Vec<_>>().join(", "));
        cargo.push_str("\n\n");
        cargo.push_str(&body);
        cargo.push('\n');
    }
    let expected = if tools {
        "a594caaaf336f0d9eebe448ff45ee29a26b55b6caa5caa84e1d5707c989d045a"
    } else {
        "cef16a7826a0b6b39bf27f6deda1ab832409984f4fbde1a6b1e2fed61c0c6e75"
    };
    verify(cargo.as_bytes(), expected, "Cargo")?;
    let result = Command::new(env::var_os("RUSTC").unwrap_or_else(|| "rustc".into()))
        .current_dir(root)
        .args(["--print", "sysroot"])
        .output()?;
    if !result.status.success() {
        return Err(io::Error::other("Cannot locate the pinned Rust toolchain"));
    }
    let path = String::from_utf8(result.stdout).map_err(io::Error::other)?;
    let rust = fs::read(Path::new(path.trim()).join("share/doc/rust/COPYRIGHT-library.html"))?;
    verify(
        &rust,
        "626556344c12679d7cab2c1aa2ce80de01937b62c2c88c62f0650a469be18799",
        "Rust library",
    )?;
    Ok(BTreeMap::from([
        ("Notices/Cargo.txt".into(), cargo.into_bytes()),
        ("Notices/Rust.html".into(), rust),
    ]))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn locked_notices_cover_the_windows_binaries_and_cells() -> io::Result<()> {
        let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
        let tools = env!("CARGO_BIN_NAME") == "gatekit-tools-package";
        let files = collect(&root, tools)?;
        let index = std::str::from_utf8(&files["Notices/Cargo.txt"]).unwrap();
        assert!(index.contains("seahash 4.1.0 (MIT)"));
        assert_eq!(index.contains("frida-sys "), tools);
        assert!(index.contains("Copyright (c) 2023 SMG"));
        assert!(!index.contains(&root.canonicalize()?.display().to_string()));
        assert!(verify(b"modified", "invalid", "test").is_err());
        Ok(())
    }
}
