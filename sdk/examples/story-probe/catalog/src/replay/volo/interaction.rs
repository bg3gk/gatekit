//! Verify the bounded conversation window independently of the player's
//! interaction and of whether any conversation actually took place.
use super::*;
use crate::conversation;
use crate::dialogs::{ORDINARY, SURGERY};

#[derive(Default)]
pub(in crate::replay) struct Interaction {
    scroll_requested: bool,
    checked: bool,
    reading: bool,
    before: Option<Value>,
    after: Option<Value>,
    signals: Vec<Value>,
    manual: bool,
    rehearsal: bool,
    trial: Vec<Value>,
    closed: bool,
    issue_index: usize,
}

fn pair(
    row: &Value,
    first: &Value,
    config: &Value,
    before: bool,
    rehearsal: bool,
) -> io::Result<()> {
    let host = &row["host"];
    actor(host, config)?;
    let pair = &row["pair"];
    let conditions = &pair["conditions"];
    if rehearsal {
        start(conditions, &config["host"])?;
    }
    let flags = conversation::required(row["selector"].as_u64().unwrap_or(0), rehearsal);
    let ready = speaker_state(conditions, &config["host"], flags)?;
    let a = coordinates(&host["GetPosition"])?;
    let b = coordinates(&pair["position"])?;
    let squared = a
        .into_iter()
        .zip(b)
        .map(|(x, y)| (x - y) * (x - y))
        .sum::<f32>();
    let distance = pair["distance"]
        .as_f64()
        .filter(|n| *n >= 0.0 && n.is_finite())
        .ok_or_else(|| io::Error::other("Missing speaker distance"))?;
    let r = crate::staging::RADIUS;
    let near = squared <= r * r && distance <= r as f64;
    require(
        pair["region"] == config["region"]
            && pair["ready"] == ready
            && pair["near"] == near
            && matches!(pair["controlled"].as_i64(), Some(0 | 1))
            && ["hero", "speaker"].into_iter().all(|k| {
                conditions[k]["GetTemplate"] == first[k]["GetTemplate"]
                    && matches!(conditions[k]["GetHasOsirisDialog"].as_i64(), Some(0 | 1))
            })
            && (!before || (ready && near && pair["controlled"] == 1)),
        "Missing or inconsistent control, registration or speaker conditions",
    )
}

fn preparation(record: &Value, first: &Value, complete: bool) -> io::Result<()> {
    for (name, _, _) in crate::scene::PREPARATION {
        require(
            record["rows"][name].is_object() && record["rows"][name] == first["rows"][name],
            "Mismatched flag operation identity",
        )?;
    }
    let hash = &record["baseline"];
    require(
        hash.as_str()
            .is_some_and(|s| s.len() == 64 && s.bytes().all(|b| b.is_ascii_hexdigit())),
        "Missing control fingerprint",
    )?;
    let changes = record["changes"]
        .as_array()
        .ok_or_else(|| io::Error::other("Missing flag commands"))?;
    require(
        if complete {
            changes.len() == 2
        } else {
            (1..=2).contains(&changes.len())
        },
        "Wrong number of flag commands",
    )?;
    for (i, item) in changes.iter().enumerate() {
        require(
            item["id"] == RESEARCH[i].1
                && item["object"] == GLOBAL
                && item["dialog_instance"] == 0
                && item["notify"] == 1,
            "Unexpected flag, object or dispatch arguments",
        )?;
        let before = item["before"] == json!([i, 0, 0]) && item["before_sha256"] == *hash;
        let after = item["after"] == json!([1, i, 0]) && item["after_sha256"] == *hash;
        let success = before && item["attempt"] == true && item["returned"] == true && after;
        if complete || i + 1 < changes.len() {
            require(success, "Missing or incorrect independent flag readback")?;
        } else {
            require(
                (item["attempt"].is_null() || item["attempt"] == true && before)
                    && (item["returned"].is_null()
                        || item["returned"] == true && item["attempt"] == true)
                    && (item["after"].is_null() || item["returned"] == true),
                "Inconsistent partial flag request",
            )?;
        }
    }
    Ok(())
}

fn instance(id: &Value) -> bool {
    id.as_i64().is_some_and(|i| i32::try_from(i).is_ok())
}

pub(super) fn dialogs(row: &Value) -> io::Result<()> {
    let flag = |v: &Value| v == "declined" || matches!(v.as_i64(), Some(0 | 1));
    for key in ["hero", "speaker"] {
        let has = &row[key]["GetHasDefaultDialog"];
        let default = &row[key]["GetDefaultDialog"];
        let active = &row[key]["SpeakerGetDialog"];
        let valid_default = if has == 1 {
            default == "declined" || default.as_str().is_some_and(valid_guid)
        } else {
            default.is_null()
        };
        require(
            flag(has)
                && valid_default
                && (active == "declined"
                    || active["dialog"].as_str().is_some_and(valid_guid)
                        && instance(&active["instance"])),
            "Incomplete actor dialog checks",
        )?;
    }
    for (key, resource) in [("ordinary", ORDINARY), ("operation", SURGERY)] {
        let automated = &row[key]["DialogIsAutomated"];
        let slots = &row[key]["DialogSpeakerHasLines"];
        let valid_slots = if automated == "declined" {
            slots.is_null()
        } else {
            slots.as_object().is_some_and(|o| o.len() == 2)
                && flag(&slots["1"])
                && flag(&slots["2"])
        };
        require(
            row[key]["resource"] == resource && flag(automated) && valid_slots,
            "Incomplete or mismatched dialog resource checks",
        )?;
    }
    Ok(())
}

impl Interaction {
    pub(in crate::replay) fn new(manual: bool, rehearsal: bool) -> Self {
        Self {
            manual,
            rehearsal,
            ..Self::default()
        }
    }

    fn next(&self) -> u64 {
        if self.before.is_none() {
            3
        } else {
            conversation::sequence(self.rehearsal)[self.trial.len()]
        }
    }

    pub(in crate::replay) fn scrolls(
        &mut self,
        row: &Value,
        first: &Value,
        config: &Value,
    ) -> io::Result<()> {
        if row["phase"] == "Request" {
            require(
                !self.scroll_requested && row["request"] == 2 && row["selector"] == 1,
                "Expected only the first scroll group after arrival",
            )?;
            self.scroll_requested = true;
        } else if !self.checked {
            require(
                self.scroll_requested && row["phase"] == "Add",
                "Missing scroll preflight",
            )?;
            pair(row, first, config, true, self.rehearsal)?;
            self.checked = true;
        }
        Ok(())
    }

    pub(in crate::replay) fn accept(
        &mut self,
        row: &Value,
        set: &scrolls::Set,
        first: &Value,
        config: &Value,
    ) -> io::Result<()> {
        require(
            self.checked && set.done() && self.after.is_none() && !self.closed,
            "Unexpected interaction observation",
        )?;
        let before = self.before.is_none();
        match row["phase"].as_str() {
            Some("Inspect") => {
                require(
                    !self.reading
                        && row["selector"] == self.next()
                        && row["accepted"] == true
                        && row["world"] == 1
                        && row["mapping"] == 1,
                    "Missing or repeated inspection request",
                )?;
                self.reading = true;
                self.issue_index = self.signals.len();
            }
            Some("Trial") if self.manual && !before => {
                require(
                    self.reading && row["selector"] == self.next(),
                    "Expired, duplicate or unrequested scene action",
                )?;
                pair(row, first, config, false, self.rehearsal)?;
                set.verify_inventory(&row["host"], config)?;
                dialogs(&row["dialogs"])?;
                self.trial_sample(row, first)?;
                self.reading = false;
            }
            Some("Before" | "After") => {
                require(
                    self.reading
                        && (!self.manual
                            || before && row["selector"] == 3 && row["prior_signals"] == 0)
                        && row["phase"] == if before { "Before" } else { "After" }
                        && row["signals"] == self.signals.len()
                        && row["completed"] == true
                        && row["error"].is_null(),
                    "Incomplete inspection",
                )?;
                pair(row, first, config, before, self.rehearsal)?;
                set.verify_inventory(&row["host"], config)?;
                dialogs(&row["dialogs"])?;
                if self.manual {
                    require(
                        row["story_result"].is_null(),
                        "Unexpected call at preflight",
                    )?;
                    conversation::verify(3, row, &self.signals, self.rehearsal)
                        .map_err(io::Error::other)?;
                } else {
                    require(
                        row["selector"].is_null() && row["story_result"].is_null(),
                        "Manual request in ordinary observation",
                    )?;
                }
                self.reading = false;
                let sample = json!({"player":row["host"]["GetPosition"],"pair":row["pair"],"dialogs":row["dialogs"]});
                if before {
                    self.before = Some(sample)
                } else {
                    self.after = Some(sample)
                }
            }
            Some("Dialog") if !before => self.signal(row)?,
            _ => return Err(io::Error::other("Out-of-order interaction event")),
        }
        Ok(())
    }

    fn trial_sample(&mut self, row: &Value, first: &Value) -> io::Result<()> {
        let id = self.next();
        let action = matches!(id, 4 | 7);
        let result = &row["story_result"];
        let prepared = id == 10 && self.rehearsal;
        require(
            prepared || row["preparation"].is_null(),
            "Unexpected flag operation",
        )?;
        if row["completed"] == false {
            // Retain an observed refusal while refusing to verify a partial
            // sample or infer that the story dispatcher was reached.
            let error = conversation::verify(id, row, &self.signals, self.rehearsal).err();
            if prepared && row["preparation"].is_object() {
                require(
                    error.is_none()
                        && result.is_null()
                        && row["error"].is_string()
                        && row["prior_signals"] == self.signals.len(),
                    "Unconfirmed preparation boundary",
                )?;
                preparation(&row["preparation"], first, false)?;
            } else {
                require(
                    error.is_some()
                        && row["error"].as_str() == error
                        && result.is_null()
                        && row["prior_signals"].is_null(),
                    "Unexplained or unverifiable stop",
                )?;
            }
            self.closed = true;
        } else {
            let prior = row["prior_signals"]
                .as_u64()
                .and_then(|v| usize::try_from(v).ok())
                .ok_or_else(|| io::Error::other("Missing dispatch boundary"))?;
            require(
                ((4..=9).contains(&id) || prepared)
                    && row["completed"] == true
                    && row["error"].is_null()
                    && row["signals"] == self.signals.len()
                    && (self.issue_index..=self.signals.len()).contains(&prior)
                    && if action {
                        result.is_boolean()
                    } else {
                        result.is_null() && prior == self.signals.len()
                    },
                "Invalid sequence, evidence boundary or query result",
            )?;
            conversation::verify(id, row, &self.signals[..prior], self.rehearsal)
                .map_err(io::Error::other)?;
            if prepared {
                preparation(&row["preparation"], first, true)?;
            }
            self.closed = id == 9 || result == false;
        }
        self.trial.push(
            json!({"selector":id,"completed":row["completed"],"story_result":result,"preparation":row["preparation"],
            "error":row["error"],"prior_signals":row["prior_signals"],"signals":self.signals.len(),
            "player":row["host"]["GetPosition"],"pair":row["pair"],"dialogs":row["dialogs"]}),
        );
        Ok(())
    }

    fn signal(&mut self, row: &Value) -> io::Result<()> {
        let signal = &row["signal"];
        let event = signal["event"].as_str();
        let request = event == Some("DialogStartRequested");
        let actors = if matches!(event, Some("DialogActorJoined" | "DialogActorLeft")) {
            signal["actor"].as_str().is_some_and(valid_guid)
                && if event == Some("DialogActorJoined") {
                    instance(&signal["speaker"]) && signal["instance_ended"].is_null()
                } else {
                    signal["speaker"].is_null()
                        && matches!(signal["instance_ended"].as_i64(), Some(0 | 1))
                }
        } else {
            matches!(
                event,
                Some(
                    "DialogStartRequested"
                        | "DialogStarted"
                        | "DialogEnded"
                        | "DialogRequestFailed"
                )
            ) && signal["actor"].is_null()
                && signal["speaker"].is_null()
                && signal["instance_ended"].is_null()
        };
        let ids = if request {
            signal["dialog"].is_null()
                && signal["instance"].is_null()
                && signal["target"].as_str().is_some_and(valid_guid)
                && signal["player"].as_str().is_some_and(valid_guid)
        } else {
            signal["dialog"].as_str().is_some_and(valid_guid)
                && instance(&signal["instance"])
                && signal["target"].is_null()
                && signal["player"].is_null()
        };
        require(
            self.signals.len() < conversation::LIMIT
                && row["overflow"] == false
                && row["index"] == self.signals.len() + 1
                && row["event_result"] == 0
                && signal["error"].is_null()
                && actors
                && ids,
            "Missing, rejected or incomplete dialog signal",
        )?;
        self.signals.push(signal.clone());
        Ok(())
    }

    fn requested(&self, hero: &Value) -> bool {
        self.signals.iter().any(|s| {
            s["event"] == "DialogStartRequested" && s["target"] == VOLO && s["player"] == *hero
        })
    }

    fn ordinary_pair(&self, hero: &Value) -> bool {
        self.signals.iter().any(|start| {
            start["event"] == "DialogStarted"
                && start["dialog"] == ORDINARY
                && [hero, &json!(VOLO)].into_iter().all(|id| {
                    self.signals.iter().any(|s| {
                        s["event"] == "DialogActorJoined"
                            && s["dialog"] == ORDINARY
                            && s["instance"] == start["instance"]
                            && s["actor"] == *id
                    })
                })
        })
    }

    pub(in crate::replay) fn finish(
        self,
        arrival: &Arrival,
        set: &scrolls::Set,
        samples: u64,
        first: &Value,
    ) -> io::Result<Value> {
        require(
            first["eligible"] == true
                && !self.reading
                && (samples == 1
                    || samples == 2
                        && (self.after.is_some() || self.manual && self.before.is_some())),
            "Incomplete interaction or premature reload",
        )?;
        let last = self.trial.last();
        let positive = |i: usize| {
            self.trial
                .iter()
                .find(|v| v["selector"] == i)
                .is_some_and(|r| r["completed"] == true && r["story_result"] != false)
        };
        let stage = if samples == 2 {
            "Restored"
        } else if last.is_some_and(|r| r["completed"] == false) {
            "Unconfirmed"
        } else if last.is_some_and(|r| r["story_result"] == false) {
            "Declined"
        } else if let Some(i) = last.and_then(|r| r["selector"].as_u64()) {
            match i {
                4 => "OrdinaryRequested",
                5 => "OrdinaryActive",
                6 => "OrdinaryEnded",
                10 => "Prepared",
                7 => "OperationRequested",
                8 => "OperationActive",
                9 => "OperationEnded",
                _ => return Err(io::Error::other("Unknown conversation stage")),
            }
        } else if self.after.is_some() {
            "After"
        } else if self.before.is_some() {
            "Before"
        } else if set.done() {
            "Scrolls"
        } else if arrival.arrived() {
            "Arrived"
        } else {
            "Ready"
        };
        Ok(
            json!({"stage":stage, "complete":samples==2 && (!self.manual || positive(9)), "before":self.before, "after":self.after,
            "trial":self.trial,"ordinary_active":positive(5),"ordinary_released":positive(6),
            "prepared":positive(10),"flags_restored":self.rehearsal && samples==2,
            "operation_active":positive(8),"operation_released":positive(9),
            "request_for_pair_observed":self.requested(&first["hero"]["actor"]),
            "signals":self.signals, "ordinary_pair_observed":self.ordinary_pair(&first["hero"]["actor"])}),
        )
    }
}

#[cfg(test)]
pub(super) fn fixture() -> Value {
    json!({
        "hero":{"GetHasDefaultDialog":0,"SpeakerGetDialog":"declined"},
        "speaker":{"GetHasDefaultDialog":1,"GetDefaultDialog":ORDINARY,
            "SpeakerGetDialog":{"dialog":ORDINARY,"instance":51}},
        "ordinary":{"resource":ORDINARY,"DialogIsAutomated":0,"DialogSpeakerHasLines":{"1":1,"2":0}},
        "operation":{"resource":SURGERY,"DialogIsAutomated":"declined"}
    })
}

#[cfg(test)]
pub(super) fn manual_control(
    set: &scrolls::Set,
    config: &Value,
    initial: &Value,
    source: &Value,
) -> io::Result<()> {
    let request =
        |key| json!({"phase":"Inspect","selector":key,"accepted":true,"world":1,"mapping":1});
    let mut before = source.clone();
    before["selector"] = json!(3);
    before["prior_signals"] = json!(0);
    before["dialogs"]["speaker"] = before["dialogs"]["hero"].clone();
    for (key, id) in [("ordinary", ORDINARY), ("operation", SURGERY)] {
        before["dialogs"][key] =
            json!({"resource":id,"DialogIsAutomated":0,"DialogSpeakerHasLines":{"1":1,"2":1}});
    }
    'session: for (rehearsal, declined, quickload, omit_exit) in [
        (false, false, false, None),
        (false, true, false, None),
        (true, false, false, None),
        (true, false, true, None),
        (true, false, false, Some(json!(VOLO))),
        (true, false, false, Some(config["host"].clone())),
    ] {
        let mut initial = initial.clone();
        if rehearsal {
            let (name, id) = conversation::START;
            before["pair"]["conditions"]["flags"][name] =
                json!({"name":name,"id":id,"object":config["host"],"value":0});
            for (name, ordinal, _) in crate::scene::PREPARATION {
                initial["rows"][name] = json!({"ordinal":ordinal});
            }
        }
        let mut trial = Interaction {
            checked: true,
            ..Interaction::new(true, rehearsal)
        };
        let mut accept = |v: &Value| trial.accept(v, set, &initial, config);
        accept(&request(3))?;
        accept(&before)?;
        assert!(accept(&request(7)).is_err());
        let mut count = 0usize;
        let mut sample = before.clone();
        sample["phase"] = json!("Trial");
        for (id, resource) in [(4, ORDINARY), (7, SURGERY)] {
            if rehearsal && id == 7 {
                assert!(accept(&request(7)).is_err());
                accept(&request(10))?;
                let hash = "a".repeat(64);
                let changes=RESEARCH.iter().enumerate().map(|(i,(_,id))|json!({
                    "id":id,"before":[i,0,0],"after":[1,i,0],"before_sha256":hash,"after_sha256":hash,
                    "attempt":true,"returned":true,"object":GLOBAL,"dialog_instance":0,"notify":1
                })).collect::<Vec<_>>();
                let mut setup = sample.clone();
                setup["selector"] = json!(10);
                setup["preparation"] =
                    json!({"baseline":hash,"rows":initial["rows"],"changes":changes});
                for key in [
                    "before",
                    "after",
                    "object",
                    "attempt",
                    "id",
                    "notify",
                    "after_sha256",
                ] {
                    let mut corrupt = setup.clone();
                    corrupt["preparation"]["changes"][1][key] = Value::Null;
                    assert!(accept(&corrupt).is_err());
                }
                accept(&setup)?;
                assert!(accept(&request(10)).is_err());
                for (name, _) in RESEARCH {
                    sample["pair"]["conditions"]["flags"][name]["value"] = json!(1);
                }
            }
            let mut reply = sample.clone();
            reply["selector"] = json!(id);
            reply["story_result"] = json!(!declined);
            reply["prior_signals"] = json!(count);
            reply["signals"] = json!(count);
            accept(&request(id))?;
            if declined {
                accept(&reply)?;
                assert!(accept(&request(id + 1)).is_err());
                break;
            }
            // Nested events may return before the query result is logged.
            let signal = |index: usize, name: &str| {
                json!({"phase":"Dialog","index":index,
                "signal":{"event":name,"dialog":resource,"instance":id},"overflow":false,"event_result":0})
            };
            for (slot, actor) in [(0, json!(VOLO)), (1, config["host"].clone())] {
                count += 1;
                let mut joined = signal(count, "DialogActorJoined");
                joined["signal"]["speaker"] = json!(slot);
                joined["signal"]["actor"] = actor;
                accept(&joined)?;
            }
            count += 1;
            accept(&signal(count, "DialogStarted"))?;
            assert!(accept(&reply).is_err());
            reply["signals"] = json!(count);
            accept(&reply)?;
            assert!(accept(&request(id)).is_err());
            assert!(accept(&request(id + 2)).is_err());
            accept(&request(id + 1))?;
            let mut live = sample.clone();
            live["selector"] = json!(id + 1);
            live["prior_signals"] = json!(count);
            live["signals"] = json!(count);
            assert!(accept(&live).is_err());
            for k in ["hero", "speaker"] {
                live["dialogs"][k]["SpeakerGetDialog"] = json!({"dialog":resource,"instance":id});
            }
            accept(&live)?;
            if quickload && id == 7 {
                break;
            }
            for actor in [json!(VOLO), config["host"].clone()] {
                if omit_exit.as_ref() == Some(&actor) {
                    // Keep the journal indices contiguous. The missing
                    // evidence must be detected from the actor identities.
                    continue;
                }
                count += 1;
                let mut exit = signal(count, "DialogActorLeft");
                exit["signal"]["actor"] = actor;
                exit["signal"]["speaker"] = json!(1);
                assert!(accept(&exit).is_err());
                exit["signal"].as_object_mut().unwrap().remove("speaker");
                exit["signal"]["instance_ended"] = json!(1);
                accept(&exit)?;
            }
            count += 1;
            accept(&signal(count, "DialogEnded"))?;
            accept(&request(id + 2))?;
            sample["selector"] = json!(id + 2);
            sample["prior_signals"] = json!(count);
            sample["signals"] = json!(count);
            if omit_exit.is_some() {
                assert!(accept(&sample).is_err());
                assert!(accept(&request(10)).is_err());
                continue 'session;
            }
            accept(&sample)?;
        }
        let report = trial.finish(&Arrival::default(), set, 2, &initial)?;
        assert_eq!(report["stage"], "Restored");
        assert_eq!(report["complete"], !declined && !quickload);
        assert_eq!(report["prepared"], rehearsal);
        assert_eq!(report["flags_restored"], rehearsal);
        assert_eq!(report["operation_released"], !declined && !quickload);
        assert_eq!(report["operation_active"], !declined);
    }
    Ok(())
}

#[test]
fn incomplete_reads_and_mixed_resource_ids_cannot_be_interpreted_as_absences() {
    let mut row = fixture();
    dialogs(&row).unwrap();
    row["speaker"]["GetHasDefaultDialog"] = json!(0);
    assert!(dialogs(&row).is_err());
    let mut row = fixture();
    row["operation"]["resource"] = json!(ORDINARY);
    assert!(dialogs(&row).is_err());
    let mut row = fixture();
    row["operation"]["DialogIsAutomated"] = json!(0);
    assert!(dialogs(&row).is_err());
    let mut row = fixture();
    row["ordinary"]["DialogSpeakerHasLines"]["2"] = Value::Null;
    assert!(dialogs(&row).is_err());
}

#[test]
fn request_identifies_both_participants_but_cannot_confirm_a_conversation() -> io::Result<()> {
    let hero = json!("fdc04c0a-d791-49e9-b3de-631eae16a240");
    let mut test = Interaction::default();
    let mut event = json!({"index":1,"overflow":false,"event_result":0,
        "signal":{"event":"DialogStartRequested","target":hero,"player":VOLO}});
    test.signal(&event)?;
    assert!(!test.requested(&hero));
    event["index"] = json!(2);
    event["signal"]["target"] = json!(VOLO);
    event["signal"]["player"] = hero.clone();
    event["signal"]["instance"] = json!(2);
    assert!(test.signal(&event).is_err());
    event["signal"]["instance"] = Value::Null;
    event["event_result"] = json!(1);
    assert!(test.signal(&event).is_err());
    event["event_result"] = json!(0);
    test.signal(&event)?;
    assert!(test.requested(&hero));
    assert!(!test.ordinary_pair(&hero));
    Ok(())
}

#[test]
fn only_matching_speakers_in_the_same_instance_confirm_an_ordinary_conversation() -> io::Result<()>
{
    let mut test = Interaction::default();
    let hero = json!("fdc04c0a-d791-49e9-b3de-631eae16a240");
    assert!(!test.ordinary_pair(&hero));
    let event = |index, instance, actor: &Value| {
        let mut signal = json!({"event":"DialogStarted","dialog":ORDINARY,"instance":instance});
        if !actor.is_null() {
            signal["event"] = json!("DialogActorJoined");
            signal["actor"] = actor.clone();
            signal["speaker"] = json!(0);
        }
        json!({"signal":signal,"event_result":0,"overflow":false,"index":index})
    };
    test.signal(&event(1, 12, &Value::Null))?;
    test.signal(&event(2, 12, &hero))?;
    test.signal(&event(3, 13, &json!(VOLO)))?;
    assert!(!test.ordinary_pair(&hero));
    assert!(test.signal(&event(3, 12, &json!(VOLO))).is_err());
    test.signal(&event(4, 12, &json!(VOLO)))?;
    assert!(test.ordinary_pair(&hero));
    Ok(())
}
