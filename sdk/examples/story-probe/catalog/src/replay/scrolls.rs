//! A command ticket proves admission only. Require separate evidence of the
//! server action, event, inventory ownership, and later world restoration.
use super::*;
use crate::loadouts::scrolls;

#[derive(Default)]
pub(super) struct Set {
    world: u64,
    baseline: bool,
    restored: bool,
    selector: Option<u64>,
    step: usize,
    instances: Vec<String>,
}

fn controlled(host: &Value) -> io::Result<()> {
    require(
        host["IsControlled"] == 1 && host["IsOnStage"] == 1 && host["IsInCombat"] == 0,
        "Host unavailable, uncontrolled or fighting",
    )
}

impl Set {
    pub(super) fn enter(&mut self, generation: u64, row: &Value) -> io::Result<()> {
        require(
            self.world + 1 == generation
                && row["world"] == generation
                && row["campaign_matched"] == true
                && (generation == 1 || generation == 2 && self.done()),
            "Unexpected world, campaign or incomplete scroll set",
        )?;
        self.world = generation;
        Ok(())
    }

    pub(super) fn sample(&mut self, generation: u64, host: &Value) -> io::Result<()> {
        controlled(host)?;
        let s = &host["scrolls"];
        require(
            s["armed"] == false && s["error"].is_null(),
            "Unexpected scroll activation",
        )?;
        match generation {
            1 if !self.baseline && s["ready"] == true && s["restored"].is_null() => {
                self.baseline = true
            }
            2 if self.done() && !self.restored && s["ready"] == false && s["restored"] == true => {
                self.restored = true
            }
            _ => {
                return Err(io::Error::other(
                    "Unexpected scroll readiness or missing recovery",
                ));
            }
        }
        Ok(())
    }

    pub(super) fn done(&self) -> bool {
        self.selector
            .and_then(scrolls)
            .is_some_and(|p| self.step == p.steps.len() * 3)
    }

    pub(super) fn accept(&mut self, s: &Value, config: &Value) -> io::Result<()> {
        require(
            self.baseline && self.world == 1 && !self.restored && s["error"].is_null(),
            "Scroll request outside the original verified world",
        )?;
        if s["phase"] == "Request" {
            let selector = s["selector"].as_u64();
            require(
                self.selector.is_none()
                    && s["world"] == 1
                    && s["accepted"] == true
                    && selector.and_then(scrolls).is_some(),
                "Duplicate, rejected or unknown scroll request",
            )?;
            self.selector = selector;
            return Ok(());
        }
        let plan = self
            .selector
            .and_then(scrolls)
            .ok_or_else(|| io::Error::other("No scroll request"))?;
        let index = self.step / 3;
        let stage = self.step % 3;
        let slot = plan
            .steps
            .get(index)
            .ok_or_else(|| io::Error::other("Repeated scroll experiment"))?;
        let root = slot.item().root();
        require(s["template"] == root, "Unexpected scroll template")?;
        if stage == 1 {
            let instance = s["instance"].as_str().unwrap_or_default();
            require(
                s["event"] == "8000255b"
                    && s["actor"] == config["host"]
                    && valid_guid(instance)
                    && s["actor"] != instance
                    && ITEMS.iter().all(|r| r.root() != instance)
                    && config["initial_inventory"]
                        .as_object()
                        .is_some_and(|initial| initial.values().all(|v| v != instance))
                    && self.instances.iter().all(|previous| previous != instance),
                "Invalid scroll event, instance or actor",
            )?;
            self.instances.push(instance.into());
        } else {
            let host = &s["host"];
            actor(host, config)?;
            controlled(host)?;
            require(
                s["completed"] == true
                    && plan.steps[..index]
                        .iter()
                        .zip(&self.instances)
                        .all(|(prior, id)| {
                            s["inventory"][prior.item().root()].as_str() == Some(id)
                        }),
                "Incomplete step or earlier inventory item displaced",
            )?;
            if stage == 0 {
                require(
                    s["phase"] == "Add"
                        && s["count"] == 0
                        && s["step"] == "TemplateAddTo"
                        && s["next"] == "AddedEvent",
                    "Repeated or incomplete scroll addition",
                )?;
                if index == 0 {
                    baseline(host, config, None)?;
                }
            } else {
                let last = index + 1 == plan.steps.len();
                require(
                    s["phase"] == "Verify"
                        && s["count"] == 1
                        && s["step"] == "GetInventoryOwner"
                        && s["owner"] == config["host"]
                        && s["actual"] == root
                        && s["instance"].as_str() == self.instances.get(index).map(String::as_str)
                        && s["inventory"][root] == s["instance"]
                        && s["next"] == if last { "Done" } else { "Add" },
                    "Missing scroll, mismatched instance or wrong owner",
                )?;
                if last {
                    self.verify_inventory(host, config)?;
                }
            }
        }
        self.step += 1;
        Ok(())
    }

    pub(super) fn verify_inventory(&self, host: &Value, config: &Value) -> io::Result<()> {
        let plan = self
            .selector
            .and_then(scrolls)
            .ok_or_else(|| io::Error::other("No scroll set"))?;
        require(
            plan.steps.len() == self.instances.len(),
            "Incomplete scroll inventory",
        )?;
        let mut expected = config.clone();
        for (slot, id) in plan.steps.iter().zip(&self.instances) {
            expected["initial_inventory"][format!("{:?}", slot.item())] = json!(id);
        }
        baseline(host, &expected, None)
    }

    pub(super) fn added(&self) -> io::Result<Value> {
        require(
            self.world == 1 && self.done() && !self.restored,
            "Expected a complete scroll set in the original world",
        )?;
        Ok(self.report(false))
    }

    pub(super) fn interaction(&self) -> io::Result<Value> {
        if self.world == 1 && self.selector.is_some() {
            return self.added();
        }
        self.finish(self.selector.is_none())
    }

    pub(super) fn finish(&self, ready: bool) -> io::Result<Value> {
        require(
            if ready {
                self.world == 1 && self.baseline && self.selector.is_none() && !self.restored
            } else {
                self.world == 2 && self.done() && self.restored
            },
            "Missing scroll readiness, server confirmation or reload evidence",
        )?;
        Ok(self.report(ready))
    }

    fn report(&self, ready: bool) -> Value {
        let additions: Vec<_> = self.selector.and_then(scrolls).into_iter().flat_map(|p|p.steps)
            .zip(&self.instances)
            .map(|(slot,id)|json!({"template":slot.item().root(),"role":format!("{:?}",slot.item()),"instance":id})).collect();
        json!({"ready":ready,"selector":self.selector,"added":additions,
            "restored":self.restored,"world":self.world})
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn hero(config: &Value) -> Value {
        let rows: Vec<_> = ITEMS
            .iter()
            .map(|role| {
                let name = format!("{role:?}");
                let id = &config["initial_inventory"][&name];
                if id.is_null() {
                    json!({"template":role.root(),"role":name,"count":0})
                } else {
                    json!({"template":role.root(),"role":name,"count":1,
                    "actual":role.root(),"owner":config["host"],"instance":id})
                }
            })
            .collect();
        json!({"GetHostCharacter":config["host"],"GetUserCount":1,"IsPlayer":1,
            "GetRegion":config["region"],"GetPosition":[1,2,3],"IsControlled":1,"IsOnStage":1,"IsInCombat":0,
            "inventory":{"experiment":config["name"],"completed":true,"items":rows}})
    }

    #[test]
    fn each_set_needs_one_request_confirmed_events_and_an_independent_reload() {
        let config: Value = serde_json::from_str(FIXTURE).unwrap();
        for selector in 1..=3 {
            let mut set = Set::default();
            let mut host = hero(&config);
            host["scrolls"] = json!({"ready":true,"armed":false});
            set.sample(1, &host).unwrap();
            let request = json!({"phase":"Request","accepted":true,"world":1,"selector":selector});
            assert!(set.accept(&request, &config).is_err());
            assert!(
                set.enter(1, &json!({"world":1,"campaign_matched":false}))
                    .is_err()
            );
            set.enter(1, &json!({"world":1,"campaign_matched":true}))
                .unwrap();
            set.finish(true).unwrap();
            assert!(set.added().is_err());
            assert!(set.finish(false).is_err());
            set.accept(&request, &config).unwrap();
            assert!(set.accept(&request, &config).is_err());
            assert!(set.finish(true).is_err());
            let mut current = config.clone();
            let mut inventory = json!({});
            let plan = scrolls(selector).unwrap();
            for (index, slot) in plan.steps.iter().enumerate() {
                assert!(set.added().is_err());
                let root = slot.item().root();
                let add = json!({"phase":"Add","next":"AddedEvent","step":"TemplateAddTo","completed":true,
                    "host":hero(&current),"inventory":inventory,"count":0,"template":root});
                set.accept(&add, &config).unwrap();
                assert!(set.accept(&add, &config).is_err());
                let id = format!("404ff662-7305-4e9e-a67a-a33d657c235{index}");
                let mut event = json!({"event":"8000255b","template":root,"actor":config["host"],
                    "instance":config["initial_inventory"]["Revivify"]});
                assert!(set.accept(&event, &config).is_err());
                event["instance"] = json!(id);
                set.accept(&event, &config).unwrap();
                current["initial_inventory"][format!("{:?}", slot.item())] = json!(id);
                inventory[root] = json!(id);
                let last = index + 1 == plan.steps.len();
                let verify = json!({"phase":"Verify","step":"GetInventoryOwner","next":if last{"Done"}else{"Add"},
                    "completed":true,"count":1,"host":hero(&current),"template":root,"owner":config["host"],
                    "actual":root,"inventory":inventory,"instance":id});
                for field in [
                    "count",
                    "owner",
                    "actual",
                    "instance",
                    "inventory",
                    "completed",
                ] {
                    let mut broken = verify.clone();
                    broken[field] = Value::Null;
                    assert!(set.accept(&broken, &config).is_err());
                }
                if last {
                    let mut broken = verify.clone();
                    broken["host"] = hero(&config);
                    assert!(set.accept(&broken, &config).is_err());
                }
                set.accept(&verify, &config).unwrap();
            }
            let added = set.added().unwrap();
            assert_eq!(added["world"], 1);
            assert_eq!(added["restored"], false);
            assert_eq!(added["added"].as_array().unwrap().len(), plan.steps.len());
            if selector == 1 {
                volo::inspect_first_group(&set, &config, &hero(&current)).unwrap();
            }
            assert!(set.finish(false).is_err());
            set.enter(2, &json!({"world":2,"campaign_matched":true}))
                .unwrap();
            assert!(set.accept(&request, &config).is_err());
            assert!(set.sample(2, &host).is_err());
            host["scrolls"] = json!({"ready":false,"armed":false,"restored":true});
            set.sample(2, &host).unwrap();
            let summary = set.finish(false).unwrap();
            assert!(set.added().is_err());
            assert_eq!(summary["added"].as_array().unwrap().len(), plan.steps.len());
            assert_eq!(summary["selector"], selector);
            assert!(set.finish(true).is_err());
        }
    }
}
