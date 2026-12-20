//! Class progression records embed selectors in one LSString. Edit only
//! recognized scalar arguments, preserving every other byte of the expression.
use super::*;
use roxmltree::{Attribute, Node};

fn attribute<'a, 'input: 'a>(
    row: Node<'a, 'input>,
    key: &str,
    kind: &str,
) -> io::Result<Option<Attribute<'a, 'input>>> {
    let mut nodes = row
        .children()
        .filter(|n| n.has_tag_name("attribute") && n.attribute("id") == Some(key));
    let Some(node) = nodes.next() else {
        return Ok(None);
    };
    if nodes.next().is_some() || node.attribute("type") != Some(kind) {
        return Err(fail(&format!(
            "Ambiguous or mistyped Progression field {key}"
        )));
    }
    node.attribute_node("value")
        .map(Some)
        .ok_or_else(|| fail(&format!("Missing Progression value for {key}")))
}

pub(super) fn parse(text: &str) -> io::Result<Parsed> {
    let doc = roxmltree::Document::parse(text).map_err(io::Error::other)?;
    let mut rows = Vec::new();
    for node in doc
        .descendants()
        .filter(|n| n.has_tag_name("node") && n.attribute("id") == Some("Progression"))
    {
        // Type zero denotes a class progression. Other progression families
        // may use the same selector spelling under different rules.
        if !attribute(node, "ProgressionType", "uint8")?.is_some_and(|v| v.value() == "0") {
            continue;
        }
        if !node
            .ancestors()
            .any(|n| n.has_tag_name("region") && n.attribute("id") == Some("Progressions"))
            || !attribute(node, "Level", "uint8")?.is_some_and(|v| v.value().parse::<u8>().is_ok())
            || !attribute(node, "Name", "LSString")?.is_some_and(|v| !v.value().is_empty())
            || !attribute(node, "TableUUID", "guid")?.is_some_and(|v| valid_uuid(v.value()))
        {
            return Err(fail("Invalid class progression structure"));
        }
        let id = attribute(node, "UUID", "guid")?
            .filter(|v| valid_uuid(v.value()))
            .ok_or_else(|| fail("Invalid Progression UUID"))?;
        let mut fields = Vec::new();
        if let Some(selectors) = attribute(node, "Selectors", "LSString")? {
            let range = selectors.range_value();
            if text.get(range.clone()) == Some(selectors.value()) {
                fields = arguments(selectors.value(), range.start)?;
            }
        }
        rows.push((Target::Progression(id.value().to_ascii_lowercase()), fields));
    }
    Ok(rows)
}

fn arguments(expression: &str, mut start: usize) -> io::Result<Vec<Field>> {
    let mut fields = Vec::new();
    let mut additions = 0;
    let mut selections = 0;
    for raw in expression.split(';') {
        // Never treat a fragment of a nested or quoted argument as a selector.
        if raw.contains(['"', '\'']) || raw.matches('(').count() != raw.matches(')').count() {
            return Ok(Vec::new());
        }
        let offset = start + raw.len() - raw.trim_start().len();
        start += raw.len() + 1;
        let Some((operation, args)) = raw.trim().split_once('(') else {
            continue;
        };
        let number = match operation {
            "SelectSpells" => &mut selections,
            "AddSpells" => &mut additions,
            _ => continue,
        };
        *number += 1;
        let Some(args) = args.strip_suffix(')').filter(|s| !s.contains(['(', ')'])) else {
            continue;
        };
        let mut parts = args.split(',');
        let Some(reference) = parts.next().filter(|s| valid_uuid(s.trim())) else {
            continue;
        };
        let name = format!("{operation}[{number}]");
        let first = offset + operation.len() + 1;
        let span = |pos: usize, arg: &str| {
            pos + arg.len() - arg.trim_start().len()..pos + arg.trim_end().len()
        };
        if operation == "SelectSpells" {
            let Some(count) = parts.next() else { continue };
            let Ok(value) = count.trim().parse::<u8>() else {
                continue;
            };
            fields.push(Field {
                name: format!("{name}.Count"),
                original: json!(value),
                value: span(first + reference.len() + 1, count),
            });
        }
        fields.push(Field {
            name: format!("{name}.SpellList"),
            original: json!(reference.trim()),
            value: span(first, reference),
        });
        if fields.len() > 128 {
            return Err(fail(
                "Too many spell selector arguments in class progression",
            ));
        }
    }
    Ok(fields)
}

pub(super) fn validate(db: &Database, record: &Record, value: &Value) -> io::Result<()> {
    let fields = value
        .as_object()
        .ok_or_else(|| fail("Progression requires a record"))?;
    if record.fields.is_empty() || fields.len() != record.fields.len() {
        return Err(fail(
            "Only existing class spell selector arguments may be edited",
        ));
    }
    for field in &record.fields {
        let supplied = fields
            .get(&field.name)
            .ok_or_else(|| fail(&format!("Missing Progression field {}", field.name)))?;
        if supplied == &field.original {
            continue;
        }
        if field.name.ends_with(".SpellList") {
            let uuid = supplied
                .as_str()
                .filter(|id| valid_uuid(id))
                .ok_or_else(|| fail(&format!("Expected a SpellList UUID for {}", field.name)))?;
            db.record(&Target::SpellList(uuid.to_ascii_lowercase()))?;
        } else if !supplied.as_u64().is_some_and(|n| u8::try_from(n).is_ok()) {
            return Err(fail(&format!(
                "Expected an unsigned byte for {}",
                field.name
            )));
        }
    }
    Ok(())
}

// Count changes can target a list edited later in the queue. For an existing
// stock reference with multiple definitions, every definition must suffice.
pub(super) fn check_counts(
    db: &Database,
    target: &Target,
    record: &Record,
    value: &Value,
    lists: &BTreeMap<&str, usize>,
    faults: &mut Problems,
) {
    let Target::Progression(id) = target else {
        return;
    };
    for field in &record.fields {
        let Some(selector) = field.name.strip_suffix(".Count") else {
            continue;
        };
        let link = format!("{selector}.SpellList");
        let uuid = value[&link].as_str().unwrap().to_ascii_lowercase();
        if value[&field.name] == field.original
            && record
                .fields
                .iter()
                .any(|f| f.name == link && f.original == value[&link])
            && !lists.contains_key(uuid.as_str())
        {
            continue;
        }
        let count = value[&field.name].as_u64().unwrap();
        let size = lists
            .get(uuid.as_str())
            .or_else(|| db.minimum_choices.get(&uuid))
            .copied();
        let reason = match size {
            Some(n) if count <= n as u64 => continue,
            Some(n) => format!(
                "Progression/{id} {} needs {count} choices but SpellList/{uuid} has only {n} distinct spells",
                field.name
            ),
            None => format!(
                "Progression/{id} {} references missing SpellList/{uuid}",
                field.name
            ),
        };
        if lists.contains_key(uuid.as_str()) {
            faults
                .entry(Target::SpellList(uuid))
                .or_insert_with(|| reason.clone());
        }
        faults.entry(target.clone()).or_insert(reason);
    }
}
