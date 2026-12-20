//! Exercise the native non-client hit test without moving the user's pointer.
use super::*;
use crate::preferences::Setting;
use gatekit_manager::desktop::{Appearance, Mode, SCALES};
use std::{ptr::null_mut, time::Instant};
use windows_sys::Win32::Foundation::HWND;

pub fn requested() -> bool {
    std::env::var("GATEKIT_PREVIEW").as_deref() == Ok("shell")
}

fn hidden() -> HWND {
    let title = format!("GateKit test {}\0", std::process::id())
        .encode_utf16()
        .collect::<Vec<_>>();
    unsafe {
        let hwnd = FindWindowW(std::ptr::null(), title.as_ptr());
        let mut owner = 0;
        GetWindowThreadProcessId(hwnd, &mut owner);
        assert_eq!(owner, std::process::id());
        assert_eq!(IsWindowVisible(hwnd), 0);
        hwnd
    }
}

fn resize(width: f32, height: f32, dpi: f32) {
    unsafe {
        assert_ne!(
            SetWindowPos(
                hidden(),
                null_mut(),
                0,
                0,
                (width * dpi) as i32,
                (height * dpi) as i32,
                SWP_NOMOVE | SWP_NOZORDER | SWP_NOACTIVATE
            ),
            0
        );
    }
}

fn hit_tests(px_per_unit: f32) {
    let packed = |x: i32, y: i32| ((y << 16) | (x & 65535)) as isize;
    unsafe {
        let hwnd = hidden();
        let mut client = RECT::default();
        assert_ne!(GetClientRect(hwnd, &mut client), 0);
        let mut outer = RECT::default();
        assert_ne!(GetWindowRect(hwnd, &mut outer), 0);
        for (offset, code) in [
            (22.5, HTCLOSE),
            (67.5, HTMAXBUTTON),
            (112.5, HTMINBUTTON),
            (-25., HTCAPTION),
        ] {
            let x = if offset < 0. { 0 } else { client.right } - (offset * px_per_unit) as i32;
            let y = (22. * px_per_unit) as i32;
            SendMessageW(hwnd, WM_MOUSEMOVE, 0, packed(x, y));
            let hit = SendMessageW(hwnd, WM_NCHITTEST, 0, packed(x + outer.left, y + outer.top));
            assert_eq!(
                hit, code as isize,
                "Unexpected non-client hit test at ({x},{y})"
            );
        }
    }
}

pub fn begin(entity: Entity<Desktop>, w: &mut Window, cx: &mut Context<Desktop>) {
    cx.spawn_in(w, async move |_, cx| {
        let dpi = cx.update(|w, _| w.scale_factor()).unwrap();
        cx.background_executor()
            .spawn(async move { resize(1170., 742., dpi) })
            .await;
        for (index, scale) in SCALES.into_iter().enumerate() {
            let mode = [Mode::Dark, Mode::System, Mode::Light][index % 3];
            cx.update(|w, c| {
                entity.update(c, |s, cx| {
                    fixture(s, Page::App);
                    s.act(
                        Action::Manager(Setting::Appearance(Appearance {
                            mode,
                            scale,
                            font: [
                                gatekit_manager::desktop::Typeface::JetBrainsMono,
                                gatekit_manager::desktop::Typeface::NotoSans,
                            ][index % 2],
                            ..Default::default()
                        })),
                        w,
                        cx,
                    );
                });
                w.draw(c).clear(c);
                assert_eq!(unit(100.), px(f32::from(scale)));
                capture(w, &format!("shell-{scale}"));
            })
            .unwrap();
            cx.background_executor()
                .spawn(async move { hit_tests(dpi * f32::from(scale) / 100.) })
                .await;
        }
        cx.background_executor()
            .spawn(async move { resize(890., 552., dpi) })
            .await;
        cx.update(|w, c| {
            entity.update(c, |s, cx| {
                s.accent_field
                    .update(cx, |f, cx| f.set("#22ABCD".to_owned(), cx));
                w.focus(&s.accent_field.read(cx).focus.clone(), cx);
            });
            key(w, c, "enter");
            assert_eq!(entity.read(c).preferences.appearance.accent, 0x22abcd);
            w.draw(c).clear(c);
            capture(w, "shell-minimum");
            entity.update(c, |s, cx| {
                fixture(s, Page::Overview);
                s.preferences.shortcuts_offered = false;
                s.sidebar.animate = false;
                s.busy = Some(jobs::Job {
                    transition: None,
                    label: tr("phase.package"),
                    cancel: Arc::default(),
                });
                assert!(!s.before_close(cx));
                s.spinner = Some(Instant::now());
                cx.notify();
            });
            w.draw(c).clear(c);
            capture(w, "shell-minimum-overview");
            entity.update(c, |s, cx| {
                s.busy = None;
                s.reading = Some(tr("overview.reading"));
                cx.notify();
            });
            w.draw(c).clear(c);
            capture(w, "shell-minimum-read");
            key(w, c, "ctrl-f");
            w.draw(c).clear(c);
            assert!(entity.read(c).drawer);
            capture(w, "shell-drawer");
            key(w, c, "escape");
            assert!(!entity.read(c).drawer);
            entity.update(c, |s, cx| {
                s.act(
                    Action::Manager(Setting::Appearance(Appearance::default())),
                    w,
                    cx,
                );
                s.reading = Some(tr("overview.reading"));
                s.spinner = Some(Instant::now());
            });
            w.draw(c).clear(c);
            capture(w, "shell-welcome");
            entity.update(c, |s, cx| {
                assert!(s.before_close(cx));
                assert_eq!(s.preferences.last_profile, s.profile_id);
                assert!(s.preferences.shortcuts_offered);
                let last = s.profile_id.clone();
                s.toggle_campaign("campaign-a", cx);
                assert!(s.campaign_collapsed("campaign-a"));
                s.profile_id = "pending".into();
                assert!(!s.campaign_collapsed("campaign-a"));
                assert!(s.before_close(cx));
                assert_eq!(s.preferences.last_profile, last);
                s.profile_id.clear();
                assert!(s.before_close(cx));
                assert!(s.preferences.last_profile.is_empty());
            });
            w.replace_root(c, |_, _| Dice);
            w.draw(c).clear(c);
            capture(w, "shell-dice");
            c.quit();
        })
        .unwrap();
    })
    .detach();
}

struct Dice;
impl Render for Dice {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        div()
            .flex()
            .size_full()
            .bg(rgb(colors().bg))
            .justify_center()
            .items_center()
            .gap_6()
            .children([0., 0.24, 0.59].into_iter().map(|t| {
                div()
                    .flex()
                    .flex_col()
                    .items_center()
                    .gap_5()
                    .child(div().size(px(210.)).child(view::face(t)))
                    .child(div().size(px(32.)).child(view::face(t)))
            }))
    }
}
