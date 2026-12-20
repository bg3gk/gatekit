//! Cross-check original campaign triggers, registration and story rules.
//! Report the references needed for a normal playthrough on a test copy.
use super::{Archive, Fields, Path, Value, digest, io, json, lsf, need, require};
const LOWER: &str = "Mods/Gustav/Levels/TUT_Avernus_C/Triggers/_merged.lsf";
use crate::staging::GUIDE_ENTRY as OUTER;
const INNER: &str = "4a295043-24aa-40dd-8be5-f9ac13765782";
const MEETING: &str = "77547ae6-d1b6-886f-b3f4-22fcb582e344";
const FOLLOWER: &str = "6625adc5-8c6d-448f-8963-26dcf458e6ae";
const TRANSPONDER: &str = "d1cac06a-9fa7-237d-1f25-5e9de38ecd2c";

fn vector(s: &str) -> io::Result<[f32; 3]> {
    let mut values = s.split_ascii_whitespace();
    let mut xyz = [0.0; 3];
    for value in &mut xyz {
        *value = values
            .next()
            .and_then(|s| s.parse::<f32>().ok())
            .filter(|n| n.is_finite())
            .ok_or_else(|| io::Error::other("Invalid trigger coordinate"))?;
    }
    require(values.next().is_none(), "Too many coordinates")?;
    Ok(xyz)
}

fn location(nodes: &[lsf::Node], id: &str, name: &str) -> io::Result<Value> {
    let mut matches = nodes
        .iter()
        .enumerate()
        .filter(|(_, n)| n.name == "GameObjects" && n.attrs.get("MapKey").is_some_and(|k| k == id));
    let (index, n) = matches
        .next()
        .ok_or_else(|| io::Error::other("Missing trigger"))?;
    require(
        matches.next().is_none()
            && need(&n.attrs, "Type")? == "trigger"
            && need(&n.attrs, "Name")? == name
            && need(&n.attrs, "LevelName")? == "TUT_Avernus_C",
        "Wrong trigger identity",
    )?;
    let mut children = nodes
        .iter()
        .filter(|n| n.parent == Some(index) && n.name == "Transform");
    let transform = children
        .next()
        .ok_or_else(|| io::Error::other("Missing transform"))?;
    let extents = vector(need(&n.attrs, "Extents")?)?;
    require(
        children.next().is_none() && extents.iter().all(|v| *v > 0.0),
        "Ambiguous trigger volume",
    )?;
    Ok(
        json!({"id":id,"name":name,"position":vector(need(&transform.attrs,"Position")?)?,"extents":extents}),
    )
}

fn check_goal(
    a: &mut Archive,
    hashes: &mut Fields,
    module: &str,
    name: &str,
    expected: &str,
    checks: &[(usize, &str)],
) -> io::Result<()> {
    let path = format!("Mods/{module}/Story/RawFiles/Goals/{name}.txt");
    let raw = a.read(&path)?;
    let hash = digest(&raw);
    require(hash == expected, "Unexpected campaign goal")?;
    let text = std::str::from_utf8(&raw).map_err(io::Error::other)?;
    for &(n, needle) in checks {
        require(
            text.lines().nth(n - 1).is_some_and(|s| s.contains(needle)),
            &format!("Wrong rule in {name} at line {n}"),
        )?;
    }
    hashes.insert(path, hash);
    Ok(())
}

pub fn read(data: &Path) -> io::Result<()> {
    let images = super::images(data)?;
    let mut a = Archive::open(&data.join("Gustav.pak"))?;
    let mut hashes = Fields::new();
    let raw = a.read(LOWER)?;
    let hash = digest(&raw);
    require(
        hash == "835923e7ea771b5aae15089f22fabd448a0cf327052cb69a7c7f3511b023c560",
        "Unexpected trigger set",
    )?;
    hashes.insert(LOWER.into(), hash);
    let triggers = lsf::decode(&raw)?;
    let guide = location(&triggers, OUTER, "S_TUT_LowerDeck_GuideDialogTrigger")?;
    let listeners = location(&triggers, INNER, "S_TUT_LowerDeck_GuideInnerTrigger")?;
    check_goal(
        &mut a,
        &mut hashes,
        "Gustav",
        "TUT_LowerDeck",
        "c09b23e180b1810b750aafc1462eed22a311187fe2303d9fdaf8f5a976ca4c67",
        &[
            (41, OUTER),
            (43, "NOT DB_TUT_LowerDeck_GuideRecruitmentGoingOn"),
            (47, "QRY_OnlyOnce"),
            (49, "PROC_SetOnStage"),
            (51, OUTER),
            (52, "FindDialogueSpeaker"),
            (72, INNER),
            (79, "PROC_DialogAddListeningActor"),
            (183, "QRY_OnlyOnce"),
            (185, "QRY_StartDialog("),
            (185, MEETING),
            (185, "_Guide, _Player"),
            (254, MEETING),
            (260, FOLLOWER),
            (263, "PROC_CheckPartyFull()"),
            (264, "PROC_GLO_PartyMembers_Add(_Guide"),
        ],
    )?;
    check_goal(
        &mut a,
        &mut hashes,
        "Gustav",
        "TUT_Helm",
        "b7110a5e9732fef5d1251b65466a3176828cf54372e056938821406f8b559fb9",
        &[
            (1252, TRANSPONDER),
            (1257, TRANSPONDER),
            (1259, "DialogSetTeleportPartyToLevelOnEnded"),
            (1259, "WLD_Main_A"),
        ],
    )?;
    check_goal(
        &mut a,
        &mut hashes,
        "Gustav",
        "Act1_GOB_VoloBallad",
        crate::scene::VOLO_BALLAD_SHA256,
        &[
            (450, "VoloFled"),
            (455, "MoveVoloToCamp(CAMP_VoloOperation"),
            (797, "PROC_LongRest()"),
            (799, "DB_GOB_VoloBallad_VoloEscape"),
            (802, "MoveVoloToCamp(CAMP_VoloOperation"),
            (812, "MoveVoloToCamp"),
            (814, "GOB_VoloBallad_State_VoloEscaped"),
        ],
    )?;
    check_goal(
        &mut a,
        &mut hashes,
        "Gustav",
        "Act1_CAMP_VoloOperation",
        crate::scene::CAMP_OPERATION_SHA256,
        &[
            (14, "DialogEnded"),
            (18, "LobotomyPatient"),
            (20, "ERSATZEYE"),
            (37, "PROC_LongRest()"),
            (39, "Researching"),
            (41, "NOT DB_GlobalFlag"),
            (43, "Researched"),
            (48, "CAMP_VOLO_NEEDLE"),
        ],
    )?;
    check_goal(
        &mut Archive::open(&data.join("Shared.pak"))?,
        &mut hashes,
        "Shared",
        "_Global_RunUpAndChat",
        "1dbf9761c1255969c735e4b5b337745f143299a0349ec8525d39363ac3b8377b",
        &[
            (35, "PROC_CharacterMoveToAndTalk"),
            (37, "CharacterMoveToAndTalk("),
            (38, "DB_CharacterMoveToAndTalk_Info"),
            (39, "CheckForFallBackCharacters"),
            (112, "CharacterMoveToAndTalkRequestDialog("),
            (114, "DB_CharacterMoveToAndTalk_Info("),
            (116, "QRY_StartDialog(_Dialog, _Character, _Target)"),
        ],
    )?;
    super::scene::check_overrides(data, &hashes)?;
    println!(
        "{}",
        serde_json::to_string_pretty(&json!({"images":images,"sha256":hashes,
        "tutorial":{"level":"TUT_Avernus_C","guide_entry":guide,"extra_listeners":listeners,
        "dialog":MEETING,"follower_flag":FOLLOWER,"transponder":TRANSPONDER,"destination":"WLD_Main_A"},
        "scope":"Stock triggers and story branches. Coordinates describe trigger transforms, not walkable destinations. No live state."}))?
    );
    Ok(())
}

#[test]
fn transforms_reject_incomplete_nonfinite_or_extra_coordinates() {
    assert_eq!(vector("-1 2 3").unwrap(), [-1.0, 2.0, 3.0]);
    for bad in ["1 2", "1 2 NaN", "1 2 3 4", "0 inf 1"] {
        assert!(vector(bad).is_err());
    }
}
