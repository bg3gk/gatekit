use super::*;
use serde_json::json;

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum ModFilter {
    All,
    Bg3,
    GateKit,
    Translations,
    Conflicts,
}

impl ModFilter {
    pub fn accepts(self, row: &Value) -> bool {
        match self {
            Self::All => true,
            Self::Bg3 => !row.b("package"),
            Self::GateKit => row.b("package"),
            Self::Translations => row.b("translation"),
            Self::Conflicts => row.b("has_issues") || !row.s("resources").is_empty(),
        }
    }
}

/// One selectable row per module. All bundle operations refer back to the
/// unmodified catalog entry, even when several rows point to the same file.
pub fn module_rows(data: &mut Value) {
    if !data["mods"].is_array() {
        return;
    }
    let bundles = data["mods"].take();
    let mut positions = strings(data.items("priorities"))
        .enumerate()
        .map(|(i, id)| (id, i + 1))
        .collect::<HashMap<_, _>>();
    let mut rows = vec![];
    let mut occurrences = HashMap::new();
    for (index, bundle) in bundles.as_array().unwrap().iter().enumerate() {
        let modules = bundle.items("modules");
        for i in 0..modules.len().max(1) {
            let mut row = modules
                .get(i)
                .cloned()
                .unwrap_or_else(|| json!({"enabled": bundle.b("enabled")}));
            let uuid = row.s("uuid").to_owned();
            let key = format!("{}:{uuid}", bundle.s("id"));
            let count = occurrences.entry(key.clone()).or_insert(0usize);
            *count += 1;
            row["id"] = json!(format!("{key}:{count}"));
            row["bundle"] = json!(index);
            row["kind"] = bundle["kind"].clone();
            row["managed"] = bundle["managed"].clone();
            row["has_issues"] = json!(!bundle.items("issues").is_empty());
            if row.s("name").is_empty() {
                row["name"] = bundle["name"].clone();
            }
            if row["artwork"].is_null() && modules.len() <= 1 {
                row["artwork"] = bundle["artwork"].clone();
            }
            row["priority"] = if uuid.is_empty() {
                json!(format!("import:{}", bundle.s("id")))
            } else {
                json!(format!("bg3:{uuid}"))
            };
            rows.push(row);
        }
    }
    let packages = data.items("packages");
    let mut by_id = HashMap::<&str, usize>::new();
    for package in packages {
        // Package commands address an ID. Never offer to update or remove
        // one arbitrary folder when verification reports duplicate IDs.
        if let Some(&index) = by_id.get(package.s("id")) {
            let row = &mut rows[index];
            row["managed"] = json!(false);
            row["duplicate"] = json!(true);
            row["has_issues"] = json!(true);
            continue;
        }
        by_id.insert(package.s("id"), rows.len());
        let mut row = package.clone();
        if !row.b("enabled") && row.s("reason") == "Disabled in this profile" {
            row["reason"] = Value::Null;
        }
        row["package"] = json!(true);
        row["priority"] = json!(format!("gatekit:{}", row.s("id")));
        row["has_issues"] = json!(
            !row.items("issues").is_empty()
                || !row.items("warnings").is_empty()
                || !row.s("reason").is_empty()
                || (row.b("enabled")
                    && row
                        .items("requires")
                        .iter()
                        .any(|edge| edge.s("status") != "available"))
        );
        row["position"] = Value::Null;
        rows.push(row);
    }

    let translations = strings(data.items("translations")).collect::<HashSet<_>>();
    let mut references = HashMap::<&str, BTreeSet<usize>>::new();
    for (index, conflict) in data.items("conflicts").iter().enumerate() {
        for step in conflict.items("history") {
            references
                .entry(step.s("source"))
                .or_default()
                .insert(index);
        }
    }
    // Keep duplicate module rows selectable, but never publish a partial order.
    rows.sort_by_key(|r| !r.b("enabled"));
    let mut providers = HashMap::<(bool, &str), Vec<&str>>::new();
    if let Some(groups) = data["native_providers"].as_object() {
        for (uuid, variants) in groups {
            for item in variants.as_array().into_iter().flatten() {
                providers
                    .entry((item.s("kind") == "gkm", item.s("provider")))
                    .or_default()
                    .push(uuid);
            }
        }
    }
    for row in &mut rows {
        let package = row.b("package");
        let provider = if package {
            row.s("id")
        } else {
            bundles[row.n("bundle") as usize].s("id")
        };
        if let Some(ids) = providers.get(&(package, provider)) {
            let mut dependencies = BTreeSet::new();
            let mut conflict = false;
            for &id in ids {
                let variants = data["native_providers"].items(id);
                conflict |= variants.iter().filter(|v| v.b("mounted")).count() > 1;
                for v in variants
                    .iter()
                    .filter(|v| v.s("provider") == provider && (v.s("kind") == "gkm") == package)
                {
                    dependencies.extend(strings(v["module"].items("dependencies")));
                }
            }
            row["native_ids"] = json!(ids);
            if conflict {
                row["has_issues"] = json!(true);
            }
            row["native_dependencies"] = json!(dependencies);
        }
        let key = row.s("priority").to_owned();
        if let Some(position) = positions.remove(key.as_str()) {
            row["position"] = json!(position);
        }
        if translations.contains(key.as_str()) {
            row["translation"] = json!(true);
        }
        if let Some(keys) = references.get(key.as_str()) {
            row["resources"] = json!(
                keys.iter()
                    .map(|&idx| data["conflicts"][idx].s("key"))
                    .collect::<Vec<_>>()
                    .join(" ")
            );
            row["references"] = json!(keys);
        }
    }
    let complete = positions.is_empty();
    data["order_complete"] = json!(complete);
    data["packages"] = Value::Null;
    rows.sort_by_key(|row| row["position"].as_u64().unwrap_or(u64::MAX));
    data["bundles"] = bundles;
    data["mods"] = Value::Array(rows);
}

impl Desktop {
    pub fn bundle(&self, row: &Value) -> &Value {
        &self.content["bundles"][row.n("bundle") as usize]
    }

    pub fn sortable_mod(&self, item: &Value, cx: &App) -> bool {
        self.page == Page::Mods
            && self.mod_filter == ModFilter::All
            && self.content.b("order_complete")
            && item.n("position") != 0
            && !item.b("duplicate")
            && self.busy.is_none()
            && self.reading.is_none()
            && !self.unavailable()
            && self.filter.read(cx).text.trim().is_empty()
    }

    pub fn adjacent_mod(&self, down: bool, cx: &App) -> Option<Action> {
        let source = self.selected();
        if !self.sortable_mod(source, cx) {
            return None;
        }
        let ix =
            (source.n("position") as usize - 1).checked_add_signed(if down { 1 } else { -1 })?;
        let target = self.rows().get(ix)?;
        self.sortable_mod(target, cx)
            .then(|| Action::Move(self.selection.clone(), target.s("id").to_owned(), down))
    }

    pub fn move_mod(&mut self, from: String, to: String, after: bool, cx: &mut Context<Self>) {
        let rows = self.rows();
        let Some(src) = rows
            .iter()
            .find(|r| r.s("id") == from && self.sortable_mod(r, cx))
        else {
            return;
        };
        let Some(dst) = rows
            .iter()
            .find(|r| r.s("id") == to && self.sortable_mod(r, cx))
        else {
            return;
        };
        let key = "priority";
        let ids = rows
            .iter()
            .take_while(|r| r.n("position") > 0)
            .map(|r| r.s(key).to_owned())
            .collect::<Vec<_>>();
        let old = serde_json::to_string(&ids).expect("JSON string array");
        if let Some(order) = reorder::moved(ids, src.s(key), dst.s(key), after) {
            let mut cmd = scoped(&["content", "order", "--expected", &old], self.root());
            cmd.extend(order);
            self.selection = from;
            self.submit(vec![cmd], cx);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{Data, args, module_rows, scoped};
    use serde_json::json;
    #[test]
    fn native_variants_flag_both_rows_until_one_is_selected() {
        let source = json!({
            "priorities":["bg3:a","gatekit:test/example"],
            "packages":[{"id":"test/example","enabled":true}],
            "mods":[{"id":"Alternative.pak","modules":[{"uuid":"a","enabled":true}]}],
            "native_providers":{"a":[
                {"kind":"pak","provider":"Alternative.pak","mounted":true},
                {"kind":"gkm","provider":"test/example","mounted":true,"module":{"dependencies":["base"]}}
            ]}
        });
        for mounted in [true, false] {
            let mut data = source.clone();
            data["native_providers"]["a"][0]["mounted"] = json!(mounted);
            module_rows(&mut data);
            assert!(
                data.items("mods")
                    .iter()
                    .all(|r| r.b("has_issues") == mounted && r["native_ids"] == json!(["a"]))
            );
            assert_eq!(data["mods"][1]["native_dependencies"], json!(["base"]));
        }
    }
    #[test]
    fn modules_from_one_bundle_can_straddle_a_second_bundle() {
        let mut data = json!({"priorities":["bg3:a","bg3:b","bg3:c","gatekit:test/package","bg3:d"],"packages":[{"id":"test/package","position":1}],"mods":[
            {"id":"clothes.pak","modules":[{"uuid":"c","enabled":true},{"uuid":"a","enabled":true}]},
            {"id":"override","enabled":true,"modules":[]},
            {"id":"duplicate","modules":[{"uuid":"b","enabled":false}]},
            {"id":"dyes.pak","modules":[{"uuid":"b","enabled":true},{"uuid":"d","enabled":false}]}
        ]});
        module_rows(&mut data);
        let rows = data.items("mods");
        assert_eq!(
            rows.iter().map(|r| r.s("uuid")).collect::<Vec<_>>(),
            ["a", "b", "c", "", "d", "", "b"]
        );
        assert_eq!(
            rows.iter().map(|r| r.n("position")).collect::<Vec<_>>(),
            [1, 2, 3, 4, 5, 0, 0]
        );
        assert_eq!(rows[0]["bundle"], rows[2]["bundle"]);
        assert_ne!(rows[1]["id"], rows[6]["id"]);
    }

    #[test]
    fn disabled_is_not_a_conflict_and_duplicates_are_read_only() {
        let mut data = json!({"priorities":["gatekit:demo/off","gatekit:demo/duplicate"],"mods":[],"packages":[
            {"id":"demo/off","enabled":false,"reason":"Disabled in this profile"},
            {"id":"demo/duplicate","managed":true,"reason":"Duplicate package ID demo/duplicate: A, B"},
            {"id":"demo/duplicate","managed":true,"reason":"Duplicate package ID demo/duplicate: A, B"}
        ]});
        module_rows(&mut data);
        let rows = data.items("mods");
        assert_eq!(rows.len(), 2);
        assert_eq!(rows[0].n("position"), 1);
        assert!(!super::ModFilter::Conflicts.accepts(&rows[0]));
        assert!(super::ModFilter::Conflicts.accepts(&rows[1]));
        assert!(rows[1].b("duplicate"));
        assert!(!rows[1].b("managed"));
    }

    #[test]
    fn multiple_native_edits_share_one_searchable_package_row() {
        let source = "gatekit:gatekit/frost";
        let mut data = json!({
            "mods": [],
            "packages": [{"id":"gatekit/frost","enabled":true}],
            "priorities": [source],
            "conflicts": [
                {"key":"Progression/abc","kind":"record","history":[
                    {"source":"bg3","position":0,"operation":"Replace"},
                    {"source":source,"position":1,"operation":"Set","field":"SelectSpells[2].Count"}
                ]},
                {"key":"SpellList/def","kind":"list","history":[
                    {"source":source,"position":1,"operation":"Remove"},
                    {"source":source,"position":1,"operation":"Add"}
                ]}
            ]
        });
        module_rows(&mut data);
        let [row] = data.items("mods") else {
            panic!("Expected one package");
        };
        assert!(super::ModFilter::Conflicts.accepts(row));
        assert_eq!(row.n("position"), 1);
        assert_eq!(row["references"], json!([0, 1]));
        assert_eq!(row.s("resources"), "Progression/abc SpellList/def");
    }

    #[test]
    fn expected_order_commands_parse() {
        let mut cmd = scoped(
            &[
                "content",
                "order",
                "--expected",
                r#"["gatekit:demo/a","import:b,c"]"#,
            ],
            "A",
        );
        cmd.extend(args(&["import:b,c", "gatekit:demo/a"]));
        gatekit_manager::validate(cmd).unwrap();
    }
}
