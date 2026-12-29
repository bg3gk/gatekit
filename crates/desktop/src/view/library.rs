use super::*;

mod commands;
mod details;
mod entry;
mod inspector;

enum Line {
    Header(String, Vec<usize>),
    Unordered,
    Item(usize),
}

fn campaign(row: &Value) -> &str {
    if row.s("version_key").is_empty() && !row.items("issues").is_empty() {
        "damaged"
    } else {
        row.s("campaign")
    }
}

impl Desktop {
    fn groups(&self, indices: impl IntoIterator<Item = usize>) -> Vec<(&str, Vec<usize>)> {
        let mut groups = Vec::<(&str, Vec<usize>)>::new();
        let mut positions = HashMap::new();
        for i in indices {
            let id = campaign(&self.rows()[i]);
            let position = positions.entry(id).or_insert_with(|| {
                groups.push((id, Vec::new()));
                groups.len() - 1
            });
            groups[*position].1.push(i);
        }
        groups
    }

    pub fn visible_slots(&self, indices: Vec<usize>, cx: &App) -> Vec<usize> {
        let searching = !self.filter.read(cx).text.trim().is_empty();
        self.groups(indices)
            .into_iter()
            .filter(|(id, _)| searching || !self.campaign_collapsed(id))
            .flat_map(|(_, items)| items)
            .collect()
    }

    fn lines(&self, cx: &App) -> Vec<Line> {
        if self.page != Page::Saves {
            let mut lines = vec![];
            let mut separated = self.page != Page::Mods;
            for i in self.visible(cx) {
                if !separated && self.rows()[i].n("position") == 0 {
                    lines.push(Line::Unordered);
                    separated = true;
                }
                lines.push(Line::Item(i));
            }
            return lines;
        }
        let searching = !self.filter.read(cx).text.trim().is_empty();
        let groups = if searching {
            self.groups(self.visible(cx))
        } else {
            self.groups(0..self.rows().len())
        };
        let mut lines = Vec::new();
        for (id, items) in groups {
            let expanded = searching || !self.campaign_collapsed(id);
            lines.push(Line::Header(id.to_owned(), items.clone()));
            if expanded {
                lines.extend(items.into_iter().map(Line::Item));
            }
        }
        lines
    }

    pub fn library_positions(&self, cx: &App) -> Vec<String> {
        self.lines(cx)
            .into_iter()
            .map(|line| match line {
                Line::Unordered => ":unordered".into(),
                Line::Header(id, _) => format!(":campaign:{id}"),
                Line::Item(i) => self.rows()[i].s(self.page.key()).to_owned(),
            })
            .collect()
    }

    fn includes_selection(&self, group: &[usize]) -> bool {
        group
            .iter()
            .any(|&i| self.rows()[i].s(self.page.key()) == self.selection)
    }

    fn header_row(&mut self, id: &str, group: &[usize], cx: &mut Context<Self>) -> Div {
        // A search changes the visible count, not the campaign's current avatar or class.
        let searching = !self.filter.read(cx).text.trim().is_empty();
        let all;
        let campaign_slots = if searching && !matches!(id, "" | "damaged") {
            all = self
                .rows()
                .iter()
                .enumerate()
                .filter(|(_, item)| campaign(item) == id)
                .map(|(i, _)| i)
                .collect::<Vec<_>>();
            all.as_slice()
        } else {
            group
        };
        let avatar = if matches!(id, "" | "damaged") {
            None
        } else {
            self.campaign_artwork(campaign_slots, cx)
        };
        let first = campaign_slots
            .iter()
            .map(|&i| &self.rows()[i])
            .find(|item| !item.s("version_key").is_empty())
            .unwrap_or(&self.rows()[group[0]]);
        let title = match id {
            "" => tr("library.unknown"),
            "damaged" => tr("library.damaged"),
            _ => first.s("campaign_name").to_owned(),
        };
        let collapsed = !searching && self.campaign_collapsed(id);
        let active = collapsed && self.includes_selection(group);
        let class = i18n::field(first.s("class"));
        let count = message("job.remove", json!({"count":group.len()}));
        div().h(unit(50.)).child(
            selection(
                ("campaign", group[0]),
                active,
                Action::Campaign(id.to_owned()),
                cx,
            )
            .relative()
            .h(unit(48.))
            .overflow_hidden()
            .gap_2()
            .pl_2()
            .pr_1()
            .when(!active, |v| v.bg(rgb(colors().bar)))
            .child(glyph(if collapsed {
                Symbol::Next
            } else {
                Symbol::Down
            }))
            .child(
                col()
                    .gap_0()
                    .flex_1()
                    .child(strong(title).truncate())
                    .child(
                        row()
                            .gap_1()
                            .when(!class.is_empty(), |s| {
                                s.child(note(class).min_w_0().truncate()).child(note("·"))
                            })
                            .child(note(count).flex_none()),
                    ),
            )
            .when_some(avatar, |item, portrait| {
                // Keep the eyes just above the midpoint. The row clips the
                // shoulders and crown, leaving the face at preview scale.
                item.child(div().w(unit(70.)).flex_none()).child(
                    img(portrait)
                        .absolute()
                        .size(unit(104.))
                        .right(unit(-20.))
                        .top(unit(-18.)),
                )
            }),
        )
    }

    pub fn delete_saves(&self, campaign: bool) -> Action {
        let mut command = scoped(&["saves", "delete"], self.root());
        if campaign {
            command.extend(args(&["--campaign", self.selected().s("campaign")]))
        } else {
            command.extend(self.selected_ids())
        }
        Action::Run(command)
    }
    fn toolbar(&self, count: usize, cx: &mut Context<Self>) -> Div {
        let mut bar = row()
            .flex_none()
            .flex_wrap()
            .px_3()
            .py_2()
            .child(space().child(self.filter.clone()))
            .child(note(message("library.shown", json!({"count":count}))));
        if self.page != Page::Logs && !self.unavailable() {
            let (action, title) = if self.page == Page::Saves {
                (Action::Form(Form::SaveImport), tr("action.import_file"))
            } else {
                (Action::Menu(Menu::Install), tr("action.install_file"))
            };
            bar = bar.child(
                btn("import", "", action, cx)
                    .gap_1()
                    .child(glyph(Symbol::Add))
                    .child(title),
            );
        }
        bar
    }

    fn bulk_bar(&self, cx: &mut Context<Self>) -> Div {
        let mut bar = row()
            .flex_none()
            .px_3()
            .pb_2()
            .child(caption(message(
                "library.selected",
                json!({"count":self.marked.len()}),
            )))
            .child(link("clear", Action::Clear, cx).child(tr("action.clear")));
        if self.page == Page::Saves {
            bar = bar.child(
                btn(
                    "delete-many",
                    tr("action.delete_many"),
                    self.delete_saves(false),
                    cx,
                )
                .text_color(rgb(colors().error)),
            )
        } else {
            bar = bar
                .child(btn(
                    "enable-many",
                    tr("action.enable"),
                    Action::ToggleMods(true),
                    cx,
                ))
                .when_some(self.preview_enable(), |v, action| {
                    v.child(btn("preview-many", tr("compat.preview_enable"), action, cx))
                })
                .child(btn(
                    "disable-many",
                    tr("action.disable"),
                    Action::ToggleMods(false),
                    cx,
                ))
                .when(self.can_replace(), |v| {
                    v.child(
                        btn("remove-many", tr("action.remove"), Action::RemoveMods, cx)
                            .text_color(rgb(colors().error)),
                    )
                })
        }
        bar
    }
    pub(super) fn library(&mut self, narrow: bool, cx: &mut Context<Self>) -> Div {
        let visible = self.lines(cx);
        let length = visible.len();
        let count = visible
            .iter()
            .filter(|line| matches!(line, Line::Item(_)))
            .count();
        // A collapsed header still represents its slots. Search narrows the
        // header's group, so a filtered-out selection stays hidden.
        let show_selection = visible.iter().any(|line| match line {
            Line::Header(_, group) => self.includes_selection(group),
            Line::Item(i) => self.rows()[*i].s(self.page.key()) == self.selection,
            Line::Unordered => false,
        });
        let items = uniform_list(
            "collection",
            length,
            cx.processor(move |s, range: std::ops::Range<usize>, _, cx| {
                range
                    .map(|ix| match &visible[ix] {
                        Line::Item(i) => s.library_row(*i, cx),
                        Line::Unordered => row()
                            .h(unit(50.))
                            .px_2()
                            .child(caption(tr("mods.separate")))
                            .child(space().child(line())),
                        Line::Header(id, items) => s.header_row(id, items, cx),
                    })
                    .collect::<Vec<_>>()
            }),
        )
        .size_full()
        .track_scroll(&self.items_scroll);
        let mut body = col().flex_1().gap_0().child(self.toolbar(count, cx));
        if self.page == Page::Mods {
            let mut filters = row().gap_1().px_3().pb_2().flex_wrap();
            for (key, filter) in [
                ("mods.all", ModFilter::All),
                ("mods.bg3", ModFilter::Bg3),
                ("mods.gatekit", ModFilter::GateKit),
                ("mods.translations", ModFilter::Translations),
                ("mods.conflicts", ModFilter::Conflicts),
            ] {
                filters = filters.child(
                    link(key, Action::Filter(filter), cx)
                        .h(unit(26.))
                        .child(tr(key))
                        .when(self.mod_filter == filter, |v| {
                            v.text_color(rgb(colors().accent))
                                .bg(rgb(colors().selected))
                        }),
                );
            }
            if !self.unavailable() {
                filters = filters
                    .child(space())
                    .child(
                        link(
                            "all-resources",
                            Action::Inspect(inspection::Request::Resources(None)),
                            cx,
                        )
                        .child(tr("inspect.resources")),
                    )
                    .child(
                        link(
                            "all-storage",
                            Action::Inspect(inspection::Request::Profile(None)),
                            cx,
                        )
                        .child(tr("inspect.profile")),
                    );
            }
            if !self.content.items("loaders").is_empty() {
                let mut detail = tr("mods.loader_hint");
                for loader in self.content.items("loaders") {
                    let state = match loader.s("state") {
                        "profile" => tr("menu.profile"),
                        "loaded" => tr("state.loaded"),
                        code => i18n::field(code),
                    };
                    detail.push_str(&format!(
                        "\n\n{} {} · {}\n{}",
                        loader.s("provider"),
                        loader.s("version"),
                        state,
                        loader.s("path")
                    ));
                }
                filters = filters.child(space()).child(
                    link("loaders", Action::Info("mods.loaders", detail), cx)
                        .h(unit(26.))
                        .child(tr("mods.loaders")),
                );
            }
            body = body.child(filters);
            if self.content["order_complete"] == false {
                body = body.child(
                    note(tr("mods.outdated"))
                        .px_3()
                        .pb_2()
                        .text_color(rgb(colors().warning)),
                );
            }
        }
        if self.profile().running() && self.page != Page::Logs {
            let source = if self.page == Page::Saves {
                tr("library.completed")
            } else {
                tr("library.config")
            };
            body = body.child(
                row()
                    .px_4()
                    .pb_2()
                    .child(caption(tr("library.read_only")))
                    .child(note(source)),
            );
        }
        if !self.marked.is_empty() && !self.unavailable() {
            body = body.child(self.bulk_bar(cx))
        }
        if !self.content.items("issues").is_empty() {
            let issues = strings(self.content.items("issues"))
                .map(i18n::diagnostic)
                .collect::<Vec<_>>()
                .join("\n");
            body = body.child(
                row().px_4().pb_2().child(
                    link("issues", Action::Info("profile.issues", issues), cx)
                        .child(message(
                            "library.review",
                            json!({"count":self.content.items("issues").len()}),
                        ))
                        .text_color(rgb(colors().error)),
                ),
            );
        }
        let empty = if self.content.is_null() {
            if self.error {
                tr("library.failed")
            } else {
                tr("library.reading")
            }
        } else if !self.rows().is_empty() {
            tr("library.no_matches")
        } else {
            match self.page {
                Page::Mods => tr("library.no_mods"),
                Page::Saves => tr("library.no_saves"),
                _ => tr("library.no_logs"),
            }
        };
        if length == 0 {
            return body.child(
                col()
                    .flex_1()
                    .items_center()
                    .justify_center()
                    .child(note(empty)),
            );
        }
        let details = if show_selection {
            self.details(cx)
        } else {
            col().p_3().child(note(tr("library.choose")))
        };
        let width = if narrow { 276. } else { 352. };
        body.child(
            row()
                .flex_1()
                .min_h_0()
                .items_stretch()
                .gap_0()
                .child(
                    div()
                        .w(unit(width))
                        .flex_none()
                        .h_full()
                        .px_2()
                        .child(items),
                )
                .child(
                    scroll(SharedString::from(format!(
                        "details-{:?}-{}-{}",
                        self.page, self.selection, self.resource_page
                    )))
                    .border_l_1()
                    .border_color(rgb(colors().line))
                    .child(details),
                ),
        )
    }
}
