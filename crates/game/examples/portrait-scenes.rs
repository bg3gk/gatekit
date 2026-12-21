//! List portrait resources and inspect camera, lighting and scenery records.
//! Pass one or more installed PAKs. Each output line is a JSON object.
use gatekit_packages::{archive::Archive, lsf};
use serde_json::json;
use std::{env, io, path::PathBuf};

fn main() -> io::Result<()> {
    let mut paths = env::args_os().skip(1).peekable();
    if paths.peek().is_none() {
        return Err(io::Error::other("Supply at least one PAK"));
    }
    for path in paths.map(PathBuf::from) {
        let mut archive = Archive::open(&path)?;
        let pak = path.file_name().unwrap_or_default().to_string_lossy();
        let mut entries = Vec::new();
        for name in archive.names() {
            let key = name.to_ascii_lowercase();
            if key.contains("/levels/sys_portrait")
                && [
                    "/triggers/_merged.lsf",
                    "/scenery/_merged.lsf",
                    "/lights/_merged.lsf",
                    "/meta.lsf",
                ]
                .iter()
                .any(|suffix| key.ends_with(suffix))
            {
                entries.push(name.to_owned());
            }
        }
        for name in entries {
            let raw = archive.read_bounded(&name, 16 << 20)?;
            let nodes = lsf::decode(&raw)?;
            let mut transforms = vec![None; nodes.len()];
            for node in &nodes {
                if node.name == "Transform"
                    && let Some(parent) = node.parent
                    && transforms[parent].replace(&node.attrs).is_some()
                {
                    return Err(io::Error::other(format!("Ambiguous transform in {name}")));
                }
            }
            for (index, node) in nodes.iter().enumerate() {
                if node.name == "GameObjects" || node.attrs.contains_key("LevelLighting") {
                    println!(
                        "{}",
                        json!({"pak":pak,"source":name,"attributes":node.attrs,"transform":transforms[index]})
                    );
                }
            }
        }
    }
    Ok(())
}
