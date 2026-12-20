//! Follow MapKey and OnUsePeaceActions by parent index. A SkillID elsewhere
//! in the same template (or in its siblings) is not evidence of a scroll.
use super::{BANKS, Fields, ITEMS, Item, Path, bank, io, lsf::Node, need, require};
use std::collections::BTreeMap;

pub struct Root {
    pub source: String,
    pub fields: Fields,
    pub spell: Option<String>,
    pub visual_from: String,
}

fn spell(nodes: &[Node], root: usize) -> io::Result<String> {
    let children = |id: usize, kind: &'static str| {
        nodes
            .iter()
            .enumerate()
            .filter(move |(_, n)| n.parent == Some(id) && n.name == kind)
    };
    let mut actions = children(root, "OnUsePeaceActions");
    let Some((list, _)) = actions.next() else {
        return Err(io::Error::other("Missing OnUsePeaceActions"));
    };
    require(actions.next().is_none(), "Multiple peace action lists")?;
    let action = children(list, "Action")
        .find(|(_, n)| n.attrs.get("ActionType").is_some_and(|v| v == "12"))
        .ok_or_else(|| io::Error::other("Missing scroll action"))?
        .0;
    let mut attrs = children(action, "Attributes");
    let Some((_, properties)) = attrs.next() else {
        return Err(io::Error::other("Missing scroll attributes"));
    };
    require(
        attrs.next().is_none() && need(&properties.attrs, "Consume")? == "1",
        "Invalid scroll consumption",
    )?;
    Ok(need(&properties.attrs, "SkillID")?.to_owned())
}

pub fn read(root: &Path) -> io::Result<BTreeMap<Item, Root>> {
    let mut result = BTreeMap::new();
    let mut parents = BTreeMap::new();
    for &entry in BANKS {
        let nodes = bank(root, entry)?;
        for (i, n) in nodes
            .iter()
            .enumerate()
            .filter(|(_, n)| n.name == "GameObjects")
        {
            let Some(id) = n.attrs.get("MapKey") else {
                continue;
            };
            let Some(item) = ITEMS.into_iter().find(|s| s.root() == id) else {
                if id == "4ffd5c4b-4c56-4f05-a228-a33754bb1806" {
                    require(
                        parents.insert(id.clone(), n.attrs.clone()).is_none(),
                        "Duplicate scroll parent",
                    )?;
                }
                continue;
            };
            require(
                need(&n.attrs, "Type")? == "item"
                    && n.attrs.get("LevelName").is_none_or(String::is_empty),
                "Expected item root template",
            )?;
            let spell = item.school().map(|_| spell(&nodes, i)).transpose()?;
            let selected = Root {
                source: entry.1.into(),
                fields: n.attrs.clone(),
                spell,
                visual_from: id.clone(),
            };
            require(
                result.insert(item, selected).is_none(),
                "Duplicate item root",
            )?;
        }
    }
    for id in ITEMS {
        let selected = result
            .get_mut(&id)
            .ok_or_else(|| io::Error::other(format!("Missing {id:?} root")))?;
        if id.school().is_some() {
            let parent = need(&selected.fields, "ParentTemplateId")?;
            let base = parents
                .get(parent)
                .ok_or_else(|| io::Error::other("Missing magic scroll parent"))?;
            require(
                need(base, "Name")? == "BASE_BOOK_Scroll_Magic" && need(base, "Type")? == "item",
                "Unexpected scroll parent",
            )?;
            if !selected.fields.contains_key("VisualTemplate") {
                selected.visual_from = parent.into();
            }
            for field in ["VisualTemplate", "PhysicsTemplate"] {
                selected
                    .fields
                    .entry(field.to_owned())
                    .or_insert(need(base, field)?.to_owned());
            }
        }
    }
    Ok(result)
}

#[cfg(test)]
mod tests {
    use super::*;
    fn node(name: &str, parent: Option<usize>, fields: &[(&str, &str)]) -> Node {
        Node {
            name: name.into(),
            parent,
            attrs: fields.iter().map(|&(k, v)| (k.into(), v.into())).collect(),
        }
    }
    #[test]
    fn spell_uses_only_the_first_cast_in_its_own_peace_actions() {
        let mut nodes = vec![
            node("GameObjects", None, &[]),
            node("OnUsePeaceActions", Some(0), &[]),
            node("Action", Some(1), &[("ActionType", "33")]),
            node(
                "Attributes",
                Some(2),
                &[("Consume", "1"), ("SkillID", "wrong")],
            ),
            node("Action", Some(1), &[("ActionType", "12")]),
            node(
                "Attributes",
                Some(4),
                &[("Consume", "1"), ("SkillID", "first")],
            ),
            node("Action", Some(1), &[("ActionType", "12")]),
            node(
                "Attributes",
                Some(6),
                &[("Consume", "1"), ("SkillID", "later")],
            ),
            node("GameObjects", None, &[]),
        ];
        assert_eq!(spell(&nodes, 0).unwrap(), "first");
        assert!(spell(&nodes, 8).is_err());
        nodes[5].attrs.remove("Consume");
        assert!(spell(&nodes, 0).is_err());
    }
}
