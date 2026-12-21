use super::*;
use crate::preferences::Setting;
use gatekit_manager::desktop::{Appearance, Mode, SCALES, Typeface};
use std::time::{Duration, Instant};

impl Desktop {
    pub(super) fn update_spinner(&mut self, cx: &mut Context<Self>) {
        let summary = self.page == Page::Overview
            && !self.root().is_empty()
            && self.info.is_null()
            && !self.content.is_null();
        if self.reading.is_none() && self.busy.is_none() && !self.artwork.loading() && !summary {
            self.spinner = None;
        } else if self.spinner.is_none() {
            let delay = Duration::from_millis(275);
            self.spinner = Some(Instant::now() + delay);
            cx.spawn(async move |this, cx| {
                cx.background_executor().timer(delay).await;
                let _ = this.update(cx, |s, cx| {
                    if s.spinner.is_some() {
                        cx.notify()
                    }
                });
            })
            .detach();
        }
    }
    pub(super) fn show_spinner(&self) -> bool {
        self.spinner
            .is_some_and(|deadline| Instant::now() >= deadline)
    }

    pub(super) fn header(&self, w: &Window, cx: &mut Context<Self>) -> Div {
        let compact = Self::compact(w);
        let mut bar = row()
            .flex_none()
            .pl_3()
            .h(unit(45.))
            .bg(rgb(colors().bar))
            .child(
                row()
                    .h_full()
                    .window_control_area(WindowControlArea::Drag)
                    .child(img(self.logo.clone()).size(unit(30.)))
                    .child(
                        col()
                            .gap_0()
                            .mr_3()
                            .child(
                                strong("GateKit")
                                    .font_weight(FontWeight::BOLD)
                                    .text_size(unit(18.))
                                    .line_height(unit(20.)),
                            )
                            .child(
                                note(env!("CARGO_PKG_VERSION"))
                                    .font(assets::mono())
                                    .text_size(unit(11.))
                                    .line_height(unit(13.)),
                            ),
                    ),
            );
        for (page, name, code) in [
            (Page::Overview, "nav.profiles", Symbol::Profiles),
            (Page::Tools, "nav.developer", Symbol::Tools),
        ] {
            let active = self.page == page || (page == Page::Overview && !self.page.global());
            let target = if active { self.page } else { page };
            let drawer = compact && page == Page::Overview;
            bar = bar.child(
                link(
                    page.tab().0,
                    if drawer {
                        Action::Drawer
                    } else {
                        Action::Page(target)
                    },
                    cx,
                )
                .px_3()
                .child(
                    glyph(if drawer { Symbol::Menu } else { code })
                        .when(active, |v| v.text_color(rgb(colors().accent))),
                )
                .child(tr(name))
                .when(active, |v| {
                    v.text_color(rgb(colors().accent))
                        .bg(rgb(colors().selected))
                }),
            );
        }
        let mut drag = row()
            .h_full()
            .flex_1()
            .window_control_area(WindowControlArea::Drag)
            .justify_end();
        let reading = self
            .reading
            .as_ref()
            .filter(|_| self.show_spinner() && self.busy.is_none());
        if let Some(progress) = reading {
            drag = drag
                .when(!compact, |v| {
                    v.child(note(progress.clone()).truncate().min_w_0())
                })
                .child(self.spinner_die("header-d20"));
        }
        bar.child(drag)
            .when(reading.is_some(), |v| {
                v.child(link("cancel-load", Action::Cancel, cx).child(tr("action.cancel")))
            })
            .child(
                link("manager-settings", Action::Page(Page::App), cx)
                    .tooltip(|_, cx| cx.new(|_| Tip(tr("nav.application"))).into())
                    .child(glyph(Symbol::Settings).size(unit(19.)))
                    .when(self.page == Page::App, |v| {
                        v.text_color(rgb(colors().accent))
                            .bg(rgb(colors().selected))
                    })
                    .when(
                        self.checks
                            .get(&args(&["update"]))
                            .is_some_and(|v| v.b("available")),
                        |v| v.child(div().rounded_full().size(unit(6.)).bg(rgb(colors().accent))),
                    ),
            )
            .child(
                row()
                    .gap_0()
                    .h_full()
                    .child(window_button(WindowControlArea::Min, Symbol::Minimize))
                    .child(window_button(
                        WindowControlArea::Max,
                        if w.is_maximized() {
                            Symbol::Restore
                        } else {
                            Symbol::Maximize
                        },
                    ))
                    .child(window_button(WindowControlArea::Close, Symbol::Close)),
            )
    }

    fn install_service(&self, cx: &mut Context<Self>) -> Div {
        row()
            .flex_wrap()
            .child(btn(
                "network.install",
                tr("network.install"),
                Action::run(&["network-service", "install"]),
                cx,
            ))
            .when(model::offer_service(&self.network_service), |v| {
                v.child(
                    link(
                        "network.decline",
                        Action::run(&["network-service", "decline"]),
                        cx,
                    )
                    .child(tr("network.decline")),
                )
            })
    }

    pub(super) fn network_offer(&self, cx: &mut Context<Self>) -> Div {
        row()
            .flex_none()
            .flex_wrap()
            .px_3()
            .py_2()
            .bg(rgb(colors().selected))
            .child(note(tr("network.offer")).flex_1().min_w(unit(230.)))
            .child(self.install_service(cx))
    }

    pub(super) fn service_settings(&self, cx: &mut Context<Self>) -> Div {
        let service = &self.network_service;
        let mut panel = card()
            .child(heading("GateKit Network Service"))
            .child(strong(tr(model::service_label(service))))
            .child(note(tr("network.approval")));
        if !service.s("error").is_empty() {
            panel = panel
                .child(note(i18n::diagnostic(service.s("error"))).text_color(rgb(colors().error)));
        }
        if self.busy.is_some() || self.reading.is_some() {
            return panel;
        }
        let mut buttons = row().flex_wrap();
        match service.s("service") {
            "absent" => buttons = buttons.child(self.install_service(cx)),
            "running" | "stopped" | "damaged" => {
                buttons = buttons.child(btn(
                    "network.service_repair",
                    tr("network.service_repair"),
                    Action::run(&["network-service", "repair"]),
                    cx,
                ));
                if service.s("service") != "damaged" {
                    buttons = buttons.child(
                        link(
                            "network.remove",
                            Action::confirm(
                                "network.remove",
                                tr("network.remove_warning"),
                                args(&["network-service", "remove"]),
                            ),
                            cx,
                        )
                        .text_color(rgb(colors().error))
                        .child(tr("network.remove")),
                    );
                }
            }
            _ => {}
        }
        panel.child(
            buttons.child(link("service.retry", Action::Reload, cx).child(tr("network.retry"))),
        )
    }

    pub(super) fn shortcuts(&self, welcome: bool, cx: &mut Context<Self>) -> Div {
        let buttons = row()
            .flex_none()
            .child(
                btn(
                    "desktop-link",
                    if self.shortcut_pending {
                        tr("appearance.creating")
                    } else {
                        tr("appearance.shortcut")
                    },
                    Action::Manager(Setting::Shortcut),
                    cx,
                )
                .tooltip(|_, cx| cx.new(|_| Tip(tr("appearance.desktop_hint"))).into()),
            )
            .child(
                btn(
                    "pin-taskbar",
                    if self.pin_pending {
                        tr("appearance.waiting")
                    } else {
                        tr("appearance.pin")
                    },
                    Action::Manager(Setting::Pin),
                    cx,
                )
                .tooltip(|_, cx| cx.new(|_| Tip(tr("appearance.taskbar_hint"))).into()),
            );
        if welcome {
            row()
                .flex_none()
                .px_3()
                .py_2()
                .bg(rgb(colors().selected))
                .child(note(tr("appearance.quick")).flex_1().min_w_0().truncate())
                .child(buttons)
                .child(
                    link("dismiss-shortcuts", Action::Manager(Setting::Dismiss), cx)
                        .child(tr("action.dismiss")),
                )
        } else {
            buttons
        }
    }
    pub(super) fn appearance(&self, cx: &mut Context<Self>) -> Div {
        let current = self.preferences.appearance;
        let choose = |a| Action::Manager(Setting::Appearance(a));
        let mut modes = row();
        for (name, mode) in [
            ("appearance.dark", Mode::Dark),
            ("appearance.light", Mode::Light),
            ("appearance.system", Mode::System),
        ] {
            modes = modes.child(option(
                ("theme", mode as usize),
                tr(name),
                mode == current.mode,
                choose(Appearance { mode, ..current }),
                cx,
            ))
        }
        let mut scale = row().flex_wrap().gap_1();
        for value in SCALES {
            scale = scale.child(option(
                ("scale", value as usize),
                format!("{value}%"),
                value == current.scale,
                choose(Appearance {
                    scale: value,
                    ..current
                }),
                cx,
            ))
        }
        let mut fonts = row().flex_wrap().gap_1();
        for font in [Typeface::NotoSans, Typeface::JetBrainsMono] {
            fonts = fonts.child(
                option(
                    ("font", font as usize),
                    font.family(),
                    current.font == font,
                    choose(Appearance { font, ..current }),
                    cx,
                )
                .font(assets::ui_font(font))
                .text_size(unit(HEADING))
                .font_weight(FontWeight::SEMIBOLD),
            );
        }
        let mut languages = row().flex_wrap().gap_1();
        for (index, tag) in std::iter::once(String::new())
            .chain(i18n::languages())
            .enumerate()
        {
            let label = match tag.as_str() {
                "" => tr("appearance.auto"),
                "en" => "English".to_owned(),
                "ru" => "Русский".to_owned(),
                _ => tag.clone(),
            };
            languages = languages.child(option(
                ("language", index),
                label,
                self.preferences.locale == tag,
                Action::Manager(Setting::Language(tag)),
                cx,
            ));
        }
        let mut shades = row().flex_wrap().gap_1();
        for accent in [
            0xa78bfa, 0xdf88b7, 0xf48b75, 0xe9c48b, 0x8fcc82, 0x55d6b2, 0x55cdea, 0x77a7fa,
        ] {
            shades = shades.child(
                clickable(
                    ("accent", accent as usize),
                    choose(Appearance { accent, ..current }),
                    cx,
                )
                .size(unit(28.))
                .justify_center()
                .rounded_full()
                .bg(rgb(accent))
                .border_2()
                .border_color(rgb(if accent == current.accent {
                    colors().text
                } else {
                    colors().panel
                }))
                .hover(|v| v.border_color(rgb(colors().muted)))
                .when(accent == current.accent, |v| {
                    v.child(glyph(Symbol::Check).text_color(rgb(0x161921)))
                }),
            );
        }
        shades = shades.child(
            row()
                .flex_none()
                .gap_1()
                .child(div().w(unit(101.)).ml_1().child(self.accent_field.clone()))
                .child(btn(
                    "apply-accent",
                    tr("action.apply"),
                    Action::Manager(Setting::HexColor),
                    cx,
                )),
        );
        col()
            .gap_3()
            .child(
                card()
                    .gap_3()
                    .child(
                        row()
                            .child(heading(tr("appearance.title")))
                            .child(space())
                            .child(
                                link("reset-theme", choose(Appearance::default()), cx)
                                    .child(tr("appearance.restore")),
                            ),
                    )
                    .child(labeled("appearance.language", languages))
                    .child(labeled("appearance.font", fonts))
                    .child(labeled("appearance.theme", modes))
                    .child(labeled("appearance.accent", shades))
                    .child(labeled("appearance.scale", scale)),
            )
            .child(
                card()
                    .child(heading(tr("appearance.quick")))
                    .child(self.shortcuts(false, cx)),
            )
    }
}
fn labeled(label: &'static str, options: Div) -> Div {
    row()
        .child(note(tr(label)).w(unit(110.)).flex_none())
        .child(options.flex_1())
}
fn option(
    id: impl Into<ElementId>,
    name: impl Into<SharedString>,
    active: bool,
    action: Action,
    cx: &mut Context<Desktop>,
) -> Stateful<Div> {
    btn(id, name, action, cx).when(active, |v| {
        v.bg(rgb(colors().selected))
            .border_color(rgb(colors().outline))
            .text_color(rgb(colors().accent))
    })
}

fn window_button(area: WindowControlArea, code: Symbol) -> Div {
    // GPUI's Windows backend dispatches the native non-client clicks, including
    // SC_CLOSE, Snap Layouts and the standard maximize/restore behavior.
    row()
        .window_control_area(area)
        .h_full()
        .w(unit(45.))
        .justify_center()
        .hover(move |v| {
            if matches!(area, WindowControlArea::Close) {
                v.bg(rgb(0xc42b1c)).text_color(rgb(0xffffff))
            } else {
                v.bg(rgb(colors().hover))
            }
        })
        .child(glyph(code).size(unit(16.)))
}
