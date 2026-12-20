//! Evidence needed for each one-shot dialog request. Replayed from the
//! exported journal without using addresses, threads or live story state.
use crate::{
    actors::VOLO,
    dialogs::{ORDINARY, SURGERY},
    volo::RESEARCH,
};
use serde_json::Value;

pub const LIMIT: usize = 32;
pub const START: (&str, &str) = ("GLO_Volo_StartON", "72e7a848-7ca3-e519-db23-4b85170ff5b6");

pub fn sequence(rehearsal: bool) -> &'static [u64] {
    if rehearsal {
        &[4, 5, 6, 10, 7, 8, 9]
    } else {
        &[4, 5, 6, 7, 8, 9]
    }
}

pub fn required(selector: u64, rehearsal: bool) -> [i32; 2] {
    [i32::from(rehearsal && (7..=9).contains(&selector)); 2]
}

#[derive(Default)]
struct Scene {
    instance: Option<i32>,
    started: bool,
    joined: [bool; 2],
    left: [bool; 2],
    ended: bool,
}

type Result<T> = std::result::Result<T, &'static str>;

impl Scene {
    fn accept(&mut self, s: &Value, hero: &Value, rehearsal: bool) -> Result<()> {
        let id = s["instance"]
            .as_i64()
            .and_then(|id| i32::try_from(id).ok())
            .ok_or("unconfirmed dialog instance")?;
        if self.ended || *self.instance.get_or_insert(id) != id || !s["error"].is_null() {
            return Err("changed, ended or unreadable dialog instance");
        }
        match s["event"].as_str() {
            Some("DialogStarted") if !self.started => self.started = true,
            Some("DialogActorJoined" | "DialogActorLeft") => {
                // Only joins carry graph indices. Both actors can leave
                // with the same InstanceEnded value on a normal release.
                let slot = if s["actor"] == VOLO {
                    0
                } else if s["actor"] == *hero {
                    1
                } else {
                    return Err("unexpected dialog actor");
                };
                if s["event"] == "DialogActorJoined"
                    && !self.joined[slot]
                    && s["speaker"] == slot
                    && s["instance_ended"].is_null()
                {
                    self.joined[slot] = true;
                } else if s["event"] == "DialogActorLeft" && self.joined[slot] && !self.left[slot] {
                    if !s["speaker"].is_null()
                        || !matches!(s["instance_ended"].as_i64(), Some(0 | 1))
                    {
                        return Err("missing dialog exit marker");
                    }
                    // Only a normal two-speaker release has been verified
                    // as a boundary for the rehearsal's story changes.
                    if rehearsal
                        && (!self.started || self.joined != [true; 2] || s["instance_ended"] != 1)
                    {
                        return Err("unconfirmed normal dialog exit");
                    }
                    self.left[slot] = true;
                } else {
                    return Err("duplicate or unordered dialog role");
                }
            }
            Some("DialogEnded") if self.started && self.joined == [true; 2] => {
                if rehearsal && self.left != [true; 2] {
                    return Err("missing rehearsal exit evidence");
                }
                self.ended = true;
            }
            _ => return Err("unexpected or incomplete dialog sequence"),
        }
        Ok(())
    }

    fn active(&self) -> bool {
        self.started && self.joined == [true; 2] && self.left == [false; 2] && !self.ended
    }
}

/// Selectors 4 and 7 examine the complete history *before* dispatch.
/// Selector 10 requires the same release as selector 6. It cannot open a dialog.
pub fn verify(selector: u64, row: &Value, signals: &[Value], rehearsal: bool) -> Result<()> {
    let config: Value = serde_json::from_str(include_str!("../fixtures/basic-level.json"))
        .map_err(|_| "invalid Basic Level fixture")?;
    let host = &row["host"];
    let pair = &row["pair"];
    let conditions = &pair["conditions"];
    let dialogs = &row["dialogs"];
    let hero = &config["host"];
    let values = required(selector, rehearsal);
    let selector = if rehearsal && selector == 10 {
        6
    } else {
        selector
    };
    if rehearsal {
        let start = &conditions["flags"][START.0];
        if start["name"] != START.0
            || start["id"] != START.1
            || start["object"] != *hero
            || start["value"] != 0
        {
            return Err("unconfirmed or started surgery on the hero");
        }
    }
    let watching = matches!(selector, 5 | 8);
    if !(3..=9).contains(&selector)
        || signals.len() > LIMIT
        || host["GetRegion"] != config["region"]
        || host["GetHostCharacter"] != *hero
        || host["IsPlayer"] != 1
        || host["GetUserCount"] != 1
        || pair["region"] != config["region"]
        || conditions["hero"]["actor"] != *hero
        || conditions["speaker"]["actor"] != VOLO
        || RESEARCH
            .iter()
            .zip(values)
            .any(|((key, _), v)| conditions["flags"][key]["value"] != v)
        || (!watching && (pair["controlled"] != 1 || pair["near"] != true || pair["ready"] != true))
    {
        return Err("unverified Basic Level participants, flags or control");
    }
    for (key, id) in [("ordinary", ORDINARY), ("operation", SURGERY)] {
        let entry = &dialogs[key];
        let slots = &entry["DialogSpeakerHasLines"];
        if entry["resource"] != id
            || entry["DialogIsAutomated"] != 0
            || slots["1"] != 1
            || slots["2"] != 1
        {
            return Err("unverified stock dialog or roles");
        }
    }
    let mut ordinary = Scene::default();
    let mut operation = Scene::default();
    for event in signals {
        if event["dialog"] == ORDINARY && selector >= 5 && operation.instance.is_none() {
            ordinary.accept(event, hero, rehearsal)?;
        } else if ordinary.ended && event["dialog"] == SURGERY && selector >= 8 {
            operation.accept(event, hero, rehearsal)?;
        } else {
            return Err("foreign or premature dialog event");
        }
    }
    if selector >= 6 && !ordinary.ended || selector == 9 && !operation.ended {
        return Err("unconfirmed end of the requested scene");
    }
    let (scene, resource) = if selector >= 8 {
        (&operation, SURGERY)
    } else {
        (&ordinary, ORDINARY)
    };
    for key in ["hero", "speaker"] {
        let state = &dialogs[key];
        if state["GetHasDefaultDialog"] != 0 || conditions[key]["GetHasOsirisDialog"] != 0 {
            return Err("unexpected stock assignment on Basic Level");
        }
        let active = &state["SpeakerGetDialog"];
        if watching {
            if !scene.active()
                || active["dialog"] != resource
                || active["instance"].as_i64() != scene.instance.map(i64::from)
            {
                return Err("missing live two-speaker confirmation");
            }
        } else if active != "declined" {
            return Err("a speaker still has a dialog");
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn check(selector: u64, row: &Value, events: &[Value]) -> Result<()> {
        verify(selector, row, events, false)
    }

    fn sample() -> Value {
        let c: Value = serde_json::from_str(include_str!("../fixtures/basic-level.json")).unwrap();
        let mut out = json!({"host":{"GetHostCharacter":c["host"],"GetRegion":c["region"],"IsPlayer":1,"GetUserCount":1},
        "pair":{"ready":true,"near":true,"controlled":1,"region":c["region"]}});
        for (key, id) in [("hero", &c["host"]), ("speaker", &json!(VOLO))] {
            out["pair"]["conditions"][key] = json!({"actor":id,"GetHasOsirisDialog":0});
            out["dialogs"][key] = json!({"GetHasDefaultDialog":0,"SpeakerGetDialog":"declined"});
        }
        for (key, _) in RESEARCH {
            out["pair"]["conditions"]["flags"][key]["value"] = json!(0);
        }
        for (key, id) in [("ordinary", ORDINARY), ("operation", SURGERY)] {
            out["dialogs"][key] =
                json!({"resource":id,"DialogIsAutomated":0,"DialogSpeakerHasLines":{"1":1,"2":1}});
        }
        out
    }

    #[test]
    fn two_distinct_roles_and_same_live_instance_are_required_before_release() {
        let before = sample();
        let mut signals = Vec::new();
        for (sel, resource) in [(4, ORDINARY), (7, SURGERY)] {
            check(sel, &before, &signals).unwrap();
            let active = json!({"dialog":resource,"instance":51});
            let mut row = before.clone();
            for key in ["hero", "speaker"] {
                row["dialogs"][key]["SpeakerGetDialog"] = active.clone();
            }
            let signal = |name| json!({"dialog":resource,"instance":51,"event":name});
            let mut joined = signal("DialogActorJoined");
            joined["actor"] = json!(VOLO);
            joined["speaker"] = json!(0);
            signals.push(joined.clone());
            signals.push(signal("DialogStarted"));
            assert!(check(sel + 1, &row, &signals).is_err());
            joined["actor"] = row["host"]["GetHostCharacter"].clone();
            joined["speaker"] = json!(1);
            signals.push(joined);
            check(sel + 1, &row, &signals).unwrap();
            row["dialogs"]["speaker"]["SpeakerGetDialog"]["instance"] = json!(52);
            assert!(check(sel + 1, &row, &signals).is_err());
            assert!(check(sel + 2, &before, &signals).is_err());
            let mut wrong = signals.clone();
            wrong.last_mut().unwrap()["speaker"] = json!(0);
            wrong.push(signal("DialogEnded"));
            assert!(check(sel + 2, &before, &wrong).is_err());
            signals.push(signal("DialogEnded"));
            check(sel + 2, &before, &signals).unwrap();
        }
    }

    fn ordinary_release(hero: &Value) -> Vec<Value> {
        vec![
            json!({"dialog":ORDINARY,"event":"DialogStarted","instance":1}),
            json!({"actor":VOLO,"dialog":ORDINARY,"event":"DialogActorJoined","instance":1,"speaker":0}),
            json!({"actor":hero,"dialog":ORDINARY,"event":"DialogActorJoined","instance":1,"speaker":1}),
            json!({"actor":VOLO,"dialog":ORDINARY,"event":"DialogActorLeft","instance":1,"instance_ended":1}),
            json!({"actor":hero,"dialog":ORDINARY,"event":"DialogActorLeft","instance":1,"instance_ended":1}),
            json!({"dialog":ORDINARY,"event":"DialogEnded","instance":1}),
        ]
    }

    #[test]
    fn exits_cannot_replace_the_end_event() {
        let r = sample();
        let mut events = ordinary_release(&r["host"]["GetHostCharacter"]);
        check(6, &r, &events).unwrap();
        assert!(check(6, &r, &events[..5]).is_err());
        events[3]["speaker"] = json!(1);
        assert!(check(6, &r, &events).is_err());
    }

    #[test]
    fn rehearsal_requires_both_normal_exits_before_flag_preparation() {
        let mut row = sample();
        let hero = row["host"]["GetHostCharacter"].clone();
        let (name, id) = START;
        row["pair"]["conditions"]["flags"][name] =
            json!({"name":name,"id":id,"object":hero,"value":0});
        let events = ordinary_release(&hero);
        for selector in [6, 10] {
            let release = |signals: &[Value]| verify(selector, &row, signals, true);
            release(&events).unwrap();
            let mut reversed = events.clone();
            reversed.swap(3, 4);
            release(&reversed).unwrap();
            let mut premature = events.clone();
            premature.swap(2, 3);
            assert!(release(&premature).is_err());
            let mut unstarted = events.clone();
            unstarted.remove(0);
            unstarted.insert(3, events[0].clone());
            assert!(release(&unstarted).is_err());
            for index in [3, 4] {
                let mut missing = events.clone();
                missing.remove(index);
                assert!(release(&missing).is_err());
                let mut early = events.clone();
                early[index]["instance_ended"] = json!(0);
                assert!(release(&early).is_err());
                let mut repeated = events.clone();
                repeated.insert(index, events[index].clone());
                assert!(release(&repeated).is_err());
                let mut late = events.clone();
                late.swap(index, 5);
                assert!(release(&late).is_err());
            }
        }
    }

    #[test]
    fn no_request_with_ambiguous_or_changed_conditions() {
        let before = sample();
        check(3, &before, &[]).unwrap();
        assert!(check(7, &before, &[]).is_err());
        for path in [
            "/host/GetRegion",
            "/host/GetHostCharacter",
            "/pair/near",
            "/pair/controlled",
            "/pair/conditions/speaker/actor",
            "/dialogs/operation/DialogSpeakerHasLines/2",
            "/dialogs/hero/SpeakerGetDialog",
            "/pair/conditions/hero/GetHasOsirisDialog",
        ] {
            let mut bad = before.clone();
            *bad.pointer_mut(path).unwrap() = Value::Null;
            assert!(check(4, &bad, &[]).is_err());
        }
        assert!(check(4, &before, &[json!({"event":"DialogStartRequested"})]).is_err());
    }
}
