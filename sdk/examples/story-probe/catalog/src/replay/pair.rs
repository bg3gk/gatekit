//! Match independent actor, grant and equip observations. The request can
//! arrive on the Host thread and the two equipment events can be nested.
use super::*;
use crate::{Item, spawn::TEMPLATE};
use temporary::Temporary;

#[cfg(test)]
mod tests;

#[derive(Default)]
pub(super) struct Comparison {
    world: bool,
    ready: bool,
    requested: bool,
    given: bool,
    new_item: Option<String>,
    equipped: bool,
    event: bool,
    checked: bool,
    restored: bool,
}

fn weapon(row: &Value, id: &str, owner: &Value, equipped: bool) -> io::Result<()> {
    require(
        row["count"] == 1
            && row["instance"] == id
            && row["owner"] == *owner
            && row["template"] == Item::Dagger.root()
            && if equipped {
                row["melee_main"] == id
            } else {
                row["melee_main"].is_null()
            },
        "Missing or displaced dagger, changed owner, count or template",
    )
}

fn control(row: &Value, c: &Value) -> io::Result<()> {
    let hero = &row["control"];
    require(
        hero["IsControlled"] == 1 && hero["IsOnStage"] == 1 && hero["IsInCombat"] == 0,
        "Control actor unavailable",
    )?;
    weapon(
        hero,
        c["initial_inventory"]["Dagger"]
            .as_str()
            .unwrap_or_default(),
        &c["host"],
        true,
    )
}

impl Comparison {
    pub(super) fn enter(&mut self, row: &Value) -> io::Result<()> {
        require(
            !self.world && !self.requested && row["campaign_matched"] == true && row["world"] == 1,
            "Unconfirmed campaign or duplicate comparison world",
        )?;
        self.world = true;
        Ok(())
    }
    pub(super) fn sample(&mut self, generation: u64, host: &Value, c: &Value) -> io::Result<()> {
        let sample = &host["actor"];
        control(sample, c)?;
        match generation {
            1 if !self.ready && sample["manual"] == true => self.ready = true,
            2 if self.checked && !self.restored => {
                let item = &sample["temporary_item"];
                require(
                    self.new_item.is_some()
                        && item["instance"].as_str() == self.new_item.as_deref()
                        && item["Exists"] == 0,
                    "Temporary item absence unconfirmed",
                )?;
                self.restored = true;
            }
            _ => return Err(io::Error::other("Unexpected paired comparison sample")),
        }
        Ok(())
    }
    pub(super) fn accept(
        &mut self,
        spawn: &mut Temporary,
        row: &Value,
        c: &Value,
    ) -> io::Result<()> {
        require(
            self.world && self.ready && !self.checked,
            "Comparison outside the authorized world",
        )?;
        if row["phase"] == "Request" {
            require(
                !self.requested
                    && row["accepted"] == true
                    && row["world"] == 1
                    && row["selector"] == 1,
                "Invalid, rejected or repeated comparison request",
            )?;
            self.requested = true;
            return Ok(());
        }
        require(self.requested, "Actor created without explicit permission")?;
        if matches!(row["event"].as_str(), Some("EnteredLevel" | "EntityEvent")) {
            return spawn.accept(row, c);
        }
        if row["event"].is_null() {
            control(row, c)?;
            if row["phase"] == "Creating" {
                baseline(&row["host"], c, None)?;
                return spawn.accept(row, c);
            }
            if row["phase"] == "Verifying" {
                return spawn.accept(row, c);
            }
        }
        let (id, target) = spawn.confirmed()?;
        require(
            row["instance"] == id,
            "Equipment operation on a different actor",
        )?;
        if let Some(event) = row["event"].as_str() {
            let item = row["item"]
                .as_str()
                .ok_or_else(|| io::Error::other("Missing dagger instance"))?;
            require(
                row["phase"].is_null()
                    && valid_guid(item)
                    && item != id
                    && item != TEMPLATE
                    && item != Item::Dagger.root()
                    && c["host"] != item
                    && c["initial_inventory"]["Dagger"] != item,
                "Invalid or reused dagger instance",
            )?;
            match event {
                "TemplateAddedTo"
                    if self.new_item.is_none() && row["value"] == Item::Dagger.root() =>
                {
                    self.new_item = Some(item.into())
                }
                "Equipped"
                    if self.given
                        && !self.event
                        && self.new_item.as_deref() == Some(item)
                        && row["value"].is_null() =>
                {
                    self.event = true
                }
                _ => {
                    return Err(io::Error::other(
                        "Missing, repeated or inconsistent equipment event",
                    ));
                }
            }
            return Ok(());
        }
        actor(&row["host"], c)?;
        require(
            row["host"]["IsControlled"] == 1
                && row["completed"] == true
                && row["template"] == TEMPLATE
                && row["IsPlayer"] == 0
                && row["IsControlled"] == 0
                && row["IsInCombat"] == 0
                && coordinates(&row["point"])? == target,
            "Invalid temporary actor or control owner",
        )?;
        temporary::placement(row, c, target)?;
        let item = &row["item"];
        match row["phase"].as_str() {
            Some("Give") if !self.given && item["count"] == 0 => self.given = true,
            Some("Equip") if self.given && !self.equipped => {
                weapon(item, self.item()?, &row["instance"], false)?;
                self.equipped = true;
            }
            Some("Check") if self.equipped && self.event => {
                weapon(item, self.item()?, &row["instance"], true)?;
                self.checked = true;
            }
            _ => return Err(io::Error::other("Missing or repeated equipment step")),
        }
        Ok(())
    }
    fn item(&self) -> io::Result<&str> {
        self.new_item
            .as_deref()
            .ok_or_else(|| io::Error::other("No observed grant"))
    }
    pub(super) fn finish(&self, spawn: &Temporary, mode: &str, c: &Value) -> io::Result<Value> {
        require(
            self.world && self.ready,
            "Missing first local world or comparison readiness",
        )?;
        if mode == "daggers-ready" {
            require(!self.requested, "Request already consumed")?;
            return Ok(json!({"ready":true,"requested":false,"selector":1}));
        }
        let (actor, _) = spawn.confirmed()?;
        require(
            self.checked && self.restored == (mode == "daggers"),
            "Missing equipment check or unexpected reload",
        )?;
        if self.restored {
            spawn.finish()?;
        }
        Ok(
            json!({"instance":actor,"template":TEMPLATE,"restored":self.restored,
            "daggers":{"template":Item::Dagger.root(),"control":c["initial_inventory"]["Dagger"],"temporary":self.item()?}}),
        )
    }
}
