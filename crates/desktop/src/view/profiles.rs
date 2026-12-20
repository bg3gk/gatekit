use super::*;
use crate::sidebar::Row;
use std::time::Duration;

fn halo(base: Div, opacity: f32) -> Div {
    base.shadow(vec![BoxShadow {
        offset: point(px(0.), px(0.)),
        color: rgb(colors().green).opacity(opacity).into(),
        blur_radius: unit(7.),
        spread_radius: unit(1.5),
        inset: false,
    }])
}

fn portrait(p: &Value, active: bool, animate: bool, index: usize) -> AnyElement {
    let image = icon(p, 34.);
    if !active {
        return image
            .when(p.running(), |v| v.border_1().border_color(rgb(state(p).1)))
            .into_any_element();
    }
    let base = div()
        .flex_none()
        .border_1()
        .border_color(rgb(colors().green))
        .rounded_md()
        .child(image);
    if !animate {
        return halo(base, 0.48).into_any_element();
    }
    base.with_animation(
        ("pulse", index),
        Animation::new(Duration::from_millis(2400))
            .repeat_synced()
            .with_max_fps(12.),
        |v, t| halo(v, 0.45 - 0.23 * (std::f32::consts::TAU * t).cos()),
    )
    .into_any_element()
}

impl Desktop {
    fn sidebar_entry(
        &self,
        ix: usize,
        narrow: bool,
        w: &Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let searching = !self.search.read(cx).text.trim().is_empty();
        let (item, id, label, offline) = match self.sidebar.rows[ix] {
            Row::Group(i, count) => {
                let category = &self.sidebar.layout.groups[i];
                let key = format!("@{category}");
                let label = if category.is_empty() {
                    tr("forms.none")
                } else {
                    category.clone()
                };
                let closed = !searching && self.sidebar.layout.collapsed.contains(category);
                let command =
                    if searching {
                        Action::Menu(Menu::Category(i))
                    } else {
                        Action::Run(self.layout_command(&[
                            if closed { "expand" } else { "collapse" },
                            category,
                        ]))
                    };
                let item = clickable(
                    SharedString::from(format!("category:{category}")),
                    command,
                    cx,
                )
                .h(unit(30.))
                .w_full()
                .gap_1()
                .px_1()
                .text_color(rgb(colors().muted))
                .hover(|v| v.bg(rgb(colors().panel)))
                .on_mouse_down(
                    MouseButton::Right,
                    cx.listener(move |s, _, w, cx| s.act(Action::Menu(Menu::Category(i)), w, cx)),
                )
                .when(!searching, |v| {
                    v.child(glyph(if closed { Symbol::Next } else { Symbol::Down }).size(unit(15.)))
                })
                .child(
                    strong(label.clone())
                        .text_size(unit(NOTE))
                        .flex_1()
                        .truncate(),
                )
                .child(note(count.to_string()))
                .child(
                    link(("category-menu", i), Action::Menu(Menu::Category(i)), cx)
                        .size(unit(25.))
                        .px_0()
                        .child(glyph(Symbol::More)),
                );
                (item, key, label, false)
            }
            Row::Profile(i) => {
                let p = &self.profiles[i];
                let key = p.s("id").to_owned();
                let label = p.s("name").to_owned();
                let live = sidebar::live(p);
                let offline = p.b("offline");
                let active = self.profile_id == key;
                let visible = if narrow { 2 } else { 3 };
                let mut chips = row().h(unit(17.)).gap_1().overflow_hidden();
                if offline {
                    chips = chips.child(note(tr("state.offline")).text_color(rgb(colors().error)));
                }
                for name in strings(p.items("badges")).take(visible) {
                    chips = chips.child(badge(name));
                }
                let extra = p.items("badges").len().saturating_sub(visible);
                if extra > 0 {
                    chips = chips.child(note(format!("+{extra}")).text_size(unit(BADGE)))
                }
                let details = col()
                    .flex_1()
                    .gap_0()
                    .child(
                        row()
                            .gap_1()
                            .child(
                                strong(label.clone())
                                    .truncate()
                                    .flex_1()
                                    .when(live, |v| v.text_color(rgb(colors().green))),
                            )
                            .when(p.b("favorite"), |v| {
                                v.child(
                                    glyph(Symbol::Favorite)
                                        .text_size(unit(NOTE))
                                        .text_color(rgb(colors().accent)),
                                )
                            }),
                    )
                    .child(chips);
                let id = key.clone();
                let tip = if state(p).0.is_empty() {
                    label.clone()
                } else {
                    format!("{label} · {}", tr(status_hint(state(p).0)))
                };
                let item = selection(("profile", i), active, Action::Profile(key.clone()), cx)
                    .gap_2()
                    .px_2()
                    .h(unit(54.))
                    .tooltip(move |_, cx| cx.new(|_| Tip(tip.clone())).into())
                    .on_mouse_down(
                        MouseButton::Right,
                        cx.listener(move |s, _, w, cx| {
                            s.act(Action::Profile(id.clone()), w, cx);
                            if !offline {
                                s.act(Action::Menu(Menu::Profile), w, cx);
                            }
                        }),
                    )
                    .child(portrait(
                        p,
                        live,
                        self.sidebar.animate && w.is_window_active(),
                        i,
                    ))
                    .child(details);
                (item, key, label, offline)
            }
        };
        let item = if searching || offline {
            item
        } else {
            let key = id.clone();
            let item = item.on_key_down(cx.listener(move |s, e: &KeyDownEvent, _, cx| {
                if e.keystroke.modifiers.alt && matches!(e.keystroke.key.as_str(), "up" | "down") {
                    cx.stop_propagation();
                    s.move_neighbor(&key, e.keystroke.key == "down", cx);
                }
            }));
            crate::reorder::profile(item, id, label, self, cx)
        };
        div().w_full().pb(unit(2.)).child(item).into_any_element()
    }
    fn active_strip(&self, cx: &mut Context<Self>) -> Stateful<Div> {
        let mut strip = row()
            .id("running-profiles")
            .flex_none()
            .h(unit(34.))
            .px_1()
            .gap_1()
            .rounded_md()
            .bg(gradient(
                mix(colors().bar, colors().green, 0.3),
                mix(colors().bar, colors().green, 0.08),
                90.,
            ))
            .overflow_x_scroll();
        let count = self.sidebar.active.len();
        for &i in &self.sidebar.active {
            let p = &self.profiles[i];
            let label = p.s("name").to_owned();
            let tip = format!(
                "{}\n{} · {} · PID {}",
                message("profile.switch", json!({"name":label})),
                tr(status_hint(state(p).0)),
                renderer(p),
                p["session"].n("pid")
            );
            strip = strip.child(
                clickable(("running", i), Action::Jump(p.s("id").to_owned()), cx)
                    .h(unit(28.))
                    .justify_center()
                    .when(count > 1 && p.s("id") == self.profile_id, |v| {
                        v.border_color(rgb(colors().green))
                    })
                    .when(!sidebar::live(p), |v| v.border_color(rgb(state(p).1)))
                    .hover(|v| v.bg(rgb(colors().green).opacity(0.24)))
                    .tooltip(move |_, cx| cx.new(|_| Tip(tip.clone())).into())
                    .child(icon(p, 24.))
                    .when(count > 3, |v| v.w(unit(28.)))
                    .when(count <= 3, |v| {
                        v.flex_1()
                            .pl(unit(1.))
                            .pr_1()
                            .gap_1()
                            .child(strong(label).flex_1().truncate().text_size(unit(NOTE)))
                    })
                    .when(count == 1, |v| {
                        v.child(status(self, p, "strip-session").flex_none())
                    }),
            );
        }
        strip
    }

    pub(super) fn sidebar(&self, narrow: bool, cx: &mut Context<Self>) -> Div {
        let items = list(
            self.profiles_scroll.clone(),
            cx.processor(move |s, ix, w, cx| s.sidebar_entry(ix, narrow, w, cx)),
        )
        .size_full();
        col()
            .w(unit(if narrow { 226. } else { 268. }))
            .h_full()
            .flex_none()
            .px_2()
            .py_2()
            .gap_1()
            .bg(rgb(colors().bar))
            .border_r_1()
            .border_color(rgb(colors().line))
            .child(
                row()
                    .gap_1()
                    .child(heading(tr("nav.profiles")))
                    .child(note(self.profiles.len().to_string()))
                    .child(space())
                    .child(
                        link("sort", Action::Menu(Menu::Sort), cx)
                            .px_1()
                            .gap_1()
                            .child(tr(match self.sidebar.layout.sort {
                                Sort::Recent => "sort.recent",
                                Sort::Name => "sort.name",
                                Sort::Manual => "sort.manual",
                            }))
                            .child(glyph(Symbol::Down).size(unit(15.))),
                    )
                    .child(
                        link("new-category", Action::Form(Form::Category(None)), cx)
                            .px_1()
                            .tooltip(|_, cx| cx.new(|_| Tip(tr("forms.category_new"))).into())
                            .child(glyph(Symbol::Sort)),
                    ),
            )
            .when(!self.sidebar.active.is_empty(), |v| {
                v.child(self.active_strip(cx))
            })
            .child(self.search.clone())
            .child(
                space()
                    .when(!self.sidebar.rows.is_empty(), |v| v.child(items))
                    .when(self.sidebar.rows.is_empty(), |v| {
                        v.child(
                            note(if self.profiles.is_empty() {
                                tr("state.new")
                            } else {
                                tr("state.not_found")
                            })
                            .p_2(),
                        )
                    }),
            )
            .child(
                row()
                    .gap_1()
                    .child(
                        btn("new", "", Action::Form(Form::Create), cx)
                            .gap_1()
                            .flex_1()
                            .child(glyph(Symbol::Add))
                            .child(tr("profile.new")),
                    )
                    .child(
                        link("attach", Action::Form(Form::Attach), cx).child(tr("action.attach")),
                    ),
            )
    }
}

pub(super) fn star(favorite: bool) -> Svg {
    glyph(if favorite {
        Symbol::Favorite
    } else {
        Symbol::Star
    })
    .text_color(rgb(if favorite {
        colors().accent
    } else {
        colors().muted
    }))
}
