use super::*;

impl Desktop {
    pub(super) fn library_row(&mut self, i: usize, cx: &mut Context<Self>) -> Div {
        let pic = self.row_artwork(i, cx);
        let item = &self.rows()[i];
        let id = item.s(self.page.key()).to_string();
        let active = self.selection == id;
        let mut entry = selection(("item", i), active, Action::Select(id.clone()), cx)
            .h(unit(48.))
            .relative()
            .overflow_hidden()
            .gap_1()
            .px_2()
            .on_mouse_down(
                MouseButton::Right,
                cx.listener(move |s, _, w, cx| {
                    if !s.marked.contains(&id) {
                        s.marked.clear()
                    }
                    s.act(Action::Select(id.clone()), w, cx);
                    s.act(Action::Menu(Menu::Item), w, cx);
                }),
            );
        let id = item.s(self.page.key()).to_owned();
        let position = item.n("position");
        if let Some(pic) = &pic
            && matches!(self.page, Page::Mods | Page::Saves)
            && !item.b("package")
        {
            entry = entry.child(
                img(pic.clone())
                    .absolute()
                    .right_0()
                    .top_0()
                    .h_full()
                    .w(unit(120.))
                    .object_fit(ObjectFit::Cover),
            );
        }
        if self.page == Page::Mods && self.rows().first().is_some_and(|r| r.n("position") > 0) {
            let digits = self.rows().len().ilog10() as f32 + 1.;
            entry = entry.child(
                note(if position == 0 {
                    String::new()
                } else {
                    position.to_string()
                })
                .text_color(rgb(colors().accent))
                .text_right()
                .w(unit((digits * 7.).max(16.)))
                .flex_none(),
            );
        }
        if self.page != Page::Logs && !self.unavailable() && !item.b("duplicate") {
            let (checked, action, tip) = if self.page == Page::Saves || !self.marked.is_empty() {
                (
                    self.marked.contains(&id),
                    Action::Mark(id.clone()),
                    "action.choose",
                )
            } else {
                (
                    item.b("enabled"),
                    Action::ToggleOne(id.clone()),
                    "library.toggle",
                )
            };
            entry = entry.child(
                link(("check", i), action, cx)
                    .px_1()
                    .text_color(rgb(if checked {
                        colors().accent
                    } else {
                        colors().muted
                    }))
                    .tooltip(move |_, cx| cx.new(|_| Tip(tr(tip))).into())
                    .child(
                        glyph(if checked {
                            Symbol::Checked
                        } else {
                            Symbol::Unchecked
                        })
                        .when(checked, |v| v.text_color(rgb(colors().accent))),
                    ),
            );
        }

        let log_name;
        let (name, subtitle) = match self.page {
            Page::Saves => (item.s("name"), i18n::field(item.s("kind"))),
            Page::Logs => {
                log_name = i18n::field(item.s("kind"));
                (log_name.as_str(), String::new())
            }
            Page::Mods if item.b("package") => (
                item.s("title"),
                format!("{}   {}", item.s("version"), item.s("author")),
            ),
            _ => {
                let bundle = self.bundle(item);
                let text = if item.s("uuid").is_empty() {
                    i18n::field(item.s("kind"))
                } else if bundle.items("modules").len() > 1 {
                    bundle.s("id").to_owned()
                } else {
                    format!("{}   {}", item.s("version"), item.s("author"))
                };
                (item.s("name"), text)
            }
        };
        if item.b("package") {
            let face = div()
                .size(unit(32.))
                .rounded_md()
                .overflow_hidden()
                .flex_none();
            entry = entry.child(match &pic {
                Some(image) => {
                    face.child(img(image.clone()).size_full().object_fit(ObjectFit::Cover))
                }
                None => face
                    .bg(rgb(colors().line))
                    .flex()
                    .items_center()
                    .justify_center()
                    .child(strong(gatekit_manager::monogram(name, &id, 0).0)),
            });
        }
        let mut text = col()
            .flex_1()
            .gap_0()
            .child(strong(name.to_owned()).truncate())
            .child(match self.page {
                Page::Saves => row().gap_1().child(note(subtitle)).child(
                    Date::iso(item.s("date"))
                        .label(("saved", i), &self.clock, cx)
                        .truncate(),
                ),
                Page::Logs => row().child(
                    Date::unix(item.n("reported_unix_ms") / 1000)
                        .label(("incident", i), &self.clock, cx)
                        .truncate(),
                ),
                _ => row()
                    .gap_1()
                    .child(badge(if item.b("package") { "GateKit" } else { "BG3" }))
                    .child(note(subtitle).flex_1().truncate()),
            });
        if pic.is_some() {
            text = match self.page {
                Page::Saves => text.mr(unit(58.)),
                Page::Mods => text.mr(unit(18.)),
                _ => text,
            };
        }
        entry = entry.child(text);
        if self.page == Page::Mods {
            let mut tag = if !item.b("enabled") {
                chip(tr("state.off"), colors().secondary)
            } else if item.b("package") && !item.b("active") {
                chip(tr("state.inactive"), colors().warning)
            } else {
                chip(tr("state.enabled"), colors().green)
            };
            if self.page == Page::Mods && !item.b("package") && pic.is_some() {
                tag = tag.bg(rgb(colors().bg).opacity(0.90));
            }
            entry = entry.child(tag);
        }
        if item.b("has_issues")
            || !item.items("issues").is_empty()
            || !item.items("warnings").is_empty()
            || !item.s("reason").is_empty()
        {
            entry = entry.child(glyph(Symbol::Warning).text_color(rgb(colors().error)))
        }
        if self.sortable_mod(item, cx) {
            entry = reorder::library(entry, id, name.to_owned(), self, cx);
        }
        div().h(unit(50.)).child(entry)
    }
}
