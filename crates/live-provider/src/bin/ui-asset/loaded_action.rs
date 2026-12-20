//! Generate a private qualification variant of a selected, named command control.
//! All surrounding layout, resource precedence and original bindings remain local.
use super::{BEHAVIORS_NS, Result, XAML_NS};
use roxmltree::{Document, Node};

pub(super) fn append_property(xml: &str, element: Node<'_, '_>, extra: &str) -> Result<String> {
    let span = element.range();
    let original = &xml[span.clone()];
    let (before, after, insert);
    if let Some(open) = original.strip_suffix("/>") {
        let end = open[1..]
            .find(char::is_whitespace)
            .map_or(open.len(), |n| n + 1);
        let qualified_name = &open[1..end];
        before = span.end - 2;
        after = span.end;
        insert = format!(">{extra}</{qualified_name}>");
    } else {
        let close = original.rfind("</").ok_or("Missing element close")?;
        before = span.start + close;
        after = before;
        insert = extra.into();
    }
    Ok(format!("{}{}{}", &xml[..before], insert, &xml[after..]))
}

#[derive(Clone, Copy)]
pub(super) enum Method {
    Command,
    ButtonPress,
}

pub(super) fn compile(
    xml: &str,
    control: Node<'_, '_>,
    expected_command: Option<&str>,
    method: Method,
) -> Result<String> {
    if control.attribute("Command") != expected_command
        || expected_command.is_some_and(|c| c.trim().is_empty())
        || matches!(method, Method::Command) && expected_command.is_none()
    {
        return Err("Explicit command must match the selected control".into());
    }
    let name = control
        .attribute((XAML_NS, "Name"))
        .or_else(|| control.attribute("Name"))
        .ok_or("A loaded-action probe requires a named control")?;
    if name.is_empty()
        || !name
            .bytes()
            .all(|ch| ch.is_ascii_alphanumeric() || ch == b'_')
    {
        return Err("Control name cannot be used in an ElementName binding".into());
    }
    let mut collections = control
        .children()
        .filter(|n| n.has_tag_name((BEHAVIORS_NS, "Interaction.Triggers")));
    let collection = collections.next();
    if collections.next().is_some() {
        return Err("Ambiguous trigger collection".into());
    }
    // Bind the control's resolved ICommand and parameter. A binding evaluated
    // on a different data context could otherwise silently select another row.
    let action = match method {
        Method::Command => format!(
            r#"<gk:InvokeCommandAction Command="{{Binding Command, ElementName={name}}}" CommandParameter="{{Binding CommandParameter, ElementName={name}}}"/>"#
        ),
        Method::ButtonPress => {
            if control.tag_name().namespace() != Some("clr-namespace:ls;assembly=Code")
                || !matches!(control.tag_name().name(), "LSButton" | "LSToggleButton")
            {
                return Err("KeyPressAction requires a Larian button".into());
            }
            r#"<engine:KeyPressAction KeyDown="True"/><engine:KeyPressAction KeyDown="False"/>"#
                .into()
        }
    };
    let trigger = format!(
        r#"
      <gk:TimerTrigger xmlns:gk="{BEHAVIORS_NS}" xmlns:engine="clr-namespace:ls;assembly=Code" EventName="Loaded" MillisecondsPerTick="5000" TotalTicks="1">
        <gk:Interaction.Behaviors>
          <gk:ConditionBehavior>
            <gk:ConditionalExpression ForwardChaining="And">
              <gk:ComparisonCondition LeftOperand="{{Binding IsEnabled, ElementName={name}}}" Operator="Equal" RightOperand="True"/>
              <gk:ComparisonCondition LeftOperand="{{Binding Visibility, ElementName={name}}}" Operator="Equal" RightOperand="Visible"/>
            </gk:ConditionalExpression>
          </gk:ConditionBehavior>
        </gk:Interaction.Behaviors>
        {action}
      </gk:TimerTrigger>
    "#
    );
    let result = if let Some(existing) = collection {
        append_property(xml, existing, &trigger)?
    } else {
        append_property(
            xml,
            control,
            &format!(
                r#"<gk:Interaction.Triggers xmlns:gk="{BEHAVIORS_NS}">{trigger}</gk:Interaction.Triggers>"#
            ),
        )?
    };
    Document::parse(&result)?;
    Ok(result)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn preserves_neighboring_controls_and_existing_triggers() {
        let head = format!(r#"<Panel xmlns:x="{XAML_NS}" xmlns:b="{BEHAVIORS_NS}">"#);
        for target in [
            r#"<Button x:Name="Open" Command="Read"/>"#,
            r#"<Button x:Name="Open" Command="Read"><b:Interaction.Triggers/></Button>"#,
            r#"<Button x:Name="Open" Command="Read"><b:Interaction.Triggers><b:EventTrigger EventName="Click"/></b:Interaction.Triggers></Button>"#,
        ] {
            let source = format!("{head}{target}<Button Command=\"Other\"/></Panel>");
            let doc = Document::parse(&source).unwrap();
            let btn = doc.root_element().first_element_child().unwrap();
            assert!(compile(&source, btn, Some("Wrong"), Method::Command).is_err());
            assert!(compile(&source, btn, Some("Read"), Method::ButtonPress).is_err());
            let output = compile(&source, btn, Some("Read"), Method::Command).unwrap();
            let result = Document::parse(&output).unwrap();
            assert_eq!(
                result
                    .descendants()
                    .filter(|n| n.has_tag_name((BEHAVIORS_NS, "TimerTrigger")))
                    .count(),
                1
            );
            assert_eq!(
                output.matches("EventName=\"Click\"").count(),
                source.matches("EventName=\"Click\"").count()
            );
            assert!(output.ends_with("<Button Command=\"Other\"/></Panel>"));
        }
    }
}
