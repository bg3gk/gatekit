//! Exercise the ordinary GPUI command path in a hidden window. Only a dedicated
//! empty test catalog is accepted. Every mutation is checked by gatekit.exe.
use super::*;
use std::{env, fs, os::windows::process::CommandExt, process::Command};
use windows_sys::Win32::System::Threading::CREATE_NO_WINDOW;

pub fn requested() -> bool {
    matches!(
        env::var("GATEKIT_PREVIEW").as_deref(),
        Ok("roundtrip" | "selection")
    )
}

fn catalog() -> Vec<Value> {
    let out = Command::new(env::current_exe().unwrap().with_file_name("gatekit.exe"))
        .args(["profile", "list", "--quick", "--json"])
        .creation_flags(CREATE_NO_WINDOW)
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let mut result: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert!(result.items("issues").is_empty(), "{result}");
    std::mem::take(result["profiles"].as_array_mut().unwrap())
}

fn dialog(
    view: &Entity<Desktop>,
    w: &mut Window,
    c: &mut App,
    form: Form,
    fields: &[&str],
    toggle: bool,
) {
    view.update(c, |s, cx| {
        s.act(Action::Form(form), w, cx);
        let Overlay::Form(d) = &s.overlay else {
            panic!("Expected a form")
        };
        for (input, value) in d.inputs.iter().zip(fields) {
            input.field.update(cx, |f, cx| f.set(value.to_string(), cx));
        }
        if toggle {
            s.act(Action::Toggle(0), w, cx)
        }
    });
    w.draw(c).clear(c);
    key(w, c, "enter");
}

#[derive(Debug, PartialEq, Clone, Copy)]
enum Step {
    Create,
    Rename,
    Color,
    Shortcut,
    Details,
    Renderer,
    Icon,
    Cancel,
    Clone,
    Category,
    MoveToCategory,
    Collapse,
    Jump,
    ReorderCategory,
    RenameCategory,
    DeleteCategory,
    MoveBefore,
    DeleteTests,
    DeleteCopy,
    DeleteOriginal,
}

pub fn begin(view: &mut Desktop, w: &mut Window, cx: &mut Context<Desktop>) {
    if env::var("GATEKIT_PREVIEW").as_deref() == Ok("selection") {
        return selection(view, w, cx);
    }
    let workspace = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .ancestors()
        .nth(2)
        .unwrap()
        .to_owned();
    let home = workspace.join("target/manager-tmp/gpui-actions");
    assert_eq!(
        PathBuf::from(env::var_os("GATEKIT_HOME").expect("Specify the dedicated test home")),
        home
    );
    if !home.exists() {
        fs::create_dir(&home).unwrap()
    }
    let home = home.canonicalize().unwrap();
    let profiles = home.join("Profiles");
    assert!(
        !profiles.exists() || fs::read_dir(&profiles).unwrap().next().is_none(),
        "Test folder is occupied"
    );
    let game = env::var("GATEKIT_TEST_GAME").expect("Specify a verified installation");
    let logo = workspace.join("crates/manager/assets/logo.png");
    let (tx, rx) = async_channel::bounded(1);
    cx.observe_self(move |_, _| {
        let _ = tx.try_send(());
    })
    .detach();
    // No synthetic data, update checks, interactive window or launch commands.
    view.preview = false;
    view.monitor = Some(watch::Monitor::start(cx).unwrap());
    // GPUI leaves hidden windows at their 1-pixel bootstrap size until first
    // presentation. Size this HWND explicitly without showing or activating it.
    let title = format!("GateKit test {}", std::process::id());
    w.set_window_title(&title);
    cx.spawn_in(w, async move |weak, cx| {
        use Step::*;
        let view = weak.upgrade().unwrap();
        cx.background_executor().spawn(async move { size_hidden(&title) }).await;
        assert!(
            cx.background_executor()
                .spawn(async { catalog() })
                .await
                .is_empty()
        );
        cx.update(|w, c| {
            w.draw(c).clear(c);
            assert!(w.render_to_image().unwrap().width() > 700);
        })
        .unwrap();
        let mut original = String::new();
        let mut before_create = 0;
        let mut copy = String::new();
        let mut avatar = Vec::new();
        for step in [
            Create,
            Rename,
            Color,
            Shortcut,
            Details,
            Renderer,
            Icon,
            Cancel,
            Clone,
            Category,
            MoveToCategory,
            Collapse,
            Jump,
            ReorderCategory,
            RenameCategory,
            DeleteCategory,
            MoveBefore,
            DeleteTests,
            DeleteCopy,
            DeleteOriginal,
        ] {
            cx.update(|w, c| {
                match step {
                    Create => dialog(&view, w, c, Form::Create, &["Desk", "", &game], true),
                    Rename => dialog(&view, w, c, Form::Rename, &["Исследование Ω"], false),
                    Color | Shortcut => view.update(c, |s, cx| {
                        let command = if step == Color { "icon" } else { "shortcut" };
                        let (_, action) = s
                            .menu_items(Menu::Profile)
                            .into_iter()
                            .find(|(_, action)| matches!(action, Action::Run(cmd) if cmd.starts_with(&args(&["profile", command]))))
                            .unwrap();
                        s.act(action, w, cx);
                    }),
                    Details => dialog(&view, w, c, Form::Organize, &["Tests", "Unicode Ω"], true),
                    Icon => dialog(&view, w, c, Form::Icon, &[logo.to_str().unwrap()], false),
                    Clone | Cancel => dialog(
                        &view,
                        w,
                        c,
                        Form::Clone,
                        &[if step == Cancel { "Cancelled" } else { "Copy" }],
                        false,
                    ),
                    Renderer => {
                        view.update(c, |s, cx| s.act(Action::Renderer(false), w, cx));
                        key(w, c, "down");
                        key(w, c, "enter")
                    }
                    Category => {
                        before_create = view.read(c).sidebar.revision;
                        dialog(&view, w, c, Form::Category(None), &["Other"], false)
                    }
                    MoveToCategory => {
                        view.update(c, |s, cx| s.reorder_profiles(&copy, "@Other", true, cx))
                    }
                    Collapse => view.update(c, |s, cx| {
                        s.act(Action::Run(s.layout_command(&["collapse", "Other"])), w, cx)
                    }),
                    Jump => view.update(c, |s, cx| s.act(Action::Jump(copy.clone()), w, cx)),
                    ReorderCategory => {
                        view.update(c, |s, cx| s.reorder_profiles("@Other", "@Tests", false, cx))
                    }
                    RenameCategory => {
                        dialog(&view, w, c, Form::Category(Some(0)), &["Библиотека"], false)
                    }
                    DeleteCategory | DeleteTests => view.update(c, |s, cx| {
                        let (_, action) = s
                            .menu_items(Menu::Category(0))
                            .into_iter()
                            .find(|(_, action)| matches!(action, Action::Confirm("confirm.category", ..)))
                            .unwrap();
                        s.act(action, w, cx);
                        s.act(Action::Submit, w, cx)
                    }),
                    MoveBefore => {
                        view.update(c, |s, cx| s.reorder_profiles(&copy, &original, false, cx))
                    }
                    DeleteCopy | DeleteOriginal => view.update(c, |s, cx| {
                        let (id, name) = if step == DeleteCopy {
                            (&copy, "Copy")
                        } else {
                            (&original, "Desk")
                        };
                        assert_eq!(&s.profile_id, id);
                        assert_eq!(PathBuf::from(s.root()), profiles.join(name));
                        let (_, action) = s
                            .menu_items(Menu::Profile)
                            .into_iter()
                            .find(|(_, action)| matches!(action, Action::Confirm("confirm.profile", ..)))
                            .unwrap();
                        s.act(action, w, cx);
                        assert!(matches!(s.overlay, Overlay::Confirm(..)));
                        s.act(Action::Submit, w, cx)
                    }),
                }
                assert!(
                    view.read(c).busy.is_some(),
                    "{step:?} failed to submit: {}",
                    view.read(c).message
                );
            })
            .unwrap();

            let mut cancelled = false;
            loop {
                rx.recv().await.unwrap();
                let done = cx
                    .update(|w, c| {
                        let s = view.read(c);
                        if let Some(job) = &s.busy {
                            if step == Cancel
                                && !cancelled
                                && job.label == tr("phase.reserve")
                            {
                                eprintln!("Escape during {}", job.label);
                                w.draw(c).clear(c);
                                key(w, c, "escape");
                                cancelled = true;
                            }
                            return false;
                        }
                        if s.reading.is_some() {
                            return false;
                        }
                        assert_eq!(s.error, step == Cancel, "{step:?}: {}", s.message);
                        if step == Cancel {
                            assert!(
                                cancelled && s.message.contains(&tr("job.cancelled")),
                                "{}",
                                s.message
                            );
                        }
                        true
                    })
                    .unwrap();
                if done {
                    break;
                }
            }
            cx.update(|w, c| w.draw(c).clear(c)).unwrap();
            if step == Category {
                let stale = Command::new(env::current_exe().unwrap().with_file_name("gatekit.exe"))
                    .args([
                        "profile",
                        "layout",
                        "--expect",
                        &before_create.to_string(),
                        "sort",
                        "name",
                        "--json",
                    ])
                    .creation_flags(CREATE_NO_WINDOW)
                    .output()
                    .unwrap();
                assert!(!stale.status.success());
                assert!(
                    String::from_utf8_lossy(&stale.stderr).contains("profile list changed")
                        || String::from_utf8_lossy(&stale.stdout).contains("profile list changed")
                );
            }
            if step == MoveBefore {
                let guard = fs::File::options()
                    .read(true)
                    .write(true)
                    .open(profiles.join("Desk/session.lock"))
                    .unwrap();
                guard.try_lock().unwrap();
                let busy = Command::new(env::current_exe().unwrap().with_file_name("gatekit.exe"))
                    .args(["profile", "layout", "rename", "Tests", "Blocked", "--json"])
                    .creation_flags(CREATE_NO_WINDOW)
                    .output()
                    .unwrap();
                assert!(!busy.status.success());
                assert!(
                    String::from_utf8_lossy(&busy.stderr).contains("already in use")
                        || String::from_utf8_lossy(&busy.stdout).contains("already in use")
                );
            }
            let list = cx.background_executor().spawn(async { catalog() }).await;
            cx.update(|w, c| {
                let s = view.read(c);
                let mut rows = s.profiles.clone();
                for row in &mut rows {
                    row.as_object_mut().unwrap().remove("badges");
                }
                assert_eq!(list, rows, "CLI and GPUI disagree after {step:?}");
                let p = s.profile();
                match step {
                    Create => {
                        assert_eq!(list.len(), 1);
                        assert!(
                            p.b("vanilla")
                                && p.b("skip_intro")
                                && p.b("sound")
                                && p.b("achievements")
                        );
                        assert!(p.get("build").is_none(), "Quick lists skip image checks");
                        original = s.profile_id.clone();
                        avatar = fs::read(p.s("icon")).unwrap();
                    }
                    Rename => {
                        assert_eq!(s.profile_id, original);
                        assert_ne!(fs::read(p.s("icon")).unwrap(), avatar);
                        avatar = fs::read(p.s("icon")).unwrap();
                        assert_eq!(p.s("name"), "Исследование Ω")
                    }
                    Color => {
                        assert_ne!(fs::read(p.s("icon")).unwrap(), avatar);
                        avatar = fs::read(p.s("icon")).unwrap();
                    }
                    Shortcut => {
                        assert_eq!(fs::read(p.s("icon")).unwrap(), avatar);
                        assert_eq!(
                            &fs::read(profiles.join("Desk/Play BG3.lnk")).unwrap()[..4],
                            &76u32.to_le_bytes()
                        );
                        assert_eq!(
                            &fs::read(profiles.join("Desk/GateKit/profile.ico")).unwrap()[..6],
                            &[0, 0, 1, 0, 10, 0]
                        );
                    }
                    Details => assert!(
                        p.b("favorite") && p.s("group") == "Tests" && p.s("notes") == "Unicode Ω"
                    ),
                    Renderer => assert_eq!(renderer(p), "Vulkan"),
                    Icon => assert!(p.b("custom_icon") && fs::read(p.s("icon")).unwrap() != avatar),
                    Cancel => assert!(list.len() == 1 && !profiles.join("Cancelled").exists()),
                    Clone => {
                        assert_eq!(list.len(), 2);
                        copy = s.profile_id.clone();
                        assert_ne!(original, copy);
                        assert_eq!(renderer(p), "Vulkan");
                        assert_eq!(p.s("name"), "Copy");
                        assert!(!p.b("favorite"));
                    }
                    Category => assert!(s.sidebar.layout.groups.contains(&"Other".into())),
                    MoveToCategory => {
                        assert_eq!(p.s("group"), "Other");
                        assert_eq!(s.sidebar.layout.sort, Sort::Manual)
                    }
                    Collapse => assert!(s.sidebar.layout.collapsed.contains("Other")),
                    Jump => assert!(!s.sidebar.layout.collapsed.contains("Other")),
                    ReorderCategory => assert_eq!(s.sidebar.layout.groups[0], "Other"),
                    RenameCategory => assert_eq!(p.s("group"), "Библиотека"),
                    DeleteCategory => assert!(p.s("group").is_empty()),
                    MoveBefore => {
                        assert_eq!(p.s("group"), "Tests");
                        assert_eq!(s.profiles[s.profiles_visible(c)[0]].s("id"), copy);
                    }
                    DeleteTests => assert!(list.iter().all(|p| p.s("group").is_empty())),
                    DeleteCopy => assert_eq!(list.len(), 1),
                    DeleteOriginal => assert!(
                        list.is_empty() && fs::read_dir(&profiles).unwrap().next().is_none()
                    ),
                }
                eprintln!("{step:?} · profiles {} · {}", list.len(), s.message);
                if step == MoveToCategory {
                    w.draw(c).clear(c);
                    capture(w, "roundtrip");
                }
            })
            .unwrap();
            if step == DeleteCopy {
                cx.update(|w, c| {
                    view.update(c, |s, cx| {
                        assert!(s.profile_id.is_empty());
                        s.act(Action::Profile(original.clone()), w, cx);
                        s.act(Action::Page(Page::Saves), w, cx);
                        s.filter.update(cx, |f, cx| f.set("keep this".into(), cx));
                        s.act(Action::Form(Form::Rename), w, cx);
                        let Overlay::Form(dialog) = &s.overlay else {
                            panic!("Missing form")
                        };
                        dialog.inputs[0]
                            .field
                            .update(cx, |f, cx| f.set("Unsaved draft".into(), cx));
                    })
                })
                .unwrap();
                let external = profiles.join("Desk");
                cx.background_executor()
                    .spawn(async move {
                        let out =
                            Command::new(env::current_exe().unwrap().with_file_name("gatekit.exe"))
                                .args(["profile", "rename"])
                                .arg(external)
                                .args(["External Ω", "--json"])
                                .creation_flags(CREATE_NO_WINDOW)
                                .output()
                                .unwrap();
                        assert!(
                            out.status.success(),
                            "{}",
                            String::from_utf8_lossy(&out.stderr)
                        );
                    })
                    .await;
                cx.update(|w, c| {
                    view.update(c, |s, cx| {
                        let Overlay::Form(dialog) = &s.overlay else {
                            panic!("Lost form")
                        };
                        assert_eq!(dialog.inputs[0].field.read(cx).text, "Unsaved draft");
                        s.act(Action::Close, w, cx);
                    })
                })
                .unwrap();
                let deadline = std::time::Instant::now() + std::time::Duration::from_secs(12);
                loop {
                    if cx
                        .update(|_, c| {
                            let s = view.read(c);
                            assert_eq!(s.page, Page::Saves);
                            assert_eq!(s.profile_id, original);
                            assert_eq!(s.filter.read(c).text, "keep this");
                            s.reading.is_none() && s.profile().s("name") == "External Ω"
                        })
                        .unwrap()
                    {
                        break;
                    }
                    assert!(std::time::Instant::now() < deadline, "External change lost");
                    cx.background_executor()
                        .timer(std::time::Duration::from_millis(30))
                        .await;
                }
                eprintln!("CLI rename observed with tab, search and draft preserved");
            }
        }
        eprintln!("GPUI roundtrip passed");
        cx.update(|_, c| c.quit()).unwrap();
    })
    .detach();
}

/// Select an unrecognized game through the ordinary form, then read back
/// the same status from a fresh CLI process in the disposable home.
fn selection(view: &mut Desktop, w: &mut Window, cx: &mut Context<Desktop>) {
    let game = env::var("GATEKIT_TEST_GAME").unwrap();
    let home = PathBuf::from(env::var_os("GATEKIT_HOME").unwrap());
    assert!(home.is_absolute() && fs::read_dir(&home).unwrap().next().is_none());
    let title = format!("GateKit test {}", std::process::id());
    w.set_window_title(&title);
    let (tx, rx) = async_channel::bounded(1);
    cx.observe_self(move |_, _| {
        let _ = tx.try_send(());
    })
    .detach();
    view.preview = false;
    view.page = Page::App;
    cx.spawn_in(w, async move |weak, cx| {
        let view = weak.upgrade().unwrap();
        cx.background_executor()
            .spawn(async move { size_hidden(&title) })
            .await;
        cx.update(|w, c| {
            w.draw(c).clear(c);
            dialog(&view, w, c, Form::Game, &[&game], false);
            assert!(view.read(c).busy.is_some());
        })
        .unwrap();
        loop {
            rx.recv().await.unwrap();
            if cx
                .update(|w, c| {
                    let s = view.read(c);
                    if s.busy.is_some() || s.reading.is_some() {
                        return false;
                    }
                    assert!(!s.error, "{}", s.message);
                    assert_eq!(s.info.s("verification"), "unknown", "{}", s.info);
                    assert_eq!(s.message, s.info.s("limitations"));
                    assert!(s.info.get("warning").is_none());
                    eprintln!("Selection · {}", s.message);
                    w.draw(c).clear(c);
                    assert!(w.render_to_image().unwrap().width() > 700);
                    true
                })
                .unwrap()
            {
                break;
            }
        }
        let result = cx
            .background_executor()
            .spawn(async move {
                let out = Command::new(env::current_exe().unwrap().with_file_name("gatekit.exe"))
                    .args(["game", "info", "--json"])
                    .creation_flags(CREATE_NO_WINDOW)
                    .output()
                    .unwrap();
                assert!(out.status.success());
                serde_json::from_slice::<Value>(&out.stdout).unwrap()
            })
            .await;
        cx.update(|_, c| {
            assert_eq!(view.read(c).info, result);
            eprintln!("GPUI game selection passed");
            c.quit();
        })
        .unwrap();
    })
    .detach();
}

pub(super) fn size_hidden(title: &str) {
    let title = title.encode_utf16().chain([0]).collect::<Vec<_>>();
    unsafe {
        let hwnd = FindWindowW(std::ptr::null(), title.as_ptr());
        let mut owner = 0;
        GetWindowThreadProcessId(hwnd, &mut owner);
        assert_eq!(owner, std::process::id());
        assert_eq!(IsWindowVisible(hwnd), 0);
        assert_ne!(
            SetWindowPos(
                hwnd,
                std::ptr::null_mut(),
                0,
                0,
                1755,
                1113,
                SWP_NOMOVE | SWP_NOZORDER | SWP_NOACTIVATE
            ),
            0
        );
        assert_eq!(IsWindowVisible(hwnd), 0);
    }
}
