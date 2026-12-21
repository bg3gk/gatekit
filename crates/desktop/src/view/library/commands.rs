use super::*;

impl Desktop {
    pub(crate) fn provider_choice(&self, item: &Value) -> Option<Action> {
        let (commands, others) = provider_commands(self.root(), &self.content, item)?;
        let mut lines = vec![tr("mods.provider_warning"), tr("mods.provider_disable")];
        lines.extend(others.iter().cloned());
        let affected = self
            .rows()
            .iter()
            .filter(|r| {
                if r.b("package") {
                    others.contains(r.s("id"))
                } else {
                    others.contains(self.bundle(r).s("id"))
                }
            })
            .map(|r| r.s("id").to_owned())
            .collect::<Vec<_>>();
        if let Some(warning) = required_by(self.rows(), &affected) {
            lines.push(warning);
        }
        Some(Action::Confirm(
            "mods.provider_confirm",
            lines.join("\n"),
            commands,
        ))
    }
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

/// BG3 mounts all modules in a PAK together. Suppress a switch if it would
/// require moving an unmanaged archive or selecting between duplicate IDs.
fn provider_commands(
    root: &str,
    content: &Value,
    item: &Value,
) -> Option<(Vec<Vec<String>>, BTreeSet<String>)> {
    let package = item.b("package");
    let chosen = if package {
        item.s("id")
    } else {
        content["bundles"][item.n("bundle") as usize].s("id")
    };
    let mut paks = BTreeSet::new();
    let mut packages = BTreeSet::new();
    for id in strings(item.items("native_ids")) {
        let variants = content["native_providers"].items(id);
        let mut matches = 0;
        for v in variants {
            let provider = v.s("provider");
            let gkm = v.s("kind") == "gkm";
            if gkm
                && content
                    .items("mods")
                    .iter()
                    .any(|r| r.s("id") == provider && r.b("duplicate"))
            {
                return None;
            }
            if provider == chosen && gkm == package {
                matches += 1;
            } else if v.b("mounted") {
                if gkm {
                    packages.insert(provider.to_owned());
                } else if v.b("managed") {
                    paks.insert(provider.to_owned());
                } else {
                    return None;
                }
            }
        }
        if matches != 1 {
            return None;
        }
    }
    let others = paks.union(&packages).cloned().collect::<BTreeSet<_>>();
    if others.is_empty() {
        return None;
    }
    let mut commands = Vec::new();
    for (kind, ids) in [("mods", paks), ("packages", packages)] {
        if !ids.is_empty() {
            let mut command = scoped(&[kind, "disable"], root);
            command.push("--".into());
            command.extend(ids);
            commands.push(command);
        }
    }
    if !item.b("enabled") {
        let (kind, id) = if package {
            ("packages", chosen.to_owned())
        } else {
            ("mods", format!("{chosen}/{}", item.s("uuid")))
        };
        let mut command = scoped(&[kind, "enable"], root);
        command.extend(["--".to_owned(), id]);
        commands.push(command);
    }
    Some((commands, others))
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
        .flat_map(|r| {
            std::iter::once(r.s("uuid"))
                .chain(strings(r.items("native_ids")).filter(|_| r.b("package")))
        })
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
                || strings(r.items("native_dependencies")).any(|uuid| modules.contains(uuid))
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
    use super::{preview_command, provider_commands, required_by};
    use serde_json::json;

    #[test]
    fn native_choice_disables_only_the_competing_managed_provider() {
        let root = "D:/Local Player";
        let mut data = json!({
            "bundles":[{"id":"Alternative.pak"}],
            "mods":[{"id":"test/mod","enabled":true,"package":true,"native_ids":["module"]},
                    {"bundle":0,"uuid":"module","enabled":true,"native_ids":["module"]}],
            "native_providers":{"module":[
                {"kind":"gkm","provider":"test/mod","mounted":true},
                {"kind":"pak","provider":"Alternative.pak","mounted":true,"managed":true}
            ]}
        });
        let commands = |index: usize| {
            provider_commands(root, &data, &data["mods"][index])
                .unwrap()
                .0
        };
        let choose_gkm = commands(0);
        let choose_pak = commands(1);
        assert_eq!(choose_gkm.len(), 1);
        assert_eq!(choose_pak.len(), 1);
        assert_eq!(
            choose_gkm[0],
            ["mods", "disable", "-p", root, "--", "Alternative.pak"]
        );
        assert_eq!(
            choose_pak[0],
            ["packages", "disable", "-p", root, "--", "test/mod"]
        );
        for c in choose_gkm.into_iter().chain(choose_pak) {
            gatekit_manager::validate(c).unwrap();
        }
        data["native_providers"]["module"][1]["managed"] = json!(false);
        assert!(provider_commands(root, &data, &data["mods"][0]).is_none());
        data["native_providers"]["module"][1]["mounted"] = json!(false);
        assert!(provider_commands(root, &data, &data["mods"][0]).is_none());
        data["mods"][1]["enabled"] = json!(false);
        let (commands, _) = provider_commands(root, &data, &data["mods"][1]).unwrap();
        assert_eq!(
            commands[1],
            ["mods", "enable", "-p", root, "--", "Alternative.pak/module"]
        );
    }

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
