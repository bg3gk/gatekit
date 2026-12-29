//! Run against the final archives, including the inventory-free SDK.
use std::{
    collections::BTreeSet,
    env,
    fs::{self, File},
    io::{self, BufReader, Read},
    path::PathBuf,
};
use zip::ZipArchive;

#[test]
#[ignore = "set GATEKIT_DIST to the folder containing all three release archives"]
fn shipped_notices_resolve_offline() -> io::Result<()> {
    let dist = PathBuf::from(env::var_os("GATEKIT_DIST").expect("Set GATEKIT_DIST"));
    let mut sources = BTreeSet::new();
    let summary = include_str!("../../../THIRD_PARTY.md");
    let folder = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../scripts/notices/rust");
    for (bundle, anchor) in [
        ("Manager", "gpui"),
        ("SDK", "iced-x86"),
        ("Tools", "frida-sys"),
    ] {
        let path = dist.join(format!("GateKit-{bundle}.zip"));
        let mut zip = ZipArchive::new(BufReader::new(File::open(path)?))?;
        assert!(!zip.file_names().any(|n| n.starts_with("notices/")));
        let mut license = Vec::new();
        zip.by_name("LICENSE")?.read_to_end(&mut license)?;
        assert_eq!(license, include_bytes!("../../../LICENSE"));
        let mut document = String::new();
        zip.by_name("THIRD_PARTY.md")?
            .read_to_string(&mut document)?;
        let (overview, appendix) = document.split_once("\n## Appendix\n").unwrap();
        let (index, texts) = appendix.split_once("\n[1]\n").unwrap();
        let mut ids = BTreeSet::new();
        let mut libraries = BTreeSet::new();
        let mut names = BTreeSet::new();
        let mut packages = BTreeSet::new();
        let mut package = None;
        for row in overview.lines().filter(|line| line.starts_with("| [")) {
            assert!(summary.lines().any(|line| line == row), "{row}");
            let name = row[3..].split_once(']').unwrap().0;
            let version = row.split(" | ").nth(1).unwrap();
            assert!(packages.insert((name, version)));
            names.insert(name);
            assert!(index.contains(&format!("\n{name} {version}\n  ")));
        }
        for line in index.lines() {
            if let Some(lib) = line.strip_prefix("  cells/") {
                libraries.insert(lib);
            } else if let Some((source, id)) = line
                .strip_prefix("  ")
                .and_then(|l| l.strip_suffix(']'))
                .and_then(|l| l.rsplit_once(" ["))
            {
                ids.insert(id.parse::<usize>().unwrap());
                if let Some((name, version)) = package {
                    sources.insert((String::from(name), String::from(version), source.to_owned()));
                }
            } else if let Some((name, version)) = line.split_once(' ') {
                package = packages.get(&(name, version)).copied();
            }
        }
        assert_eq!(ids, (1..=ids.len()).collect());
        let mut entries = BTreeSet::new();
        let mut rest = texts;
        for id in 2..=ids.len() {
            let (text, next) = rest.split_once(&format!("\n[{id}]\n")).unwrap();
            assert!(!text.trim().is_empty() && entries.insert(text.trim_end()));
            rest = next;
        }
        let last = rest.split_once("\n~~~").unwrap().0;
        assert!(!last.trim().is_empty() && entries.insert(last.trim_end()));
        for name in [anchor, "icu_plurals", "zstd-sys"] {
            assert!(names.contains(name), "{bundle}: {name}");
        }
        assert!(index.contains("Copyright notices for The Rust Standard Library"));
        if bundle == "Tools" {
            let frida: serde_json::Value =
                serde_json::from_str(include_str!("../../../scripts/notices/frida/index.json"))?;
            for (url, item) in frida.as_object().unwrap() {
                assert!(index.contains(url));
                let path = folder
                    .parent()
                    .unwrap()
                    .join("frida")
                    .join(item["file"].as_str().unwrap());
                assert!(
                    entries.contains(fs::read_to_string(path)?.replace("\r\n", "\n").trim_end()),
                    "{url}"
                );
            }
            for marker in ["frida-core.h byte", "frida-gum.h byte", "LGPL-2.1-or-later"] {
                assert!(appendix.contains(marker), "{marker}");
            }
        }
        if bundle == "Manager" {
            assert!(overview.contains("JetBrains Mono"));
            assert!(
                appendix.contains("Independent JPEG Group")
                    || overview.contains("Independent JPEG Group")
            );
        }
        let shipped = zip
            .file_names()
            .filter_map(|path| path.strip_prefix("cells/"))
            .filter(|name| name.ends_with(".rlib") && !name.starts_with("libgatekit_"))
            .collect::<BTreeSet<_>>();
        assert_eq!(libraries, shipped);
        assert_eq!(bundle == "Tools", !libraries.is_empty());
        println!(
            "{bundle}: {} packages, {} texts, {} third-party rlibs",
            packages.len(),
            entries.len(),
            libraries.len()
        );
    }

    // A missing supplement must fail even if the package also has a root license.
    for file in ["index.json", "embedded.json"] {
        let entries: Vec<serde_json::Value> =
            serde_json::from_reader(File::open(folder.join(file))?)?;
        for entry in entries {
            let source = match entry["url"].as_str() {
                Some(url) => url.to_owned(),
                None => format!(
                    "{}#L{}-L{}",
                    entry["path"].as_str().unwrap(),
                    entry["first"],
                    entry["last"]
                ),
            };
            let key = (
                entry["name"].as_str().unwrap().to_owned(),
                entry["version"].as_str().unwrap().to_owned(),
                source,
            );
            assert!(sources.contains(&key), "Missing notice: {key:?}");
        }
    }
    Ok(())
}
