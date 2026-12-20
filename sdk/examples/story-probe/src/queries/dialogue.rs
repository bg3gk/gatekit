//! Story observations. Only the explicit volo-dialog gate can request
//! either of the two fixed story resources through the story submodule.
use super::*;
use std::hash::BuildHasher;
pub(super) mod story;

#[cfg(any(feature = "guide-entry", feature = "volo-interaction"))]
pub(super) fn event_values(
    signature: crate::observations::Signature,
    mut args: usize,
) -> Result<[Node; 4]> {
    let mut values = [Node::default(); 4];
    if signature.types().len() > values.len() {
        return Err("unexpected scene event arity");
    }
    for (node, &tag) in values.iter_mut().zip(signature.types()) {
        let raw = Local
            .read::<24>(args)
            .filter(|_| args.is_multiple_of(8))
            .ok_or("invalid event arguments")?;
        if raw[16..19] != [tag, 0, u8::from(tag != 1)] {
            return Err("unexpected scene event layout");
        }
        args = usize::from_le_bytes(raw[..8].try_into().unwrap());
        node.value = u64::from_le_bytes(raw[8..16].try_into().unwrap());
    }
    if args != 0 {
        return Err("unexpected scene event arity");
    }
    Ok(values)
}

#[cfg(any(feature = "guide-entry", feature = "volo-interaction"))]
pub(super) fn dialog_event(
    signature: crate::observations::Signature,
    args: usize,
) -> Result<Value> {
    let values = event_values(signature, args)?;
    let id = |i: usize| guid(&text(&values[i])?).map(str::to_owned);
    #[cfg(feature = "volo-interaction")]
    if signature.handle() == crate::observations::interaction::REQUEST.handle() {
        return Ok(json!({"event":signature.name(),"target":id(0)?,"player":id(1)?}));
    }
    let mut row =
        json!({"event":signature.name(),"dialog":id(0)?,"instance":values[1].value as i32});
    if signature.types().len() == 4 {
        row["actor"] = json!(id(2)?);
        let fourth = values[3].value as i32;
        if signature.handle() == crate::observations::DIALOG_JOINED.handle() {
            row["speaker"] = json!(fourth);
        } else {
            #[cfg(feature = "volo-interaction")]
            if signature.handle() == crate::observations::DIALOG_LEFT.handle()
                && matches!(fourth, 0 | 1)
            {
                row["instance_ended"] = json!(fourth);
                return Ok(row);
            }
            return Err("unrecognized dialog actor event or end marker");
        }
    }
    Ok(row)
}

pub(super) fn eligible(generation: u64, report: &Value) -> bool {
    generation != 0
        && (report["GetRegion"] == "TUT_Avernus_C"
            || (generation == 1 || cfg!(feature = "volo-check") && generation == 2)
                && report["inventory"]["completed"] == true)
}

#[test]
fn tutorial_follows_gameplay_across_menu_and_reload_without_extending_basic() {
    let tutorial = json!({"GetRegion":"TUT_Avernus_C","inventory":{"completed":false}});
    let basic = json!({"GetRegion":"Basic_Level_A","inventory":{"completed":true}});
    assert!(!eligible(0, &tutorial));
    assert!(eligible(1, &basic));
    for n in [2, 3, 4] {
        assert!(eligible(n, &tutorial));
        assert_eq!(eligible(n, &basic), n == 2 && cfg!(feature = "volo-check"));
    }
}

pub(super) fn sample(
    probe: &Probe,
    scope: Scope,
    generation: u64,
    methods: &Methods,
    current: impl Fn() -> Result<()>,
) -> Value {
    let mut out = json!({"completed":false,"actors":[],"generation":generation});
    let attempt = (|| {
        let mapped = probe
            .state
            .lock()
            .map_err(|_| "unavailable story mappings")?
            .active
            .as_ref()
            .is_some_and(|active| {
                active.current(generation, probe.owners.hash_one(scope.owner))
                    && active.thread == thread()
                    && active.table.dialogue()
            });
        current()?;
        out["story"] = story::snapshot(&Local, probe.session.osiris);
        current()?;
        if !mapped {
            return Err("unverified actor signatures");
        }
        for (name, id, template) in crate::actors::GLOBALS {
            let key = CString::new(id).map_err(|_| "invalid actor key")?;
            let mut actor = json!({"name":name,"global":id,"expected_template":template});
            if let Err(e) = inspect_actor(&mut actor, template, |op| {
                current()?;
                let mut args = Arguments::new(methods);
                let result = args.read(op, &[&key])?;
                current()?;
                match op {
                    Read::Template => Ok(json!(guid(&text(&result[1])?)?)),
                    Read::Region => {
                        let region = text(&result[1])?;
                        Ok(json!(region.to_str().map_err(|_| "invalid region")?))
                    }
                    Read::Position => {
                        let xyz: [f32; 3] =
                            std::array::from_fn(|i| f32::from_bits(result[i + 1].value as u32));
                        if !xyz.iter().all(|n| n.is_finite()) {
                            return Err("invalid actor position");
                        }
                        Ok(json!(xyz))
                    }
                    _ => match result[1].value as i32 {
                        flag @ 0..=1 => Ok(json!(flag)),
                        _ => Err("invalid actor flag"),
                    },
                }
            }) {
                actor["error"] = json!(e);
            }
            out["actors"].as_array_mut().unwrap().push(actor);
            current()?;
        }
        Ok(())
    })();
    match attempt {
        Ok(()) => out["completed"] = json!(true),
        Err(e) => out["error"] = json!(e),
    }
    out
}

fn inspect_actor(
    actor: &mut Value,
    template: &str,
    mut read: impl FnMut(Read) -> Result<Value>,
) -> Result<()> {
    for op in [
        Read::Exists,
        Read::Character,
        Read::Template,
        Read::OnStage,
        Read::Player,
        Read::HasDialog,
        Read::InCombat,
        Read::Region,
        Read::Position,
    ] {
        actor["step"] = json!(op.name());
        let value = read(op)?;
        actor[op.name()] = value.clone();
        match op {
            Read::Exists if value == 0 => break,
            Read::Character if value != 1 => return Err("global is not a character"),
            Read::Template if value != template => return Err("other actor template"),
            Read::OnStage if value != 1 => break,
            _ => (),
        }
    }
    Ok(())
}

#[test]
fn actor_queries_stop_at_absent_replaced_or_offstage_character() {
    for (stop, last) in [
        (Read::Exists, 1),
        (Read::Character, 2),
        (Read::Template, 3),
        (Read::OnStage, 4),
        (Read::Position, 9),
    ] {
        let mut calls = vec![];
        let mut actor = json!({});
        let sample = inspect_actor(&mut actor, "original", |op| {
            calls.push(op);
            Ok(if op == stop {
                json!(0)
            } else if op == Read::Template {
                json!("original")
            } else {
                json!(1)
            })
        });
        assert_eq!(
            sample.is_err(),
            matches!(stop, Read::Character | Read::Template)
        );
        assert_eq!(calls.last(), Some(&stop));
        assert_eq!(calls.len(), last);
    }
    let mut actor = json!({});
    assert_eq!(
        inspect_actor(&mut actor, "original", |_| Err("stale")),
        Err("stale")
    );
    assert_eq!(actor["step"], "Exists");
}
