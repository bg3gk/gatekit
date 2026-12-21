use super::super::overview::{difficulty, location, preview};
use super::*;

fn display(value: &Value) -> String {
    match value {
        Value::String(v) => v.clone(),
        Value::Array(v) => v.iter().map(display).collect::<Vec<_>>().join(", "),
        Value::Object(v) => v
            .iter()
            .map(|(k, v)| format!("{k} {}", display(v)))
            .collect::<Vec<_>>()
            .join(", "),
        Value::Null => String::new(),
        _ => value.to_string(),
    }
}
fn warnings(row: &Value) -> Div {
    let mut list = col().gap_1();
    for issue in strings(row.items("issues"))
        .chain(strings(row.items("warnings")))
        .chain([row.s("reason")])
        .filter(|s| !s.is_empty())
    {
        list = list.child(note(i18n::diagnostic(issue)).text_color(rgb(colors().error)));
    }
    list
}
fn facts(v: &Value, keys: &[(&'static str, &str)]) -> Div {
    let mut body = col().gap_2();
    for &(label, key) in keys {
        let value = match key {
            "location" => location(v),
            "kind" | "class" => i18n::field(v.s(key)),
            "difficulty" => difficulty(v),
            _ => display(&v[key]),
        };
        if !value.is_empty() {
            body = body.child(info_row(label, value))
        }
    }
    body
}

impl Desktop {
    pub(super) fn details(&mut self, cx: &mut Context<Self>) -> Div {
        let picture = (self.page == Page::Saves).then(|| self.save_preview(204., cx));
        let art = if self.page == Page::Mods {
            self.mod_preview(cx)
        } else {
            None
        };
        let item = self.selected();
        let incident;
        let name = match self.page {
            Page::Logs => {
                incident = i18n::diagnostic(item.s("summary"));
                incident.as_str()
            }
            Page::Mods if item.b("package") => item.s("title"),
            _ => item.s("name"),
        };
        let menu = link("detail-menu", Action::Menu(Menu::Item), cx).child(glyph(Symbol::More));
        let mut card = col().px_3().pb_3().gap_2();
        let show_author = art.is_none() && !item.s("author").is_empty();
        card = if let Some(image) = art {
            card.child(
                super::super::overview::banner(image, 182.)
                    .child(
                        row()
                            .child(title(name.to_owned()).flex_1().min_w_0().truncate())
                            .child(menu.text_color(rgb(0xffffff))),
                    )
                    .child(note(item.s("author").to_owned()).text_color(rgb(0xe8e5ee))),
            )
        } else if let Some(picture) = picture {
            card.child(
                picture
                    .relative()
                    .child(menu.absolute().top_1().right_1().bg(rgb(colors().panel))),
            )
        } else {
            card.child(
                row()
                    .child(heading(name.to_owned()).flex_1().min_w_0())
                    .child(menu),
            )
        };
        if !item.items("issues").is_empty()
            || !item.items("warnings").is_empty()
            || !item.s("reason").is_empty()
        {
            card = card.child(warnings(item))
        }
        if !self.detail.s("error").is_empty() {
            card = card.child(
                note(i18n::diagnostic(self.detail.s("error"))).text_color(rgb(colors().error)),
            )
        }
        match self.page {
            Page::Saves => {
                card = card.child(Date::iso(item.s("date")).fact("date.saved", &self.clock, cx));
                if !self.unavailable() {
                    card = card.child(
                        row()
                            .flex_wrap()
                            .child(btn(
                                "inspect-save",
                                tr("inspect.save"),
                                Action::Inspect(inspection::Request::Save(self.selection.clone())),
                                cx,
                            ))
                            .child(btn(
                                "campaign-storage",
                                tr("inspect.campaign"),
                                Action::Inspect(inspection::Request::Campaign(
                                    self.selection.clone(),
                                )),
                                cx,
                            )),
                    );
                    card = card.child(
                        row()
                            .flex_wrap()
                            .child(primary(
                                "play-save",
                                tr("menu.play"),
                                self.command(&["run", "--save", &self.selection]),
                                cx,
                            ))
                            .child(btn(
                                "export",
                                tr("action.export_file"),
                                Action::Form(Form::SaveExport),
                                cx,
                            ))
                            .child(
                                link("copy-save", Action::Menu(Menu::Copy), cx)
                                    .child(tr("action.copy_to")),
                            ),
                    );
                }
                card = card
                    .child(facts(
                        item,
                        &[
                            ("library.type", "kind"),
                            ("library.character", "character"),
                            ("library.class", "class"),
                            ("forms.level", "level"),
                            ("forms.location", "location"),
                            ("library.difficulty", "difficulty"),
                            ("library.time", "play_time"),
                            ("library.campaign", "campaign"),
                        ],
                    ))
                    .child(info_row("library.size", bytes(item.n("bytes"))));
                if !item.items("modules").is_empty() {
                    card = card.child(line()).child(heading(tr("library.requires")));
                    for module in item.items("modules") {
                        card = card.child(note(format!(
                            "{}   {}   ·  {}",
                            module.s("name"),
                            module.s("version"),
                            i18n::field(module.s("status"))
                        )));
                    }
                }
                if !self.unavailable() {
                    card = card.child(
                        row()
                            .flex_wrap()
                            .child(
                                link("delete-save", self.delete_saves(false), cx)
                                    .text_color(rgb(colors().error))
                                    .child(tr("library.delete")),
                            )
                            .when(!item.s("campaign").is_empty(), |v| {
                                v.child(
                                    link("delete-campaign", self.delete_saves(true), cx)
                                        .text_color(rgb(colors().error))
                                        .child(tr("menu.remove_campaign")),
                                )
                            }),
                    )
                }
            }
            Page::Logs => {
                let reported = Date {
                    clock: true,
                    seconds_precision: true,
                    ..Date::unix(item.n("reported_unix_ms") / 1000)
                };
                card = card.child(reported.fact("date.report", &self.clock, cx));
                let pic = item.s("image");
                if !pic.is_empty() {
                    card = card.child(preview(pic, "", 164., &self.logo))
                }
                card = card
                    .child(facts(
                        item,
                        &[
                            ("library.session", "session"),
                            ("launch.renderer", "renderer"),
                            ("library.pid", "pid"),
                            ("library.age", "age_ms"),
                        ],
                    ))
                    .child(line())
                    .child(
                        note(self.detail.s("text").to_owned())
                            .font(assets::mono())
                            .text_color(rgb(colors().text)),
                    )
                    .child(note(item.s("folder").to_owned()).font(assets::mono()))
            }
            _ => {
                if !self.unavailable() && self.marked.is_empty() && !item.b("duplicate") {
                    card = card.child(
                        row()
                            .flex_wrap()
                            .child(btn(
                                "toggle-item",
                                if item.b("enabled") {
                                    tr("action.disable")
                                } else {
                                    tr("action.enable")
                                },
                                Action::ToggleMods(!item.b("enabled")),
                                cx,
                            ))
                            .when_some(self.preview_enable(), |v, action| {
                                v.child(btn(
                                    "preview-enable",
                                    tr("compat.preview_enable"),
                                    action,
                                    cx,
                                ))
                            })
                            .when(self.can_replace(), |v| {
                                v.child(
                                    link("remove-item", Action::RemoveMods, cx)
                                        .text_color(rgb(colors().error))
                                        .child(tr("action.remove")),
                                )
                            }),
                    );
                }
                if !item.items("native_ids").is_empty() {
                    card = card.child(line()).child(heading(tr("mods.providers")));
                    let mut unmanaged = false;
                    let mut alternatives = false;
                    for uuid in strings(item.items("native_ids")) {
                        let variants = self.content["native_providers"].items(uuid);
                        alternatives |= variants.len() > 1;
                        card = card.child(note(uuid.to_owned()).font(assets::mono()));
                        for variant in variants {
                            let gkm = variant.s("kind") == "gkm";
                            unmanaged |= !gkm && !variant.b("managed");
                            let module = &variant["module"];
                            let label = if variant.b("mounted") {
                                tr("mods.provider_active")
                            } else {
                                tr("mods.provider_idle")
                            };
                            card = card.child(note(format!(
                                "{} · {} · {} · {} · {}",
                                if gkm { "GKM" } else { "PAK" },
                                variant.s("provider"),
                                module.s("folder"),
                                module.s("version"),
                                label
                            )));
                            if !module.items("dependencies").is_empty() {
                                card = card.child(info_row(
                                    "library.dependencies",
                                    display(&module["dependencies"]),
                                ));
                            }
                        }
                    }
                    if alternatives {
                        card = card.child(note(tr("mods.provider_warning")));
                        if unmanaged {
                            card = card.child(note(tr("mods.provider_manual")));
                        }
                        if !self.unavailable()
                            && self.marked.is_empty()
                            && !item.b("duplicate")
                            && let Some(action) = self.provider_choice(item)
                        {
                            card = card.child(btn(
                                "choose-provider",
                                tr("mods.provider_choose"),
                                action,
                                cx,
                            ));
                        }
                    }
                }
                if show_author {
                    card = card.child(info_row("library.author", item.s("author").to_owned()));
                }
                if self.selected().b("package") {
                    if !self.unavailable() && !item.b("duplicate") {
                        let owner = Some(item.s("id").to_owned());
                        card = card.child(
                            row()
                                .flex_wrap()
                                .child(btn(
                                    "package-resources",
                                    tr("inspect.resources"),
                                    Action::Inspect(if item.b("active") {
                                        inspection::Request::Resources(owner.clone())
                                    } else {
                                        inspection::Request::Inactive(item.s("id").into())
                                    }),
                                    cx,
                                ))
                                .child(btn(
                                    "package-storage",
                                    tr("inspect.profile"),
                                    Action::Inspect(inspection::Request::Profile(owner)),
                                    cx,
                                )),
                        );
                    }
                    card = card
                        .child(
                            note(item.s("description").to_owned()).text_color(rgb(colors().text)),
                        )
                        .child(facts(
                            item,
                            &[
                                ("library.version", "version"),
                                ("library.id", "id"),
                                ("compat.api", "api"),
                                ("compat.schema", "schema"),
                                ("compat.builds", "builds"),
                                ("mods.conflicts", "conflicts"),
                                ("library.position", "position"),
                            ],
                        ));
                    if let Some(text) = crate::model::compatibility::activation(
                        item,
                        &self.content["last_activation"],
                        &self.profile()["session"],
                    ) {
                        card = card
                            .child(line())
                            .child(heading(tr("compat.activation")))
                            .child(note(text));
                    }
                    for (title, text) in crate::model::compatibility::sections(item) {
                        card = card
                            .child(line())
                            .child(heading(tr(title)))
                            .child(note(text));
                    }
                    if !self.unavailable() {
                        card = card.child(line());
                        if !item.b("duplicate") && !item.s("entry").is_empty() {
                            card = card.child(btn(
                                "package-settings",
                                tr("library.package_settings"),
                                self.command(&["packages", "settings", item.s("id"), "--open"]),
                                cx,
                            ));
                        }
                        if item.b("managed") {
                            let repository = item.s("repository");
                            let mut preview = self.package_update();
                            if self
                                .checks
                                .get(&preview)
                                .is_some_and(|check| check.b("available"))
                            {
                                preview.push("--preview".into());
                                card = card.child(btn(
                                    "preview-release",
                                    tr("compat.preview"),
                                    Action::Run(preview),
                                    cx,
                                ));
                            }
                            card = card
                                .child(
                                    row()
                                        .child(heading(tr("library.source")))
                                        .child(space())
                                        .child(
                                            link(
                                                "change-source",
                                                Action::Form(Form::PackageSource),
                                                cx,
                                            )
                                            .child(tr("action.change")),
                                        ),
                                )
                                .when(!repository.is_empty(), |v| {
                                    v.child(note(repository.to_owned()))
                                })
                                .child(self.updates(
                                    self.package_update(),
                                    repository,
                                    Form::PackageLocal,
                                    cx,
                                ));
                        } else {
                            card = card.child(note(tr("library.local")));
                        }
                    }
                } else {
                    let bundle = self.bundle(item);
                    if item.b("has_issues") {
                        card = card.child(warnings(bundle));
                    }
                    card = card
                        .child(facts(
                            item,
                            &[
                                ("library.version", "version"),
                                ("library.uuid", "uuid"),
                                ("library.position", "position"),
                                ("library.dependencies", "dependencies"),
                                ("mods.conflicts", "conflicts"),
                                ("library.description", "description"),
                            ],
                        ))
                        .child(line())
                        .child(info_row("library.bundle", bundle.s("id").to_owned()));
                    if bundle.items("modules").len() > 1 {
                        for module in bundle.items("modules") {
                            card = card.child(
                                row()
                                    .child(note(module.s("name").to_owned()).flex_1())
                                    .child(if module.b("enabled") {
                                        chip(tr("state.enabled"), colors().green)
                                    } else {
                                        chip(tr("state.off"), colors().secondary)
                                    }),
                            );
                        }
                        if !self.unavailable() && self.marked.is_empty() && !item.b("duplicate") {
                            let all = bundle.items("modules").iter().all(|m| m.b("enabled"));
                            card = card.child(
                                row()
                                    .flex_wrap()
                                    .when(!all, |v| {
                                        v.child(btn(
                                            "enable-bundle",
                                            tr("library.enable_bundle"),
                                            self.toggle_selection(true, true),
                                            cx,
                                        ))
                                    })
                                    .when(bundle.b("enabled"), |v| {
                                        v.child(btn(
                                            "disable-bundle",
                                            tr("library.disable_bundle"),
                                            self.toggle_selection(false, true),
                                            cx,
                                        ))
                                    }),
                            );
                        }
                    }
                }
                if item.n("position") == 0 {
                    card = card.child(note(tr("mods.unordered")));
                }
                card = self.inspector(card, item, cx);
                let path = if !item.b("package") {
                    self.bundle(item).s("path")
                } else {
                    item.s("path")
                };
                let path = std::path::Path::new(path);
                card = card.child(
                    note(
                        path.strip_prefix(self.root())
                            .unwrap_or(path)
                            .display()
                            .to_string(),
                    )
                    .font(assets::mono()),
                );
            }
        }
        card
    }
}
