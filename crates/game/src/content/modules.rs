//! PAK metadata and composition of the game's single module order.
use super::*;
use archive::{Archive, MAX};
use roxmltree::{Document, Node};
use serde::Serialize;

const BASE: &str = "cb555efe-2d9e-131f-8195-a89329d218ea";
const HONOUR: &str = "b77b6210-ac50-4cb1-a3d5-5702fb9c744c";
const HONOUR_X: &str = "767d0062-d82c-279c-e16b-dfee7fe94cdd";

// Honour mode saves can list HonourX as a dependency. The game supplies
// both rulesets from Gustav.pak and GustavX.pak and selects them itself.
pub(super) fn builtin(id: &str) -> bool {
    matches!(id, BASE | HONOUR | HONOUR_X)
}

#[test]
#[ignore = "Read the Honour manifests in a stock GATEKIT_TEST_BG3_DATA directory"]
fn installed_honour_manifests() -> io::Result<()> {
    let data = PathBuf::from(
        std::env::var_os("GATEKIT_TEST_BG3_DATA").ok_or_else(|| fail("Missing test directory"))?,
    );
    for (pak, folder, uuid) in [
        ("Gustav.pak", "Honour", HONOUR),
        ("GustavX.pak", "HonourX", HONOUR_X),
    ] {
        let mut archive = Archive::from_file(fs::File::open(data.join(pak))?)?;
        let path = format!("Mods/{folder}/meta.lsx");
        let bytes = archive.read(&path)?;
        let module = parse(std::str::from_utf8(&bytes).map_err(io::Error::other)?)?;
        assert_eq!(module.folder, folder);
        assert_eq!(module.name, folder);
        assert_eq!(module.uuid, uuid);
        assert!(builtin(&module.uuid));
        assert_eq!(module.version64, "36028797026107188");
        if uuid == HONOUR_X {
            assert!(module.dependencies.iter().any(|id| id == BASE));
            assert!(module.dependencies.iter().any(|id| id == HONOUR));
        }
        eprintln!(
            "{pak} {path} {uuid} version {} sha256 {:x}",
            module.version64,
            Sha256::digest(&bytes)
        );
    }
    Ok(())
}

/// Check the packaged rulesets rather than assuming an editor-only test
/// goal or party helper ships in both retail stories. Names alone do not
/// establish that a goal is active or callable from an external runtime.
#[test]
#[ignore = "Read the stock Hotfix 11 stories in GATEKIT_TEST_BG3_DATA"]
fn installed_party_story_names() -> io::Result<()> {
    let data = PathBuf::from(
        std::env::var_os("GATEKIT_TEST_BG3_DATA").ok_or_else(|| fail("Missing test directory"))?,
    );
    let mut archive = Archive::from_file(fs::File::open(data.join("Patch8_HotFix11.pak"))?)?;
    for folder in ["GustavX", "HonourX"] {
        let path = format!("Mods/{folder}/Story/story.div.osi");
        let bytes = archive.read_bounded(&path, 64 << 20)?;
        eprintln!("{path} sha256 {:x}", Sha256::digest(&bytes));
        // Story names are NUL-terminated with the same mask as the function
        // table parsed by gatekit-lab. Check only the requested names.
        let mut names = [
            "MakePlayer",
            "AddPartyFollower",
            "StartChangeAppearance",
            "GLO_MagicMirror",
            "GLO_Test",
            "spawnAsPlayerCharacter",
            "DEBUG_SpawnedNewPlayer",
            "PROC_GLO_PartyMembers_Add",
            "PROC_AddDebugCharToParty",
            "PROC_AssignCharacterToPlayer",
        ]
        .map(|s| (s, s.bytes().map(|b| b ^ 0xad).collect::<Vec<_>>(), 0usize));
        for field in bytes.split(|&b| b == 0xad) {
            for (_, name, count) in &mut names {
                *count += usize::from(field.ends_with(name));
            }
        }
        for (name, _, count) in names {
            eprintln!("{name}: {count}");
            if matches!(
                name,
                "MakePlayer" | "AddPartyFollower" | "StartChangeAppearance"
            ) {
                assert!(count > 0);
            }
        }
    }
    Ok(())
}

#[derive(Default, Debug, Clone, Serialize)]
pub(crate) struct Module {
    pub uuid: String,
    pub name: String,
    pub author: String,
    pub folder: String,
    pub version: String,
    pub version64: String,
    pub description: String,
    pub dependencies: Vec<String>,
    pub conflicts: Vec<String>,
    pub enabled: bool,
    #[serde(skip)]
    pub(super) ambiguous: bool,
    pub publish_handle: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) artwork: Option<artwork::Artwork>,
}
pub(super) fn version(raw: &str) -> String {
    match raw.parse::<u64>() {
        Ok(n) => format!(
            "{}.{}.{}.{}",
            n >> 55,
            (n >> 47) & 255,
            (n >> 31) & 65535,
            n & 0x7fffffff
        ),
        _ => raw.into(),
    }
}
fn node(n: Node<'_, '_>, id: &str) -> bool {
    n.has_tag_name("node") && n.attribute("id") == Some(id)
}
fn attr(n: Node<'_, '_>, id: &str) -> String {
    n.children()
        .find(|n| n.has_tag_name("attribute") && n.attribute("id") == Some(id))
        .and_then(|n| n.attribute("value"))
        .unwrap_or_default()
        .into()
}

pub(crate) fn parse(xml: &str) -> io::Result<Module> {
    let doc = Document::parse(xml).map_err(io::Error::other)?;
    let mut info = doc.descendants().filter(|n| node(*n, "ModuleInfo"));
    let entry = info
        .next()
        .ok_or_else(|| fail("Missing ModuleInfo in meta.lsx"))?;
    let uuid = attr(entry, "UUID").to_ascii_lowercase();
    let folder = attr(entry, "Folder");
    let duplicate = ["UUID", "Folder", "Version64"].iter().any(|id| {
        entry
            .children()
            .filter(|n| n.has_tag_name("attribute") && n.attribute("id") == Some(*id))
            .nth(1)
            .is_some()
    });
    if info.next().is_some() || duplicate || !valid_uuid(&uuid) || folder.is_empty() {
        return Err(fail("Ambiguous or invalid ModuleInfo"));
    }
    let relations = |name: &str| {
        doc.descendants()
            .filter(|n| node(*n, name))
            .flat_map(|n| n.descendants())
            .filter(|n| n.has_tag_name("node"))
            .map(|n| attr(n, "UUID").to_ascii_lowercase())
            .filter(|u| valid_uuid(u))
            .collect()
    };
    // With an int64 Version alone, build 27290467 reports Version64 = 0
    // in both the live module table and meta.lsf. PublishVersion is separate.
    let version64 = match entry
        .children()
        .find(|n| n.has_tag_name("attribute") && n.attribute("id") == Some("Version64"))
    {
        Some(n) => n.attribute("value").unwrap_or_default().to_owned(),
        None => {
            let mut fields = entry
                .children()
                .filter(|n| n.has_tag_name("attribute") && n.attribute("id") == Some("Version"));
            match (fields.next(), fields.next()) {
                (Some(n), None)
                    if n.attribute("type") == Some("int64")
                        && n.attribute("value")
                            .and_then(|v| v.parse::<u64>().ok())
                            .is_some() =>
                {
                    "0".into()
                }
                _ => {
                    return Err(fail(
                        "Missing or ambiguous 64-bit module version in meta.lsx",
                    ));
                }
            }
        }
    };
    let publish = attr(entry, "PublishHandle");
    if version64.parse::<u64>().is_err() || (!publish.is_empty() && publish.parse::<u64>().is_err())
    {
        return Err(fail("Invalid Version64 or PublishHandle in meta.lsx"));
    }
    Ok(Module {
        uuid,
        name: attr(entry, "Name"),
        folder,
        author: attr(entry, "Author"),
        description: attr(entry, "Description"),
        version: version(&version64),
        version64,
        dependencies: relations("Dependencies"),
        conflicts: relations("Conflicts"),
        publish_handle: if publish.is_empty() {
            "0".into()
        } else {
            publish
        },
        enabled: false,
        ambiguous: false,
        artwork: None,
    })
}

#[test]
fn module_with_only_version_has_zero_runtime_version64() {
    let xml = include_str!("../../fixtures/ModDev/Mods/GateKitModDev/meta.lsx");
    let old = xml.replace("Version64", "Version");
    let published = old.replacen(
        "</node>",
        r#"<children><node id="PublishVersion"><attribute id="Version" type="int64" value="1"/></node></children></node>"#,
        1,
    );
    assert_eq!(parse(xml).unwrap().version64, "36028797018963968");
    assert_eq!(parse(&published).unwrap().version64, "0");
    assert!(parse(&old.replace("36028797018963968", "bad")).is_err());
    assert!(parse(&old.replace("int64", "int32")).is_err());
    let mixed = old.replacen(
        r#"<attribute id="Version""#,
        r#"<attribute id="Version64" type="int64" value=""/><attribute id="Version""#,
        1,
    );
    assert!(parse(&mixed).is_err());
    assert!(parse(&mixed.replace("Version64", "Version")).is_err());
}

pub(crate) fn inspect(path: &Path, issues: &mut Vec<String>) -> io::Result<Vec<Module>> {
    inspect_archive(Archive::open(path)?, path, Some(issues))
}

/// Inspect the deployed view, including sibling modules. Only the engine
/// visitor establishes which declarations were actually accepted.
pub(crate) fn sources(
    mods: &Path,
    active: &[crate::packages::Package],
    physical: &[gatekit_packages::storage::Physical],
    pins: &mut Vec<fs::File>,
) -> io::Result<Vec<gatekit_packages::storage::Module>> {
    use gatekit_packages::storage::Physical;
    let archives = physical
        .iter()
        .filter_map(|source| match source {
            Physical::Package {
                id,
                archive_sha256: Some(sha256),
            } => Some((id, sha256)),
            _ => None,
        })
        .collect::<BTreeMap<_, _>>();
    let mut result = Vec::new();
    let mut add = |sha256: &str, declarations: Vec<Module>| {
        result.extend(
            declarations
                .into_iter()
                .map(|m| gatekit_packages::storage::Module {
                    uuid: m.uuid,
                    version: m.version64,
                    sha256: Some(sha256.to_owned()),
                }),
        );
    };
    for package in active {
        if let Some(sha256) = archives.get(&package.manifest.id) {
            add(sha256, projected(package.source())?);
        }
    }
    if mods.try_exists()? {
        for entry in fs::read_dir(mods)? {
            let path = entry?.path();
            if extension(&path, "pak") {
                pins.push(gatekit_session::packages::source::regular(&path)?);
                // A PAK outside the supported reader must not block BG3 or
                // lead to a false unique-source match for another archive.
                let Ok(declarations) = inspect(&path, &mut Vec::new()) else {
                    return Ok(Vec::new());
                };
                if !declarations.is_empty() {
                    add(&hash(&path, &|_| Ok(()), "Module source")?, declarations);
                }
            }
        }
    }
    Ok(result)
}

/// The GKM's LSPK table includes rebased entries from content.pak.
/// Read that same table and offsets the game is going to mount.
pub(super) fn projected(path: &Path) -> io::Result<Vec<Module>> {
    use std::io::{Read, Seek};
    let mut file = gatekit_session::packages::source::regular(path)?;
    let mut magic = [0; 4];
    file.read_exact(&mut magic)?;
    if &magic == b"PK\x03\x04" {
        return Ok(Vec::new());
    }
    file.rewind()?;
    inspect_archive(Archive::from_file(file)?, path, None)
}

fn inspect_archive(
    mut archive: Archive,
    path: &Path,
    mut issues: Option<&mut Vec<String>>,
) -> io::Result<Vec<Module>> {
    let metas = archive
        .names()
        .filter(|name| {
            let mut parts = name.split('/');
            let Some(root) = parts.next() else {
                return false;
            };
            let Some(folder) = parts.next() else {
                return false;
            };
            let Some(file) = parts.next() else {
                return false;
            };
            root.eq_ignore_ascii_case("Mods")
                && !folder.is_empty()
                && file.eq_ignore_ascii_case("meta.lsx")
                && parts.next().is_none()
        })
        .map(String::from)
        .collect::<Vec<_>>();
    if metas.len() > 256 {
        return Err(fail("Excessive module count in PAK"));
    }
    if let Some(issues) = &mut issues {
        if metas.is_empty() {
            issues.push("No module metadata. This PAK may override existing assets.".into());
        } else if metas.len() == archive.names().count() {
            issues.push("This PAK contains only metadata. BG3 may reset the module list.".into());
        }
    }
    let mut result = Vec::new();
    let mut budget = MAX;
    for name in metas {
        let item = archive.read(&name).and_then(|raw| {
            budget = budget
                .checked_sub(raw.len())
                .ok_or_else(|| fail("Excessive PAK metadata"))?;
            parse(std::str::from_utf8(&raw).map_err(io::Error::other)?)
        });
        match item {
            Ok(mut module) => {
                if issues.is_some() {
                    module.artwork = artwork::packed(&archive, path, &name, &module.name);
                }
                result.push(module);
            }
            Err(e) => match &mut issues {
                Some(issues) => issues.push(format!("{name}: {e}")),
                None => return Err(fail(&format!("{name}: {e}"))),
            },
        }
    }
    Ok(result)
}

pub(super) fn settings(path: &Path) -> io::Result<String> {
    if !path.try_exists()? {
        // The stock settings for the supported build contain only GustavX.
        let base = Module {
            name: "GustavX".into(),
            folder: "GustavX".into(),
            uuid: BASE.into(),
            version64: "145241946983300916".into(),
            publish_handle: "0".into(),
            ..Module::default()
        };
        return Ok(format!(
            r#"<?xml version="1.0" encoding="utf-8"?><save><version major="4" minor="8" revision="0" build="700"/><region id="ModuleSettings"><node id="root"><children><node id="Mods"><children>{}</children></node></children></node></region></save>"#,
            description(&base)
        ));
    }
    validate_writable_file(path)?;
    if checked(path)?.len() > MAX as u64 {
        return Err(fail("Module settings exceed 16 MiB"));
    }
    fs::read_to_string(path)
}
pub(crate) fn escape(v: &str) -> String {
    v.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('"', "&quot;")
}
fn description(m: &Module) -> String {
    let mut s = String::from(r#"<node id="ModuleShortDesc">"#);
    for (id, t, v) in [
        ("Folder", "LSString", m.folder.as_str()),
        ("MD5", "LSString", ""),
        ("Name", "LSString", &m.name),
        ("PublishHandle", "uint64", &m.publish_handle),
        ("UUID", "guid", &m.uuid),
        ("Version64", "int64", &m.version64),
    ] {
        s += &format!(r#"<attribute id="{id}" type="{t}" value="{}"/>"#, escape(v));
    }
    s + "</node>"
}

/// Keep the unrecognized nodes, attributes and base modules. The only changed
/// nodes are the two order tables, if the game build uses both.
pub(super) fn compose(
    source: &str,
    order: &[String],
    disabled: &BTreeSet<String>,
    active: &BTreeMap<String, Module>,
) -> io::Result<String> {
    let original = crate::mods::selected(source)?;
    let doc = Document::parse(source).map_err(io::Error::other)?;
    let root = doc
        .descendants()
        .find(|n| n.has_tag_name("region") && n.attribute("id") == Some("ModuleSettings"))
        .and_then(|region| region.children().find(|n| node(*n, "root")))
        .and_then(|root| root.children().find(|n| n.has_tag_name("children")))
        .ok_or_else(|| fail("Missing settings root"))?;
    let mut tables = root
        .children()
        .filter(|n| node(*n, "Mods") || node(*n, "ModOrder"))
        .collect::<Vec<_>>();
    let mods = tables
        .iter()
        .find(|n| node(**n, "Mods"))
        .ok_or_else(|| fail("Missing module list"))?;
    let mut retained = BTreeMap::new();
    let mut base = Vec::new();
    for n in mods.descendants().filter(|n| node(*n, "ModuleShortDesc")) {
        let id = attr(n, "UUID").to_ascii_lowercase();
        if builtin(&id) {
            base.push(id.clone());
        }
        retained.insert(id, &source[n.range()]);
    }
    let mut ids = base;
    for id in order.iter().chain(original.iter().map(|p| &p.0)) {
        if !disabled.contains(id)
            && !ids.contains(id)
            && (retained.contains_key(id) || active.contains_key(id))
        {
            ids.push(id.clone())
        }
    }
    let mut out = source.to_string();
    tables.reverse();
    for table in tables {
        let is_order = node(table, "ModOrder");
        let mut children = String::new();
        for id in &ids {
            if is_order {
                if !builtin(id) {
                    children += &format!(
                        r#"<node id="Module"><attribute id="UUID" type="FixedString" value="{id}"/></node>"#
                    );
                }
            } else if let Some(m) = active.get(id).filter(|_| !builtin(id)) {
                children += &description(m);
            } else if let Some(saved) = retained.get(id) {
                children += saved;
            }
        }
        let name = if is_order { "ModOrder" } else { "Mods" };
        out.replace_range(
            table.range(),
            &format!(r#"<node id="{name}"><children>{children}</children></node>"#),
        );
    }
    crate::mods::selected(&out)?;
    Ok(out)
}
