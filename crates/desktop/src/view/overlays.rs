use super::*;

const CAPTURES: &[(&str, &[&str])] = &[
    ("menu.frame", &["shot"]),
    ("menu.gif", &["gif"]),
    (
        "menu.series",
        &[
            "series",
            "--duration",
            "5s",
            "--interval",
            "100ms",
            "--size",
            "1280x720",
            "--gif",
        ],
    ),
];

#[core::prelude::v1::test]
fn every_capture_action_targets_one_selected_profile() {
    let target = capture::Target::read(&json!({"root":"Test profile","id":"first",
        "session":{"state":"running","session":"run-1","pid":42}}))
    .unwrap();
    for (_, args) in CAPTURES {
        let cmd = target.quick(args);
        assert_eq!(
            cmd[args.len()..],
            ["-p", "Test profile", "--session", "run-1", "--pid", "42"]
        );
        gatekit_manager::validate(cmd).unwrap();
    }
}

impl Desktop {
    pub(super) fn renderer_select(
        &self,
        vulkan: bool,
        dialog: bool,
        cx: &mut Context<Self>,
    ) -> Div {
        let open = self
            .renderer_menu
            .filter(|_| dialog == matches!(self.overlay, Overlay::Form(_)));
        let id = if dialog {
            "launch-renderer"
        } else {
            "renderer"
        };
        let button = btn(
            id,
            if vulkan { "Vulkan" } else { "DX11" },
            Action::Renderer(vulkan),
            cx,
        )
        .w(unit(98.))
        .justify_between()
        .px_2()
        .child(
            glyph(if open.is_some() {
                Symbol::Up
            } else {
                Symbol::Down
            })
            .text_size(unit(BADGE)),
        );
        col()
            .flex_none()
            .gap_0()
            .child(button)
            .when_some(open, |v, highlight| {
                let mut menu = col()
                    .id("renderer-dropdown")
                    .occlude()
                    .p_1()
                    .gap_0()
                    .w(unit(116.))
                    .rounded_md()
                    .bg(rgb(colors().button))
                    .border_1()
                    .border_color(rgb(colors().line))
                    .shadow_lg()
                    .on_mouse_down_out(cx.listener(|s, _, _, cx| {
                        s.renderer_menu = None;
                        cx.notify()
                    }));
                for (index, (label, value)) in
                    [("DX11", false), ("Vulkan", true)].into_iter().enumerate()
                {
                    menu = menu.child(
                        link(
                            ("renderer-choice", index),
                            Action::ChooseRenderer(value),
                            cx,
                        )
                        .justify_between()
                        .child(label)
                        .text_color(rgb(colors().text))
                        .when(value == highlight, |v| v.bg(rgb(colors().hover)))
                        .when(value == vulkan, |v| {
                            v.child(glyph(Symbol::Check).text_color(rgb(colors().accent)))
                        }),
                    );
                }
                v.child(
                    deferred(
                        anchored()
                            .offset(point(px(0.), unit(32.)))
                            .snap_to_window_with_margin(unit(8.))
                            .child(menu),
                    )
                    .priority(2),
                )
            })
    }
    pub fn menu_items(&self, menu: Menu) -> Vec<(String, Action)> {
        let mut items = Vec::new();
        let mut push = |name: &str, act| items.push((name.to_owned(), act));
        let root = self.root();
        let p = self.profile();
        match menu {
            Menu::Profile => {
                if self.can_relink() {
                    push(&tr("relink.title"), Action::Form(Form::Relink));
                    if p.b("relink_pending") {
                        return items;
                    }
                }
                push(&tr("menu.folder"), Action::Menu(Menu::Folder));
                push(&tr("menu.copy"), Action::run(&["profile", "command", root]));
                if p.running() {
                    if p["session"].n("pid") > 0
                        && !matches!(p["session"].s("state"), "starting" | "stopping" | "busy")
                    {
                        if let Some(target) = capture::Target::read(p) {
                            for (label, args) in CAPTURES {
                                push(&tr(label), Action::Run(target.quick(args)));
                            }
                            push(
                                &tr("capture.custom"),
                                Action::Form(Form::Capture(capture::Kind::Shot)),
                            );
                        }
                        if !p.b("vanilla") {
                            push(&tr("menu.conflicts"), self.conflicts(&["show"]));
                        }
                    }
                } else {
                    push(
                        &tr("menu.shortcut"),
                        Action::run(&["profile", "shortcut", root]),
                    );

                    push(&tr("menu.rename"), Action::Form(Form::Rename));
                    push(&tr("menu.organize"), Action::Form(Form::Organize));
                    push(&tr("menu.picture"), Action::Form(Form::Icon));
                    push(
                        &tr(if p.b("custom_icon") {
                            "menu.reset_icon"
                        } else {
                            "menu.color"
                        }),
                        Action::run(&["profile", "icon", root, "--generate"]),
                    );
                    push(&tr("menu.clone"), Action::Form(Form::Clone));
                    push(&tr("menu.move"), Action::Form(Form::Move));
                    push(
                        &tr("menu.delete"),
                        Action::confirm(
                            "confirm.profile",
                            format!("{}\n\n{}\n{}", tr("confirm.all"), p.s("name"), root),
                            args(&["profile", "delete", root, "--confirm"]),
                        ),
                    );
                }
            }
            Menu::Folder => {
                for (target, name) in [
                    ("root", &tr("menu.profile")),
                    ("mods", &tr("menu.bg3")),
                    ("packages", &tr("menu.gatekit")),
                    ("saves", &tr("nav.saves")),
                    ("logs", &tr("nav.logs")),
                    ("incidents", &tr("menu.incidents")),
                ] {
                    push(name, self.open(target))
                }
            }
            Menu::Sort => {
                for sort in [Sort::Recent, Sort::Name, Sort::Manual] {
                    push(
                        &tr(match sort {
                            Sort::Recent => "sort.recent",
                            Sort::Name => "sort.name",
                            Sort::Manual => "sort.manual",
                        }),
                        Action::Run(self.layout_command(&[
                            "sort",
                            match sort {
                                Sort::Recent => "recent",
                                Sort::Name => "name",
                                Sort::Manual => "manual",
                            },
                        ])),
                    )
                }
                push(&tr("menu.add_category"), Action::Form(Form::Category(None)));
            }
            Menu::Category(index) => {
                if let Some(group) = self.sidebar.layout.groups.get(index)
                    && !group.is_empty()
                {
                    push(
                        &tr("menu.rename_category"),
                        Action::Form(Form::Category(Some(index))),
                    );
                    push(
                        &tr("menu.delete_category"),
                        Action::confirm(
                            "confirm.category",
                            message("confirm.ungroup", json!({"group":group})),
                            self.layout_command(&["delete", group]),
                        ),
                    );
                }
                push(&tr("menu.add_category"), Action::Form(Form::Category(None)));
            }
            Menu::Copy => {
                for profile in self
                    .profiles
                    .iter()
                    .filter(|p| p.s("id") != self.profile_id && !p.running())
                {
                    push(
                        profile.s("name"),
                        self.command(&[
                            "saves",
                            "copy",
                            &self.selection,
                            "--to",
                            profile.s("root"),
                        ]),
                    )
                }
            }
            Menu::Install => {
                push(&tr("mods.install_bg3"), Action::Form(Form::Install));
                push(
                    &tr("mods.install_gatekit"),
                    Action::Form(Form::InstallPackage),
                );
            }
            Menu::Item => {
                if self.page == Page::Mods {
                    if !self.unavailable() && !self.selected().b("duplicate") {
                        push(&tr("action.enable"), Action::ToggleMods(true));
                        push(&tr("action.disable"), Action::ToggleMods(false));
                        push(
                            &tr(if self.marked.contains(&self.selection) {
                                "action.deselect"
                            } else {
                                "action.choose"
                            }),
                            Action::Mark(self.selection.clone()),
                        );
                        if self.selected().b("package") && self.selected().b("managed") {
                            push(&tr("menu.repository"), Action::Form(Form::PackageSource));
                            push(&tr("menu.local"), Action::Form(Form::PackageLocal));
                        }
                        if self.can_replace() {
                            push(&tr("action.remove"), Action::RemoveMods)
                        }
                    }
                    push(
                        &tr("menu.open"),
                        self.open(if self.selected().b("package") {
                            "packages"
                        } else {
                            "mods"
                        }),
                    );
                } else if self.page == Page::Saves {
                    if !self.unavailable() {
                        push(
                            &tr("menu.play"),
                            self.command(&["run", "--save", &self.selection]),
                        );
                        push(&tr("menu.start"), self.set("--save", &self.selection));
                        push(&tr("menu.transfer"), Action::Menu(Menu::Copy));
                        push(&tr("action.export_file"), Action::Form(Form::SaveExport));
                        push(&tr("menu.remove"), self.delete_saves(false));
                        if !self.selected().s("campaign").is_empty() {
                            push(&tr("menu.remove_campaign"), self.delete_saves(true));
                        }
                    }
                    push(
                        &tr("menu.save_folder"),
                        self.command(&["saves", "open", &self.selection]),
                    );
                } else {
                    push(&tr("menu.incidents_folder"), self.open("incidents"));
                    push(&tr("menu.logs_folder"), self.open("logs"));
                }
            }
        }
        items
    }

    pub(super) fn overlay(&self, w: &Window, cx: &mut Context<Self>) -> Div {
        let viewport = w.viewport_size();
        let backdrop = div()
            .absolute()
            .inset_0()
            .occlude()
            .flex()
            .items_center()
            .justify_center();
        if let Overlay::Menu(menu, point) = self.overlay {
            let items = self.menu_items(menu);
            let height = f32::from(unit(items.len().max(1) as f32 * 30. + 20.))
                .min(f32::from(viewport.height) - 28.);
            let width = unit(256.);
            let top = (point.y + unit(4.))
                .min(viewport.height - px(height + 10.))
                .max(px(10.));
            let left = point
                .x
                .min(viewport.width - width - unit(16.))
                .max(unit(8.));
            let mut menu = col()
                .gap_0()
                .bg(rgb(colors().button))
                .border_1()
                .border_color(rgb(colors().line))
                .rounded_lg()
                .shadow_lg()
                .p_2()
                .absolute()
                .top(top)
                .left(left)
                .w(width)
                .max_h(px(height))
                .id("context-menu")
                .overflow_y_scroll()
                .on_mouse_down_out(cx.listener(|s, _, w, cx| s.act(Action::Close, w, cx)));
            if items.is_empty() {
                menu = menu.child(note(tr("menu.empty")).px_2().py_1())
            }
            for (idx, (name, action)) in items.into_iter().enumerate() {
                let color = if matches!(
                    &action,
                    Action::RemoveMods
                        | Action::Confirm("confirm.profile" | "confirm.category", ..)
                ) || matches!(&action, Action::Run(args) if args.get(1).is_some_and(|op| op == "delete"))
                {
                    colors().error
                } else {
                    colors().text
                };
                menu = menu.child(
                    link(("choice", idx), action, cx)
                        .justify_start()
                        .text_color(rgb(color))
                        .child(div().truncate().child(name)),
                );
            }
            return backdrop.child(menu);
        }
        let mut body = col().gap_2().p_4();
        let (name, submit) = match &self.overlay {
            Overlay::Form(d) => {
                if matches!(d.form, Form::Game) {
                    body = body.child(note(tr("relink.default")));
                }
                if matches!(d.form, Form::Relink) {
                    let p = self.profile();
                    body = body
                        .child(strong(p.s("name").to_owned()))
                        .child(info_row("settings.game", p.s("game").to_owned()))
                        .child(note(tr(if p.b("relink_pending") {
                            "relink.recover"
                        } else {
                            "relink.hint"
                        })));
                }
                if matches!(d.form, Form::Launch) && self.profile().b("vanilla") {
                    body =
                        body.child(note(tr("inspect.warning")).text_color(rgb(colors().warning)));
                }
                if let Form::Capture(selected) = d.form {
                    let mut choices = row().flex_wrap();
                    for kind in capture::Kind::ALL {
                        choices = choices.child(if selected == kind {
                            chip(tr(kind.label()), colors().accent)
                                .id(kind.label())
                                .px_3()
                                .py_1()
                        } else {
                            btn(
                                kind.label(),
                                tr(kind.label()),
                                Action::Form(Form::Capture(kind)),
                                cx,
                            )
                        });
                    }
                    body = body.child(choices).child(note(tr("capture.fit")));
                    if selected != capture::Kind::Shot {
                        body = body.child(note(tr("capture.limit")));
                    }
                }
                for (index, input) in d.inputs.iter().enumerate() {
                    let mut field = row().child(space().child(input.field.clone()));
                    if matches!(input.kind, PathKind::File | PathKind::Either) {
                        field = field.child(btn(
                            ("file", index),
                            tr("action.browse_file"),
                            Action::Browse(index, false),
                            cx,
                        ));
                    }
                    if matches!(input.kind, PathKind::Directory | PathKind::Either) {
                        field = field.child(btn(
                            ("folder", index),
                            tr("action.browse_folder"),
                            Action::Browse(index, true),
                            cx,
                        ));
                    }
                    body = body.child(col().gap_1().child(note(tr(input.label))).child(field));
                }
                for (i, &(name, value)) in d.flags.iter().enumerate() {
                    if i == 1 && matches!(d.form, Form::Launch) {
                        body = body.child(
                            row()
                                .child(note(tr("launch.renderer")))
                                .child(self.renderer_select(value, true, cx)),
                        );
                        continue;
                    }
                    body = body.child(
                        row()
                            .id(("flag-hint", i))
                            .when(matches!(name, "forms.hidden" | "forms.desktop"), |v| {
                                v.tooltip(move |_, cx| {
                                    cx.new(|_| {
                                        Tip(tr(if name == "forms.hidden" {
                                            "forms.hidden_hint"
                                        } else {
                                            "forms.desktop_hint"
                                        }))
                                    })
                                    .into()
                                })
                            })
                            .child(toggle(("flag", i), value, Action::Toggle(i), cx))
                            .child(tr(name)),
                    )
                }
                (
                    d.title,
                    Some(if d.preview_only() {
                        "compat.preview"
                    } else {
                        d.submit
                    }),
                )
            }
            Overlay::Confirm(title, text, _) => {
                body = body.child(text.clone());
                (
                    *title,
                    Some(
                        if matches!(
                            *title,
                            "confirm.profile"
                                | "confirm.slots"
                                | "confirm.uninstall"
                                | "confirm.remove"
                                | "confirm.category"
                                | "confirm.clear"
                        ) {
                            "action.delete"
                        } else {
                            "action.confirm"
                        },
                    ),
                )
            }
            Overlay::Info(title, text) => {
                body = body.child(text.clone());
                (*title, None)
            }
            Overlay::Captures => {
                body = body.child(self.captures.details(&self.profile_id));
                ("capture.results", None)
            }
            Overlay::Conflicts(report) => {
                body = body.child(self.conflict_report(report, cx));
                ("menu.conflicts", None)
            }
            Overlay::Inspection(report, section, page) => {
                body = body.child(self.inspection_panel(report, *section, *page, cx));
                (report.title, None)
            }
            _ => return backdrop,
        };
        if self.error {
            body = body.child(note(self.message.clone()).text_color(rgb(colors().error)))
        }
        let mut actions = row().p_3().flex_none().justify_end().child(btn(
            "close",
            if submit.is_some() {
                tr("action.cancel")
            } else {
                tr("action.close")
            },
            Action::Close,
            cx,
        ));
        if let Some(submit) = submit {
            actions = actions.child(
                primary("accept", tr(submit), Action::Submit, cx)
                    .when(submit == "action.delete", |v| {
                        v.bg(rgb(colors().error)).border_color(rgb(colors().error))
                    }),
            );
        }
        backdrop.bg(rgba(0x08090bae)).child(
            col()
                .gap_0()
                .max_h(viewport.height - unit(54.))
                .w(if matches!(self.overlay, Overlay::Inspection(..)) {
                    unit(760.).min(viewport.width - unit(36.))
                } else {
                    unit(548.)
                })
                .bg(rgb(colors().panel))
                .border_1()
                .border_color(rgb(colors().line))
                .rounded_lg()
                .shadow_xl()
                .child(heading(tr(name)).p_4().flex_none())
                .child(line())
                .child(
                    div()
                        .id("form-scroll")
                        .min_h_0()
                        .overflow_y_scroll()
                        .child(body),
                )
                .child(line())
                .child(actions),
        )
    }
}
