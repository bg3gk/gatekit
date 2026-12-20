//! Read-only prerequisites for the two camp dialogs. Only the separate
//! arrival build can move the confirmed speaker into the loaded region.
use super::*;
use crate::{
    actors::{GLOBALS, VOLO},
    observations::{
        CONDITIONS, DISTANCE, FLAG_NAME, GET_FLAG, RESERVED, SET_FLAG, STAGE, STOP, TO_ACTOR,
    },
    volo::{GLOBAL, RESEARCH},
};
use gatekit_sdk as sdk;
use std::hash::BuildHasher;
#[cfg(feature = "volo-arrival")]
pub(crate) mod arrival;
#[cfg(any(feature = "volo-interaction", feature = "camp-check"))]
pub(in crate::queries) mod resources;

pub(crate) fn lifecycle(probe: &Probe, event: &sdk::Event) {
    if event.kind != sdk::WORLD_ENTER {
        return;
    }
    let current = probe.client.read(sdk::CAMPAIGN, "", 0);
    #[cfg(not(feature = "camp-check"))]
    let matched = event.value == 1
        && serde_json::from_slice::<Value>(inventory::EXPERIMENT).is_ok_and(|f| {
            f["campaign"]
                .as_str()
                .is_some_and(|id| current.as_deref() == Some(id.as_bytes()))
        });
    #[cfg(not(feature = "camp-check"))]
    let world = json!({"world":event.generation,"campaign_matched":matched});
    #[cfg(feature = "camp-check")]
    let world = {
        use sha2::{Digest, Sha256};
        let hash = current.map(|v| format!("{:x}", Sha256::digest(v)));
        json!({"world":event.generation,"local":event.value==1,"campaign_sha256":hash})
    };
    if let Ok(mut state) = probe.state.lock() {
        probe.enqueue(
            &mut state,
            crate::EVENT,
            probe.generation.load(Ordering::Acquire),
            json!({"volo_world":world}),
        );
    }
}

fn point(value: &Value) -> Result<[f32; 3]> {
    let xyz = serde_json::from_value::<[f32; 3]>(value.clone())
        .map_err(|_| "invalid Volo coordinates")?;
    if !xyz.into_iter().all(f32::is_finite) {
        return Err("nonfinite Volo coordinates");
    }
    Ok(xyz)
}

fn preflight(report: &Value, generation: u64) -> Result<()> {
    let expected: Value = serde_json::from_str(include_str!("../../fixtures/volo.json"))
        .map_err(|_| "invalid Volo fixture")?;
    let scene = &report["dialogue"];
    let stage = &report["staging"];
    let speaker = &scene["actors"][0];
    if !(1..=2).contains(&generation)
        || scene["generation"] != generation
        || scene["completed"] != true
        || stage["completed"] != true
        || stage["generation"] != generation
        || stage["IsControlled"] != 1
        || stage["anchor"] != report["GetHostCharacter"]
        || point(&report["GetPosition"])? != point(&expected["host_origin"])?
        || point(&stage["valid"])? != point(&expected["candidate"])?
        || ["query", "definition", "adapter"]
            .iter()
            .any(|name| scene["story"][name]["shape_match"] != true)
    {
        return Err("unverified hero, position or story query");
    }
    if speaker["global"] != VOLO
        || speaker["GetTemplate"] != GLOBALS[0].2
        || !speaker["error"].is_null()
        || speaker["GetRegion"] != expected["region"]
        || speaker["GetRegion"] == report["GetRegion"]
        || point(&speaker["GetPosition"])? != point(&expected["origin"])?
        || speaker["Exists"] != 1
        || speaker["IsCharacter"] != 1
        || speaker["IsPlayer"] != 0
        || speaker["IsOnStage"] != 1
        || speaker["IsInCombat"] != 0
    {
        return Err("Volo not on the expected stage");
    }
    Ok(())
}

fn conditions(
    hero: bool,
    row: &mut Value,
    mut observe: impl FnMut(crate::observations::Signature) -> Result<i32>,
) -> Result<bool> {
    let mut ready = true;
    for op in CONDITIONS.into_iter().chain([RESERVED]) {
        // The force-turn-based query explicitly takes a player character.
        if !hero && op.name() == "IsInForceTurnBasedMode" {
            continue;
        }
        let flag = observe(op)?;
        if !matches!(flag, 0 | 1) {
            return Err("unexpected speaker condition");
        }
        row[op.name()] = json!(flag);
        ready &= flag == i32::from(op.name() == "CanMove");
    }
    Ok(ready)
}

pub(super) fn sample(
    probe: &Probe,
    before: Scope,
    methods: &Methods,
    current: impl Fn() -> Result<()>,
    hero: &CStr,
    report: &Value,
    out: &mut Value,
) -> Result<bool> {
    let generation = out["generation"]
        .as_u64()
        .ok_or("missing Volo generation")?;
    current()?;
    let verified = probe
        .state
        .lock()
        .map_err(|_| "invalid story mappings")?
        .active
        .as_ref()
        .is_some_and(|a| {
            a.current(generation, probe.owners.hash_one(before.owner))
                && a.thread == thread()
                && a.table.complete()
        });
    if !verified {
        return Err("incomplete Volo mapping");
    }
    let config: Value =
        serde_json::from_slice(inventory::EXPERIMENT).map_err(|_| "invalid inventory fixture")?;
    if cfg!(feature = "camp-check") {
        #[cfg(feature = "camp-check")]
        check_camp(report, generation)?;
    } else {
        inventory::baseline(&config, report, |_| false)?;
        preflight(report, generation)?;
    }
    let rows = [
        TO_ACTOR, STAGE, GET_FLAG, FLAG_NAME, SET_FLAG, STOP, RESERVED, DISTANCE,
    ]
    .into_iter();
    #[cfg(any(feature = "volo-interaction", feature = "camp-check"))]
    let rows = rows.chain(crate::observations::interaction::READS);
    for signature in rows {
        out["step"] = json!(signature.name());
        current()?;
        out["rows"][signature.name()] = target(probe, before, signature)?;
    }
    let available = speakers(methods, &current, hero, out)?;
    #[cfg(feature = "camp-check")]
    {
        out["dialogs"] = resources::sample(methods, hero, |op| {
            current()?;
            target(probe, before, op).map(drop)
        })?;
        let speaker = &report["dialogue"]["actors"][0];
        out["speaker"]["GetHasOsirisDialog"] = speaker["GetHasOsirisDialog"].clone();
        out["speaker"]["position"] = speaker["GetPosition"].clone();
        out["hero"]["position"] = report["GetPosition"].clone();
        current()?;
        let has = Arguments::new(methods).read(Read::HasDialog, &[hero])?[1].value as i32;
        if !matches!(has, 0 | 1) {
            return Err("invalid hero registration");
        }
        out["hero"]["GetHasOsirisDialog"] = json!(has);
        out["items"] = report["inventory"]["items"].clone();
    }
    current()?;
    Ok(available)
}

#[cfg(feature = "camp-check")]
fn check_camp(report: &Value, generation: u64) -> Result<()> {
    let scene = &report["dialogue"];
    let actor = &scene["actors"][0];
    if !(1..=2).contains(&generation)
        || report["GetUserCount"] != 1
        || report["IsPlayer"] != 1
        || report["GetHostCharacter"] != crate::camp::HERO
        || report["GetRegion"] != crate::camp::REGION
        || report["staging"]["IsControlled"] != 1
        || report["staging"]["generation"] != generation
        || scene["completed"] != true
        || scene["generation"] != generation
        || actor["global"] != VOLO
        || actor["IsPlayer"] != 0
        || actor["GetRegion"] != crate::camp::REGION
        || actor["GetTemplate"] != GLOBALS[0].2
        || actor["IsOnStage"] != 1
        || !actor["error"].is_null()
    {
        return Err("missing Wilderness actors, control or region");
    }
    point(&actor["GetPosition"])?;
    point(&report["GetPosition"])?;
    Ok(())
}

fn speakers(
    methods: &Methods,
    current: impl Fn() -> Result<()>,
    hero: &CStr,
    out: &mut Value,
) -> Result<bool> {
    speaker_state(methods, current, hero, out, [0, 0])
}

fn speaker_state(
    methods: &Methods,
    current: impl Fn() -> Result<()>,
    hero: &CStr,
    out: &mut Value,
    values: [i32; 2],
) -> Result<bool> {
    use Input::Text;
    let mut checked = true;
    let volo = CString::new(VOLO).map_err(|_| "invalid Volo reference")?;
    for (key, actor) in [("hero", hero), ("speaker", volo.as_c_str())] {
        let mut row = json!({"actor":guid(actor)?});
        for read in [Read::Template, Read::OnStage, Read::InCombat] {
            out["step"] = json!(read.name());
            current()?;
            let mut args = Arguments::new(methods);
            let val = args.read(read, &[actor])?[1];
            if read == Read::Template {
                row[read.name()] = json!(guid(&text(&val)?)?);
                if key == "speaker" && row[read.name()] != GLOBALS[0].2 {
                    return Err("changed Volo template");
                }
            } else {
                row[read.name()] = json!(val.value as i32);
                if val.value as i32 != i32::from(read == Read::OnStage) {
                    return Err("unavailable speaker");
                }
            }
        }
        checked &= conditions(key == "hero", &mut row, |op| {
            current()?;
            out["step"] = json!(op.name());
            Ok(Arguments::new(methods).invoke(
                methods.query,
                op.handle(),
                op.types(),
                &[Text(actor)],
            )?[1]
                .value as i32)
        })?;
        out[key] = row;
    }
    checked &= flags_match(methods, &current, hero, out, values)?;
    Ok(checked)
}

fn flags_match(
    methods: &Methods,
    current: impl Fn() -> Result<()>,
    _hero: &CStr,
    out: &mut Value,
    values: [i32; 2],
) -> Result<bool> {
    use Input::Text;
    let mut checked = true;
    let null = CString::new(GLOBAL).map_err(|_| "invalid global flag object")?;
    let flags = RESEARCH
        .into_iter()
        .zip(values)
        .map(|(key, v)| (key, Some(v), null.as_c_str(), GLOBAL));
    #[cfg(feature = "camp-check")]
    let flags = flags.chain(
        crate::camp::LOCATIONS
            .into_iter()
            .map(|key| (key, None, null.as_c_str(), GLOBAL)),
    );
    #[cfg(feature = "volo-rehearsal")]
    let flags = flags.chain([(crate::conversation::START, Some(0), _hero, guid(_hero)?)]);
    for ((expected, id), want, actor, object) in flags {
        current()?;
        let key = CString::new(id).map_err(|_| "invalid flag reference")?;
        let mut args = Arguments::new(methods);
        out["step"] = json!(FLAG_NAME.name());
        let name = text(
            &args.invoke(
                methods.query,
                FLAG_NAME.handle(),
                FLAG_NAME.types(),
                &[Text(&key)],
            )?[1],
        )?;
        let name = name.to_str().map_err(|_| "invalid flag name")?;
        out["flags"][expected] = json!({"id":id,"name":name,"object":object});
        if name != expected {
            return Err("wrong research flag name");
        }
        current()?;
        out["step"] = json!(GET_FLAG.name());
        let value = Arguments::new(methods).invoke(
            methods.query,
            GET_FLAG.handle(),
            GET_FLAG.types(),
            &[Text(&key), Text(actor)],
        )?[2]
            .value as i32;
        if !matches!(value, 0 | 1) {
            return Err("unexpected research flag value");
        }
        out["flags"][expected]["value"] = json!(value);
        if let Some(want) = want {
            checked &= value == want;
        }
    }
    current()?;
    Ok(checked)
}

#[test]
fn changed_scene_or_reused_generation_does_not_reach_the_speaker_checks() {
    let c: Value = serde_json::from_str(include_str!("../../fixtures/volo.json")).unwrap();
    let scene = json!({"GetHostCharacter":"hero","GetRegion":"Basic_Level_A","GetPosition":c["host_origin"],
        "staging":{"completed":true,"generation":1,"anchor":"hero","valid":c["candidate"],"IsControlled":1},
        "dialogue":{"generation":1,"completed":true,
            "story":{"query":{"shape_match":true},"definition":{"shape_match":true},"adapter":{"shape_match":true}},
            "actors":[{"global":VOLO,"GetTemplate":GLOBALS[0].2,"GetRegion":c["region"],"GetPosition":c["origin"],
                "Exists":1,"IsCharacter":1,"IsPlayer":0,"IsOnStage":1,"IsInCombat":0}]}});
    preflight(&scene, 1).unwrap();
    assert!(preflight(&scene, 2).is_err());
    for field in [
        "GetRegion",
        "GetTemplate",
        "global",
        "IsOnStage",
        "IsInCombat",
        "GetPosition",
    ] {
        let mut mismatch = scene.clone();
        mismatch["dialogue"]["actors"][0][field] = Value::Null;
        assert!(preflight(&mismatch, 1).is_err());
    }
}

#[test]
fn the_distinct_speaker_never_receives_a_player_only_query() {
    let available = |op: crate::observations::Signature| Ok(i32::from(op.name() == "CanMove"));
    let mut speaker = json!({});
    assert!(conditions(false, &mut speaker, available).unwrap());
    assert!(speaker["IsInForceTurnBasedMode"].is_null());
    let mut host = json!({});
    assert!(conditions(true, &mut host, available).unwrap());
    assert_eq!(host["IsInForceTurnBasedMode"], 0);
    for key in [
        "IsSpeakerReserved",
        "IsDialogueBlocked",
        "CanMove",
        "IsDead",
    ] {
        assert!(
            !conditions(true, &mut host, |op| if op.name() == key {
                Ok(1 - available(op)?)
            } else {
                available(op)
            })
            .unwrap()
        );
    }
    assert!(conditions(true, &mut host, |_| Ok(2)).is_err());
}
