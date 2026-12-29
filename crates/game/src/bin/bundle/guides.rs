//! Resolve the guides' inline links against the standalone Tools inventory.
use std::{fs, io, path::Path};

const GUIDES: &[(&str, &str)] = &[
    ("crates/tadpole/INSPECTION.md", "docs/INSPECTION.md"),
    ("crates/candlekeep/README.md", "docs/Candlekeep.md"),
    ("crates/candlekeep/data/runtime.md", "data/runtime.md"),
    ("crates/host/DEVELOPER.md", "docs/DEVELOPER.md"),
    ("crates/host/OBSERVE.md", "docs/OBSERVE.md"),
    ("crates/host/INTERACTION.md", "docs/INTERACTION.md"),
    ("crates/host/RELOAD.md", "docs/RELOAD.md"),
    ("crates/host/SCRIPT.md", "docs/SCRIPT.md"),
    ("crates/host/TRACE.md", "docs/TRACE.md"),
    ("crates/host/UI.md", "docs/UI.md"),
    ("crates/live-provider/UI.md", "docs/EngineUI.md"),
    (
        "crates/workbench/src/bin/gatekit-dev/cells/README.md",
        "docs/Cells.md",
    ),
];

pub fn collect(root: &Path) -> io::Result<Vec<(&'static str, String)>> {
    let root = root.canonicalize()?;
    GUIDES
        .iter()
        .map(|&(source, dest)| {
            let path = root.join(source);
            let text = fs::read_to_string(&path)?;
            let mut rest = text.as_str();
            let mut guide = String::new();
            while let Some((before, tail)) = rest.split_once("](") {
                let Some((prefix, label)) = before.rsplit_once('[') else {
                    guide.push_str(before);
                    guide.push_str("](");
                    rest = tail;
                    continue;
                };
                let Some((link, next)) = tail.split_once(')') else {
                    break;
                };
                rest = next;
                if link.starts_with('#') || link.starts_with("https://") {
                    guide.push_str(&format!("{before}]({link})"));
                    continue;
                }
                let (file, anchor) = link.split_at(link.find('#').unwrap_or(link.len()));
                let absolute = path
                    .parent()
                    .unwrap()
                    .join(file)
                    .canonicalize()
                    .map_err(|e| io::Error::other(format!("{source}: {file}: {e}")))?;
                let relative = absolute
                    .strip_prefix(&root)
                    .map_err(io::Error::other)?
                    .to_string_lossy()
                    .replace('\\', "/");
                let target = GUIDES
                    .iter()
                    .copied()
                    .chain([
                        ("crates/candlekeep/data/catalog.jsonl", "data/catalog.jsonl"),
                        ("crates/tadpole/README.md", "docs/Tadpole.md"),
                    ])
                    .find(|(key, _)| *key == relative);
                if let Some((_, target)) = target {
                    guide.push_str(&format!("{before}](../{target}{anchor})"));
                } else {
                    guide.push_str(&format!("{prefix}{label} (source `{relative}{anchor}`)"));
                }
            }
            guide.push_str(rest);
            Ok((dest, guide))
        })
        .collect()
}

#[test]
fn installed_guides_link_to_tools_or_identify_checkout_sources() -> io::Result<()> {
    let guides = collect(super::workspace())?;
    assert!(
        guides
            .iter()
            .any(|(path, body)| *path == "docs/INSPECTION.md"
                && body.contains("../docs/Tadpole.md#inspect-a-function"))
    );
    let find = |name| {
        guides
            .iter()
            .find(|(target, _)| *target == name)
            .unwrap()
            .1
            .as_str()
    };
    assert!(find("docs/Candlekeep.md").contains("](../data/catalog.jsonl)"));
    assert!(find("docs/SCRIPT.md").contains("](../docs/Cells.md)"));
    assert!(find("data/runtime.md").contains("source `crates/tadpole/examples/paired_gear.md`"));
    Ok(())
}
