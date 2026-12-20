//! Compare the physical deployment and the requirements of one save independently.
use crate::{appcontainer::Container, checked, fail, profile, profiles, validate_private_handle};
use gatekit_packages::{archive::Archive, changes::valid_uuid, lsf};
use gatekit_session::{hold_route, pin, saves};
use roxmltree::{Document, Node};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
    io::{self, Read},
    path::{Path, PathBuf},
};

pub(crate) fn selected(xml: &str) -> io::Result<Vec<(String, String)>> {
    let doc = Document::parse(xml).map_err(io::Error::other)?;
    fn single<'a, 'i>(
        parent: Node<'a, 'i>,
        tag: &str,
        id: Option<&str>,
    ) -> io::Result<Node<'a, 'i>> {
        let mut found = parent
            .children()
            .filter(|n| n.has_tag_name(tag) && id.is_none_or(|key| n.attribute("id") == Some(key)));
        let node = found
            .next()
            .ok_or_else(|| fail("Missing module settings element"))?;
        if found.next().is_some() {
            return Err(fail("Ambiguous module settings element"));
        }
        Ok(node)
    }
    fn attr<'a, 'i>(node: Node<'a, 'i>, id: &str) -> io::Result<&'a str> {
        single(node, "attribute", Some(id))?
            .attribute("value")
            .ok_or_else(|| fail("Missing module attribute value"))
    }
    fn uuid(value: &str) -> io::Result<String> {
        if !valid_uuid(value) {
            return Err(fail("Invalid selected module UUID"));
        }
        Ok(value.to_ascii_lowercase())
    }
    let region = single(doc.root_element(), "region", Some("ModuleSettings"))?;
    let root = single(single(region, "node", Some("root"))?, "children", None)?;
    let mods = single(root, "node", Some("Mods"))?;
    let mut descriptions = BTreeMap::new();
    let mut keys = Vec::new();
    let entries = if mods.children().any(|n| n.is_element()) {
        Some(single(mods, "children", None)?)
    } else {
        None
    };
    for entry in entries
        .into_iter()
        .flat_map(|e| e.children())
        .filter(Node::is_element)
    {
        if entry.attribute("id") != Some("ModuleShortDesc") {
            return Err(fail("Unexpected module description"));
        }
        let key = uuid(attr(entry, "UUID")?)?;
        if descriptions
            .insert(key.clone(), attr(entry, "Name")?.to_owned())
            .is_some()
        {
            return Err(fail("Duplicate module UUID"));
        }
        keys.push(key);
    }
    if root
        .children()
        .any(|node| node.attribute("id") == Some("ModOrder"))
    {
        keys.clear();
        let node = single(root, "node", Some("ModOrder"))?;
        let mut seen = BTreeSet::new();
        if node.children().any(|item| item.has_tag_name("children")) {
            for entry in single(node, "children", None)?
                .children()
                .filter(Node::is_element)
            {
                if entry.attribute("id") != Some("Module") {
                    return Err(fail("Unexpected module order record"));
                }
                let key = uuid(attr(entry, "UUID")?)?;
                if !seen.insert(key.clone()) {
                    return Err(fail("Duplicate ordered module UUID"));
                }
                keys.push(key);
            }
        }
    }
    Ok(keys
        .into_iter()
        .map(|key| {
            let name = descriptions
                .remove(&key)
                .unwrap_or_else(|| "unknown name".into());
            (key, name)
        })
        .collect())
}

fn sorted(path: &Path) -> io::Result<Vec<PathBuf>> {
    let mut entries = fs::read_dir(path)?
        .map(|r| r.map(|e| e.path()))
        .collect::<io::Result<Vec<_>>>()?;
    entries.sort();
    Ok(entries)
}
fn pak(path: &Path) -> bool {
    path.extension()
        .is_some_and(|v| v.eq_ignore_ascii_case("pak"))
}

/// These explicit inspections require a stopped profile. A read lease
/// cannot initialize a view or recover pending changes to its saves.
fn inspect(
    requested: &Path,
    read: impl FnOnce(&Path, &Path) -> io::Result<Value>,
) -> io::Result<Value> {
    fn lease(root: &Path) -> io::Result<fs::File> {
        let file = profile::lease_file(&root.join("session.lock"), false, false)?;
        file.try_lock_shared()?;
        Ok(file)
    }
    let root = profiles::resolve_workspace(requested)?;
    let _route = hold_route(&root)?;
    let _workspace = lease(&root)?;
    let view = profiles::existing_view(&root)?;
    let _view_route = view.as_deref().map(hold_route).transpose()?;
    let _view = view.as_deref().map(lease).transpose()?;
    let container = Container::reopen(&root)?;
    read(&root, &container.player())
}

/// The installed library can include disabled imports and project mappings.
/// Report the files and settings actually present in this player's home.
pub fn deployed(requested: &Path) -> io::Result<Value> {
    inspect(requested, report)
}

fn report(root: &Path, data: &Path) -> io::Result<Value> {
    let mods = data.join("Mods");
    let _mods = hold_route(&mods)?;
    let mut paks = Vec::new();
    for path in sorted(&mods)? {
        if pak(&path) && checked(&path)?.is_file() {
            let mut file = pin(&path, false)?;
            validate_private_handle(&file, &path)?;
            let mut hash = Sha256::new();
            let bytes = io::copy(&mut file, &mut hash)?;
            let sha256 = format!("{:x}", hash.finalize());
            paks.push(json!({
                "file":path.file_name().unwrap().to_string_lossy(),
                "sha256":sha256,
                "bytes":bytes,
            }));
        }
    }
    let profiles = profile::resolve(&data.join("PlayerProfiles"))?;
    let _profiles = hold_route(&profiles)?;
    let mut players = Vec::new();
    for player in sorted(&profiles)? {
        if !checked(&player)?.is_dir() {
            continue;
        }
        let _player = hold_route(&player)?;
        let path = player.join("modsettings.lsx");
        let mut order = Vec::new();
        let settings = match pin(&path, false) {
            Err(e) if e.kind() == io::ErrorKind::NotFound => None,
            file => {
                let mut file = file?;
                validate_private_handle(&file, &path)?;
                if file.metadata()?.len() > 16 * 1024 * 1024 {
                    return Err(fail("Module settings file exceeds 16 MiB"));
                }
                let mut source = String::new();
                file.read_to_string(&mut source)?;
                let rows = selected(&source)
                    .map_err(|e| io::Error::other(format!("{}: {e}", path.display())))?;
                for (uuid, name) in rows {
                    order.push(json!({"uuid":uuid,"name":name}));
                }
                Some(path)
            }
        };
        players.push(json!({"name":player.file_name().unwrap().to_string_lossy(),"settings":settings,"order":order}));
    }
    Ok(json!({
        "profile":root.file_name().unwrap().to_string_lossy(),
        "player":data,
        "paks":paks,
        "players":players,
    }))
}

#[derive(Debug, serde::Serialize)]
pub(crate) struct SavedModule<'a> {
    pub uuid: String,
    pub name: &'a str,
    pub folder: &'a str,
    pub version64: &'a str,
}

/// Follow the direct metadata path. A descriptor from another branch
/// cannot establish a saved dependency. An absent table and an explicit
/// empty table carry different information.
pub(crate) fn saved_modules(tree: &[lsf::Node]) -> io::Result<Option<Vec<SavedModule<'_>>>> {
    let mut parent = None;
    for key in ["MetaData", "MetaData", "ModuleSettings", "Mods"] {
        let mut matches = tree
            .iter()
            .enumerate()
            .filter(|(_, n)| n.parent == parent && n.name == key);
        let Some((index, _)) = matches.next() else {
            if key == "ModuleSettings" {
                return Ok(None);
            }
            return Err(fail(&format!("Missing {key} in save module table")));
        };
        if matches.next().is_some() {
            return Err(fail(&format!("Ambiguous {key} in save module table")));
        }
        parent = Some(index);
    }
    let mut modules = Vec::new();
    let mut seen = BTreeSet::new();
    for node in tree.iter().filter(|n| n.parent == parent) {
        if node.name != "ModuleShortDesc" {
            return Err(fail("Unexpected save module table member"));
        }
        let field = |name: &str| {
            node.attrs
                .get(name)
                .map(String::as_str)
                .filter(|value| !value.is_empty())
                .ok_or_else(|| fail(&format!("Missing saved module field {name}")))
        };
        let uuid = field("UUID")?.to_ascii_lowercase();
        if !valid_uuid(&uuid) || !seen.insert(uuid.clone()) {
            return Err(fail("Invalid or duplicate saved module UUID"));
        }
        let version64 = field("Version64")?;
        if !version64.bytes().all(|b| b.is_ascii_digit()) || version64.parse::<u64>().is_err() {
            return Err(fail("Invalid saved module Version64"));
        }
        modules.push(SavedModule {
            uuid,
            name: field("Name")?,
            folder: field("Folder")?,
            version64,
        });
    }
    Ok(Some(modules))
}

/// Decode and hash a single slot on one pinned file. The payload stays
/// private to the selected profile. Only the compact observation leaves it.
pub fn save_modules(requested: &Path, slot: &str) -> io::Result<Value> {
    inspect(requested, |_, player| {
        let folder = saves::SaveSource::new(player)?.slot(slot)?;
        let _folder = hold_route(&folder)?;
        let path = saves::archive_path(&folder)?;
        let mut file = pin(&path, false)?;
        validate_private_handle(&file, &path)?;
        let mut archive = Archive::from_file(file.try_clone()?)?;
        let tree = lsf::decode(&archive.read_bounded("meta.lsf", 16 << 20)?)?;
        let modules = saved_modules(&tree)?.ok_or_else(|| fail("Save has no module settings"))?;
        let sha256 = format!("{:x}", saves::archive_digest(&mut file)?);
        validate_private_handle(&file, &path)?;
        if saves::archive_path(&folder)? != path {
            return Err(fail("Save archive changed during inspection"));
        }
        Ok(json!({
            "slot":slot,
            "file":path.strip_prefix(player.join("PlayerProfiles")).map_err(io::Error::other)?,
            "sha256":sha256,
            "modules":modules,
        }))
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn saved_table_requires_one_path_and_complete_distinct_rows() -> io::Result<()> {
        fn node(name: &str, parent: Option<usize>) -> lsf::Node {
            lsf::Node {
                name: name.into(),
                parent,
                attrs: BTreeMap::new(),
            }
        }
        let description = || lsf::Node {
            attrs: BTreeMap::from([
                ("UUID".into(), "767D0062-D82C-279C-E16B-DFEE7FE94CDD".into()),
                ("Name".into(), "HonourX".into()),
                ("Folder".into(), "HonourX".into()),
                ("Version64".into(), "36028797026107188".into()),
            ]),
            ..node("ModuleShortDesc", Some(3))
        };
        let mut tree = vec![
            node("MetaData", None),
            node("MetaData", Some(0)),
            node("ModuleSettings", Some(1)),
            node("Mods", Some(2)),
            description(),
            node("ModuleShortDesc", Some(1)),
        ];
        assert!(saved_modules(&tree[..2])?.is_none());
        assert!(saved_modules(&tree[..3]).is_err());
        assert!(saved_modules(&tree[..4])?.unwrap().is_empty());
        let modules = saved_modules(&tree)?.unwrap();
        assert_eq!(modules.len(), 1);
        assert_eq!(modules[0].uuid, "767d0062-d82c-279c-e16b-dfee7fe94cdd");
        let mut duplicate = description();
        duplicate
            .attrs
            .get_mut("UUID")
            .unwrap()
            .make_ascii_lowercase();
        for invalid in [
            duplicate,
            node("Other", Some(3)),
            node("Mods", Some(2)),
            node("ModuleSettings", Some(1)),
        ] {
            tree.push(invalid);
            assert!(saved_modules(&tree).is_err());
            tree.pop();
        }
        for key in ["Name", "Folder", "UUID", "Version64"] {
            tree[4] = description();
            tree[4].attrs.remove(key);
            assert!(saved_modules(&tree).is_err());
        }
        for invalid in ["", "1.0", "-1", "+1", "18446744073709551616"] {
            tree[4].attrs.insert("Version64".into(), invalid.into());
            assert!(saved_modules(&tree).is_err());
        }
        Ok(())
    }

    #[test]
    fn selection_respects_module_order_and_rejects_duplicate_keys() -> io::Result<()> {
        let shared = "cb555efe-2d9e-131f-8195-a89329d218ea";
        let modkey = "d9582df8-6eef-a756-117f-965e22007ff6";
        let desc = |key: &str, name: &str| {
            format!(
                r#"<node id="ModuleShortDesc"><attribute id="UUID" value="{key}"/><attribute id="Name" value="{name}"/></node>"#
            )
        };
        let xml = |rows: String, order: &str| {
            format!(
                r#"<save><region id="ModuleSettings"><node id="root"><children>{order}<node id="Mods"><children>{rows}</children></node></children></node></region></save>"#
            )
        };
        let rows = desc(shared, "GustavX") + &desc(modkey, "Better Topbar");
        assert_eq!(selected(&xml(rows.clone(), ""))?.len(), 2);
        let order = format!(
            r#"<node id="ModOrder"><children><node id="Module"><attribute id="UUID" value="{modkey}"/></node></children></node>"#
        );
        assert_eq!(
            selected(&xml(rows.clone(), &order))?,
            [(modkey.to_owned(), "Better Topbar".to_owned())]
        );
        assert!(selected(&xml(rows + &desc(modkey, "Different Name"), "")).is_err());
        assert!(selected(&xml(String::new(), ""))?.is_empty());
        Ok(())
    }
}
