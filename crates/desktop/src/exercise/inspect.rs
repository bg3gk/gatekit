//! Hidden GPUI exercise for a disposable profile populated through the CLI.
use super::*;
use crate::inspection::{Report, Request};
use std::{env, fs};

pub fn requested() -> bool {
    matches!(
        env::var("GATEKIT_PREVIEW").as_deref(),
        Ok("inspect" | "package-update" | "vanilla-warning")
    )
}

fn report(s: &Desktop) -> Arc<Report> {
    let Overlay::Inspection(r, ..) = &s.overlay else {
        panic!("Missing report: {}", s.message)
    };
    r.clone()
}

fn draw_report(view: &Entity<Desktop>, w: &mut Window, c: &mut App) {
    let r = report(view.read(c));
    eprintln!("{} · {}", tr(r.title), r.subject);
    for (index, part) in r.sections.iter().enumerate() {
        let title = tr(part.label);
        assert_ne!(title, part.label);
        eprintln!("  {} · {}", title, part.cards.len());
        let mut statuses = std::collections::BTreeSet::new();
        for card in &part.cards {
            if let Some(status) = card.status {
                statuses.insert(status);
            }
            for &(key, _) in &card.facts {
                assert_ne!(tr(key), key);
            }
            for &(key, _) in &card.buttons {
                assert_ne!(tr(key), key);
            }
        }
        for status in statuses {
            let value = tr(status);
            assert_ne!(value, status);
            eprintln!("    {value}");
        }
        for page in [0, part.pages() - 1].into_iter().take(part.pages()) {
            view.update(c, |s, cx| {
                s.act(Action::ShowInspection(r.clone(), index, page), w, cx)
            });
            w.draw(c).clear(c);
        }
    }
    assert!(w.render_to_image().unwrap().width() > 700);
}

fn choice(s: &Desktop, button: &str) -> Action {
    let r = report(s);
    let card = r
        .sections
        .iter()
        .find(|p| p.label == "mods.conflicts")
        .unwrap()
        .cards
        .iter()
        .find(|v| v.name.contains("example/items/rule"))
        .unwrap();
    if button == "menu.clear_choice" {
        assert_eq!(card.status, Some("inspect.player"))
    }
    Action::Inspect(
        card.buttons
            .iter()
            .find(|(label, _)| *label == button)
            .unwrap()
            .1
            .clone(),
    )
}

pub fn begin(s: &mut Desktop, w: &mut Window, cx: &mut Context<Desktop>) {
    let home = PathBuf::from(env::var_os("GATEKIT_HOME").unwrap())
        .canonicalize()
        .unwrap();
    let id = env::var("GATEKIT_PREVIEW_PROFILE").unwrap();
    assert!(!id.is_empty());
    assert_eq!(
        fs::read_to_string(home.join(".gpui-inspection"))
            .unwrap()
            .trim(),
        id
    );
    let update = env::var("GATEKIT_PREVIEW").as_deref() == Ok("package-update");
    let vanilla = env::var("GATEKIT_PREVIEW").as_deref() == Ok("vanilla-warning");
    let slot = if update || vanilla {
        String::new()
    } else {
        env::var("GATEKIT_TEST_SLOT").unwrap()
    };
    let new = env::var("GATEKIT_TEST_RESTORE").unwrap_or_default();
    assert!(matches!(new.as_str(), "" | "new" | "current"));
    let destination = format!("Restored-{}", std::process::id());
    assert!(!home.join("Profiles").join(&destination).exists());
    let title = format!("GateKit test {}", std::process::id());
    w.set_window_title(&title);
    let (tx, rx) = async_channel::bounded(1);
    cx.observe_self(move |_, _| {
        let _ = tx.try_send(());
    })
    .detach();
    s.profile_id = id.clone();
    s.preview = false;
    s.page = if vanilla { Page::Overview } else { Page::Mods };
    s.refresh(true, cx);
    assert!(s.reading.is_some());
    cx.spawn_in(w, async move |weak, cx| {
        let view = weak.upgrade().unwrap();
        cx.background_executor()
            .spawn(async move { roundtrip::size_hidden(&title) })
            .await;
        let steps: &[&str] = if vanilla {
            &["warning"]
        } else if update {
            &[
                "provider",
                "switch",
                "disable",
                "preview-update",
                "update",
                "alternate-variant",
                "reject",
                "redeploy",
                "second-variant",
                "enable",
                "updated",
            ]
        } else {
            &[
                "provider",
                "switch",
                "resources",
                "choose",
                "clear",
                "owner",
                "storage",
                "saves",
                "save",
                "bytes",
                "campaign",
                "preview",
                "alternate",
                "apply",
                "finish",
            ]
        };
        for &step in steps {
            loop {
                let ready = cx
                    .update(|_, c| {
                        let s = view.read(c);
                        assert!(!s.error || step == "redeploy", "{step}: {}", s.message);
                        s.busy.is_none() && s.reading.is_none()
                    })
                    .unwrap();
                if ready {
                    break;
                }
                rx.recv().await.unwrap();
            }
            eprintln!("GPUI {step}");
            cx.update(|w, c| {
                let s = view.read(c);
                assert_eq!(s.profile_id, id);
                assert_eq!(
                    PathBuf::from(s.root())
                        .canonicalize()
                        .unwrap()
                        .parent()
                        .unwrap(),
                    home.join("Profiles")
                );
                assert!(!s.unavailable());
                if vanilla {
                    assert!(s.profile().b("vanilla") && !s.profile().running());
                    let warning = i18n::progress(gatekit_manager::storage::SAVE_WARNING.into());
                    assert_eq!(warning, tr("inspect.warning"));
                    assert_ne!(warning, "inspect.warning");
                    eprintln!("GPUI {warning}");
                    for screen in ["overview", "launch"] {
                        if screen == "launch" {
                            view.update(c, |s, cx| s.act(Action::Form(Form::Launch), w, cx));
                            assert!(matches!(view.read(c).overlay, Overlay::Form(..)));
                        }
                        w.draw(c).clear(c);
                        let image = w.render_to_image().unwrap();
                        let path =
                            home.join(format!("warning-{screen}-{}.png", std::process::id()));
                        image
                            .write_to(
                                &mut fs::File::create_new(path).unwrap(),
                                image::ImageFormat::Png,
                            )
                            .unwrap();
                    }
                    return;
                }
                if matches!(s.overlay, Overlay::Inspection(..)) {
                    draw_report(&view, w, c);
                }
                if update && !matches!(step, "provider" | "switch") {
                    update_step(step, &view, w, c, &home);
                    return;
                }
                view.update(c, |s, cx| {
                    let action = match step {
                        "provider" => {
                            let item = s
                                .rows()
                                .iter()
                                .find(|m| s.provider_choice(m).is_some())
                                .expect("Prepare alternate native providers");
                            let pick = s.provider_choice(item).unwrap();
                            s.act(Action::Select(item.s("id").to_owned()), w, cx);
                            pick
                        }
                        "switch" => {
                            assert!(matches!(
                                s.overlay,
                                Overlay::Confirm("mods.provider_confirm", ..)
                            ));
                            Action::Submit
                        }
                        "resources" => Action::Inspect(Request::Resources(None)),
                        "choose" => choice(s, "menu.apply_choice"),
                        "clear" => choice(s, "menu.clear_choice"),
                        "owner" => {
                            assert!(
                                !report(s)
                                    .sections
                                    .iter()
                                    .flat_map(|p| &p.cards)
                                    .any(|v| v.name.contains("example/items/rule")
                                        && v.status == Some("inspect.player"))
                            );
                            Action::Inspect(Request::Resources(Some("example/items".into())))
                        }
                        "storage" => Action::Inspect(Request::Profile(None)),
                        "saves" => Action::Page(Page::Saves),
                        "save" => {
                            s.act(Action::Select(slot.clone()), w, cx);
                            assert!(!s.selected().is_null());
                            Action::Inspect(Request::Save(slot.clone()))
                        }
                        "bytes" => {
                            let r = report(s);
                            for label in [
                                "inspect.world",
                                "inspect.modules",
                                "inspect.snapshot",
                                "inspect.diff",
                            ] {
                                assert!(r.sections.iter().any(|p| p.label == label), "{label}");
                            }
                            let Some((_, request)) = r
                                .sections
                                .iter()
                                .flat_map(|p| &p.cards)
                                .flat_map(|v| &v.buttons)
                                .find(|(key, _)| *key == "inspect.bytes")
                            else {
                                return;
                            };
                            Action::Inspect(request.clone())
                        }
                        "campaign" => Action::Inspect(Request::Campaign(slot.clone())),
                        "preview" | "alternate" => {
                            if step == "alternate" {
                                review(s, new != "new");
                            }
                            s.act(Action::Form(Form::Restore), w, cx);
                            let Overlay::Form(d) = &s.overlay else {
                                panic!("Restore dialog")
                            };
                            assert!(d.flags[0].1);
                            return;
                        }
                        "apply" => {
                            review(s, new == "new");
                            if new.is_empty() {
                                return;
                            }
                            Action::Submit
                        }
                        "finish" => {
                            if !new.is_empty() {
                                let Overlay::Info("inspect.restored", text) = &s.overlay else {
                                    panic!("Missing restoration result")
                                };
                                assert!(text.contains(&tr("inspect.backup_path")));
                                eprintln!("{text}");
                            }
                            return;
                        }
                        _ => unreachable!(),
                    };
                    s.act(action, w, cx);
                    if matches!(step, "resources" | "save" | "switch") {
                        assert!(s.busy.is_some(), "{step}: {}", s.message);
                    }
                });
                w.draw(c).clear(c);
                if matches!(step, "preview" | "alternate") {
                    if (step == "alternate") == (new == "new") {
                        type_text(w, c, destination.clone());
                    }
                    key(w, c, "enter");
                    assert!(view.read(c).busy.is_some(), "{}", view.read(c).message);
                    w.draw(c).clear(c);
                }
            })
            .unwrap();
        }
        eprintln!("GPUI inspection passed");
        cx.update(|_, c| c.quit()).unwrap();
    })
    .detach();
}

fn review(s: &Desktop, new: bool) {
    let Overlay::Confirm("inspect.review", text, commands) = &s.overlay else {
        panic!("Restore preview: {}", s.message)
    };
    eprintln!("{text}");
    assert_eq!(commands.len(), 1);
    let cmd = &commands[0];
    for flag in ["--revision", "--apply", "--backup"] {
        assert!(cmd.iter().any(|v| v == flag))
    }
    assert_eq!(cmd.iter().any(|v| v == "--new"), new);
}

fn update_step(
    step: &str,
    view: &Entity<Desktop>,
    w: &mut Window,
    c: &mut App,
    home: &std::path::Path,
) {
    const ID: &str = "example/patch";
    let mut path = None;
    view.update(c, |s, cx| {
        if step == "redeploy" {
            assert!(
                s.error && s.message.contains(&tr("compat.newer")),
                "{}",
                s.message
            );
            eprintln!("Refused update: {}", s.message);
        }
        if step == "update" {
            assert!(matches!(s.overlay, Overlay::Info("compat.title", _)));
        }
        if matches!(step, "reject" | "enable") {
            let expected = if step == "reject" {
                "alternate"
            } else {
                "second"
            };
            let r = report(s);
            assert!(r.sections.iter().flat_map(|p| &p.cards).any(|card| {
                card.name == ID
                    && card
                        .facts
                        .iter()
                        .any(|(key, value)| *key == "inspect.variant" && value == expected)
            }));
        }
        s.act(Action::Select(ID.into()), w, cx);
        let row = s.selected();
        assert!(row.b("managed") && !row.b("duplicate"));
        assert_eq!(row.b("enabled"), matches!(step, "disable" | "updated"));
        assert_eq!(
            row.s("version"),
            if matches!(step, "disable" | "preview-update" | "update") {
                "1.0.0"
            } else {
                "1.1.0"
            }
        );
        eprintln!(
            "{} {} enabled={} active={} {}",
            ID,
            row.s("version"),
            row.b("enabled"),
            row.b("active"),
            row.s("sha256")
        );
        match step {
            "disable" | "enable" => s.act(Action::ToggleMods(step == "enable"), w, cx),
            "preview-update" | "update" | "reject" | "redeploy" => {
                let action = s
                    .menu_items(Menu::Item)
                    .into_iter()
                    .find(|(_, a)| matches!(a, Action::Form(Form::PackageLocal)))
                    .unwrap()
                    .1;
                s.act(action, w, cx);
                if step == "preview-update" {
                    s.act(Action::Toggle(0), w, cx);
                }
                if step == "redeploy" {
                    s.act(Action::Toggle(1), w, cx);
                }
                let dir = if matches!(step, "reject" | "redeploy") {
                    "second"
                } else {
                    "alternate"
                };
                let source = home.join(dir).join("dist/Example_Patch-1.1.0.gkm");
                assert_eq!(source.canonicalize().unwrap(), source);
                path = Some(source.to_str().unwrap().to_owned());
            }
            "alternate-variant" | "second-variant" => {
                s.act(Action::Inspect(Request::Inactive(ID.into())), w, cx)
            }
            "updated" => assert!(row.b("active")),
            _ => unreachable!(),
        }
    });
    w.draw(c).clear(c);
    if let Some(path) = path {
        type_text(w, c, path);
        key(w, c, "enter");
        assert!(view.read(c).busy.is_some(), "{}", view.read(c).message);
        w.draw(c).clear(c);
    }
}
