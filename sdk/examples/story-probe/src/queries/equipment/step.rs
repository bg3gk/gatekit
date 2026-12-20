use super::*;

impl Trial {
    fn check_item(
        game: &impl Game,
        actor: &CStr,
        slot: Slot,
        expected: &str,
        report: &mut Value,
    ) -> Result<()> {
        let name = match slot {
            Slot::Shield => c"Melee Offhand Weapon",
            Slot::Main => c"Ranged Main Weapon",
            Slot::Off => c"Ranged Offhand Weapon",
            Slot::Inventory(role) => {
                let root = CString::new(role.root()).map_err(|_| "invalid scroll root")?;
                let item = game.id(Read::FindItem, &[&root, actor])?;
                if game.count(&root, actor)? != 1
                    || guid(&item)? != expected
                    || guid(&game.id(Read::Owner, &[&item])?)? != guid(actor)?
                    || guid(&game.id(Read::Template, &[&item])?)? != role.root()
                {
                    return Err("unexpected scroll count, instance, owner or template");
                }
                report[slot.key()][role.root()] = json!(expected);
                return Ok(());
            }
        };
        report["step"] = json!(Read::EquippedItem.name());
        let item = game.id(Read::EquippedItem, &[actor, name])?;
        let actual = guid(&item)?;
        report[slot.key()] = json!(actual);
        if actual != expected {
            return Err("wrong equipped item");
        }
        Ok(())
    }

    pub(super) fn advance(
        &mut self,
        game: &impl Game,
        actor: &CStr,
        report: &mut Value,
    ) -> Result<()> {
        let slot = self.slot()?;
        let key = slot.item().root();
        let template = CString::new(key).map_err(|_| "invalid equipment template")?;
        if self.actor != guid(actor)? {
            return Err("host changed");
        }
        for (&prior, expected) in self.plan.steps.iter().zip(&self.verified) {
            Self::check_item(game, actor, prior, expected, report)?;
        }
        report["step"] = json!(Read::Count.name());
        let count = game.count(&template, actor)?;
        report["count"] = json!(count);
        if self.phase == Phase::Add {
            if count != 0 {
                return Err("item already present or count unavailable");
            }
            report["step"] = json!("TemplateAddTo");
            game.command(actor, Command::Add(&template))?;
            self.phase = Phase::AddedEvent;
            return Ok(());
        }
        if !matches!(self.phase, Phase::Equip | Phase::Verify) || count != 1 {
            return Err("expected exactly one item after addition");
        }
        let expected = self.instance.as_deref().ok_or("missing item event")?;
        report["step"] = json!(Read::FindItem.name());
        let item = game.id(Read::FindItem, &[&template, actor])?;
        report["instance"] = json!(guid(&item)?);
        if guid(&item)? != expected {
            return Err("event instance mismatch");
        }
        report["step"] = json!(Read::Template.name());
        let actual = game.id(Read::Template, &[&item])?;
        report["actual"] = json!(guid(&actual)?);
        if guid(&actual)? != key {
            return Err("wrong equipment template");
        }
        report["step"] = json!(Read::Owner.name());
        let owner = game.id(Read::Owner, &[&item])?;
        report["owner"] = json!(guid(&owner)?);
        if guid(&owner)? != self.actor {
            return Err("wrong equipment owner");
        }
        if self.phase == Phase::Equip {
            if matches!(slot, Slot::Inventory(_)) {
                return Err("inventory item cannot be equipped");
            }
            report["step"] = json!("Equip");
            game.command(actor, Command::Equip(&item))?;
            self.phase = Phase::EquippedEvent;
        } else {
            Self::check_item(game, actor, slot, expected, report)?;
            self.verified
                .push(self.instance.take().ok_or("missing event")?);
            self.phase = if self.verified.len() == self.plan.steps.len() {
                Phase::Done
            } else {
                Phase::Add
            };
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests;
