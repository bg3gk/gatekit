use super::super::bank::Catalog;
use super::*;

fn field<'a>(row: &'a Value, key: &str) -> io::Result<&'a str> {
    row[key]
        .as_str()
        .filter(|s| !s.is_empty())
        .ok_or_else(|| fail(&format!("Missing portrait field {key}")))
}

fn visual<'a>(bank: &'a Catalog, mut template: &'a str) -> io::Result<(&'a str, Value)> {
    for _ in 0..64 {
        let row = bank
            .obj(template)
            .ok_or_else(|| fail(&format!("Missing character template {template}")))?;
        if let Some(id) = row
            .get("CharacterVisualResourceID")
            .filter(|id| *id != ZERO)
        {
            let cv = bank
                .cv(id)
                .ok_or_else(|| fail(&format!("Missing character visual {id}")))?;
            return Ok((id, cv));
        }
        template = ["TemplateName", "ParentTemplateId"]
            .into_iter()
            .filter_map(|k| row.get(k))
            .find(|s| !s.is_empty() && *s != ZERO)
            .ok_or_else(|| fail("Missing parent character template"))?;
    }
    Err(fail("Character template chain too long"))
}

fn original(m: &Value, origin: &Value) -> io::Result<bool> {
    let current = field(m, "template")?;
    let actor = field(m, "actor_template")?;
    if current == actor {
        return Ok(false);
    }
    // A persistent story change can also have a shapeshift record. Preserve
    // its creation override even when the entity template has not changed.
    if m["template_override"] == current {
        return Ok(false);
    }
    let shape = &m["shape"];
    if shape["shared_32"] == 1
        && shape["server_bytes"] == 688
        && m["template_override"].is_null()
        && origin["GlobalTemplate"] == actor
        && origin["RaceUUID"].is_string()
        && origin["RaceUUID"] == m["stats"]["race"]
        && origin["SubRaceUUID"] == m["stats"]["subrace"]
    {
        if origin["IsHenchman"] == "true" && shape["server_template"] == current {
            return Ok(true);
        }
        if m["role"] == "member"
            && origin["AppearanceLocked"] == "true"
            && origin["Unique"] == "true"
            && shape["server_template"] == ""
            && shape["visual_template"] == current
            && m["choices"].as_array().is_some_and(Vec::is_empty)
        {
            return Ok(true);
        }
    }
    Err(fail("Unconfirmed character visual override"))
}

fn cc(bank: &Catalog, id: &str) -> io::Result<Value> {
    if id == ZERO {
        return Ok(Value::Null);
    }
    bank.cc(id)
        .ok_or_else(|| fail(&format!("Missing character creation choice {id}")))
}
fn preset(p: &Value, presets: &mut Vec<String>) {
    if let Some(id) = p.as_str().filter(|s| *s != ZERO) {
        presets.push(id.to_string())
    }
}

pub(in crate::portraits) fn enrich(m: &mut Value, bank: &Catalog) -> io::Result<()> {
    if let Some(reason) = m["unavailable"].as_str() {
        return Err(fail(reason));
    }
    let origin = cc(bank, field(m, "origin_uuid")?)?;
    m["role"] = json!(if m["avatar"] == true {
        "avatar"
    } else if origin["IsHenchman"] == "true" {
        "hireling"
    } else {
        "member"
    });
    let restore = original(m, &origin)?;
    if restore && m["role"] == "member" {
        let active = bank
            .obj(field(m, "template")?)
            .ok_or_else(|| fail("Missing disguise template"))?;
        let actor = bank
            .obj(field(m, "actor_template")?)
            .ok_or_else(|| fail("Missing companion template"))?;
        let scene = actor
            .get("Icon")
            .ok_or_else(|| fail("Missing actor icon"))?
            .rsplit_once("_(")
            .and_then(|(_, s)| s.strip_suffix(')'));
        if active.get("Icon").map(String::as_str) != Some(field(&m["shape"], "visual_icon")?)
            || scene != Some(field(m, "scene")?)
        {
            return Err(fail("Unconfirmed companion disguise"));
        }
    }
    let template = field(
        m,
        if restore {
            "actor_template"
        } else {
            "template"
        },
    )?
    .to_string();
    let (cv, definition) = visual(bank, &template)?;
    let root = &definition["root"];
    let mut slots = BTreeMap::new();
    let mut presets = Vec::new();
    let mut parameters = BTreeMap::new();
    for row in definition["children"]
        .as_array()
        .ok_or_else(|| fail("Missing visual definition"))?
    {
        let a = &row[1];
        if row[0] == "Slots" {
            slots.insert(
                field(a, "Slot")?.to_owned(),
                field(a, "VisualResource")?.to_owned(),
            );
        }
        preset(&a["MaterialPresetResource"], &mut presets);
        if let (Some(k), Some(v)) = (
            a["Parameter"]
                .as_str()
                .or_else(|| a["ParameterName"].as_str()),
            a["Value"].as_str(),
        ) {
            parameters.insert(k, v);
        }
    }
    let mut choices = Vec::new();
    let mut body_choice = Value::Null;
    for id in m["choices"]
        .as_array()
        .ok_or_else(|| fail("Missing appearance choices"))?
    {
        let row = cc(
            bank,
            id.as_str()
                .ok_or_else(|| fail("Invalid appearance choice"))?,
        )?;
        let key = field(&row, "SlotName")?;
        let value = field(&row, "VisualResource")?;
        if key != "Piercing" {
            if value == ZERO {
                slots.remove(key);
            } else {
                slots.insert(key.to_owned(), value.to_owned());
            }
        }
        if key == "Head" {
            body_choice = json!({"source":"head","race":row["RaceUUID"],"body_shape":row["BodyShape"],"body_type":row["BodyType"]});
        }
        choices.push(row);
    }
    if restore {
        if (m["role"] == "hireling"
            && (body_choice["race"] != origin["RaceUUID"]
                || body_choice["body_type"] != origin["BodyType"]
                || body_choice["body_shape"] != origin["BodyShape"]))
            || root["ShowEquipmentVisuals"] != "1"
        {
            return Err(fail("Cannot establish original body under temporary form"));
        }
        m["shape"]["restored"] = json!(true);
        m["shape"]["active_template"] = m["template"].take();
        m["template"] = json!(template);
    }
    m["body_choice"] = body_choice;
    m["character_visual"] = json!(cv);
    m["body"] = json!(field(root, "BaseVisual")?);
    m["body_set"] = root["BodySetVisual"].clone();
    m["slots"] = Value::Array(choices);
    for (key, slot) in [
        ("head", "Head"),
        ("hair", "Hair"),
        ("horns", "Horns"),
        ("beard", "Beard"),
        ("dragonborn_top", "DragonbornTop"),
        ("dragonborn_jaw", "DragonbornJaw"),
        ("dragonborn_chin", "DragonbornChin"),
    ] {
        m[key] = json!(slots.get(slot));
    }
    if m["head"].is_null() {
        return Err(fail("Missing head visual"));
    }
    for key in ["skin", "left_eye", "right_eye", "hair"] {
        let color = &mut m["colors"][key];
        let row = cc(bank, field(color, "uuid")?)?;
        preset(&row["MaterialPresetUUID"], &mut presets);
        color["preset"] = row["MaterialPresetUUID"].clone();
        color["name"] = row["Name"].clone();
        color["ui"] = row["UIColor"].clone();
    }
    for mat in m["materials"]
        .as_array_mut()
        .ok_or_else(|| fail("Missing materials"))?
    {
        let row = cc(bank, field(mat, "uuid")?)?;
        mat["slot"] = row["MaterialType"].clone();
        mat["name"] = row["Name"].clone();
        mat["preset"] = row["MaterialPresetUUID"].clone();
        if matches!(
            mat["slot"].as_str(),
            Some("Tattoo" | "Makeup" | "Scar" | "LipsMakeup")
        ) {
            preset(&mat["preset"], &mut presets);
        }
    }
    m["presets"] = json!(presets);
    m["effective"] = json!(parameters);
    m["appearance_complete"] = json!(true);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn locked_companion_disguise_requires_matching_visual_and_preserves_story_changes()
    -> io::Result<()> {
        let origin = json!({"Unique":"true","AppearanceLocked":"true","GlobalTemplate":"actor",
            "RaceUUID":"race","SubRaceUUID":"subrace"});
        let mut m = json!({"template":"disguise","actor_template":"actor","role":"member","choices":[],
            "stats":{"race":"race","subrace":"subrace"},
            "shape":{"server_template":"","visual_template":"disguise","server_bytes":688,"shared_32":1}});
        assert!(original(&m, &origin)?);
        m["shape"]["visual_template"] = json!("other");
        assert!(original(&m, &origin).is_err());
        m["template_override"] = json!("disguise");
        assert!(!original(&m, &origin)?);
        Ok(())
    }

    #[test]
    fn temporary_form_needs_matching_server_and_origin_evidence() -> io::Result<()> {
        let origin = json!({"IsHenchman":"true", "GlobalTemplate":"actor",
            "RaceUUID":"race", "SubRaceUUID":"subrace"});
        let mut m = json!({"template":"current", "actor_template":"actor",
            "stats":{"race":"race", "subrace":"subrace"},
            "shape":{"server_template":"current", "server_bytes":688, "shared_32":1}});
        assert!(original(&m, &origin)?);
        m["stats"]["race"] = json!("different");
        assert!(original(&m, &origin).is_err());
        m["stats"]["race"] = json!("race");
        m["shape"]["server_template"] = json!("other");
        assert!(original(&m, &origin).is_err());
        m["template_override"] = json!("current");
        assert!(!original(&m, &origin)?);
        Ok(())
    }
}
