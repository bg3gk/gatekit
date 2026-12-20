//! Presentation only. Both the CLI and these views use Manager's resolved graph.
use super::*;

pub(crate) fn dependency(edge: &Value, reverse: bool) -> String {
    let mut parts = vec![];
    if reverse {
        parts.push(format!("{} {}", edge.s("consumer"), edge.s("version")));
    }
    let contract = &edge["import"];
    if contract.is_object() {
        parts.push(format!(
            "{} v{}",
            contract.s("operation"),
            contract.n("generation")
        ));
        if !contract.s("feature").is_empty() {
            parts.push(contract.s("feature").into());
        }
        if contract.b("optional") {
            parts.push(tr("compat.optional"));
        }
    } else {
        parts.push(format!("{} {}", edge.s("provider"), edge.s("requires")));
    }
    if !reverse && !edge.s("provider_version").is_empty() {
        parts.push(format!(
            "{} {}",
            edge.s("provider"),
            edge.s("provider_version")
        ));
    }
    if edge.s("status") == "incompatible_generation" {
        parts.push(message("compat.provided",json!({"generations":edge.items("provided").iter().map(|n|format!("v{n}")).collect::<Vec<_>>().join(", ")})));
    }
    if !edge.s("status").is_empty() {
        parts.push(tr(&format!("compat.{}", edge.s("status"))));
    }
    if reverse && edge["eligible"] == false {
        parts.push(tr("state.inactive"));
    }
    if !contract.s("source").is_empty() {
        parts.push(contract.s("source").into());
    }
    parts.join(" · ")
}

pub(crate) fn sections(package: &Value) -> Vec<(&'static str, String)> {
    visible_sections(package, |_| true)
}

fn visible_sections(
    package: &Value,
    include_user: impl Fn(&Value) -> bool,
) -> Vec<(&'static str, String)> {
    let mut sections = vec![];
    let exports = package["contracts"]
        .items("exports")
        .iter()
        .chain(package.items("exports"))
        .map(|operation| {
            format!(
                "{} v{}",
                operation.s("operation"),
                operation.n("generation")
            )
        })
        .collect::<Vec<_>>();
    if !exports.is_empty() {
        sections.push(("compat.exports", exports.join("\n")));
    }
    for (key, title, reverse) in [
        ("requires", "library.dependencies", false),
        ("required_by", "compat.users", true),
    ] {
        let links = package
            .items(key)
            .iter()
            .filter(|edge| !reverse || include_user(edge))
            .map(|edge| dependency(edge, reverse))
            .collect::<Vec<_>>();
        if !links.is_empty() {
            sections.push((title, links.join("\n")));
        }
    }
    sections
}

/// The sidebar can refresh before the slower package listing. Never carry
/// a current-session label across that transition.
pub(crate) fn activation(item: &Value, last: &Value, live: &Value) -> Option<String> {
    let package = last.items("expected").iter().find(|p| p[0] == item["id"])?;
    let label = if !last.b("same_selection") || package[1] != item["sha256"] {
        "compat.stale"
    } else if !last.b("approved") {
        "compat.rejected"
    } else if last.b("active")
        && last["launch"] == live["session"]
        && last["session"] == live["player_session"]
        && last["pid"] == live["pid"]
        && last["renderer"] == live["renderer"]
        && matches!(live.s("state"), "running" | "menu")
    {
        "compat.live"
    } else {
        "compat.previous"
    };
    let mut lines = vec![
        tr(label),
        format!(
            "{} · {} · {}",
            last.s("renderer"),
            last.n("build"),
            last.s("launch")
        ),
    ];
    let diagnostic = last.s("diagnostic");
    if !diagnostic.is_empty() {
        lines.push(i18n::diagnostic(diagnostic));
    }
    for error in strings(last.items("errors")) {
        if error
            .strip_prefix(item.s("id"))
            .is_some_and(|tail| tail.starts_with([':', ' ']))
            && !diagnostic.contains(error)
        {
            lines.push(i18n::diagnostic(error));
        }
    }
    Some(lines.join("\n"))
}

pub(crate) fn preview(data: &Value) -> String {
    let members = match data.items("members") {
        [] => std::slice::from_ref(data),
        members => members,
    };
    let name = |item: &Value| format!("{} {}", item.s("id"), item.s("version"));
    let mut lines = vec![members.iter().map(name).collect::<Vec<_>>().join(", ")];
    if data["runtime_enabled"] == false {
        lines.push(tr("errors.runtime"));
    }
    lines.push(tr(if data.b("compatible") {
        "compat.ready"
    } else {
        "compat.breaks"
    }));
    for (key, title) in [
        ("inactive", "compat.inactive"),
        ("restored", "compat.restored"),
    ] {
        if !data.items(key).is_empty() {
            lines.push(message(
                title,
                json!({"mods":strings(data.items(key)).collect::<Vec<_>>().join(", ")}),
            ));
        }
    }
    let changed = [
        ("optional", "compat.optional_lost"),
        ("optional_restored", "compat.optional_restored"),
    ];
    fn key(edge: &Value) -> (&str, &str, u64) {
        (
            edge.s("consumer"),
            edge["import"].s("operation"),
            edge["import"].n("generation"),
        )
    }
    let mut shown = BTreeSet::new();
    for (field, title) in changed {
        if !data.items(field).is_empty() {
            lines.push(format!("\n{}", tr(title)));
            for link in data.items(field) {
                shown.insert(key(link));
                lines.push(dependency(link, true));
            }
        }
    }
    for member in members {
        let details = visible_sections(member, |edge| !shown.contains(&key(edge)));
        if members.len() > 1 && !details.is_empty() {
            lines.push(format!("\n{}", name(member)));
        }
        for (title, text) in details {
            lines.push(format!("\n{}\n{text}", tr(title)));
        }
    }
    for problem in strings(data.items("problems")) {
        lines.push(match problem.split_once(": ") {
            Some((id, reason)) if id.contains('/') => {
                format!("{id} · {}", i18n::diagnostic(reason))
            }
            _ => i18n::diagnostic(problem),
        });
    }
    lines.join("\n")
}

#[cfg(test)]
mod tests {
    use super::{activation, preview, tr};
    use serde_json::json;

    #[test]
    fn a_receipt_is_current_only_for_the_matching_session_and_payload() {
        let mut item = json!({"id":"demo/lamp","sha256":"ab"});
        let mut last = json!({"launch":"launch","session":"token","renderer":"dx11","build":11,
            "expected":[["demo/lamp","ab"]],"approved":true,"active":true,"same_selection":true,
            "pid":832,"errors":["demo/lamp: test warning","demo/lamps: unrelated"]});
        let mut live = json!({"session":"launch","player_session":"token","pid":832,"state":"menu","renderer":"dx11"});
        let text = activation(&item, &last, &live).unwrap();
        assert!(text.starts_with(&tr("compat.live")));
        assert!(text.contains("test warning") && !text.contains("unrelated"));
        live["session"] = json!("new");
        assert!(
            activation(&item, &last, &live)
                .unwrap()
                .starts_with(&tr("compat.previous"))
        );
        last["approved"] = json!(false);
        assert!(
            activation(&item, &last, &live)
                .unwrap()
                .starts_with(&tr("compat.rejected"))
        );
        item["sha256"] = json!("cd");
        assert!(
            activation(&item, &last, &live)
                .unwrap()
                .starts_with(&tr("compat.stale"))
        );
        item["id"] = json!("other/package");
        assert!(activation(&item, &last, &live).is_none());
    }

    #[test]
    fn preview_identifies_both_versions_source_feature_and_optional_loss() {
        let edge = json!({"consumer":"example/addon","version":"1.3.2","provider":"example/core",
            "provider_version":"2.1.0","import":{"operation":"example/core/lamp","feature":"Brightness",
            "source":"second:12","optional":true,"generation":1},"provided":[2,3],"status":"incompatible_generation"});
        let report = preview(
            &json!({"id":"example/core","version":"2.1.0","compatible":true,"optional":[edge]}),
        );
        for value in [
            "example/core 2.1.0",
            "example/addon 1.3.2",
            "Brightness",
            "example/core/lamp v1",
            "v2, v3",
            "second:12",
        ] {
            assert!(report.contains(value), "{report}");
        }
    }

    #[test]
    fn group_preview_marks_runtime_and_distinguishes_recovered_features() {
        let edge = json!({"consumer":"demo/u","version":"1.0.0","status":"available",
            "import":{"operation":"demo/p/light","generation":1,"feature":"Color","optional":true}});
        let report = preview(&json!({"compatible":true,"runtime_enabled":false,
            "members":[{"id":"demo/p","version":"1.0.0","required_by":[edge]},
                       {"id":"demo/s","version":"2.0.0"}],
            "optional_restored":[edge],"restored":["demo/extension"]}));
        for label in [
            "demo/p 1.0.0",
            "demo/s 2.0.0",
            "demo/extension",
            "demo/u 1.0.0",
            &tr("errors.runtime"),
            &tr("compat.optional_restored"),
        ] {
            assert!(report.contains(label), "{report}");
        }
        assert!(!report.contains(&tr("compat.optional_lost")));
        assert_eq!(report.matches("Color").count(), 1);
    }
}
