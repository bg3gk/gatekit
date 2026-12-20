//! Distinguish a dialog resource from a story rule assigning it to a speaker.
use super::*;

const GOALS: [(&str, &str, &str); 4] = [
    (
        "Gustav",
        "Act1_CAMP_VoloOperation",
        crate::scene::CAMP_OPERATION_SHA256,
    ),
    (
        "Gustav",
        "Act1_DEN_VoloTravel",
        crate::scene::GROVE_TRAVEL_SHA256,
    ),
    (
        "Gustav",
        "Act1_GOB_VoloBallad",
        crate::scene::VOLO_BALLAD_SHA256,
    ),
    (
        "GustavDev",
        "Act3b_LOW_VoloFate",
        "0928bd3ad75901050e3c0c2ac57ec104815f37d0fae27de943310632e67b1ce7",
    ),
];

fn reference(line: &str) -> Option<(&str, &'static str, bool)> {
    let code = line.split("//").next()?.trim_start();
    let (rule, args) = code.split_once('(')?;
    let target = [ORDINARY, SURGERY]
        .into_iter()
        .find(|id| args.contains(id))?;
    Some((rule, target, args.contains(VOLO)))
}

fn selection(data: &Path) -> io::Result<Fields> {
    let mut archive = Archive::open(&data.join("Shared.pak"))?;
    let mut hashes = Fields::new();
    for (name, expected, rules) in [
        (
            "QRY_Characters",
            "3fac83e3cd55eed0f739145513be5815a36f6a50cccb7549b3433b177fc31342",
            &[
                (501, "GetHasOsirisDialog("),
                (508, "DB_QRYRTN_GetHasDialogAny(0)"),
                (510, "GetHasDefaultDialog(_NPC,1)"),
            ][..],
        ),
        (
            "__PROC",
            "fb7d32feecf59fb01a3f2660ed5cd5399b1db88ee8941a21b3e8656639bf97d4",
            &[
                (671, "GetDefaultDialog((CHARACTER)_Npc,_Dialog)"),
                (673, "DB_SelectedDialog(_Dialog, _Npc, _Player)"),
            ][..],
        ),
        (
            "_CRIME_CrimeTriggers",
            "9762bb5a8ac06ef6b83896e54cfff735a794ab30df140405469b30bc443d642b",
            &[(5292, "NOT SpeakerGetDialog(_Char,0,_,_)")][..],
        ),
    ] {
        let path = format!("Mods/Shared/Story/RawFiles/Goals/{name}.txt");
        let bytes = archive.read_bounded(&path, 4 << 20)?;
        let hash = digest(&bytes);
        require(hash == expected, "Unexpected dialog selection rules")?;
        let lines = std::str::from_utf8(&bytes).map_err(io::Error::other)?;
        for &(number, prefix) in rules {
            require(
                lines
                    .lines()
                    .nth(number - 1)
                    .is_some_and(|l| l.trim_start().starts_with(prefix)),
                "Dialog selection rule mismatch",
            )?;
        }
        hashes.insert(path, hash);
    }
    check_overrides(data, &hashes)?;
    Ok(hashes)
}

pub(super) fn audit(data: &Path, actor: &Fields, archive: &mut Archive) -> io::Result<Value> {
    let declared: Vec<_> = actor
        .keys()
        .filter(|key| key.to_ascii_lowercase().contains("dialog"))
        .collect();
    let mut hashes = Fields::new();
    let mut calls = Vec::new();
    for (module, goal, expected) in GOALS {
        let path = format!("Mods/{module}/Story/RawFiles/Goals/{goal}.txt");
        let bytes = archive.read_bounded(&path, 2 << 20)?;
        let hash = digest(&bytes);
        require(hash == expected, "Unexpected Volo assignment goal")?;
        hashes.insert(path, hash);
        let text = std::str::from_utf8(&bytes).map_err(io::Error::other)?;
        for (index, line) in text.lines().enumerate() {
            if let Some((rule, resource, speaker)) = reference(line) {
                calls.push(json!({"goal":goal, "line":index+1, "rule":rule,
                    "names_speaker":speaker, "resource":resource}));
            }
        }
    }
    check_overrides(data, &hashes)?;
    require(
        calls.iter().any(|r| {
            r["goal"] == "Act3b_LOW_VoloFate"
                && r["line"] == 551
                && r["rule"] == "DB_Dialogs"
                && r["resource"] == ORDINARY
                && r["names_speaker"] == true
        }) && calls.iter().any(|r| {
            r["goal"] == "Act1_GOB_VoloBallad"
                && r["line"] == 455
                && r["rule"] == "PROC_GOB_VoloBallad_MoveVoloToCamp"
                && r["resource"] == SURGERY
        }),
        "Missing Volo registration or camp procedure reference",
    )?;
    Ok(
        json!({"explicit_global_dialog_fields":declared, "sha256":hashes, "references":calls,
        "selection_sha256":selection(data)?,
        "scope":"Direct mentions in four stock goals and separate stock selection checks. No inferred registration in the loaded world."}),
    )
}

#[test]
fn dialog_events_and_commented_calls_do_not_assign_a_conversation() {
    let assignment = format!("DB_Dialogs({VOLO}, {ORDINARY});");
    assert_eq!(reference(&assignment), Some(("DB_Dialogs", ORDINARY, true)));
    assert_eq!(reference(&format!("// {assignment}")), None);
    assert_eq!(
        reference(&format!("DialogEnded({SURGERY}, _)")),
        Some(("DialogEnded", SURGERY, false))
    );
}
