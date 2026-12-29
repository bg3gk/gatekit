use super::*;

/// Both veils are painted over the final crop, so text contrast stays
/// consistent as the panel changes width.
pub(super) fn banner(image: Arc<RenderImage>, height: f32) -> Div {
    let veil = |angle, start, end| {
        div().absolute().inset_0().rounded_md().bg(linear_gradient(
            angle,
            linear_color_stop(rgba(start), 0.),
            linear_color_stop(rgba(end), 1.),
        ))
    };
    col()
        .relative()
        .flex_none()
        .h(unit(height))
        .rounded_md()
        .overflow_hidden()
        .p_3()
        .justify_end()
        .text_color(rgb(0xffffff))
        .bg(rgb(0x101217))
        .child(
            img(image)
                .absolute()
                .inset_0()
                .size_full()
                .rounded_md()
                .object_fit(ObjectFit::Cover),
        )
        .child(veil(90., 0x080b1480, 0x080b1400))
        .child(veil(180., 0x080b1400, 0x080b14cc))
}

pub(super) fn preview(path: &str, empty: &str, h: f32, logo: &Arc<RenderImage>) -> Div {
    let background = div()
        .flex_none()
        .h(unit(h))
        .rounded_md()
        .overflow_hidden()
        .bg(rgb(colors().well))
        .flex()
        .justify_center()
        .items_center();
    if path.is_empty() {
        background.child(
            col()
                .items_center()
                .gap_2()
                .child(img(logo.clone()).size(unit(55.)).opacity(0.6))
                .child(note(empty.to_owned())),
        )
    } else {
        background.child(
            img(PathBuf::from(path))
                .size_full()
                .object_fit(ObjectFit::Contain),
        )
    }
}

pub(super) fn difficulty(save: &Value) -> String {
    let values = strings(save.items("difficulty")).collect::<Vec<_>>();
    if values.contains(&"RulesetHonour") {
        return tr("game.honour").to_owned();
    }
    match values.first().copied().unwrap_or(save.s("difficulty")) {
        "DifficultyEasy" => tr("game.explorer"),
        "DifficultyMedium" => tr("game.balanced"),
        "DifficultyHard" => tr("game.tactician"),
        "DifficultyCustom" => tr("game.custom"),
        other => other.to_owned(),
    }
    .to_owned()
}

fn campaign_time(save: &Value) -> String {
    let raw = save.s("play_time");
    let mut parts = raw.split(':');
    match (parts.next(), parts.next()) {
        (Some(hours), Some(minutes)) => {
            message("overview.time", json!({"hours":hours, "minutes":minutes}))
        }
        _ => raw.to_owned(),
    }
}

pub(super) fn location(save: &Value) -> String {
    match save.s("location") {
        "TUT_Avernus_C" => tr("game.nautiloid"),
        "WLD_Main_A" => tr("game.wilderness"),
        "CAMP_SUB" => tr("game.camp"),
        "GOB_ThroneRoom_SUB" => tr("game.sanctum"),
        "SCL_Main_A" => tr("game.cursed"),
        "BGO_Main_A" => tr("game.rivington"),
        "CTY_Main_A" => tr("game.city"),
        other => other.to_owned(),
    }
}

impl Desktop {
    pub(super) fn save_preview(&mut self, height: f32, cx: &mut Context<Self>) -> Div {
        let pictures = self.selected_artwork(cx);
        let save = self.selected();
        if self.show_spinner()
            && (self.content.is_null() || pictures.is_none() && self.artwork.loading())
        {
            return col()
                .h(unit(88.))
                .flex_none()
                .items_center()
                .justify_center()
                .rounded_md()
                .bg(rgb(colors().well))
                .child(self.die())
                .child(note(if self.content.is_null() {
                    tr("overview.reading")
                } else {
                    tr("overview.opening")
                }));
        }
        let pictures = pictures.unwrap_or_default();
        let has_art = pictures.image.is_some();
        let mut body = if let Some(main) = pictures.image {
            banner(main, height).child(
                col()
                    .gap_0()
                    .child(heading(save.s("name").to_owned()).truncate())
                    .child(
                        note(location(save).to_owned())
                            .text_color(rgb(0xe8e5ee))
                            .truncate(),
                    ),
            )
        } else {
            col().gap_1().when(!save.is_null(), |v| {
                v.child(heading(save.s("name").to_owned()).truncate())
            })
        };
        let members = save.items("party");
        if pictures.party.iter().any(Option::is_some) {
            let mut party = row()
                .gap_1()
                .flex_wrap()
                .when(has_art, |v| v.max_h(unit(height - 64.)).overflow_hidden());
            let mut order = (0..members.len()).collect::<Vec<_>>();
            order.sort_by_key(|index| {
                (
                    pictures.summoners.get(index).unwrap_or(index).to_owned(),
                    pictures.summoners.contains_key(index),
                )
            });
            for index in order {
                let member = &members[index];
                let summoned = pictures.summoners.contains_key(&index);
                let Some(Some(picture)) = pictures.party.get(index) else {
                    continue;
                };
                let title = if index == 0 {
                    save.s("character")
                } else if summoned && !member.s("race").is_empty() {
                    member.s("race")
                } else {
                    match member.s("origin") {
                        "Laezel" => &tr("game.lae_zel"),
                        "DarkUrge" => &tr("game.dark_urge"),
                        name => name,
                    }
                };
                let description = [
                    title.to_owned(),
                    if summoned {
                        tr("game.summon")
                    } else {
                        i18n::field(member.s("class"))
                    },
                ]
                .into_iter()
                .filter(|s| !s.is_empty())
                .collect::<Vec<_>>()
                .join("  ·  ");
                let avatar = div()
                    .id(("party", index))
                    .flex_none()
                    .rounded_full()
                    .overflow_hidden()
                    .flex()
                    .items_center()
                    .justify_center()
                    .size(unit(if index == 0 {
                        44.
                    } else if summoned {
                        30.
                    } else {
                        38.
                    }))
                    .bg(rgb(colors().bar))
                    .border_2()
                    .border_color(rgb(if index == 0 {
                        colors().accent
                    } else {
                        colors().panel
                    }))
                    .tooltip(move |_, cx| cx.new(|_| Tip(description.clone())).into())
                    .child(
                        img(picture.clone())
                            .size_full()
                            .object_fit(ObjectFit::Cover),
                    );
                party = party.child(avatar);
            }
            body = body.child(party);
        }
        body
    }

    pub(super) fn overview(&mut self, narrow: bool, cx: &mut Context<Self>) -> Stateful<Div> {
        let picture = self.save_preview(if narrow { 164. } else { 216. }, cx);
        let p = self.profile();
        let save = self.selected();
        let session = &p["session"];
        let mut latest = card()
            .flex_1()
            .child(
                row()
                    .flex_wrap()
                    .child(heading(tr("overview.latest")))
                    .child(space())
                    .child(
                        link("all-saves", Action::Page(Page::Saves), cx)
                            .child(tr("overview.all"))
                            .child(glyph(Symbol::Next).size(unit(15.))),
                    ),
            )
            .child(picture);
        if !save.is_null() {
            let mut hero = vec![save.s("character").to_owned(), i18n::field(save.s("class"))];
            if save.n("level") > 0 {
                hero.push(message("overview.level", json!({"level":save.n("level")})))
            }
            let facts = [difficulty(save), campaign_time(save)]
                .into_iter()
                .filter(|s| !s.is_empty())
                .map(|s| badge(&s));
            latest = latest
                .child(heading(
                    hero.into_iter()
                        .filter(|s| !s.is_empty())
                        .collect::<Vec<_>>()
                        .join("  ·  "),
                ))
                .child(row().gap_1().flex_wrap().children(facts))
                .when(!self.unavailable() && !save.s("date").is_empty(), |v| {
                    v.child(
                        primary(
                            "continue",
                            tr("action.continue"),
                            self.command(&["run", "--save", save.s("slot")]),
                            cx,
                        )
                        .w_full()
                        .h(unit(34.)),
                    )
                });
        } else if !self.content.is_null() && !self.unavailable() {
            latest = latest
                .child(heading(tr("overview.new")))
                .child(note(tr("overview.empty")))
                .child(
                    row()
                        .flex_wrap()
                        .child(primary(
                            "new-play",
                            tr("launch.play"),
                            self.command(&["run", "--menu"]),
                            cx,
                        ))
                        .child(btn(
                            "import-save",
                            tr("overview.import"),
                            Action::Form(Form::SaveImport),
                            cx,
                        )),
                );
        }
        let info = &self.info;
        let badges = if info.items("badges").is_empty() {
            p.items("badges")
        } else {
            info.items("badges")
        };
        let mut mods = card().child(
            row()
                .child(heading(tr("overview.mods")))
                .when(info.is_null() && self.show_spinner(), |v| {
                    v.child(self.spinner_die("summary-d20"))
                })
                .child(space())
                .child(link("changes", Action::Composition, cx).child(tr("action.details"))),
        );
        for (key, label, filter) in [
            ("mod", tr("overview.bg3"), ModFilter::Bg3),
            ("package", tr("overview.gatekit"), ModFilter::GateKit),
        ] {
            let enabled = info[format!("{key}_enabled")].as_u64();
            let count = info[format!("{key}_count")].as_u64();
            let label_count = match (enabled, count) {
                (Some(n), Some(total)) => format!("{n} / {total}"),
                (Some(n), None) if filter == ModFilter::Bg3 => {
                    message("overview.deployed", json!({"count":n}))
                }
                (Some(n), None) => message("overview.loaded", json!({"count":n})),
                _ if info.is_null() => "…".into(),
                _ => "—".into(),
            };
            mods = mods.child(
                link(key, Action::Filter(filter), cx)
                    .w_full()
                    .child(strong(label))
                    .child(space())
                    .child(caption(label_count))
                    .child(glyph(Symbol::Next).size(unit(15.))),
            );
        }
        let extra = strings(badges)
            .filter(|b| !matches!(*b, "BG3 Mods" | "GateKit Mods"))
            .map(badge)
            .collect::<Vec<_>>();
        if !extra.is_empty() {
            mods = mods.child(row().flex_wrap().gap_1().children(extra));
        }
        if !info.s("overlay").is_empty() {
            mods = mods.child(info_row("overview.overlay", i18n::field(info.s("overlay"))))
        }
        for loader in info.items("loaders").iter().take(3) {
            let state = i18n::field(loader.s("state"));
            let summary = [loader.s("provider"), loader.s("version"), &state]
                .into_iter()
                .filter(|s| !s.is_empty())
                .collect::<Vec<_>>()
                .join("  ·  ");
            mods = mods.child(note(summary));
        }
        if !info.s("error").is_empty() {
            mods =
                mods.child(note(i18n::diagnostic(info.s("error"))).text_color(rgb(colors().error)))
        }
        let last = info["last_run"].as_u64().unwrap_or_else(|| p.n("last_run"));
        let mut activity = card()
            .child(
                row()
                    .child(heading(tr("overview.activity")))
                    .child(space())
                    .child(
                        link("open-logs", Action::Page(Page::Logs), cx)
                            .child(tr("nav.logs"))
                            .child(glyph(Symbol::Next).size(unit(15.))),
                    ),
            )
            .child(Date::unix(last).fact("date.launch", &self.clock, cx))
            .when(!save.s("date").is_empty(), |v| {
                v.child(Date::iso(save.s("date")).fact("date.save", &self.clock, cx))
            })
            .when(self.info.get("build").is_some(), |v| {
                v.child(info_row("overview.build", build_label(&self.info)))
            });
        if self.can_relink() && info["installation"]["error"].is_string() {
            activity = activity
                .child(note(tr("relink.unavailable")).text_color(rgb(colors().warning)))
                .child(btn(
                    "relink",
                    tr("relink.title"),
                    Action::Form(Form::Relink),
                    cx,
                ));
        }
        if p.running() {
            activity = activity.child(
                row()
                    .child(status(self, p, "activity-session"))
                    .child(space())
                    .child(note(renderer(p))),
            );
            if session.n("pid") > 0
                && !matches!(session.s("state"), "starting" | "stopping" | "busy")
            {
                if let Some(target) = capture::Target::read(p) {
                    activity = activity.child(btn(
                        "frame",
                        tr("menu.frame"),
                        Action::Run(target.quick(&["shot"])),
                        cx,
                    ));
                }
                if !p.b("vanilla") {
                    activity = activity.child(btn(
                        "conflicts",
                        tr("menu.conflicts"),
                        self.conflicts(&["show"]),
                        cx,
                    ));
                }
            }
        } else {
            let outcome = info["last_outcome"].as_str().unwrap_or(p.s("last_outcome"));
            if !matches!(outcome, "never" | "") {
                let outcome = match outcome {
                    "graceful" => tr("state.graceful"),
                    "forced" => tr("state.forced"),
                    "interrupted" => tr("state.interrupted"),
                    "timeout" => tr("state.timeout"),
                    "crash" => tr("state.crash"),
                    "abnormal_exit" => tr("state.abnormal"),
                    "unknown" => tr("date.unknown"),
                    other => other.to_owned(),
                };
                activity = activity.child(info_row("overview.result", outcome.to_owned()));
            }
        }
        let mut body = col().p_3().gap_3().child(
            row()
                .items_start()
                .gap_3()
                .when(narrow, |v| v.flex_col().items_stretch())
                .child(latest.when(narrow, |s| s.flex_none()))
                .child(
                    col()
                        .flex_1()
                        .when(narrow, |s| s.flex_none())
                        .gap_3()
                        .child(mods)
                        .child(activity),
                ),
        );
        if !p.s("notes").is_empty() {
            body = body.child(
                card()
                    .child(
                        row()
                            .child(heading(tr("forms.notes")))
                            .child(note(p.s("group").to_owned()))
                            .child(space())
                            .when(!p.running(), |v| {
                                v.child(
                                    link("edit-notes", Action::Form(Form::Organize), cx)
                                        .child(tr("action.edit")),
                                )
                            }),
                    )
                    .child(p.s("notes").to_owned()),
            )
        } else if !p.running() {
            body = body.child(row().child(
                link("edit-notes", Action::Form(Form::Organize), cx).child(tr("overview.notes")),
            ))
        }
        scroll("overview").child(body)
    }
    pub fn composition(&self) -> String {
        let badges = if self.info.items("badges").is_empty() {
            self.profile().items("badges")
        } else {
            self.info.items("badges")
        };
        let mut text = strings(badges)
            .map(i18n::field)
            .collect::<Vec<_>>()
            .join("  ·  ");
        if self.info.b("media_adapter") {
            text.push_str(&format!("\n\n{}", tr("overview.media")));
        }
        let loaders = self.info.items("loaders");
        if !loaders.is_empty() {
            text.push_str(&format!("\n\n{}", tr("overview.loaders")));
            for loader in loaders {
                let version = loader["version"]
                    .as_str()
                    .map(str::to_owned)
                    .unwrap_or_else(|| tr("overview.unknown"));
                text.push_str(&format!(
                    "\n{} {} · {}\n{}",
                    loader.s("provider"),
                    version,
                    i18n::field(loader.s("state")),
                    loader.s("path")
                ));
            }
        }
        if !self.info.items("disabled").is_empty() {
            text.push_str(&format!("\n\n{}", tr("overview.disabled")));
            for line in strings(self.info.items("disabled")) {
                text.push_str(&format!("\n{}", i18n::change(line)));
            }
        }
        for (source, heading) in [
            (false, tr("overview.changes")),
            (true, tr("overview.excluded")),
        ] {
            let mut added = false;
            for change in strings(self.info.items("changes")) {
                let path = change.strip_prefix("Excluded from installation: ");
                if path.is_some() != source {
                    continue;
                }
                if !added {
                    text.push_str(&format!("\n\n{heading}"));
                    added = true;
                }
                text.push_str(&format!(
                    "\n{}",
                    path.map_or_else(|| i18n::change(change), str::to_owned)
                ));
            }
        }
        let loaded = self.info.items("modules");
        if !loaded.is_empty() {
            text.push_str(&format!(
                "\n\n{}",
                message("overview.modules", json!({"count":loaded.len()}))
            ));
            for module in loaded {
                text.push_str(&format!("\n{}", module.s("path")));
            }
        }
        if !self.info.s("error").is_empty() {
            text.push_str(&format!("\n\n{}", i18n::diagnostic(self.info.s("error"))))
        }
        text
    }
    fn network_settings(&self, cx: &mut Context<Self>) -> Div {
        let data = &self.info["network_status"];
        let status = model::Network::status(data);
        let editable = !self.unavailable() && !self.info.running() && data["active"].is_null();
        let idle = self.reading.is_none() && self.busy.is_none();
        let mut panel = card()
            .child(heading(tr("network.title")))
            .child(note(tr("network.scope")));
        if let Some(state) = status {
            for (name, route, enable, disable) in [
                ("network.lan", state.lan, "lan-on", "lan-off"),
                (
                    "network.internet",
                    state.internet,
                    "internet-on",
                    "internet-off",
                ),
            ] {
                let (verb, label) = if route.requested {
                    (disable, "network.disable")
                } else {
                    (enable, "network.enable")
                };
                let requested = if state.preferences_invalid {
                    "network.unreadable"
                } else if route.requested {
                    "network.yes"
                } else {
                    "network.no"
                };
                let authorized = if route.authorized {
                    "network.allowed"
                } else {
                    "network.denied"
                };
                let color = if route.requested != route.authorized {
                    colors().warning
                } else if route.authorized {
                    colors().green
                } else {
                    colors().secondary
                };
                panel = panel.child(
                    row()
                        .flex_wrap()
                        .child(strong(tr(name)).min_w(unit(86.)))
                        .child(note(tr(requested)))
                        .child(chip(tr(authorized), color))
                        .when_some(route.active, |v, enabled| {
                            v.child(note(tr(if enabled {
                                "network.active_on"
                            } else {
                                "network.active_off"
                            })))
                        })
                        .child(space())
                        .when(editable && idle && !state.preferences_invalid, |v| {
                            v.child(btn(verb, tr(label), self.command(&["network", verb]), cx))
                        }),
                );
            }
            panel = panel
                .child(note(tr(model::service_label(data))))
                .child(note(tr("network.scope_lan")));
            if !data["active"].s("diagnostic").is_empty() {
                panel = panel.child(note(i18n::diagnostic(data["active"].s("diagnostic"))));
            }
            if state.restart_required {
                panel = panel
                    .child(note(tr("network.restart_needed")).text_color(rgb(colors().warning)));
            } else {
                panel = panel.child(note(tr("network.next")));
            }
            if data.b("pending_launch") {
                panel = panel.child(note(tr("network.pending")));
            } else if !state.ready {
                let message = tr(if state.preferences_invalid {
                    "network.reset"
                } else {
                    "network.incomplete"
                });
                panel = panel.child(note(message.clone()).text_color(rgb(colors().warning)));
                if !data.s("diagnostic").is_empty() {
                    let detail = i18n::diagnostic(data.s("diagnostic"));
                    if detail != message {
                        panel = panel.child(note(detail));
                    }
                }
            }
        } else {
            let detail = if !data.s("error").is_empty() {
                i18n::diagnostic(data.s("error"))
            } else if self.reading.is_some() {
                tr("network.checking")
            } else {
                tr("settings.unverified")
            };
            panel = panel.child(note(detail).text_color(rgb(colors().warning)));
        }
        if !editable {
            panel = panel.child(note(tr("settings.stop")));
        }
        if idle {
            let mut buttons = row().flex_wrap();
            if editable && let Some(state) = status {
                if !state.preferences_invalid
                    && !data.b("pending_launch")
                    && data.s("service") == "running"
                {
                    buttons = buttons.child(btn(
                        "network.repair",
                        tr("network.repair"),
                        self.command(&["network", "repair"]),
                        cx,
                    ));
                }
                if state.preferences_invalid
                    || state.lan.requested
                    || state.internet.requested
                    || data.b("present")
                {
                    buttons = buttons.child(btn(
                        "network.offline",
                        tr("network.offline"),
                        self.command(&["network", "disable"]),
                        cx,
                    ));
                }
            }
            panel = panel.child(
                buttons
                    .child(
                        link("network.manage", Action::Page(Page::App), cx)
                            .child(tr("network.manage")),
                    )
                    .child(link("network.retry", Action::Reload, cx).child(tr("network.retry"))),
            );
        }
        panel
    }

    pub(super) fn settings(&self, cx: &mut Context<Self>) -> Stateful<Div> {
        let p = self.profile();
        let mut launch = card().child(heading(tr("settings.launch")));
        if p.running() {
            launch = launch.child(note(tr("settings.stop")).text_color(rgb(colors().warning)))
        }
        if !p.running() {
            launch = launch.child(
                row()
                    .flex_wrap()
                    .child(tr("launch.renderer"))
                    .child(self.renderer_select(renderer(p) == "Vulkan", false, cx))
                    .child(space())
                    .child(btn(
                        "launch-once",
                        tr("launch.once"),
                        Action::Form(Form::Launch),
                        cx,
                    )),
            );
        }
        for (key, flag, label) in [
            ("skip_intro", "--skip-intro", tr("forms.skip")),
            ("hidden", "--hidden", tr("forms.hidden")),
            ("sound", "--sound", tr("forms.sound")),
            ("gamepad", "--gamepad", tr("forms.gamepad")),
            ("vanilla", "--vanilla", tr("settings.vanilla")),
            ("achievements", "--achievements", tr("forms.achievements")),
        ] {
            let active = p.b(key);
            let allowed = !p.running() && !(key == "achievements" && p.b("vanilla"));
            let mut option = row().child(label).child(space());
            option = if allowed {
                option.child(
                    toggle(
                        key,
                        active,
                        self.set(flag, if active { "false" } else { "true" }),
                        cx,
                    )
                    .when(key == "hidden", |v| {
                        v.tooltip(|_, cx| cx.new(|_| Tip(tr("forms.hidden_hint"))).into())
                    }),
                )
            } else {
                option.child(note(if key == "achievements" && p.b("vanilla") {
                    tr("settings.default")
                } else if active {
                    tr("state.on")
                } else {
                    tr("state.off")
                }))
            };
            launch = launch.child(option);
        }
        let destination = if p.b("continue") {
            tr("overview.latest")
        } else if !p.s("save").is_empty() {
            p.s("save").to_owned()
        } else if !p.s("level").is_empty() {
            p.s("level").to_owned()
        } else {
            tr("settings.menu")
        };
        launch = launch
            .child(line())
            .child(
                row()
                    .child(note(tr("settings.start")))
                    .child(strong(destination.to_owned()).truncate().flex_1())
                    .when(!p.running(), |v| {
                        v.child(btn(
                            "destination",
                            tr("action.change"),
                            Action::Form(Form::Startup),
                            cx,
                        ))
                    }),
            )
            .child(info_row(
                "settings.achievements",
                if self.info.s("achievements_status").is_empty() {
                    tr("settings.eligibility").to_owned()
                } else {
                    i18n::field(self.info.s("achievements_status"))
                },
            ))
            .child(info_row(
                "overview.overlay",
                if self.info.s("overlay").is_empty() {
                    tr("settings.unverified")
                } else {
                    i18n::field(self.info.s("overlay"))
                },
            ));
        let profile = card()
            .child(
                row()
                    .child(heading(tr("settings.files")))
                    .child(space())
                    .child(link("open-location", self.open("root"), cx).child(tr("menu.open"))),
            )
            .child(info_row("menu.profile", self.root().to_owned()))
            .child(info_row("settings.game", p.s("game").to_owned()))
            .when_some(installation_note(&self.info["installation"]), |v, text| {
                v.child(note(text))
            })
            .child(info_row("library.id", p.s("id").to_owned()))
            .when(!p.running(), |v| {
                v.child(
                    row()
                        .flex_wrap()
                        .child(btn(
                            "import-settings",
                            tr("settings.import"),
                            Action::Form(Form::ImportSettings),
                            cx,
                        ))
                        .child(btn(
                            "sync",
                            tr("settings.refresh"),
                            Action::run(&["profile", "refresh", self.root()]),
                            cx,
                        ))
                        .child(btn(
                            "relink",
                            tr("relink.title"),
                            Action::Form(Form::Relink),
                            cx,
                        ))
                        .child(btn(
                            "profile-details",
                            tr("menu.organize"),
                            Action::Form(Form::Organize),
                            cx,
                        )),
                )
            });
        let retention = &self.info["usage"]["retention"];
        let sessions = retention["sessions"].as_u64().unwrap_or(20);
        let mib = retention["mib"].as_u64().unwrap_or(1024);
        let diagnostics = card()
            .child(heading(tr("settings.diagnostics")))
            .child(note(message(
                "settings.keep",
                json!({"sessions":sessions,"mib":mib}),
            )))
            .when(!p.running(), |v| {
                v.child(
                    row()
                        .flex_wrap()
                        .child(btn(
                            "budget",
                            tr("settings.limits"),
                            Action::Form(Form::Retention),
                            cx,
                        ))
                        .child(btn(
                            "clean",
                            tr("settings.trim"),
                            Action::run(&["profile", "clean", self.root()]),
                            cx,
                        ))
                        .child(
                            link(
                                "clean-all",
                                Action::confirm(
                                    "confirm.clear",
                                    tr("settings.remove"),
                                    args(&["profile", "clean", self.root(), "--all"]),
                                ),
                                cx,
                            )
                            .child(tr("settings.clear")),
                        ),
                )
            });
        scroll("profile-settings").child(
            col()
                .p_3()
                .gap_3()
                .child(launch)
                .child(self.network_settings(cx))
                .child(profile)
                .child(diagnostics),
        )
    }

    pub(super) fn updates(
        &self,
        key: Vec<String>,
        source: &str,
        local: Form,
        cx: &mut Context<Self>,
    ) -> Div {
        let mut body = col().gap_2();
        let mut buttons = row().flex_wrap();
        if !source.is_empty() {
            let check = self.checks.get(&key);
            if let Some(result) = check {
                if result.is_null() {
                    body = body.child(note(tr("update.checking")))
                } else if result.b("available") {
                    buttons = buttons.child(primary(
                        "install-release",
                        message("update.install", json!({"version":result.s("version")})),
                        Action::Run(key.clone()),
                        cx,
                    ));
                } else if !result.s("reason").is_empty() {
                    body = body.child(note(i18n::diagnostic(result.s("reason"))));
                } else {
                    body = body.child(note(tr("update.ready")))
                }
            }
            if !check.is_some_and(Value::is_null) {
                buttons = buttons.child(btn(
                    "check-release",
                    tr("update.check"),
                    Action::Check(key),
                    cx,
                ))
            }
        }
        body.child(buttons.child(btn(
            "local-release",
            tr(if matches!(local, Form::PackageLocal) {
                "menu.local"
            } else {
                "update.zip"
            }),
            Action::Form(local),
            cx,
        )))
    }
    pub(super) fn global(&self, cx: &mut Context<Self>) -> Stateful<Div> {
        let data = &self.content;
        let mut page = col()
            .w_full()
            .max_w(unit(850.))
            .p_6()
            .gap_3()
            .child(title(self.page.title()));
        if self.page == Page::Tools {
            page = page.child(note(tr("tools.summary")));
            let status = if data.is_null() {
                "tools.check"
            } else if data.b("verified") {
                "tools.verified"
            } else if data.b("ready") {
                "tools.installed"
            } else if data.b("installed") {
                "tools.repair"
            } else {
                "tools.missing"
            };
            let mut tools = card()
                .child(
                    row()
                        .child(heading("GateKit Tools"))
                        .child(chip(
                            tr(status),
                            if status == "tools.repair" {
                                colors().warning
                            } else {
                                colors().secondary
                            },
                        ))
                        .child(space())
                        .child(
                            link("verify", Action::run(&["tools", "verify"]), cx)
                                .child(tr("tools.verify")),
                        ),
                )
                .child(info_row("forms.location", data.s("path").to_string()));
            if data.b("installed") {
                tools = tools
                    .child(info_row("library.version", data.s("version").to_owned()))
                    .child(info_row("tools.size", bytes(data.n("bytes"))));
                for missing in strings(data.items("missing")) {
                    tools = tools.child(note(missing.to_string()).text_color(rgb(colors().error)))
                }
                tools = tools
                    .child(line())
                    .child(self.updates(
                        args(&["tools", "update"]),
                        data.s("repository"),
                        Form::ToolsZip,
                        cx,
                    ))
                    .child(
                        row()
                            .child(btn(
                                "repair",
                                tr("tools.fix"),
                                Action::Form(Form::ToolsRepair),
                                cx,
                            ))
                            .child(space())
                            .child(
                                link(
                                    "uninstall",
                                    Action::confirm(
                                        "confirm.uninstall",
                                        message("tools.warning", json!({"path":data.s("path")})),
                                        args(&["tools", "remove", "--confirm"]),
                                    ),
                                    cx,
                                )
                                .text_color(rgb(colors().error))
                                .child(tr("tools.remove")),
                            ),
                    );
            } else if !data.is_null() {
                tools = tools.child(row().child(primary(
                    "install-tools",
                    tr("tools.install"),
                    Action::Form(Form::ToolsInstall),
                    cx,
                )));
            }
            tools = tools.child(
                row()
                    .child(primary(
                        "setup-dev",
                        tr("tools.setup"),
                        Action::run(&["setup"]),
                        cx,
                    ))
                    .child(
                        link("add-path", Action::run(&["path", "add"]), cx)
                            .child(tr("tools.add_path")),
                    )
                    .child(
                        link("remove-path", Action::run(&["path", "remove"]), cx)
                            .child(tr("tools.remove_path")),
                    ),
            );
            page = page.child(tools)
        } else {
            page = page
                .child(self.service_settings(cx))
                .child(self.appearance(cx));
            let path = if self.info.s("source").is_empty() {
                tr("settings.install")
            } else {
                self.info.s("source").to_owned()
            };
            page = page
                .child(
                    card()
                        .child(
                            row()
                                .child(heading("Baldur’s Gate 3"))
                                .child(space())
                                .child(btn(
                                    "game",
                                    tr("settings.choose"),
                                    Action::Form(Form::Game),
                                    cx,
                                )),
                        )
                        .child(note(path.to_owned()).font(assets::mono()))
                        .when(self.info.get("build").is_some(), |v| {
                            v.child(info_row("overview.build", build_label(&self.info)))
                        })
                        .when_some(installation_note(&self.info), |v, text| v.child(note(text)))
                        .when(!self.info.s("error").is_empty(), |v| {
                            v.child(
                                note(i18n::diagnostic(self.info.s("error")))
                                    .text_color(rgb(colors().error)),
                            )
                        }),
                )
                .child(
                    card()
                        .child(
                            row()
                                .child(heading("GateKit Manager"))
                                .child(note(data.s("version").to_owned())),
                        )
                        .child(info_row("settings.home", data.s("home").to_owned()))
                        .when_some(data["warning"].as_str(), |card, issue| {
                            card.child(
                                note(message(
                                    "update.report",
                                    json!({"error": i18n::diagnostic(issue)}),
                                ))
                                .text_color(rgb(colors().error)),
                            )
                        })
                        .when_some(
                            data["last_update"]["result"]["version"].as_str(),
                            |card, version| {
                                card.child(note(message(
                                    "update.completed",
                                    json!({"version":version}),
                                )))
                            },
                        )
                        .when_some(
                            data["last_update"]["result"]["error"].as_str(),
                            |card, issue| {
                                card.child(
                                    note(message(
                                        "update.failed",
                                        json!({"error": i18n::diagnostic(issue)}),
                                    ))
                                    .text_color(rgb(colors().error)),
                                )
                            },
                        )
                        .child(
                            row()
                                .child(note(tr("forms.release")))
                                .child(
                                    div()
                                        .flex_1()
                                        .truncate()
                                        .child(data.s("repository").to_owned()),
                                )
                                .child(btn(
                                    "source",
                                    tr("action.change"),
                                    Action::Form(Form::Repository),
                                    cx,
                                )),
                        )
                        .child(self.updates(
                            args(&["update"]),
                            data.s("repository"),
                            Form::ManagerZip,
                            cx,
                        )),
                )
                .child(
                    card()
                        .child(heading(tr("settings.shortcuts")))
                        .child(info_row("Ctrl + N", tr("profile.new")))
                        .child(info_row("Ctrl + F", tr("settings.find")))
                        .child(info_row("Ctrl + ↑ / ↓", tr("settings.switch")))
                        .child(info_row("Ctrl + Alt + ↑ / ↓", tr("settings.move")))
                        .child(info_row("Alt + ↑ / ↓", tr("settings.arrange")))
                        .child(info_row("Ctrl + 1–5", tr("settings.tabs")))
                        .child(info_row("Ctrl + L", tr("settings.search")))
                        .child(info_row("Ctrl + Enter", tr("launch.play")))
                        .child(info_row("F5", tr("settings.reload"))),
                );
        }
        scroll("app-settings").child(col().items_center().child(page))
    }
}

fn build_label(info: &Value) -> String {
    info["build"]
        .as_u64()
        .map_or_else(|| tr("date.unknown"), |n| n.to_string())
}

fn installation_note(info: &Value) -> Option<String> {
    if info["verification"] == "stock-bin" {
        Some(tr("settings.verified"))
    } else if let Some(error) = info["error"].as_str() {
        Some(i18n::diagnostic(error))
    } else {
        gatekit_manager::desktop::installation_notice(info)
            .map(|(key, names)| message(key, json!({"name": names})))
    }
}
