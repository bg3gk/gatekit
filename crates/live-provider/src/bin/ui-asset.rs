//! Inspect declarative BG3 UI assets with the semantic SDK's normal selectors.
use gatekit_host::ui::{self, PackageResult};
use gatekit_host::ui::{Authority, Node, ParameterBinding, Selector, Snapshot, Surface};
use roxmltree::Document;
use sha2::{Digest, Sha256};
use std::{env, error::Error, fs, io, path::Path};

type Result<T> = std::result::Result<T, Box<dyn Error>>;
const XAML_NS: &str = "http://schemas.microsoft.com/winfx/2006/xaml";
const PRESENTATION_NS: &str = "http://schemas.microsoft.com/winfx/2006/xaml/presentation";
const BEHAVIORS_NS: &str = "http://schemas.microsoft.com/xaml/behaviors";
#[path = "ui-asset/loaded_action.rs"]
mod loaded_action;
#[path = "ui-asset/pack_resource.rs"]
mod pack_resource;
#[path = "ui-asset/resource_action.rs"]
mod resource_action;

struct EventCommand<'a> {
    event: &'a str,
    trigger: &'a str,
    interval_ms: Option<&'a str>,
    ticks: Option<&'a str>,
    conditional: bool,
    command: &'a str,
    parameter: Option<&'a str>,
    position: roxmltree::TextPos,
}

fn event_commands<'a>(owner: roxmltree::Node<'a, '_>) -> Vec<EventCommand<'a>> {
    let mut declarations = Vec::new();
    for triggers in owner
        .children()
        .filter(|n| n.has_tag_name((BEHAVIORS_NS, "Interaction.Triggers")))
    {
        for trigger in triggers.children().filter(|n| {
            n.is_element()
                && n.tag_name().namespace() == Some(BEHAVIORS_NS)
                && matches!(n.tag_name().name(), "EventTrigger" | "TimerTrigger")
        }) {
            let Some(event) = trigger.attribute("EventName") else {
                continue;
            };
            let conditional = trigger
                .children()
                .filter(|n| n.has_tag_name((BEHAVIORS_NS, "Interaction.Behaviors")))
                .flat_map(|n| n.children())
                .any(|n| n.has_tag_name((BEHAVIORS_NS, "ConditionBehavior")));
            for action in trigger
                .children()
                .filter(|n| n.has_tag_name((BEHAVIORS_NS, "InvokeCommandAction")))
            {
                if let Some(command) = action.attribute("Command") {
                    declarations.push(EventCommand {
                        event,
                        trigger: trigger.tag_name().name(),
                        interval_ms: trigger.attribute("MillisecondsPerTick"),
                        ticks: trigger.attribute("TotalTicks"),
                        conditional,
                        command,
                        parameter: action.attribute("CommandParameter"),
                        position: action.document().text_pos_at(action.range().start),
                    });
                }
            }
        }
    }
    declarations
}

fn node_key<'a>(node: roxmltree::Node<'a, '_>) -> Option<&'a str> {
    node.attribute((XAML_NS, "Name"))
        .or_else(|| node.attribute("Name"))
        .or_else(|| node.attribute((XAML_NS, "Key")))
}

fn parameter_binding(owner: roxmltree::Node<'_, '_>) -> Option<ParameterBinding> {
    if owner.attribute("CommandParameter").is_some() {
        return None;
    }
    let property_name = format!("{}.CommandParameter", owner.tag_name().name());
    let mut properties = owner.children().filter(|n| {
        n.is_element()
            && n.tag_name().namespace() == owner.tag_name().namespace()
            && n.tag_name().name() == property_name
    });
    let mut children = properties.next()?.children().filter(|n| n.is_element());
    let multi = children.next()?;
    if properties.next().is_some()
        || children.next().is_some()
        || !multi.has_tag_name((PRESENTATION_NS, "MultiBinding"))
        || multi
            .attributes()
            .any(|a| a.namespace().is_some() || a.name() != "Converter")
    {
        return None;
    }
    let mut sources = Vec::new();
    for binding in multi.children().filter(|n| n.is_element()) {
        if !binding.has_tag_name((PRESENTATION_NS, "Binding"))
            || binding.attributes().len() != 1
            || binding.children().any(|n| n.is_element())
        {
            return None;
        }
        sources.push(binding.attribute("Source")?.to_owned());
    }
    (!sources.is_empty()).then(|| ParameterBinding {
        converter: multi.attribute("Converter").map(str::to_owned),
        sources,
    })
}

fn snapshot(doc: &Document<'_>, digest: String, path: &Path) -> Result<Snapshot> {
    let root = doc.root_element();
    let surface = Surface {
        profile: "local-asset-catalogue".into(),
        process_instance: "offline XAML".into(),
        build: digest,
        surface: node_key(root)
            .unwrap_or_else(|| path.to_str().unwrap_or("unnamed asset"))
            .into(),
        player: 0,
        input_mode: "asset declaration".into(),
        generation: 0,
    };
    let nodes = root
        .descendants()
        .filter(|node| node.is_element())
        .map(|node| Node {
            id: node.id().get_usize() as u64,
            parent: node
                .parent_element()
                .map(|parent| parent.id().get_usize() as u64),
            role: node.tag_name().name().into(),
            key: node_key(node).map(String::from),
            text: None,
            visible: None,
            enabled: None,
            selected: None,
            bounds: None,
            command: node.attribute("Command").map(String::from),
            command_parameter: node.attribute("CommandParameter").map(String::from),
            parameter_binding: parameter_binding(node),
            actions: Default::default(),
        })
        .collect();
    Snapshot::new(surface, 0, 0, Authority::StaticAsset, None, nodes)
        .map_err(|e| io::Error::other(format!("Invalid asset tree: {e:?}")).into())
}

fn inspect(tree: &Snapshot, name: &str) -> Result<String> {
    use std::fmt::Write;
    match name {
        "root" => {
            let root = tree.nodes().next().ok_or("Missing UI root")?;
            Ok(format!(
                "{:?} {} {}",
                tree.authority,
                root.role,
                root.key.as_deref().unwrap_or("(unnamed)")
            ))
        }
        "load-game" => {
            let target = tree
                .query(&Selector {
                    role: Some("LSButton".into()),
                    command: Some("{Binding CustomEvent}".into()),
                    command_parameter: Some("LoadGameOpen".into()),
                    ..Selector::default()
                })
                .map_err(|e| format!("Load game selector: {e:?}"))?;
            let button = tree
                .inspect(&target)
                .map_err(|e| format!("Load game inspection: {e:?}"))?;
            Ok(button.key.clone().ok_or("Load game button has no key")?)
        }
        "parameter-bindings" => {
            let mut result = String::new();
            for role in ["LSButton", "LSGameCommandData"] {
                for node in tree.nodes().filter(|node| node.role == role) {
                    if let Some(binding) = &node.parameter_binding {
                        write!(
                            result,
                            "{} {} sources",
                            node.role,
                            binding.converter.as_deref().unwrap_or_default()
                        )?;
                        for source in &binding.sources {
                            write!(result, " [{source}]")?;
                        }
                        result.push('\n');
                    }
                }
            }
            Ok(result)
        }
        _ => Err("Expected root, load-game or parameter-bindings".into()),
    }
}

fn main() -> Result<()> {
    let mut args = env::args_os().skip(1);
    let path = args
        .next()
        .ok_or("Supply XAML_FILE or pack-resource. Use --help for the supported forms.")?;
    if path == "--help" {
        println!("ui-asset XAML_FILE [--role ROLE] [--key KEY] [--command COMMAND] [--parameter PARAMETER] [--parent ID]
ui-asset XAML_FILE --inspect root|load-game|parameter-bindings
ui-asset XAML_FILE --request REQUEST.json --emit-style-action NEW_XAML | --emit-loaded-action NEW_XAML | --emit-loaded-press NEW_XAML
ui-asset XAML_FILE --key CONTAINER --panel FRAGMENT --emit-panel NEW_XAML
ui-asset pack-resource GAME_PAK VERIFIED_BASE_PAK REQUEST.json LSLIB_TOOLS_DIR NEW_OUTPUT_DIRECTORY");
        return Ok(());
    }
    if path == "pack-resource" {
        return pack_resource::run(args.collect());
    }
    let path = Path::new(&path);
    let mut selector = Selector::default();
    let mut querying = false;
    let mut request = None;
    let mut inspection = None;
    let mut emit = None;
    let mut style_output = None;
    let mut panel = None;
    let mut panel_output = None;
    while let Some(flag) = args.next() {
        let value = args
            .next()
            .ok_or("Missing selector value")?
            .into_string()
            .map_err(|_| "Invalid Unicode selector")?;
        match flag.to_str() {
            Some("--role") if selector.role.is_none() => selector.role = Some(value),
            Some("--key") if selector.key.is_none() => selector.key = Some(value),
            Some("--command") if selector.command.is_none() => selector.command = Some(value),
            Some("--parameter") if selector.command_parameter.is_none() => {
                selector.command_parameter = Some(value)
            }
            Some("--parent") if selector.parent.is_none() => selector.parent = Some(value.parse()?),
            Some("--request") if request.is_none() => {
                request = Some(value);
                continue;
            }
            Some("--inspect") if inspection.is_none() => {
                inspection = Some(value);
                continue;
            }
            Some("--emit-loaded-action") if emit.is_none() => {
                emit = Some((value, loaded_action::Method::Command));
                continue;
            }
            Some("--emit-loaded-press") if emit.is_none() => {
                emit = Some((value, loaded_action::Method::ButtonPress));
                continue;
            }
            Some("--emit-style-action") if style_output.is_none() => {
                style_output = Some(value);
                continue;
            }
            Some("--panel") if panel.is_none() => {
                panel = Some(value);
                continue;
            }
            Some("--emit-panel") if panel_output.is_none() => {
                panel_output = Some(value);
                continue;
            }
            _ => return Err("Unknown or repeated selector option".into()),
        }
        querying = true;
    }
    let bytes = fs::read(path)?;
    if panel.is_some() != panel_output.is_some()
        || panel.is_some()
            && (request.is_some()
                || inspection.is_some()
                || emit.is_some()
                || style_output.is_some()
                || !querying)
    {
        return Err("A panel requires one selected source container, --panel FRAGMENT and --emit-panel NEW_XAML".into());
    }
    let hash = format!("{:x}", Sha256::digest(&bytes));
    let xml = std::str::from_utf8(&bytes)?.trim_start_matches('\u{feff}');
    let doc = Document::parse(xml)?;
    let tree = snapshot(&doc, hash.clone(), path)?;
    println!(
        "Static XAML asset {:?}, SHA-256 {hash}, {} elements",
        tree.surface.surface,
        tree.nodes().count()
    );
    if let Some(name) = inspection {
        if querying || request.is_some() || emit.is_some() || style_output.is_some() {
            return Err("Choose one read-only inspection".into());
        }
        println!("{}", inspect(&tree, &name)?);
        return Ok(());
    }
    if let Some(path) = request {
        if querying || (emit.is_some() && style_output.is_some()) {
            return Err("Choose a selector or a declarative activation request".into());
        }
        use std::io::Read;
        let mut source = Vec::new();
        fs::File::open(path)?
            .take(ui::ActionRequest::MAX_BYTES as u64 + 1)
            .read_to_end(&mut source)?;
        let plan = ui::ActionRequest::from_json(&source)?
            .resolve(&tree)
            .map_err(|e| format!("Action target: {e:?}"))?;
        match (plan, style_output, emit) {
            (
                PackageResult::Intent {
                    target,
                    action,
                    expected,
                    frames,
                },
                style_path,
                source_path,
            ) if action == "activate" && (style_path.is_some() || source_path.is_some()) => {
                use std::io::Write;
                let node = tree
                    .inspect(&target)
                    .map_err(|error| format!("{error:?}"))?;
                let declaration = doc
                    .descendants()
                    .find(|item| item.id().get_usize() as u64 == node.id)
                    .ok_or("Selected source declaration missing")?;
                let (output, resource) = match (style_path, source_path) {
                    (Some(output), None) => (output, resource_action::compile(node, declaration)?),
                    (None, Some((output, method))) => (
                        output,
                        loaded_action::compile(xml, declaration, node.command.as_deref(), method)?,
                    ),
                    _ => return Err("Select exactly one native output".into()),
                };
                let mut file = fs::File::create_new(output)?;
                file.write_all(resource.as_bytes())?;
                file.sync_all()?;
                println!(
                    "Staged native resource for {:?} from request SHA-256 {:x}; resource SHA-256 {:x}.",
                    node.key,
                    Sha256::digest(source),
                    Sha256::digest(resource)
                );
                println!(
                    "Pending live observation {:?}, deadline {frames} frames from activation. This build has no running game clock.",
                    expected
                );
            }
            _ => return Err("Select an activate request and one native output".into()),
        }
        return Ok(());
    }
    if style_output.is_some() {
        return Err("--emit-style-action requires --request REQUEST.json".into());
    }
    if !querying {
        if emit.is_some() {
            return Err("Select a unique control and its declared --command".into());
        }
        for node in tree.nodes().filter(|node| node.key.is_some()) {
            println!(
                "{}\tparent={:?}\t{}\t{:?}",
                node.id,
                node.parent,
                node.role,
                node.key.as_deref().unwrap()
            );
        }
        return Ok(());
    }
    let handle = tree
        .query(&selector)
        .map_err(|e| format!("Asset query: {e:?}"))?;
    let node = tree
        .inspect(&handle)
        .map_err(|e| format!("Asset inspection: {e:?}"))?;
    println!(
        "Node {} parent={:?} role={} key={:?}",
        node.id, node.parent, node.role, node.key
    );
    let declaration = doc
        .descendants()
        .find(|item| item.id().get_usize() as u64 == node.id)
        .ok_or("Source declaration missing")?;
    if let (Some(fragment), Some(output)) = (panel, panel_output) {
        use std::io::Write;
        if declaration.tag_name().namespace() != Some(PRESENTATION_NS)
            || !matches!(
                declaration.tag_name().name(),
                "Grid" | "StackPanel" | "DockPanel" | "Canvas"
            )
        {
            return Err("Expected a panel that can own multiple children".into());
        }
        let overlay = fs::read_to_string(fragment)?;
        let fragment = Document::parse(&overlay)?;
        for name in fragment
            .descendants()
            .filter_map(|n| n.attribute((XAML_NS, "Name")))
        {
            if doc
                .descendants()
                .any(|n| n.attribute((XAML_NS, "Name")) == Some(name))
            {
                return Err(format!("Panel name already exists: {name}").into());
            }
        }
        let result = loaded_action::append_property(
            xml,
            declaration,
            &overlay[fragment.root_element().range()],
        )?;
        Document::parse(&result)?;
        let mut file = fs::File::create_new(output)?;
        file.write_all(result.as_bytes())?;
        file.sync_all()?;
        println!(
            "Appended the selected panel. Source SHA-256 {hash}. Result SHA-256 {:x}",
            Sha256::digest(result)
        );
    }
    if let Some((output, method)) = emit {
        use std::io::Write;
        if selector.key.is_none() && selector.command.is_none() {
            return Err("Supply the selected --key or --command".into());
        }
        let command = selector.command.as_deref();
        let result = loaded_action::compile(xml, declaration, command, method)?;
        let mut file = fs::File::create_new(&output)?;
        if bytes.starts_with(&[0xef, 0xbb, 0xbf]) {
            file.write_all(&[0xef, 0xbb, 0xbf])?;
        }
        file.write_all(result.as_bytes())?;
        file.sync_all()?;
        println!(
            "Private qualification asset {output}. One invocation per Loaded event after five seconds, subject to the control's visibility and enabled state."
        );
    }
    for attribute in declaration.attributes() {
        println!("  {} = {:?}", attribute.name(), attribute.value());
    }
    if let Some(parameter) = &node.parameter_binding {
        println!(
            "  Declared MultiBinding converter={:?} ordered sources={:?}",
            parameter.converter, parameter.sources
        );
    }
    for binding in event_commands(declaration) {
        println!(
            "  Nested trigger declaration at {}:{}:{} event={:?} command={:?} parameter={:?} trigger={} conditional={}",
            path.display(),
            binding.position.row,
            binding.position.col,
            binding.event,
            binding.command,
            binding.parameter,
            binding.trigger,
            binding.conditional
        );
        if binding.trigger == "TimerTrigger" {
            println!(
                "  Declared timer interval_ms={:?} total_ticks={:?}",
                binding.interval_ms, binding.ticks
            );
        }
    }
    println!("Runtime properties and actions require a live adapter.");
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn nested_parameter_sources_require_the_owning_property_and_complete_simple_bindings() {
        let doc=Document::parse(r#"<Grid xmlns="http://schemas.microsoft.com/winfx/2006/xaml/presentation"
            xmlns:ls="clr-namespace:ls;assembly=Code">
            <ls:LSButton Command="Open"><ls:LSButton.CommandParameter><MultiBinding Converter="Pass">
                <Binding Source="first"/><Binding Source="{StaticResource second}"/>
            </MultiBinding></ls:LSButton.CommandParameter></ls:LSButton>
            <ls:LSButton><ls:LSButton.CommandParameter><MultiBinding><Binding Path="Context"/>
            </MultiBinding></ls:LSButton.CommandParameter></ls:LSButton>
        </Grid>"#).unwrap();
        let tree = snapshot(&doc, "unit".into(), Path::new("sample")).unwrap();
        let handles = tree
            .find_all(&Selector {
                role: Some("LSButton".into()),
                ..Default::default()
            })
            .unwrap();
        assert!(
            tree.inspect(&handles[1])
                .unwrap()
                .parameter_binding
                .is_none()
        );
        assert!(tree.nodes().next().unwrap().parameter_binding.is_none());
        let target = tree
            .query(&Selector {
                command: Some("Open".into()),
                ..Default::default()
            })
            .unwrap();
        let node = tree.inspect(&target).unwrap();
        assert!(node.command_parameter.is_none());
        assert_eq!(
            node.parameter_binding
                .as_ref()
                .unwrap()
                .converter
                .as_deref(),
            Some("Pass")
        );
        assert_eq!(
            inspect(&tree, "parameter-bindings").unwrap(),
            "LSButton Pass sources [first] [{StaticResource second}]\n"
        );
    }

    #[test]
    fn declarative_requests_match_the_reviewed_static_controls() {
        let xml = r#"<Grid xmlns:ls="clr-namespace:ls;assembly=Code">
          <ls:LSButton Name="LoadGameButton" Command="{Binding OpenLoadGameDialog}" Style="{StaticResource BigBrownButtonStyle}"/>
          <ls:LSButton Name="LoadButton" Command="{Binding CustomEvent}" CommandParameter="LoadGameOpen"/>
        </Grid>"#;
        let doc = Document::parse(xml).unwrap();
        let tree = snapshot(&doc, "unit".into(), Path::new("menu")).unwrap();
        assert_eq!(
            inspect(&tree, "root").unwrap(),
            "StaticAsset Grid (unnamed)"
        );
        assert_eq!(inspect(&tree, "load-game").unwrap(), "LoadButton");
        let open =
            ui::ActionRequest::from_json(include_bytes!("../../ui-main-menu/open-saves.json"))
                .unwrap();
        let PackageResult::Intent {
            target,
            action,
            expected,
            frames,
        } = open.resolve(&tree).unwrap()
        else {
            panic!()
        };
        assert_eq!((action.as_str(), frames), ("activate", 600));
        assert_eq!(expected.selector.key.as_deref(), Some("LoadGame"));
        assert_eq!(expected.state, ui::State::Present);
        let load = tree.inspect(&target).unwrap();
        assert_eq!(load.key.as_deref(), Some("LoadGameButton"));
        let xaml =
            resource_action::compile(load, doc.root_element().first_element_child().unwrap())
                .unwrap();
        assert_eq!(
            xaml,
            include_str!("../../ui-main-menu/SaveListResource.xaml")
        );
        let panel = include_str!("../../ui-main-menu/research-panel/Panel.xaml");
        let doc = Document::parse(panel).unwrap();
        let tree = snapshot(&doc, "unit".into(), Path::new("panel")).unwrap();
        let details = ui::ActionRequest::from_json(include_bytes!(
            "../../ui-main-menu/research-panel/open-details.json"
        ))
        .unwrap();
        let PackageResult::Intent {
            target,
            action,
            expected,
            frames,
        } = details.resolve(&tree).unwrap()
        else {
            panic!()
        };
        assert_eq!((action.as_str(), frames), ("activate", 600));
        assert_eq!(
            expected.selector.key.as_deref(),
            Some("GateKitResearchResult")
        );
        assert_eq!(expected.state, ui::State::Visible(true));
        let toggle = tree.inspect(&target).unwrap();
        assert_eq!(toggle.key.as_deref(), Some("GateKitResearchDetails"));
        let declaration = doc
            .descendants()
            .find(|item| item.id().get_usize() as u64 == toggle.id)
            .unwrap();
        let xaml =
            loaded_action::compile(panel, declaration, None, loaded_action::Method::ButtonPress)
                .unwrap();
        assert_eq!(xaml.matches("KeyPressAction").count(), 2);
    }

    #[test]
    fn nested_commands_belong_to_their_declaring_control() {
        let doc = Document::parse(r#"<Combo xmlns:b="http://schemas.microsoft.com/xaml/behaviors">
            <b:Interaction.Triggers><b:EventTrigger EventName="SelectionChanged">
                <b:InvokeCommandAction Command="{Binding ValueChanged}" CommandParameter="{Binding .}"/>
                <b:InvokeCommandAction Command="Refresh"/>
                <InvokeCommandAction Command="DifferentNamespace"/>
            </b:EventTrigger></b:Interaction.Triggers>
            <Child><b:Interaction.Triggers><b:EventTrigger EventName="Loaded">
                <b:InvokeCommandAction Command="OtherControl"/>
            </b:EventTrigger></b:Interaction.Triggers></Child>
        </Combo>"#).unwrap();
        let bindings = event_commands(doc.root_element());
        assert_eq!(bindings.len(), 2);
        assert_eq!(bindings[0].event, "SelectionChanged");
        assert_eq!(bindings[0].command, "{Binding ValueChanged}");
        assert_eq!(bindings[0].parameter, Some("{Binding .}"));
        assert_eq!(bindings[0].position.row, 3);
        assert_eq!(bindings[1].parameter, None);
    }

    #[test]
    fn identifies_the_native_load_list_trial_as_a_guarded_one_shot() {
        let doc = Document::parse(include_str!("../../ui-main-menu/OpenLoadList.xaml")).unwrap();
        let bindings = event_commands(doc.root_element());
        assert_eq!(bindings.len(), 1);
        let trigger = &bindings[0];
        assert_eq!((trigger.event, trigger.trigger), ("Loaded", "TimerTrigger"));
        assert_eq!(
            (trigger.interval_ms, trigger.ticks),
            (Some("3000"), Some("1"))
        );
        assert!(trigger.conditional);
        assert_eq!(trigger.command, "{Binding OpenLoadGameDialog}");
    }
}
