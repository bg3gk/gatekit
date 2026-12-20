//! Resolve localized answer handles to graph nodes in both representations.
//! A structural path cannot say which conditions pass in a live conversation.
use super::*;
use std::collections::{BTreeMap, VecDeque};
mod labels;
mod observed;
pub(crate) use labels::localized;
pub(crate) use observed::read as observe;

const ANSWERS: [&str; 2] = [
    "hd6d77cbbg5c4cg4ef4gbe4cg7f0d5e686f05",
    "h06b78688g9508g4d5bg8a6aga3e071b6e421",
];

fn contains(value: &Value, handle: &str) -> bool {
    match value {
        Value::Array(entries) => entries.iter().any(|v| contains(v, handle)),
        Value::Object(fields) => {
            fields.get("handle").is_some_and(|h| h == handle)
                || fields.values().any(|v| contains(v, handle))
        }
        _ => false,
    }
}

fn field<'a>(row: &'a Value, key: &str) -> io::Result<&'a str> {
    row[key]["value"]
        .as_str()
        .ok_or_else(|| io::Error::other(format!("Missing dialog {key}")))
}

fn route<'a>(
    graph: &BTreeMap<&'a str, Vec<&'a str>>,
    start: &'a str,
    end: &str,
) -> io::Result<Vec<&'a str>> {
    let mut previous = BTreeMap::from([(start, None)]);
    let mut pending = VecDeque::from([start]);
    while let Some(current) = pending.pop_front() {
        if current == end {
            let mut path = vec![current];
            while let Some(from) = previous[path.last().unwrap()] {
                path.push(from);
            }
            path.reverse();
            return Ok(path);
        }
        for &child in graph
            .get(current)
            .ok_or_else(|| io::Error::other("Missing dialog child"))?
        {
            if let std::collections::btree_map::Entry::Vacant(slot) = previous.entry(child) {
                slot.insert(Some(current));
                pending.push_back(child);
            }
        }
    }
    Err(io::Error::other(format!(
        "No path between operation answers {start} and {end}"
    )))
}

pub(super) fn surgery(dialog: &Value, tree: &[Node]) -> io::Result<Value> {
    let nodes = dialog["nodes"][0]["node"]
        .as_array()
        .ok_or_else(|| io::Error::other("Missing operation nodes"))?;
    let mut graph = BTreeMap::new();
    let mut answers = BTreeMap::new();
    for node in nodes {
        let id = field(node, "UUID")?;
        let mut children = node["children"][0]["child"]
            .as_array()
            .into_iter()
            .flatten()
            .map(|row| field(row, "UUID"))
            .collect::<io::Result<Vec<_>>>()?;
        if node["constructor"]["value"] == "Jump" {
            let target = field(node, "jumptarget")?;
            let compiled = one(tree, "node", "UUID", id)?;
            require(
                need(compiled, "jumptarget")? == target,
                "Jump target mismatch",
            )?;
            children.push(target);
        }
        require(
            graph.insert(id, children).is_none(),
            "Duplicate dialog node",
        )?;
        for handle in ANSWERS {
            if contains(&node["TaggedTexts"], handle) {
                let compiled = one(tree, "node", "UUID", id)?;
                let kind = field(node, "constructor")?;
                require(
                    need(compiled, "constructor")? == kind,
                    "Compiled answer type mismatch",
                )?;
                let speaker = need(compiled, "speaker")?;
                require(
                    kind == "TagQuestion" && speaker == "1",
                    "Expected an answer by the second speaker",
                )?;
                require(
                    answers.insert(handle, (id, kind, speaker)).is_none(),
                    "Ambiguous localization handle",
                )?;
            }
        }
    }
    require(answers.len() == 2, "Missing operation answers")?;
    let [first, last] = ANSWERS.map(|h| answers[h].0);
    let path = route(&graph, first, last)?;
    let mut jumps = Vec::new();
    for &id in &path {
        let compiled = one(tree, "node", "UUID", id)?;
        if need(compiled, "constructor")? == "Jump" {
            jumps.push(json!({"node":id,"target":need(compiled,"jumptarget")?,"point":need(compiled,"jumptargetpoint")?}));
        }
    }
    let nodes = ANSWERS.map(|handle| {
        let (id, kind, speaker) = answers[handle];
        json!({"handle":handle,"node":id,"kind":kind,"speaker":speaker})
    });
    Ok(json!({"answers":nodes,"path":path,"jumps":jumps}))
}

#[test]
fn conversation_paths_handle_cycles_but_require_connected_answers() {
    let mut graph = BTreeMap::from([
        ("first", vec!["line"]),
        ("line", vec!["first", "last"]),
        ("last", vec![]),
    ]);
    assert_eq!(
        route(&graph, "first", "last").unwrap(),
        ["first", "line", "last"]
    );
    graph.insert("line", vec!["first"]);
    assert!(route(&graph, "first", "last").is_err());
    graph.insert("line", vec!["unknown"]);
    assert!(route(&graph, "first", "last").is_err());
}
