use super::*;
mod avatars;
mod chrome;
mod conflicts;
mod die;
mod inspection_panel;
use avatars::generated_icon;
#[cfg(feature = "visual-tests")]
pub(crate) use die::face;
mod library;
mod overlays;
mod overview;
mod profiles;

struct Tip(String);

impl Render for Tip {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        div()
            .rounded_md()
            .p_2()
            .bg(rgb(colors().panel))
            .border_1()
            .border_color(rgb(colors().line))
            .text_size(unit(NOTE))
            .text_color(rgb(colors().text))
            .max_w(unit(290.))
            .child(self.0.clone())
    }
}

fn row() -> Div {
    div().flex().flex_row().items_center().gap_2().min_w_0()
}
fn col() -> Div {
    div().flex().flex_col().gap_2().min_w_0().min_h_0()
}
fn space() -> Div {
    div().flex_1().min_w_0().min_h_0()
}
fn line() -> Div {
    div().h(px(1.)).w_full().bg(rgb(colors().line)).flex_none()
}
fn title(text: impl Into<SharedString>) -> Div {
    div()
        .text_size(unit(TITLE))
        .font_weight(FontWeight::BOLD)
        .child(text.into())
}
fn heading(text: impl Into<SharedString>) -> Div {
    div()
        .text_size(unit(HEADING))
        .font_weight(FontWeight::BOLD)
        .child(text.into())
}
fn note(text: impl Into<SharedString>) -> Div {
    div()
        .text_size(unit(NOTE))
        .font_weight(FontWeight::MEDIUM)
        .text_color(rgb(colors().muted))
        .child(text.into())
}
pub(crate) mod date;
use date::Date;
fn strong(text: impl Into<SharedString>) -> Div {
    div().font_weight(FontWeight::SEMIBOLD).child(text.into())
}
fn caption(text: impl Into<SharedString>) -> Div {
    strong(text)
        .text_color(rgb(colors().accent))
        .text_size(unit(NOTE))
}
use crate::assets::{Symbol, glyph};
fn card() -> Div {
    col()
        .flex_none()
        .p_3()
        .rounded_lg()
        .bg(rgb(colors().panel))
        .border_1()
        .border_color(rgb(colors().line))
}
fn scroll(id: impl Into<ElementId>) -> Stateful<Div> {
    div()
        .id(id)
        .flex_1()
        .min_h_0()
        .min_w_0()
        .overflow_y_scroll()
}
fn badge(name: &str) -> Div {
    let (key, color) = match name {
        "Vanilla" => ("state.vanilla", colors().green),
        "Ready" => ("state.ready", colors().green),
        "Enabled" => ("state.enabled", colors().green),
        "Inactive" => ("state.inactive", colors().warning),
        "Off" => ("state.off", colors().secondary),
        "GateKit Mods" => ("overview.gatekit", colors().accent),
        "BG3 Mods" => ("overview.bg3", colors().secondary),
        "Modified" => ("state.modified", colors().warning),
        "Unknown" => ("date.unknown", colors().warning),
        "Missing" => ("state.missing", colors().error),
        "Crashed" => ("state.crash", colors().error),
        "SE" | "NML" | "GateKit" => return chip(name.to_owned(), colors().accent),
        _ => return chip(name.to_owned(), colors().secondary),
    };
    chip(tr(key), color)
}

fn chip(name: String, color: u32) -> Div {
    div()
        .flex_none()
        .text_size(unit(BADGE))
        .line_height(unit(16.))
        .font_weight(FontWeight::SEMIBOLD)
        .rounded(unit(4.))
        .px(unit(5.))
        .text_color(rgb(color))
        .bg(rgb(color).opacity(0.105))
        .child(name)
}
fn status_hint(state: &'static str) -> &'static str {
    match state {
        "state.isolated" => "state.isolated_hint",
        "state.hidden" => "state.hidden_hint",
        _ => state,
    }
}

fn status(s: &Desktop, p: &Value, id: &'static str) -> Stateful<Div> {
    let (text, color) = s
        .busy
        .as_ref()
        .and_then(|job| job.transition)
        .filter(|_| p.s("id") == s.profile_id)
        .map_or_else(|| state(p), |label| (label, colors().accent));
    row()
        .id(id)
        .when(status_hint(text) != text, |v| {
            v.tooltip(move |_, cx| cx.new(|_| Tip(tr(status_hint(text)))).into())
        })
        .gap_1()
        .child(div().size(unit(6.)).rounded_full().bg(rgb(color)))
        .child(
            div()
                .text_size(unit(NOTE))
                .text_color(rgb(color))
                .child(tr(text)),
        )
}
fn gradient(dark: u32, light: u32, angle: f32) -> Background {
    linear_gradient(
        angle,
        linear_color_stop(rgb(dark), 0.),
        linear_color_stop(rgb(light), 1.),
    )
}

fn icon(p: &Value, side: f32) -> Div {
    let container = div()
        .size(unit(side))
        .flex_none()
        .rounded(unit(side * 0.16))
        .overflow_hidden()
        .bg(rgb(colors().button))
        .flex()
        .items_center()
        .justify_center();
    if p.b("custom_icon") && !p.s("icon").is_empty() {
        container.child(
            img(PathBuf::from(p.s("icon")))
                .size_full()
                .rounded(unit(side * 0.16))
                .object_fit(ObjectFit::Cover),
        )
    } else {
        let key = (p.s("name").to_owned(), p.s("id").to_owned(), p.n("seed"));
        container.child(
            img(move |w: &mut Window, cx: &mut App| generated_icon(&key, w, cx))
                .size_full()
                .rounded(unit(side * 0.16)),
        )
    }
}
fn clickable(id: impl Into<ElementId>, action: Action, cx: &mut Context<Desktop>) -> Stateful<Div> {
    let keyboard = action.clone();
    row()
        .id(id)
        .focusable()
        .tab_stop(true)
        .flex_none()
        .cursor_pointer()
        .rounded_md()
        .border_1()
        .border_color(gpui::transparent_black())
        .focus_visible(|s| s.border_color(rgb(colors().accent)))
        .on_click(cx.listener(move |s, _, w, c| {
            c.stop_propagation();
            s.act(action.clone(), w, c)
        }))
        .on_key_down(cx.listener(move |s, e: &KeyDownEvent, w, c| {
            if matches!(e.keystroke.key.as_str(), "space" | "enter") {
                c.stop_propagation();
                s.act(keyboard.clone(), w, c)
            }
        }))
}
fn control(id: impl Into<ElementId>, action: Action, cx: &mut Context<Desktop>) -> Stateful<Div> {
    clickable(id, action, cx)
        .h(unit(30.))
        .px_2()
        .justify_center()
        .text_color(rgb(colors().muted))
        .text_size(unit(BASE))
        .font_weight(FontWeight::SEMIBOLD)
}
fn link(id: impl Into<ElementId>, action: Action, cx: &mut Context<Desktop>) -> Stateful<Div> {
    control(id, action, cx).hover(|s| s.bg(rgb(colors().hover)).text_color(rgb(colors().text)))
}
fn btn(
    id: impl Into<ElementId>,
    name: impl Into<SharedString>,
    action: Action,
    cx: &mut Context<Desktop>,
) -> Stateful<Div> {
    control(id, action, cx)
        .text_color(rgb(colors().text))
        .bg(rgb(colors().button))
        .border_color(rgb(colors().line))
        .px_3()
        .hover(|s| s.bg(rgb(colors().hover)))
        .child(name.into())
}
fn primary(
    id: impl Into<ElementId>,
    name: impl Into<SharedString>,
    action: Action,
    cx: &mut Context<Desktop>,
) -> Stateful<Div> {
    control(id, action, cx)
        .child(name.into())
        .text_color(rgb(colors().on_accent))
        .bg(rgb(colors().accent))
        .border_color(rgb(colors().accent))
        .px_4()
        .hover(|s| {
            s.bg(rgb(mix(
                colors().accent,
                if colors().light { 0 } else { 0xffffff },
                0.12,
            )))
        })
}
fn selection(
    id: impl Into<ElementId>,
    active: bool,
    action: Action,
    cx: &mut Context<Desktop>,
) -> Stateful<Div> {
    clickable(id, action, cx)
        .px_3()
        .w_full()
        .when(active, |v| {
            v.bg(rgb(colors().selected))
                .border_color(rgb(colors().outline))
        })
        .hover(|s| s.bg(rgb(colors().hover)))
}
fn toggle(
    id: impl Into<ElementId>,
    active: bool,
    action: Action,
    cx: &mut Context<Desktop>,
) -> Stateful<Div> {
    clickable(id, action, cx)
        .w(unit(34.))
        .h(unit(20.))
        .rounded_full()
        .p(unit(3.))
        .bg(rgb(if active {
            colors().accent
        } else {
            colors().muted
        }))
        .when(active, |v| v.justify_end())
        .child(div().size(unit(12.)).rounded_full().bg(rgb(if active {
            colors().on_accent
        } else {
            colors().panel
        })))
}
fn info_row(key: &'static str, value: impl Into<SharedString>) -> Div {
    let label = if key.contains('.') {
        tr(key)
    } else {
        key.into()
    };
    row()
        .items_start()
        .child(note(label).w(unit(115.)).flex_none())
        .child(
            div()
                .flex_1()
                .min_w_0()
                .when(
                    matches!(
                        key,
                        "library.id"
                            | "library.uuid"
                            | "library.session"
                            | "library.pid"
                            | "library.version"
                            | "library.campaign"
                            | "library.bundle"
                            | "forms.location"
                            | "settings.home"
                            | "settings.game"
                            | "menu.profile"
                            | "resources.source"
                            | "resources.final"
                            | "resources.field"
                            | "resources.anchor"
                    ),
                    |v| v.font(assets::mono()).text_size(unit(NOTE)),
                )
                .child(value.into()),
        )
}

impl Desktop {
    fn profile_bar(&self, narrow: bool, cx: &mut Context<Self>) -> Div {
        let p = self.profile();
        let mut bar = row()
            .px_3()
            .h(unit(64.))
            .flex_none()
            .gap_2()
            .child(icon(p, 38.))
            .child(
                col()
                    .flex_1()
                    .gap_0()
                    .ml_1()
                    .child(title(p.s("name").to_owned()).truncate())
                    .when(!state(p).0.is_empty(), |v| {
                        v.child(
                            row()
                                .child(status(self, p, "header-session"))
                                .when(p["session"].n("pid") > 0, |v| {
                                    v.child(note(format!("PID {}", p["session"].n("pid"))))
                                }),
                        )
                    }),
            )
            .when(!p.running(), |bar| {
                bar.child(
                    link(
                        "favorite",
                        self.set("--favorite", if p.b("favorite") { "false" } else { "true" }),
                        cx,
                    )
                    .child(profiles::star(p.b("favorite"))),
                )
            })
            .child(link("more", Action::Menu(Menu::Profile), cx).child(glyph(Symbol::More)));
        if let Some(phase) = self.busy.as_ref().and_then(|job| job.transition) {
            bar = bar.child(caption(format!("{}…", tr(phase))))
        } else if p.running() && p["session"].n("pid") > 0 && p["session"].s("state") != "stopping"
        {
            bar = bar.child(note(renderer(p)));
            let session = &p["session"];
            if let Some(command) = model::visibility_command(session) {
                bar = bar.child(primary(
                    "visibility",
                    if command == "show" {
                        tr("profile.show")
                    } else {
                        tr("profile.hide")
                    },
                    self.command(&[command]),
                    cx,
                ));
            }
            bar = bar.child(btn(
                "stop",
                tr("profile.stop"),
                Action::confirm("confirm.quit", p.s("name"), scoped(&["stop"], self.root())),
                cx,
            ))
        } else if !p.running() {
            bar = bar.child(
                primary("play", "", self.command(&["run"]), cx)
                    .h(unit(32.))
                    .gap_1()
                    .child(glyph(Symbol::Play).text_color(rgb(colors().on_accent)))
                    .child(tr("launch.play")),
            );
        }
        let mut tabs = row().px_2().gap_1().flex_none();
        for page in Page::TABS {
            let active = page == self.page;
            tabs = tabs.child(
                link(page.tab().0, Action::Page(page), cx)
                    .gap_1()
                    .child(glyph(page.tab().1).when(active, |v| v.text_color(rgb(colors().accent))))
                    .h(unit(34.))
                    .rounded_none()
                    .px(unit(if narrow { 4. } else { 11. }))
                    .when(active, |v| {
                        v.text_color(rgb(colors().accent))
                            .border_b_2()
                            .border_color(rgb(colors().accent))
                            .border_t_0()
                            .border_l_0()
                            .border_r_0()
                    })
                    .child(page.title()),
            )
        }
        col()
            .flex_none()
            .gap_0()
            .child(bar)
            .child(tabs)
            .when(p.b("vanilla") && !p.running(), |v| {
                v.child(
                    note(tr("inspect.warning"))
                        .text_color(rgb(colors().warning))
                        .px_3()
                        .pb_2(),
                )
            })
            .child(line())
    }
    pub fn compact(w: &Window) -> bool {
        w.viewport_size().width < unit(860.)
    }
    fn body(&mut self, narrow: bool, compact: bool, cx: &mut Context<Self>) -> Div {
        if self.page.global() {
            return col().flex_1().child(self.global(cx));
        }
        let body = if self.profile().b("offline") {
            col()
                .flex_1()
                .items_center()
                .justify_center()
                .child(title(self.profile().s("name").to_owned()))
                .child(note(tr("profile.offline")))
        } else if self.profile().b("relink_pending") && self.can_relink() {
            col()
                .flex_1()
                .items_center()
                .justify_center()
                .p_4()
                .gap_2()
                .child(title(self.profile().s("name").to_owned()))
                .child(note(tr("relink.recover")))
                .child(primary(
                    "recover-game",
                    tr("relink.title"),
                    Action::Form(Form::Relink),
                    cx,
                ))
        } else if self.profile().is_null() {
            col()
                .flex_1()
                .items_center()
                .justify_center()
                .gap_4()
                .child(img(self.logo.clone()).size(unit(94.)))
                .child(title(tr("profile.title")))
                .child(note(tr("profile.intro")))
                .child(
                    row()
                        .child(primary(
                            "welcome-new",
                            tr("forms.create"),
                            Action::Form(Form::Create),
                            cx,
                        ))
                        .child(btn(
                            "welcome-attach",
                            tr("profile.attach"),
                            Action::Form(Form::Attach),
                            cx,
                        )),
                )
                .child(
                    link("choose-game", Action::Form(Form::Game), cx).child(tr("profile.install")),
                )
        } else {
            col()
                .flex_1()
                .gap_0()
                .child(self.profile_bar(narrow, cx))
                .child(match self.page {
                    Page::Overview => self.overview(narrow, cx).into_any_element(),
                    Page::Profile => self.settings(cx).into_any_element(),
                    _ => self.library(narrow, cx).into_any_element(),
                })
        };
        row()
            .flex_1()
            .min_h_0()
            .items_stretch()
            .gap_0()
            .relative()
            .when(!compact, |v| v.child(self.sidebar(narrow, cx)))
            .child(body)
            .when(compact && self.drawer, |v| {
                v.child(
                    row()
                        .absolute()
                        .inset_0()
                        .occlude()
                        .gap_0()
                        .items_stretch()
                        .child(self.sidebar(false, cx))
                        .child(
                            space()
                                .id("close-drawer")
                                .bg(rgba(0x08090b80))
                                .on_click(cx.listener(|s, _, w, cx| s.act(Action::Drawer, w, cx))),
                        ),
                )
            })
    }
    fn banner(&self, cx: &mut Context<Self>) -> Div {
        let mut footer = row()
            .px_4()
            .py_2()
            .flex_none()
            .border_t_1()
            .border_color(rgb(colors().line))
            .bg(rgb(colors().panel));
        if let Some(job) = &self.busy {
            let stopping = job.cancel.is_cancelled();
            footer = footer
                .when(self.show_spinner(), |v| {
                    v.child(self.spinner_die("progress-d20"))
                })
                .child(
                    caption(if stopping {
                        tr("job.cancel")
                    } else {
                        job.label.clone()
                    })
                    .flex_1()
                    .truncate(),
                );
            if !stopping {
                footer = footer.child(btn("cancel", tr("action.cancel"), Action::Cancel, cx))
            }
        } else {
            footer = footer
                .child(
                    div()
                        .id("notice")
                        .flex_1()
                        .min_w_0()
                        .max_h(unit(72.))
                        .overflow_y_scroll()
                        .child(note(self.message.clone()).text_color(rgb(if self.error {
                            colors().error
                        } else {
                            colors().green
                        }))),
                )
                .child(link("dismiss", Action::Close, cx).child(tr("action.dismiss")))
        }
        footer
    }
}

impl Render for Desktop {
    fn render(&mut self, w: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        #[cfg(feature = "visual-tests")]
        exercise::rendered();
        theme::apply(self.preferences.appearance, w.appearance());
        w.set_rem_size(unit(14.));
        let narrow = w.viewport_size().width < unit(1060.);
        let compact = Self::compact(w);
        if !compact || self.page.global() {
            self.drawer = false;
        }
        let dialog = !matches!(self.overlay, Overlay::None);
        let mut root = col()
            .relative()
            .size_full()
            .gap_0()
            .overflow_hidden()
            .text_color(rgb(colors().text))
            .bg(rgb(colors().bg))
            .font(assets::ui_font(self.preferences.appearance.font))
            .text_size(unit(BASE))
            .track_focus(&self.focus)
            .on_key_down(cx.listener(Self::key))
            .on_drag_move::<ExternalPaths>(|drag, w, cx| {
                // GPUI converts file drags to mouse events after choosing the input
                // modality. Reset keyboard hover suppression before hit-testing a drop.
                if w.last_input_was_keyboard() {
                    w.dispatch_event(drag.event.clone().to_platform_input(), cx);
                }
            })
            .on_drop(cx.listener(Self::drop_files))
            .child(self.header(w, cx))
            .child(line())
            .when(self.page != Page::App, |v| {
                if model::offer_service(&self.network_service) {
                    v.child(self.network_offer(cx))
                } else if !self.preferences.shortcuts_offered {
                    v.child(self.shortcuts(true, cx))
                } else {
                    v
                }
            })
            .child(self.body(narrow, compact, cx));
        self.update_spinner(cx);
        if !dialog
            && !self.page.global()
            && let Some((text, failed)) = self.captures.status(&self.profile_id)
        {
            root = root.child(
                row()
                    .flex_none()
                    .px_4()
                    .py_2()
                    .border_t_1()
                    .border_color(rgb(colors().line))
                    .child(
                        div()
                            .id("capture-status")
                            .min_w_0()
                            .flex_1()
                            .max_h(unit(78.))
                            .overflow_y_scroll()
                            .child(note(text).text_color(rgb(if failed {
                                colors().error
                            } else {
                                colors().text
                            }))),
                    )
                    .child(btn(
                        "capture-results",
                        tr("capture.results"),
                        Action::Captures,
                        cx,
                    ))
                    .child(
                        link("dismiss-captures", Action::DismissCaptures, cx)
                            .child(tr("action.dismiss")),
                    ),
            );
        }
        if self.busy.is_some() || (!self.message.is_empty() && !dialog) {
            root = root.child(self.banner(cx))
        }
        if dialog {
            root = root.child(
                self.overlay(w, cx)
                    .track_focus(&self.dialog_focus)
                    .tab_stop(false)
                    .child(
                        div()
                            .absolute()
                            .track_focus(&self.dialog_end)
                            .tab_stop(false),
                    ),
            )
        }
        root
    }
}
