use roxmltree::{Document, Node};
use sha2::{Digest, Sha256};
use std::{env, fs::File, io::Read, path::Path, process::ExitCode};

#[cfg(test)]
#[path = "review-anubis-canary/tests.rs"]
mod tests;

const LIMIT: u64 = 1024 * 1024;
const CARRIER: &str = "8b264254-c193-47d5-ae34-c92cb18817e1";
const TEMPLATE: &str = "f156dd4e-0e50-4662-a2fb-d271209b5e80";
const CONFIG: &str = "GateKitAnubisCanary";
const STATE: &str = "DefaultCharacter.nodes.Idle.GateKitAnubisCanary";
const ACTION: &str = "DefaultCharacter.nodes.Idle.GateKitAnubisCanary.nodes.Emit";
type LsxNode<'a> = Node<'a, 'a>;
type Result<T> = std::result::Result<T, String>;

fn unique<T>(mut items: impl Iterator<Item = T>, label: &str) -> Result<T> {
    let item = items.next().ok_or_else(|| format!("missing {label}"))?;
    if items.next().is_some() {
        return Err(format!("ambiguous {label}"));
    }
    Ok(item)
}

fn children<'a>(node: LsxNode<'a>, id: &'a str) -> impl Iterator<Item = LsxNode<'a>> {
    node.children()
        .filter(|child| child.has_tag_name("children"))
        .flat_map(|container| container.children())
        .filter(move |child| child.has_tag_name("node") && child.attribute("id") == Some(id))
}

fn value<'a>(node: LsxNode<'a>, id: &str, kind: &str) -> Result<&'a str> {
    let attribute = unique(
        node.children()
            .filter(|child| child.has_tag_name("attribute") && child.attribute("id") == Some(id)),
        id,
    )?;
    if attribute.attribute("type") != Some(kind) {
        return Err(format!("unexpected type for {id}"));
    }
    attribute
        .attribute("value")
        .ok_or_else(|| format!("missing value for {id}"))
}

fn equals(node: LsxNode<'_>, id: &str, expected: &str) -> bool {
    node.children().any(|child| {
        child.has_tag_name("attribute")
            && child.attribute("id") == Some(id)
            && child.attribute("value") == Some(expected)
    })
}

fn index(node: LsxNode<'_>, id: &str, kind: &str) -> Result<usize> {
    let n = value(node, id, kind)?
        .parse::<u32>()
        .map_err(|_| format!("invalid index {id}"))?;
    if kind == "int32" && n > i32::MAX as u32 {
        return Err(format!("index {id} exceeds int32"));
    }
    Ok(n as usize)
}

fn region<'a>(doc: &'a Document<'_>, id: &str) -> Result<LsxNode<'a>> {
    let root = doc.root_element();
    if !root.has_tag_name("save") {
        return Err("expected decoded LSX save".into());
    }
    let region = unique(
        root.children()
            .filter(|node| node.has_tag_name("region") && node.attribute("id") == Some(id)),
        id,
    )?;
    unique(
        region
            .children()
            .filter(|node| node.has_tag_name("node") && node.attribute("id") == Some(id)),
        id,
    )
}

fn row(node: LsxNode<'_>) -> u32 {
    node.document().text_pos_at(node.range().start).row
}

fn verify_positive(doc: &Document<'_>, event: bool) -> Result<()> {
    let settings = region(doc, "ModuleSettings")?;
    let settings = unique(
        children(settings, "ModuleSettings"),
        "inner module settings",
    )?;
    let mods = unique(children(settings, "Mods"), "mods")?;
    let carrier = unique(
        children(mods, "ModuleShortDesc").filter(|node| equals(*node, "UUID", CARRIER)),
        "GateKitEffect carrier",
    )?;
    if value(carrier, "UUID", "guid")? != CARRIER
        || value(carrier, "Folder", "LSString")? != "GateKitEffect"
    {
        return Err("carrier identity mismatch".into());
    }

    let characters = region(doc, "Characters")?;
    let factory = unique(
        children(characters, "CharacterFactory"),
        "character factory",
    )?;
    let placement = unique(children(factory, "Creators"), "creators")?;
    let creator = unique(
        children(placement, "Creator").filter(|node| equals(*node, "TemplateID", TEMPLATE)),
        "canary creator",
    )?;
    let entity = value(creator, "Entity", "guid")?;
    if value(creator, "TemplateID", "FixedString")? != TEMPLATE
        || entity.len() != 36
        || entity == "00000000-0000-0000-0000-000000000000"
        || !entity.bytes().enumerate().all(|(i, ch)| match i {
            8 | 13 | 18 | 23 => ch == b'-',
            _ => ch.is_ascii_hexdigit(),
        })
    {
        return Err("invalid actor identity".into());
    }
    unique(
        children(placement, "Creator").filter(|node| equals(*node, "Entity", entity)),
        "canary creator entity",
    )?;

    let framework = region(doc, "AnubisFramework")?;
    let component = unique(
        children(framework, "Component").filter(|node| equals(*node, "Handle", entity)),
        "Anubis component for canary entity",
    )?;
    if value(component, "Handle", "guid")? != entity
        || value(component, "ConfigName", "LSString")? != CONFIG
    {
        return Err("Anubis component identity mismatch".into());
    }
    unique(
        children(framework, "Component").filter(|node| equals(*node, "ConfigName", CONFIG)),
        "component with canary config",
    )?;
    let tree_index = index(component, "TreeIndex", "int32")?;
    for other in children(framework, "Component").filter(|other| *other != component) {
        if index(other, "TreeIndex", "int32")? == tree_index {
            return Err("ambiguous ownership of canary tree".into());
        }
    }
    let tree = children(framework, "Tree")
        .nth(tree_index)
        .ok_or("canary tree index out of range")?;
    if !event && value(tree, "SelectedNode", "LSString")? != ACTION {
        return Err("canary tree did not select Emit".into());
    }
    let state = unique(
        children(tree, "State").filter(|node| equals(*node, "Path", STATE)),
        "canary state",
    )?;
    if value(state, "Path", "LSString")? != STATE || value(state, "Initialized", "bool")? != "True"
    {
        return Err("canary state did not initialize".into());
    }
    let indices = unique(
        children(state, "ValueIndices"),
        "canary state value indices",
    )?;
    let begin = index(indices, "Begin", "int32")?;
    let count = index(indices, "Count", "int32")?;
    let variables: Vec<_> = children(framework, "Variable").collect();
    let end = begin
        .checked_add(count)
        .ok_or("canary state variable range overflow")?;
    let scope = variables
        .get(begin..end)
        .ok_or("canary state variable range out of bounds")?;
    println!(
        "carrier={CARRIER} row={} template={TEMPLATE} row={} entity={entity} component row={} tree[{tree_index}] row={}",
        row(carrier),
        row(creator),
        row(component),
        row(tree),
    );
    let markers: &[&str] = if event {
        &["eventSent", "eventReceived"]
    } else {
        &["played"]
    };
    for marker in markers {
        verify_marker(framework, scope, marker)?;
    }
    Ok(())
}

fn verify_marker(framework: LsxNode<'_>, scope: &[LsxNode<'_>], name: &str) -> Result<()> {
    let variable = unique(
        scope
            .iter()
            .copied()
            .filter(|node| equals(*node, "Name", name)),
        name,
    )?;
    if value(variable, "Name", "LSString")? != name {
        return Err(format!("{name} variable name mismatch"));
    }
    let reference = unique(children(variable, "Value"), "marker reference")?;
    if value(reference, "Kind", "int16")? != "0" {
        return Err(format!("{name} reference is not a scalar"));
    }
    let scalar_index = index(reference, "Index", "uint32")?;
    let scalar = children(framework, "Scalar")
        .nth(scalar_index)
        .ok_or("marker scalar index out of range")?;
    let pointer = unique(
        children(scalar, "DataIndex"),
        "marker scalar data reference",
    )?;
    let data_index = index(pointer, "DataIndex", "int32")?;
    let entry_index = index(pointer, "EntryIndex", "int32")?;
    let data = children(framework, "Data")
        .nth(data_index)
        .ok_or("marker data index out of range")?;
    if value(data, "TypeName", "LSString")? != "Boolean" {
        return Err(format!("{name} marker is not Boolean"));
    }
    let entry = children(data, "Entry")
        .nth(entry_index)
        .ok_or("marker entry index out of range")?;
    if value(entry, "Value", "int8")? != "1" {
        return Err(format!("{name} is not true"));
    }
    println!(
        "{name} row={} -> Scalar[{scalar_index}] row={} -> Data[{data_index}] row={} -> Boolean Entry[{entry_index}] row={} true",
        row(variable),
        row(scalar),
        row(data),
        row(entry),
    );
    Ok(())
}

fn read(path: &Path) -> Result<String> {
    let file = File::open(path).map_err(|error| format!("{}: {error}", path.display()))?;
    let mut bytes = Vec::new();
    file.take(LIMIT + 1)
        .read_to_end(&mut bytes)
        .map_err(|error| error.to_string())?;
    if bytes.len() as u64 > LIMIT {
        return Err(format!("{} exceeds {LIMIT} bytes", path.display()));
    }
    println!("{} SHA-256 {:x}", path.display(), Sha256::digest(&bytes));
    String::from_utf8(bytes).map_err(|error| error.to_string())
}

fn compare(baseline: &str, positive: &str, event: bool) -> Result<()> {
    let baseline = Document::parse(baseline).map_err(|error| error.to_string())?;
    region(&baseline, "ModuleSettings")?;
    region(&baseline, "Characters")?;
    if baseline.descendants().any(|node| {
        node.has_tag_name("attribute")
            && matches!(
                node.attribute("value"),
                Some(CARRIER | TEMPLATE | CONFIG | STATE | ACTION)
            )
    }) {
        return Err("baseline includes a canary marker".into());
    }
    let positive = Document::parse(positive).map_err(|error| error.to_string())?;
    verify_positive(&positive, event)
}

fn run() -> Result<()> {
    let args: Vec<_> = env::args_os().skip(1).collect();
    let (event, baseline, positive) = match args.as_slice() {
        [baseline, positive] => (false, baseline, positive),
        [option, baseline, positive] if option == "--event" => (true, baseline, positive),
        _ => {
            return Err(
                "usage: review-anubis-canary [--event] BASELINE_LEVEL.lsx POSITIVE_LEVEL.lsx"
                    .into(),
            );
        }
    };
    let baseline = read(Path::new(baseline))?;
    let positive = read(Path::new(positive))?;
    compare(&baseline, &positive, event)?;
    if event {
        println!(
            "Both event flags were set in the same saved state. Verify receiver execution independently."
        );
    } else {
        println!(
            "The saved character selected Emit with played=true. Verify the package identity and animation independently."
        );
    }
    Ok(())
}

fn main() -> ExitCode {
    if let Err(error) = run() {
        eprintln!("review-anubis-canary: {error}");
        return ExitCode::FAILURE;
    }
    ExitCode::SUCCESS
}
