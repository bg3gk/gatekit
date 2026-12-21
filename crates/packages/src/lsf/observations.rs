//! Directly observed fields only. A template or Stats reference does not
//! establish the supplying package or prove the object can be recreated.
use super::{fail, io, sections, symbols, u32le, value};
use std::collections::BTreeMap;

#[derive(Default, serde::Serialize)]
pub struct Observations {
    pub references: BTreeMap<&'static str, BTreeMap<String, usize>>,
    pub regions: BTreeMap<String, usize>,
    pub truncated: bool,
}

pub fn inspect(raw: &[u8]) -> io::Result<Observations> {
    let r = sections(raw, 128 << 20)?;
    if r.long {
        return Err(io::Error::new(
            io::ErrorKind::Unsupported,
            "Extended save layout",
        ));
    }
    let (nodes, tail) = r.nodes.as_chunks::<12>();
    let (attrs, extra) = r.attributes.as_chunks::<12>();
    if !tail.is_empty() || !extra.is_empty() || nodes.len() > 1_200_000 || attrs.len() > 2_400_000 {
        return Err(fail("Invalid save observation tables"));
    }
    let names = symbols(&r.strings)?;
    let label = |row: &[u8]| {
        names
            .get(&u32le(row, 0)?)
            .copied()
            .ok_or_else(|| fail("Invalid save symbol"))
    };
    let mut owners = BTreeMap::new();
    let mut result = Observations::default();
    for node in nodes {
        let kind = label(node)?;
        if u32le(node, 8)? == u32::MAX {
            *result.regions.entry(kind.to_owned()).or_default() += 1;
        }
        let head = u32le(node, 4)?;
        if head == u32::MAX
            || !matches!(
                kind,
                "Creator" | "Character" | "Item" | "Mod" | "ModVariables"
            )
        {
            continue;
        }
        let field = attrs
            .get(head as usize)
            .ok_or_else(|| fail("Invalid save record"))?;
        let owner = u32le(field, 8)?;
        if owners.insert(owner, kind).is_some() {
            return Err(fail("Repeated save record owner"));
        }
    }
    let mut at = 0;
    let mut remaining = 8192;
    for attr in attrs {
        let field = u32le(attr, 4)?;
        let end = at + (field >> 6) as usize;
        let bytes = r
            .values
            .get(at..end)
            .ok_or_else(|| fail("Invalid save observation range"))?;
        at = end;
        let Some(&kind) = owners.get(&u32le(attr, 8)?) else {
            continue;
        };
        let key = match (kind, label(attr)?) {
            ("Creator", "TemplateID") => "Creator.TemplateID",
            ("Character", "Stats") => "Character.Stats",
            ("Item", "Stats") => "Item.Stats",
            ("Item", "CurrentTemplate") => "Item.CurrentTemplate",
            ("Mod", "ModId") => "Mod.ModId",
            ("ModVariables", "Module") => "ModVariables.Module",
            _ => continue,
        };
        if bytes.len() > 512 {
            result.truncated = true;
            continue;
        }
        if let Some(v) = value(field & 63, bytes)?
            && !v.is_empty()
        {
            let group = result.references.entry(key).or_default();
            if let Some(count) = group.get_mut(&v) {
                *count += 1;
            } else if remaining > 0 {
                group.insert(v, 1);
                remaining -= 1;
            } else {
                result.truncated = true;
            }
        }
    }
    Ok(result)
}
