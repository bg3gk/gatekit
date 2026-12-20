//! Inspect the two stock graphs against the Russian localization.
use super::*;
use std::collections::BTreeSet;

const PAK: &str = "Localization/Russian/Russian.pak";
const LOCA: &str = "Localization/Russian/Russian.loca";

fn declarations(data: &Path, source: &Value, ids: &BTreeSet<&str>) -> io::Result<Value> {
    let mut out = BTreeMap::new();
    let mut hashes = Fields::new();
    for pak in ["Gustav.pak", "Shared.pak"] {
        let mut bank = Archive::open(&data.join(pak))?;
        let files = bank
            .names()
            .filter_map(|path| {
                let (dir, key) = path.rsplit_once('/')?;
                let id = key.strip_suffix(".lsf")?;
                (ids.contains(id) && (dir.ends_with("/Tags") || dir.ends_with("/Flags")))
                    .then(|| (id.to_owned(), path.to_owned()))
            })
            .collect::<Vec<_>>();
        for (id, path) in files {
            let raw = bank.read_bounded(&path, 1024 * 1024)?;
            let tree = lsf::decode(&raw)?;
            let info = tree
                .iter()
                .find(|n| n.attrs.get("UUID") == Some(&id))
                .ok_or_else(|| io::Error::other("Unexpected declaration identity"))?;
            require(
                out.insert(
                    id,
                    json!({"file":path,"pak":pak,"name":need(&info.attrs,"Name")?}),
                )
                .is_none(),
                "Ambiguous tag or flag declaration",
            )?;
            hashes.insert(path, digest(&raw));
        }
    }
    check_overrides(data, &hashes)?;
    let goal = source["global_flags"]["path"]
        .as_str()
        .ok_or_else(|| io::Error::other("Missing global flags helper"))?;
    let raw = Archive::open(&data.join("Shared.pak"))?.read_bounded(goal, 2 << 20)?;
    require(
        source["global_flags"]["sha256"] == digest(&raw),
        "Changed flag helper",
    )?;
    let line = std::str::from_utf8(&raw)
        .map_err(io::Error::other)?
        .lines()
        .nth(3277);
    Ok(json!({"fields":out,"sha256":hashes,"global_set_example":line}))
}

fn handles<'a>(node: &'a Value, keys: &mut BTreeSet<&'a str>) {
    match node {
        Value::Array(a) => {
            for x in a {
                handles(x, keys)
            }
        }
        Value::Object(o) => {
            if let Some(id) = node["handle"].as_str() {
                keys.insert(id);
            }
            for x in o.values() {
                handles(x, keys)
            }
        }
        _ => {}
    }
}

fn graph(data: &mut Archive, scene: &Value, hashes: &Value, module: &str) -> io::Result<Value> {
    let key = scene["name"]
        .as_str()
        .ok_or_else(|| io::Error::other("Missing dialog name"))?;
    let mut read = |extension: &str| {
        let (folder, ext) = if extension == "lsj" {
            ("Dialogs", "lsj")
        } else {
            ("DialogsBinary", "lsf")
        };
        let path = format!("Mods/{module}/Story/{folder}/Camp/{key}.{ext}");
        let raw = data.read_bounded(&path, 8 << 20)?;
        require(hashes[&path] == digest(&raw), "Changed stock graph")?;
        Ok::<_, io::Error>(raw)
    };
    let source: Value = serde_json::from_slice(&read("lsj")?)?;
    let tree = lsf::decode(&read("lsf")?)?;
    let mut result = BTreeMap::new();
    let dialog = &source["save"]["regions"]["dialog"];
    let nodes = dialog["nodes"][0]["node"]
        .as_array()
        .ok_or_else(|| io::Error::other("Missing dialog graph"))?;
    let parent = |n: &Node| {
        n.parent
            .and_then(|p| tree.get(p))
            .ok_or_else(|| io::Error::other("Missing parent in compiled dialog"))
    };
    for n in nodes {
        let id = field(n, "UUID")?;
        let compiled = one(&tree, "node", "UUID", id)?;
        let kind = field(n, "constructor")?;
        require(
            need(compiled, "constructor")? == kind,
            "Different compiled node kind",
        )?;
        let mut keys = BTreeSet::new();
        handles(&n["TaggedTexts"], &mut keys);
        let children = n["children"][0]["child"]
            .as_array()
            .into_iter()
            .flatten()
            .map(|v| field(v, "UUID"))
            .collect::<io::Result<Vec<_>>>()?;
        let mut edges = Vec::new();
        for edge in tree.iter().filter(|v| v.name == "child") {
            let group = parent(edge)?;
            let owner = parent(group)?;
            if group.name == "children" && owner.name == "node" && need(&owner.attrs, "UUID")? == id
            {
                edges.push(need(&edge.attrs, "UUID")?);
            }
        }
        require(children == edges, "Different compiled choice order")?;
        let mut flags = Vec::new();
        for node in tree.iter().filter(|n| n.name == "flag") {
            let group = parent(node)?;
            let op = parent(group)?;
            let owner = parent(op)?;
            if owner.name != "node" || need(&owner.attrs, "UUID")? != id {
                continue;
            }
            require(
                group.name == "flaggroup" && matches!(op.name.as_str(), "checkflags" | "setflags"),
                "Unexpected flag parent",
            )?;
            let uid = need(&node.attrs, "UUID")?;
            let name = FLAGS
                .iter()
                .find_map(|(name, key)| (*key == uid).then_some(*name));
            flags.push(json!({"kind":op.name,"scope":need(&group.attrs,"type")?,"name":name,"flag":node.attrs}));
        }
        require(
            result
                .insert(
                    id,
                    json!({"info":compiled,"handles":keys,"flags":flags,"children":children}),
                )
                .is_none(),
            "Duplicate node",
        )?;
    }
    Ok(
        json!({"resource":scene["dialog_resource"],"nodes":result,"roots":dialog["nodes"][0]["RootNodes"]}),
    )
}

pub(super) fn evidence(data: &Path) -> io::Result<Value> {
    let source = volo_evidence(data)?;
    let mut archive = Archive::open(&data.join("Gustav.pak"))?;
    let mut ordinary = graph(
        &mut archive,
        &source["ordinary"],
        &source["sha256"],
        "GustavDev",
    )?;
    let mut operation = graph(
        &mut archive,
        &source["operation"],
        &source["sha256"],
        "Gustav",
    )?;
    let path = data.join(PAK);
    let hash = gatekit_game::digest(&path)?;
    let expected =
        include_str!("../../../../../../../crates/game/fixtures/stock-data-27290467.sha256");
    let line = format!(
        "{} {} {PAK}",
        hash.to_ascii_lowercase(),
        path.metadata()?.len()
    );
    require(
        expected.lines().any(|r| r == line),
        "Unverified Russian localization archive",
    )?;
    let raw = Archive::open(&path)?.read_bounded(LOCA, 128 << 20)?;
    require(gatekit_game::digest(&path)? == hash, "Localization changed")?;
    let mut wanted = BTreeSet::new();
    for scene in [&ordinary, &operation] {
        for node in scene["nodes"].as_object().unwrap().values() {
            for id in node["handles"].as_array().unwrap() {
                wanted.insert(id.as_str().unwrap().to_owned());
            }
        }
    }
    let mut rows = BTreeMap::new();
    for e in gatekit_i18n::loca::read_bounded(&raw, 1_000_000).map_err(io::Error::other)? {
        if wanted.contains(&e.handle) {
            require(
                rows.insert(e.handle, e.text).is_none(),
                "Ambiguous answer translation",
            )?;
        }
    }
    for scene in [&mut ordinary, &mut operation] {
        for node in scene["nodes"].as_object_mut().unwrap().values_mut() {
            node["lines"] = Value::Array(
                node["handles"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .map(|v| json!(rows.get(v.as_str().unwrap())))
                    .collect(),
            );
        }
    }
    let ids = [&ordinary, &operation]
        .into_iter()
        .flat_map(|graph| graph["nodes"].as_object().unwrap().values())
        .flat_map(|row| row["flags"].as_array().unwrap())
        .filter_map(|v| v["flag"]["UUID"].as_str())
        .collect();
    let fields = declarations(data, &source, &ids)?;
    Ok(
        json!({"scope":"Russian base localization and authored branches only. Confirm the active answer in game.",
        "stock":source["set_sha256"],"archive":hash,"loca":digest(&raw),"ordinary":ordinary,"operation":operation,"declarations":fields}),
    )
}

pub fn localized(data: &Path) -> io::Result<()> {
    println!("{}", serde_json::to_string_pretty(&evidence(data)?)?);
    Ok(())
}

#[test]
#[ignore = "Requires verified stock data and the Russian base localization"]
fn surgical_choice_uses_two_globals_and_an_unstarted_player_flag() -> io::Result<()> {
    use crate::{conversation::START, volo::RESEARCH};
    let data = std::env::var_os("GATEKIT_BG3_DATA")
        .ok_or_else(|| io::Error::other("Set GATEKIT_BG3_DATA"))?;
    let record = evidence(Path::new(&data))?;
    let nodes = &record["operation"]["nodes"];
    let question = &nodes["b960876e-bf66-92fb-f55c-41c39152798b"];
    let wait = "53f57f42-a3c5-8bd2-4a53-e40ccd42b741";
    let accept = &nodes["bb90f8f8-d9df-4985-4c1b-3bd3c5604612"];
    for (entry, handle) in [
        (question, "hd6d77cbbg5c4cg4ef4gbe4cg7f0d5e686f05"),
        (accept, "h06b78688g9508g4d5bg8a6aga3e071b6e421"),
    ] {
        assert_eq!(entry["handles"], json!([handle]));
        assert!(entry["lines"][0].as_str().is_some_and(|s| !s.is_empty()));
        assert_eq!(entry["info"]["speaker"], "1");
    }
    let guard = |node: &Value, index: usize, id: &str, scope: &str, value: &str| {
        let entry = &node["flags"][index];
        assert_eq!(entry["kind"], "checkflags");
        assert_eq!(entry["scope"], scope);
        assert_eq!(entry["flag"]["UUID"], id);
        assert_eq!(entry["flag"]["value"], value);
        if scope != "Global" {
            assert_eq!(entry["flag"]["paramval"], "1");
        }
    };
    guard(question, 0, RESEARCH[0].1, "Global", "1");
    guard(question, 1, START.1, "Object", "0");
    assert_eq!(question["children"][0], wait);
    guard(&nodes[wait], 0, RESEARCH[1].1, "Global", "0");
    for (index, id, name) in [
        (1, "b5de40c5-edec-43a7-a918-1d85c13232de", "CANTLOSEEYE"),
        (2, "5f40def5-d3ec-4698-a367-01a339888956", "REALLY_WYLL"),
    ] {
        guard(accept, index, id, "Tag", "0");
        assert_eq!(record["declarations"]["fields"][id]["name"], name);
    }
    let boundary = "18a5b916-0262-5b8c-4d63-c2bc562881d5";
    assert_eq!(accept["children"], json!([boundary]));
    assert_eq!(nodes[boundary]["flags"], json!([]));
    let next = &nodes["4a2835dc-1676-dfd9-e1e8-f72475d78a4d"]["flags"][0];
    assert_eq!(next["kind"], "setflags");
    assert_eq!(
        next["flag"],
        json!({"UUID":START.1,"paramval":"1","value":"1"})
    );
    Ok(())
}
