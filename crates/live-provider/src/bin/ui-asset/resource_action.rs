//! Compile one declarative activation request for the native UI probe.
use super::{Node, Result};
use roxmltree::Document;

const TEMPLATE: &str = include_str!("../../../ui-main-menu/SaveListResource.xaml");

fn identifier(value: &str) -> bool {
    let mut bytes = value.bytes();
    bytes
        .next()
        .is_some_and(|ch| ch.is_ascii_alphabetic() || ch == b'_')
        && bytes.all(|ch| ch.is_ascii_alphanumeric() || ch == b'_')
}

pub(super) fn compile(node: &Node, xml: roxmltree::Node<'_, '_>) -> Result<String> {
    if !matches!(node.role.as_str(), "LSButton" | "LSToggleButton")
        || xml.tag_name().namespace() != Some("clr-namespace:ls;assembly=Code")
    {
        return Err("Resource activation requires a Larian button declaration".into());
    }
    let key = xml
        .attribute((super::XAML_NS, "Name"))
        .or_else(|| xml.attribute("Name"))
        .filter(|name| identifier(name))
        .ok_or("Missing simple control name")?;
    let style = xml
        .attribute("Style")
        .and_then(|value| value.strip_prefix("{StaticResource "))
        .and_then(|value| value.strip_suffix('}'))
        .filter(|name| identifier(name))
        .ok_or("Expected a named static button style")?;
    let binding = node
        .command
        .as_deref()
        .and_then(|value| value.strip_prefix("{Binding "))
        .and_then(|value| value.strip_suffix('}'))
        .filter(|path| path.split('.').all(identifier))
        .ok_or("Unsupported command binding expression")?;
    if node.command_parameter.is_some()
        || xml.children().any(|child| {
            child.is_element() && child.tag_name().name().ends_with(".CommandParameter")
        })
    {
        return Err("Use a direct control probe to forward a command parameter".into());
    }
    // Substitute only the source-controlled attributes. Selected identifiers
    // are validated above and cannot introduce XML or markup extensions.
    let source = TEMPLATE
        .replace(
            r#"x:Key="BigBrownButtonStyle""#,
            &format!(r#"x:Key="{style}""#),
        )
        .replace(
            r#"RightOperand="LoadGameButton""#,
            &format!(r#"RightOperand="{key}""#),
        )
        .replace(
            r#"Command="{Binding OpenLoadGameDialog}""#,
            &format!(r#"Command="{{Binding {binding}}}""#),
        );
    Document::parse(&source)?;
    Ok(source)
}
