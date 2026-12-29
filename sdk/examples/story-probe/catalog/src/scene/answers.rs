//! Read the stock dialogue controls without granting action authority.
use super::*;
use roxmltree::{Document, Node, ParsingOptions};

const INPUTS: [(&str, &str); 3] = [
    (
        "Mods/MainUI/GUI/Pages/Dialogue.xaml",
        "702ffff66b78648f75222a8cd049c10735ec8e9e04c614dfa180a747721f2d14",
    ),
    (
        "Mods/MainUI/GUI/Pages/Dialogue_c.xaml",
        "75b537f83fb85745620ca451ae2ff0fa1954167112f9e9fbcdc90dce2d4ecc02",
    ),
    (
        "Public/Game/GUI/Library/DialogueTemplates.xaml",
        "7999eae856c487680c0913014129a75b7af5fa3d2ff95da2d88000fd92f790e4",
    ),
];

const XAML: &str = "http://schemas.microsoft.com/winfx/2006/xaml";
const NAME: (&str, &str) = (XAML, "Name");
const KEY: (&str, &str) = (XAML, "Key");
const LS: &str = "clr-namespace:ls;assembly=Code";
const WPF: &str = "http://schemas.microsoft.com/winfx/2006/xaml/presentation";
const ACTIVE: &str = "CurrentPlayer.SelectedCharacter.PlayerCharacterProperties.ActiveDialogue";
const LIST_STYLE: &str = "AnswerListboxItem";
const TEMPLATE: &str = "Dialogue.BodyAndAnswersContainer";

fn unique<'a, 'b>(
    scope: Node<'a, 'b>,
    tag: (&str, &str),
    accept: impl Fn(Node<'a, 'b>) -> bool,
) -> io::Result<Node<'a, 'b>> {
    let mut all = scope
        .descendants()
        .filter(|n| n.has_tag_name(tag) && accept(*n));
    all.next()
        .filter(|_| all.next().is_none())
        .ok_or_else(|| io::Error::other(format!("Missing or ambiguous {}", tag.1)))
}

fn line(node: Node<'_, '_>) -> u32 {
    node.document().text_pos_at(node.range().start).row
}

fn page(root: Node<'_, '_>, pad: bool) -> io::Result<Value> {
    let name = if pad { "Dialogue_c" } else { "Dialogue" };
    require(
        root.has_tag_name((LS, "UIWidget"))
            && root.attribute(NAME) == Some(name)
            && root.attribute((LS, "UIWidget.ContextName")) == Some("Dialogue"),
        "Unexpected dialogue page or context",
    )?;
    let style = format!("{{StaticResource {TEMPLATE}}}");
    let control = unique(root, (WPF, "Control"), |n| {
        n.attribute("Template") == Some(style.as_str())
    })?;
    let event = if pad { "UIAccept" } else { "UISelectSlot1" };
    let input = unique(root, (LS, "LSInputBinding"), |n| {
        n.attribute("BoundEvent") == Some(event)
    })?;
    let trigger = format!("{{Binding {ACTIVE}.ShowAnswers}}");
    if pad {
        require(
            input.attribute("Command") == Some("{Binding SelectorEnterCommand}")
                && input.attribute("CommandParameter") == Some("{Binding PlayerId}")
                && input.attribute("IsEnabled") == Some(trigger.as_str()),
            "Unexpected controller confirmation gate",
        )?;
    } else {
        let hidden = format!(
            "{{Binding {ACTIVE}.ShowAnswers, Converter={{StaticResource InvertBoolConverter}}, Mode=OneWay}}"
        );
        require(
            input.attribute("Style") == Some("{StaticResource Dialogue.ContinueBinding}")
                && input.attribute("IsEnabled") == Some(hidden.as_str()),
            "Unexpected continue binding",
        )?;
    }
    Ok(
        json!({"name":name,"context":"Dialogue","template_line":line(control),"input":{"line":line(input),"event":event,"command":input.attribute("Command"),"parameter":input.attribute("CommandParameter"),"style":input.attribute("Style"),"enabled":input.attribute("IsEnabled")}}),
    )
}

fn controls(root: Node<'_, '_>) -> io::Result<Value> {
    let template = unique(root, (WPF, "ControlTemplate"), |n| {
        n.attribute(KEY) == Some(TEMPLATE)
    })?;
    let panel = unique(template, (WPF, "Grid"), |n| {
        n.attribute(NAME) == Some("AnswersContainer")
    })?;
    let source = format!("{{Binding {ACTIVE}}}");
    require(
        panel.attribute("DataContext") == Some(source.as_str()),
        "Unexpected dialogue data context",
    )?;
    let decision = unique(panel, (WPF, "DataTrigger"), |n| {
        n.attribute("Binding") == Some("{Binding ShowAnswers}")
    })?;
    let visible = unique(decision, (WPF, "Setter"), |n| {
        n.attribute("Property") == Some("Visibility")
    })?;
    require(
        decision.attribute("Value") == Some("True")
            && visible.attribute("Value") == Some("Visible"),
        "Wrong answer visibility gate",
    )?;
    let rows = unique(panel, (LS, "LSListBox"), |n| {
        n.attribute(NAME) == Some("answerList")
    })?;
    let style = format!("{{StaticResource {LIST_STYLE}}}");
    require(
        rows.attribute("ItemsSource") == Some("{Binding Answers}")
            && rows.attribute("ItemContainerStyle") == Some(style.as_str())
            && rows.attribute("SelectedItem") == Some("{Binding LocalHighlightedAnswer}"),
        "Unexpected answer collection",
    )?;
    let continuation = unique(panel, (LS, "LSListBoxItem"), |n| {
        n.attribute("DataContext") == Some("{Binding ContinueAnswer}")
    })?;
    require(
        continuation.attribute("Style") == Some(style.as_str())
            && !continuation.ancestors().any(|n| n == rows),
        "Continue row is not separate",
    )?;
    let item = unique(root, (WPF, "Style"), |n| {
        n.attribute(KEY) == Some(LIST_STYLE)
    })?;
    let answer = unique(item, (WPF, "Grid"), |n| {
        n.attribute(NAME) == Some("AnswerRoot")
    })?;
    let button = unique(answer, (LS, "LSButton"), |n| {
        n.attribute("BoundEvent") == Some("{Binding BoundEvent}")
    })?;
    require(
        button.attribute("Command")
            == Some(
                "{Binding DataContext.SelectAnswerCommand, RelativeSource={RelativeSource AncestorType={x:Type ls:UIWidget}}}",
            )
            && button.attribute("CommandParameter") == Some("{Binding .}"),
        "Unexpected answer target or payload",
    )?;
    let prefix = unique(answer, (WPF, "TextBlock"), |n| {
        n.attribute("Name") == Some("AnswerTextPrefix")
    })?;
    let number = unique(prefix, (WPF, "Run"), |n| {
        n.attribute("Text")
            == Some(
                "{Binding AnswerIdx, Converter={StaticResource AddConverter}, ConverterParameter='1'}",
            )
    })?;
    let label = unique(answer, (WPF, "TextBlock"), |n| {
        n.attribute(NAME) == Some("AnswerText")
    })?;
    let content = unique(label, (LS, "CtxTransStringRunGeneratorBehavior"), |n| {
        n.attribute("Source") == Some("{Binding CtxAnswer}")
    })?;
    let disabled = unique(item, (WPF, "DataTrigger"), |n| {
        n.attribute("Binding") == Some("{Binding Enabled}") && n.attribute("Value") == Some("False")
    })?;
    let appearance = unique(disabled, (WPF, "Setter"), |_| true)?;
    require(
        appearance.attribute("TargetName") == Some("AnswerText")
            && appearance.attribute("Property") == Some("Foreground")
            && appearance.attribute("Value") == Some("{StaticResource Dialogue.Answer.Disabled}"),
        "Unexpected disabled item rendering",
    )?;
    Ok(json!({
        "template":TEMPLATE,"context":{"line":line(panel),"path":ACTIVE},
        "visible":{"line":line(decision),"property":"ShowAnswers"},
        "list":{"line":line(rows),"name":"answerList","source":"Answers","selection":"LocalHighlightedAnswer","style":LIST_STYLE},
        "continue":{"line":line(continuation),"source":"ContinueAnswer","style":LIST_STYLE},
        "item":{
            "binding":{"line":line(button),"event":"BoundEvent","command":"SelectAnswerCommand","parameter":"current item"},
            "prefix":{"line":line(number),"index":"AnswerIdx","add":1},
            "label":{"line":line(content),"source":"CtxAnswer"},
            "disabled":{"line":line(disabled),"property":"Enabled","effect":"AnswerText.Foreground"}
        }
    }))
}

fn audit(data: &Path) -> io::Result<Value> {
    let name = "Game.pak";
    let mut pak = Archive::open(&data.join(name))?;
    let mut report = json!({"authority":"StaticAsset","archive":name,"build":gatekit_game::player::BUILD,"scope":"Stock bindings only. Live player, instance, visibility, availability and dispatch remain unverified."});
    let mut hashes = Fields::new();
    for ((path, expected), part) in INPUTS
        .into_iter()
        .zip(["keyboard", "controller", "controls"])
    {
        let bytes = pak.read_bounded(path, 2 << 20)?;
        require(
            digest(&bytes) == expected,
            "Unverified dialogue UI resource",
        )?;
        let src = std::str::from_utf8(&bytes).map_err(io::Error::other)?;
        let doc = Document::parse_with_options(
            src,
            ParsingOptions {
                nodes_limit: 100_000,
                ..Default::default()
            },
        )
        .map_err(io::Error::other)?;
        let root = doc.root_element();
        report[part] = match part {
            "controls" => controls(root)?,
            _ => page(root, part == "controller")?,
        };
        report[part]["path"] = json!(path);
        hashes.insert(path.into(), expected.into());
    }
    check_overrides(data, &hashes)?;
    report["resources"] = json!(hashes);
    Ok(report)
}

pub fn read(data: &Path) -> io::Result<()> {
    println!("{}", serde_json::to_string_pretty(&audit(data)?)?);
    Ok(())
}

#[test]
#[ignore = "Requires the verified Game.pak and stock patch set"]
fn separate_live_answers_from_continue_and_disabled_styling() -> io::Result<()> {
    let data = std::env::var_os("GATEKIT_BG3_DATA")
        .ok_or_else(|| io::Error::other("Set GATEKIT_BG3_DATA"))?;
    let observation = audit(Path::new(&data))?;
    let controls = &observation["controls"];
    assert_eq!(observation["authority"], "StaticAsset");
    assert_eq!(controls["list"]["source"], "Answers");
    assert_eq!(controls["continue"]["source"], "ContinueAnswer");
    assert_eq!(
        controls["item"]["disabled"]["effect"],
        "AnswerText.Foreground"
    );
    assert_eq!(
        observation["controller"]["input"]["command"],
        "{Binding SelectorEnterCommand}"
    );
    assert_eq!(observation["keyboard"]["input"]["event"], "UISelectSlot1");
    Ok(())
}
