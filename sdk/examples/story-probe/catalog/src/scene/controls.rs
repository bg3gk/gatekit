//! Local stock comparisons. The inputs remain external to the SDK and mod.
use super::*;
use std::{collections::BTreeMap, env, path::PathBuf};

fn input(name: &str) -> io::Result<PathBuf> {
    env::var_os(name)
        .map(PathBuf::from)
        .ok_or_else(|| io::Error::other(format!("Set {name}")))
}

#[test]
#[ignore = "Requires the verified Wilderness control copy and stock Data directory"]
fn camp_leader_and_grove_assignment_are_independent() -> io::Result<()> {
    let data = input("GATEKIT_BG3_DATA")?;
    let path = input("GATEKIT_CAMP_A")?;
    let digest = env::var("GATEKIT_CAMP_A_SHA256").map_err(io::Error::other)?;
    let audit = camp::audit(&data, &path, &digest)?;
    let facts = &audit["story"];
    require(
        facts["members"] == json!({"hero":true,"speaker":false})
            && facts["assignments"]
                .as_array()
                .is_some_and(|a| a.len() == 1 && a[0]["grove"] == true)
            && facts["flags"][crate::camp::LOCATIONS[0].0] == 1
            && facts["operation_in_camp"] == false
            && audit["speaker"]["has_osiris_dialog"] == 1
            && audit["module_check"]["modded"] == "0"
            && audit["module_check"]["unofficial_mods"] == "1",
        "Expected the distinct camp hero and grove speaker control",
    )
}

fn read_scene(
    archive: &mut Archive,
    globals: &[Node],
    module: &str,
    name: &str,
    expected: &str,
    phases: usize,
) -> io::Result<()> {
    let mut load = |path: String| lsf::decode(&archive.read_bounded(&path, 32 << 20)?);
    let graph = load(format!("Mods/{module}/Story/DialogsBinary/Camp/{name}.lsf"))?;
    let scene = load(format!(
        "Public/{module}/Timeline/Generated/{name}_Scene.lsf"
    ))?;
    let content = load(format!("Public/{module}/Timeline/Generated/{name}.lsf"))?;
    let id = need(&scene[0].attrs, "Identifier")?;
    require(
        scene[0].name == "TLScene" && id == expected,
        "Scene identity changed",
    )?;
    let volo = one(&scene, "TLActor", "ActorType", "8")?;
    let secondary = one(&scene, "TLActor", "ActorType", "2")?;
    require(need(volo, "TemplateId")? == VOLO, "Wrong scene speaker")?;
    let reference = one(
        globals,
        "GameObjects",
        "MapKey",
        need(secondary, "TemplateId")?,
    )?;
    let required: Vec<_> = content
        .iter()
        .enumerate()
        .filter(|(_, n)| n.name == "RequiredCinematicLevelTemplateIds")
        .collect();
    require(
        required.len() == 1
            && required[0].1.attrs.is_empty()
            && !content.iter().any(|n| n.parent == Some(required[0].0)),
        "Explicit cinematic level requirement",
    )?;
    let mut timeline = Vec::new();
    for n in content.iter().filter(|n| n.name == "Phase") {
        let key = need(&n.attrs, "DialogNodeId")?;
        one(&graph, "node", "UUID", key)?;
        timeline.push(key);
    }
    require(
        timeline.len() == phases,
        "Unexpected number of timeline phases",
    )?;
    println!(
        "{name} scene={id} phases={phases} type2_reference={} level_ids=0",
        need(reference, "Name")?
    );
    for (index, speaker) in [("0", VOLO), ("1", PARTNER)] {
        let row = one(&graph, "speaker", "index", index)?;
        let mapping = need(row, "SpeakerMappingId")?;
        require(need(row, "list")? == speaker, "Incorrect scene role")?;
        let mut tracks = BTreeMap::<usize, BTreeMap<&str, usize>>::new();
        for track in content
            .iter()
            .filter(|n| n.name == "Actor" && n.attrs.get("UUID").is_some_and(|v| v == mapping))
        {
            let Some(parent) = track
                .parent
                .map(|i| &content[i])
                .filter(|n| n.name == "EffectComponent")
            else {
                continue;
            };
            let phase = parent
                .attrs
                .get("PhaseIndex")
                .map(|v| v.parse::<usize>())
                .transpose()
                .map_err(io::Error::other)?
                .unwrap_or(0);
            let kind = need(&parent.attrs, "Type")?;
            *tracks.entry(phase).or_default().entry(kind).or_default() += 1;
        }
        require(
            tracks.keys().copied().eq(0..phases),
            "Missing timeline tracks for role",
        )?;
        println!(
            "{name} speaker={index} map={mapping} references={}",
            tracks.len()
        );
        if name == "CAMP_VoloOperation" {
            for i in [0, 46] {
                let effects = tracks
                    .get(&i)
                    .ok_or_else(|| io::Error::other("Missing target phase"))?;
                println!("phase={i} node={} components={effects:?}", timeline[i]);
            }
        }
    }
    Ok(())
}

#[test]
#[ignore = "Requires GATEKIT_BG3_DATA pointing to the verified stock Data directory"]
fn volo_scene_roles() -> io::Result<()> {
    let data = input("GATEKIT_BG3_DATA")?;
    volo(&data)?;
    let mut archive = Archive::open(&data.join("Gustav.pak"))?;
    let globals = lsf::decode(&archive.read(GLOBAL_BANK)?)?;
    let path = "Public/Shared/Voice/SpeakerGroups.lsf";
    let mut shared = Archive::open(&data.join("Shared.pak"))?;
    let raw = shared.read_bounded(path, 2 << 20)?;
    let hash = digest(&raw);
    require(
        hash == "2269b9273f0b1ff219adfa3468e0dcfc308a5ad660a6b536f8d4487e6f911f9c",
        "Unexpected speaker groups",
    )?;
    check_overrides(&data, &Fields::from([(path.into(), hash)]))?;
    let groups = lsf::decode(&raw)?;
    let group = one(&groups, "SpeakerGroup", "UUID", PARTNER)?;
    require(
        need(group, "Name")? == "GROUP_Players",
        "Wrong partner group",
    )?;
    println!("partner={} group={PARTNER}", need(group, "Name")?);
    let path = data.join("Mods/GustavX/Story/RawFiles/story_header.div");
    let source = std::fs::read(path)?;
    require(
        digest(&source) == "2b7f295e621a093d4b55e02a868f3599be1b781710193d970a46d6650dfd7976",
        "Unexpected story header",
    )?;
    let header = std::str::from_utf8(&source).map_err(io::Error::other)?;
    let goal = "Mods/Gustav/Story/RawFiles/Goals/Start.txt";
    let example = archive.read_bounded(goal, 1 << 20)?;
    let hash = digest(&example);
    require(
        hash == "c723639018c5ae4cc1e7e48baf3f631eca100bf2ceadc846b91cb32568c3cc3d"
            && std::str::from_utf8(&example)
                .map_err(io::Error::other)?
                .lines()
                .nth(23)
                .is_some_and(|line| {
                    line.starts_with("SetFlag(")
                        && line.ends_with(&format!(", {}, 0, 1);", crate::volo::GLOBAL))
                }),
        "Unexpected global SetFlag example",
    )?;
    check_overrides(&data, &Fields::from([(goal.into(), hash)]))?;
    for (name, ordinal, tags) in DIALOG_READS
        .into_iter()
        .chain([REQUEST])
        .chain(PREPARATION)
        .chain([
            ("DialogActorJoined", 497, &[11, 1, 5, 1][..]),
            ("DialogActorLeft", 499, &[11, 1, 5, 1][..]),
        ])
    {
        let (kind, code) = match ordinal {
            497 | 499 | 501 => ("event", 3),
            482 => ("call", 1),
            _ => ("query", 2),
        };
        let prefix = format!("{kind} {name}(");
        let mut lines = header.lines().filter(|l| l.starts_with(&prefix));
        let line = lines
            .next()
            .ok_or_else(|| io::Error::other("Missing declaration"))?;
        match ordinal {
            497 => require(
                line.contains("(INTEGER)_SpeakerIndex)"),
                "Unexpected join signature",
            )?,
            499 => require(
                line.contains("(INTEGER)_InstanceEnded)"),
                "Unexpected exit signature",
            )?,
            482 => require(
                line.contains("(INTEGER)_DialogInstance, (INTEGER)_SendFlagSetEventIfChanged)"),
                "Unexpected SetFlag signature",
            )?,
            _ => (),
        }
        require(
            lines.next().is_none() && line.ends_with(&format!("({code},0,{ordinal},1)")),
            "Unexpected or ambiguous stock operation",
        )?;
        let types = line
            .split_once(") (")
            .ok_or_else(|| io::Error::other("Invalid story declaration"))?
            .0;
        let args: Vec<_> = types[prefix.len()..].split(',').map(str::trim).collect();
        require(
            args.len() == tags.len()
                && args.iter().zip(tags).all(|(arg, tag)| {
                    let ty = match tag {
                        1 => "(INTEGER)",
                        4 => "(STRING)",
                        16 => "(FLAG)",
                        5 => "(GUIDSTRING)",
                        6 => "(CHARACTER)",
                        11 => "(DIALOGRESOURCE)",
                        _ => return false,
                    };
                    arg.contains(ty)
                }),
            "Stock argument types changed",
        )?;
        println!("stock {kind} {name} ordinal={ordinal} tags={tags:?}");
    }
    read_scene(
        &mut archive,
        &globals,
        "GustavDev",
        "CAMP_Volo",
        "bd2b731b-c5d5-ab35-61c2-8ef9035b382b",
        58,
    )?;
    read_scene(
        &mut archive,
        &globals,
        "Gustav",
        "CAMP_VoloOperation",
        "35fb951b-19d2-f498-0880-3258cd310e90",
        72,
    )
}

#[test]
#[ignore = "Requires two independently hashed offline save copies"]
fn same_camp_state() -> io::Result<()> {
    let mut rows = Vec::new();
    for source in ["GATEKIT_CAMP_A", "GATEKIT_CAMP_B"] {
        let path = input(source)?;
        let want = env::var(format!("{source}_SHA256")).map_err(io::Error::other)?;
        require(
            gatekit_game::digest(&path)?.eq_ignore_ascii_case(&want),
            "Unexpected camp input",
        )?;
        let mut archive = Archive::open(&path)?;
        let mut fields = Fields::new();
        for name in [
            "meta.lsf",
            "SaveInfo.json",
            "Globals.lsf",
            "StorySave.bin",
            "LevelCache/WLD_Main_A.lsf",
        ] {
            let raw = archive.read_bounded(name, 64 << 20)?;
            fields.insert(name.to_owned(), digest(&raw));
            if name == "meta.lsf" {
                let tree = lsf::decode(&raw)?;
                let node = tree
                    .iter()
                    .find(|n| n.name == "MetaData" && n.attrs.contains_key("GameID"))
                    .ok_or_else(|| io::Error::other("Missing save identity"))?;
                for key in ["GameID", "GameSessionID", "TimeStamp", "Level"] {
                    fields.insert(key.to_owned(), digest(need(&node.attrs, key)?.as_bytes()));
                }
                require(
                    need(&node.attrs, "Level")? == "WLD_Main_A",
                    "Unexpected camp level",
                )?;
            }
        }
        require(
            gatekit_game::digest(&path)?.eq_ignore_ascii_case(&want),
            "Camp input changed",
        )?;
        println!("{source} sha256={want}");
        rows.push(fields);
    }
    for (key, hash) in &rows[0] {
        println!("{key} equal={}", rows[1].get(key) == Some(hash));
        if key != "meta.lsf" {
            require(rows[1].get(key) == Some(hash), "Distinct gameplay states")?;
        }
    }
    Ok(())
}
