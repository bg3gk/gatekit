use super::*;

impl Desktop {
    fn targets(&self) -> Vec<&Value> {
        if self.marked.is_empty() {
            vec![self.selected()]
        } else {
            self.rows()
                .iter()
                .filter(|r| self.marked.contains(r.s("id")))
                .collect()
        }
    }

    pub fn toggle_mods(&self, enable: bool) -> Action {
        self.toggle_selection(enable, false)
    }

    pub(super) fn preview_enable(&self) -> Option<Action> {
        let rows = self.targets();
        if !self.marked.is_empty() && rows.len() != self.marked.len() {
            return None;
        }
        preview_command(self.root(), &rows).map(Action::Run)
    }

    pub(super) fn toggle_selection(&self, enable: bool, whole: bool) -> Action {
        let mut packages = vec![];
        let mut modules = BTreeSet::new();
        let mut affected = vec![];
        for row in self.targets() {
            if row.b("package") {
                packages.push(row.s("id").to_owned());
            } else {
                let bundle = self.bundle(row);
                if whole || row.s("uuid").is_empty() {
                    modules.insert(bundle.s("id").to_owned());
                    affected.extend(
                        self.rows()
                            .iter()
                            .filter(|r| r["bundle"] == row["bundle"])
                            .map(|r| r.s("id").to_owned()),
                    );
                    continue;
                }
                modules.insert(format!("{}/{}", bundle.s("id"), row.s("uuid")));
            }
            affected.push(row.s("id").to_owned());
        }
        let operation = if enable { "enable" } else { "disable" };
        let mut commands = vec![];
        for (kind, ids) in [
            ("mods", modules.into_iter().collect::<Vec<_>>()),
            ("packages", packages),
        ] {
            if !ids.is_empty() {
                let mut command = scoped(&[kind, operation], self.root());
                command.push("--".into());
                command.extend(ids);
                commands.push(command);
            }
        }
        if !enable && let Some(warning) = required_by(self.rows(), &affected) {
            return Action::Confirm("mods.required", warning, commands);
        }
        Action::Batch(commands)
    }

    pub(in crate::view) fn can_replace(&self) -> bool {
        self.targets().iter().all(|item| item.b("managed"))
    }

    pub fn remove_mods(&self) -> Action {
        let mut affected = Vec::new();
        let mut lines = vec![];
        let mut commands = vec![];
        let mut bundles = BTreeSet::new();
        for row in self.targets() {
            if row.b("package") {
                let id = row.s("id");
                lines.push(id.to_owned());
                affected.push(id.to_owned());
                commands.push(scoped(
                    &["packages", "remove", id, "--confirm"],
                    self.root(),
                ));
            } else {
                bundles.insert(row.n("bundle"));
            }
        }
        if !bundles.is_empty() {
            affected.extend(
                self.rows()
                    .iter()
                    .filter(|r| !r.b("package") && bundles.contains(&r.n("bundle")))
                    .map(|r| r.s("id").to_owned()),
            );
            let mut command = scoped(&["mods", "remove", "--confirm"], self.root());
            command.push("--".into());
            for index in bundles {
                let bundle = &self.content["bundles"][index as usize];
                command.push(bundle.s("id").to_owned());
                lines.push(bundle.s("id").to_owned());
                lines.extend(
                    bundle
                        .items("modules")
                        .iter()
                        .map(|m| format!("  {} ({})", m.s("name"), m.s("uuid"))),
                );
                lines.extend(strings(bundle.items("files")).map(|file| format!("  {file}")));
            }
            commands.push(command);
        }
        if let Some(warning) = required_by(self.rows(), &affected) {
            lines.push(warning);
        }
        Action::Confirm("confirm.remove", lines.join("\n"), commands)
    }
}

// A partial preview of a mixed BG3 and GateKit selection would be misleading.
fn preview_command(root: &str, rows: &[&Value]) -> Option<Vec<String>> {
    if rows.iter().any(|r| !r.b("package") || r.b("duplicate"))
        || rows.iter().all(|r| r.b("enabled"))
    {
        return None;
    }
    let mut command = scoped(&["packages", "enable", "--preview"], root);
    command.push("--".into());
    command.extend(rows.iter().map(|r| r.s("id").to_owned()));
    Some(command)
}

fn required_by(rows: &[Value], ids: &[String]) -> Option<String> {
    let selected = ids.iter().map(String::as_str).collect::<HashSet<_>>();
    let modules = rows
        .iter()
        .filter(|r| selected.contains(r.s("id")))
        .map(|r| r.s("uuid"))
        .filter(|s| !s.is_empty())
        .collect::<HashSet<_>>();
    let mut dependents = rows
        .iter()
        .filter(|r| !selected.contains(r.s("id")))
        .filter(|r| {
            (!r["requires"].is_array()
                && r["dependencies"]
                    .as_object()
                    .is_some_and(|deps| deps.keys().any(|id| selected.contains(id.as_str()))))
                || strings(r.items("dependencies")).any(|uuid| modules.contains(uuid))
        })
        .map(|r| {
            if r.s("title").is_empty() {
                r.s("name")
            } else {
                r.s("title")
            }
        })
        .collect::<Vec<_>>();
    let impact = gatekit_manager::package_impact(rows, ids);
    for edge in impact.items("inactive") {
        dependents.push(edge.s("consumer"));
    }
    let mut lines = Vec::new();
    if !dependents.is_empty() {
        lines.push(message(
            "library.required",
            json!({"mods":dependents.join(", ")}),
        ));
    }
    for edge in impact
        .items("inactive")
        .iter()
        .chain(impact.items("optional"))
    {
        let import = &edge["import"];
        if import.is_object() {
            let mut line = format!(
                "{} · {} v{}",
                edge.s("consumer"),
                import.s("operation"),
                import.n("generation")
            );
            if !import.s("feature").is_empty() {
                line.push_str(&format!(" · {}", import.s("feature")));
            }
            if import.b("optional") {
                line.push_str(&format!(" · {}", tr("compat.optional_loss")));
            }
            lines.push(line);
        }
    }
    (!lines.is_empty()).then(|| lines.join("\n"))
}

#[cfg(test)]
mod tests {
    use super::{preview_command, required_by};
    use serde_json::json;

    #[test]
    fn preview_is_one_profile_scoped_operation_for_every_selected_package() {
        let rows = [
            json!({"id":"demo/core","package":true}),
            json!({"id":"demo/extra","package":true,"enabled":true}),
            json!({"id":"ordinary","package":false}),
            json!({"id":"demo/duplicate","package":true,"duplicate":true}),
        ];
        let root = "D:/Local Player";
        let cmd = preview_command(root, &[&rows[0], &rows[1]]).unwrap();
        assert_eq!(
            cmd,
            [
                "packages",
                "enable",
                "--preview",
                "-p",
                root,
                "--",
                "demo/core",
                "demo/extra"
            ]
        );
        gatekit_manager::validate(cmd).unwrap();
        assert!(preview_command(root, &[&rows[0]]).is_some());
        assert!(preview_command(root, &[&rows[1]]).is_none());
        assert!(preview_command(root, &[&rows[0], &rows[2]]).is_none());
        assert!(preview_command(root, &[&rows[0], &rows[3]]).is_none());
        assert!(preview_command(root, &[]).is_none());
    }
    #[test]
    fn warnings_refer_to_the_selected_module_only() {
        let rows = [
            json!({"id":"library:a","uuid":"a"}),
            json!({"id":"library:b","uuid":"b"}),
            json!({"id":"addon:c","name":"Addon","uuid":"c","dependencies":["b"]}),
        ];
        assert!(required_by(&rows, &["library:a".into()]).is_none());
        assert_eq!(
            required_by(&rows, &["library:b".into()]).as_deref(),
            Some("Required by Addon")
        );
        assert!(required_by(&rows, &["library:b".into(), "addon:c".into()]).is_none());
    }
    #[test]
    fn gatekit_dependencies_include_version_requirements() {
        let rows = [
            json!({"id":"common"}),
            json!({"id":"addon","title":"Addon","dependencies":{"common":"^1"}}),
        ];
        assert_eq!(
            required_by(&rows, &["common".into()]).as_deref(),
            Some("Required by Addon")
        );
    }

    #[test]
    fn warnings_follow_service_chains_without_disabling_optional_users() {
        let rows = [
            json!({"id":"a","required_by":[
                {"consumer":"b","status":"available","eligible":true,"import":{"operation":"demo/a/main","generation":1,"feature":"Lamp"}},
                {"consumer":"d","status":"available","eligible":true,"import":{"operation":"demo/a/main","generation":1,"feature":"Color","optional":true}}]}),
            json!({"id":"b","required_by":[{"consumer":"c","status":"available","eligible":true,"requires":"^1"}]}),
            json!({"id":"d","required_by":[{"consumer":"x","status":"available","eligible":true,"requires":"^1"}]}),
        ];
        let warning = required_by(&rows, &["a".into()]).unwrap();
        assert!(warning.starts_with("Required by b, c\n"), "{warning}");
        assert!(
            warning.contains("demo/a/main v1")
                && warning.contains("Lamp")
                && warning.contains("Color")
        );
        assert!(
            required_by(
                &rows,
                &["a".into(), "b".into(), "c".into(), "d".into(), "x".into()]
            )
            .is_none()
        );
    }
}
