//! Render the synthetic gallery or inspect an explicit test installation.
//! Only hidden exercises with dedicated test profiles submit changes.
use super::*;
use serde_json::json;
use windows_sys::Win32::{Foundation::RECT, UI::WindowsAndMessaging::*};
pub mod drag;
pub mod inspect;
pub mod portraits;
pub mod roundtrip;
pub mod shell;
pub static START: std::sync::OnceLock<std::time::Instant> = std::sync::OnceLock::new();
pub fn metric(name: &str) {
    eprintln!(
        "main_to_{name}_ms={:.2}",
        START.get().unwrap().elapsed().as_secs_f64() * 1000.
    );
}

thread_local! {
    static RENDERS: std::cell::Cell<usize> = const {std::cell::Cell::new(0)};
}

pub fn rendered() {
    RENDERS.set(RENDERS.get() + 1)
}

fn idle(cx: &mut Context<Desktop>, w: &mut Window) {
    cx.spawn_in(w, async move |this, cx| {
        use std::time::Duration;
        // Match the packaged window's four-second settling period. The test
        // schedules no frames and sends no input during the five-second sample.
        cx.background_executor().timer(Duration::from_secs(4)).await;
        let before = RENDERS.get();
        cx.background_executor().timer(Duration::from_secs(5)).await;
        cx.update(|_, c| {
            let entity = this.upgrade().unwrap();
            let s = entity.read(c);
            assert!(!s.error, "{}", s.message);
            assert!(!s.first_catalog && !s.info.is_null() && !s.content.is_null());
            assert!(!s.artwork.loading() && s.reading.is_none() && s.busy.is_none());
            eprintln!(
                "dashboard_renders_settling={before} dashboard_renders_idle={}",
                RENDERS.get() - before
            );
            c.quit();
        })
        .unwrap();
    })
    .detach();
}

pub fn begin(view: &mut Desktop, window: &mut Window, cx: &mut Context<Desktop>) {
    if portraits::requested() {
        portraits::begin(view, window, cx);
        return;
    }
    if inspect::requested() {
        inspect::begin(view, window, cx);
        return;
    }
    if roundtrip::requested() {
        roundtrip::begin(view, window, cx);
        return;
    }
    if library_reads() {
        view.profile_id = std::env::var("GATEKIT_PREVIEW_PROFILE").expect("Choose a profile ID");
        if std::env::var("GATEKIT_PREVIEW").as_deref() == Ok("idle") {
            view.monitor = Some(watch::Monitor::start(cx).expect("Start desktop notifications"));
            view.refresh(true, cx);
            idle(cx, window);
            return;
        }
        if std::env::var("GATEKIT_PREVIEW").as_deref() == Ok("observe") {
            view.monitor = Some(watch::Monitor::start(cx).expect("Start desktop notifications"));
            view.page = Page::Saves;
            view.refresh(true, cx);
            observe(cx, window);
            return;
        }
        let page = if incident() {
            Page::Logs
        } else {
            Page::Overview
        };
        view.page = page;
        view.refresh(true, cx);
        window.on_next_frame(|_, _| metric("next_frame"));
        library(
            cx.entity(),
            Page::TABS.iter().position(|p| *p == page).unwrap(),
            0,
            window,
        );
        return;
    }
    if std::env::var("GATEKIT_PREVIEW").as_deref() == Ok("live") {
        let read = cx.background_executor().spawn(async {
            let result = gatekit_manager::execute(args(&["profile", "list"])).unwrap();
            let profiles = result.items("profiles").to_vec();
            let first = profiles.first().expect("Choose a populated GATEKIT_HOME");
            let info =
                gatekit_manager::execute(args(&["profile", "info", first.s("root")])).unwrap();
            (profiles, info, result["layout"].clone())
        });
        cx.spawn_in(window, async move |entity, cx| {
            let (profiles, info, layout) = read.await;
            cx.update(move |w, c| {
                let entity = entity.upgrade().unwrap();
                entity.update(c, |s, cx| {
                    s.profile_id = profiles[0].s("id").into();
                    s.profiles = profiles;
                    s.sidebar.layout = serde_json::from_value(layout).unwrap();
                    s.rebuild_sidebar(true, cx);
                    s.info = info;
                    s.content = json!({"locked":s.profile().running()});
                    cx.notify()
                });
                live(entity, 0, w);
            })
            .unwrap();
        })
        .detach();
        return;
    }
    let names = [
        "Moonrise Towers",
        "Tactician",
        "Research · Лаборатория",
        "Vanilla",
        "Vulkan tests",
        "Compatibility",
    ];
    for i in 0..2000 {
        let name = names
            .get(i)
            .map_or_else(|| format!("Test profile {i}"), |v| v.to_string());
        let badges = match i {
            0 => vec!["GateKit", "BG3 Mods"],
            1 => vec!["SE", "NML", "BG3 Mods"],
            2 => vec!["GateKit", "SE", "Modified"],
            3 => vec!["Vanilla"],
            _ => vec!["GateKit"],
        };
        let mut profile = json!({
            "id":format!("profile-{i}"),"root":format!("Profiles/{name}"),"name":name,"favorite":i==0,
            "group":if i<2{"Campaigns"}else if i<6{"Development"}else{"Research"},"notes":"Check the new party inventory before entering the next region.",
            "badges":badges,"renderer":"dx11","skip_intro":true,"achievements":true,"sound":true,
            "last_run":1797464820,"last_crash":i==4,"game":"Games/Baldur’s Gate 3"
        });
        if i == 1 || i == 2 {
            profile["session"] = json!({"pid":1200+i,"session":format!("run-{i}"),"state":"running","hidden":i==2,"renderer":"vulkan"})
        }
        view.profiles.push(profile);
    }
    view.profile_id = "profile-0".into();
    view.rebuild_sidebar(true, cx);
    fixture(view, Page::Overview);
    window.set_window_title(&format!("GateKit test {}", std::process::id()));
    let entity = cx.entity();
    if shell::requested() {
        shell::begin(entity, window, cx);
        return;
    }
    if drag::requested() {
        drag::begin(entity, view, window, cx);
        return;
    }
    window.on_next_frame(move |w, c| advance(entity, 0, w, c));
    window.refresh();
}

fn incident() -> bool {
    std::env::var("GATEKIT_PREVIEW").as_deref() == Ok("incident")
}
pub fn library_reads() -> bool {
    matches!(
        std::env::var("GATEKIT_PREVIEW").as_deref(),
        Ok("library" | "incident" | "observe" | "idle" | "portraits")
    ) && std::env::var_os("GATEKIT_HOME").is_some()
}

/// Launch a test game externally. The only input simulated here is F5 once
/// the lifecycle event has already reached the real Saves page.
fn observe(cx: &mut Context<Desktop>, w: &mut Window) {
    cx.spawn_in(w, async move |this, cx| {
        let mut observed = false;
        let mut last = String::new();
        let mut captured = false;
        let mut slot = String::new();
        let verify_overwrite = std::env::var_os("GATEKIT_EXPECT_OVERWRITE").is_some();
        let mut initial_version = String::new();
        let mut updated = false;
        let start = std::time::Instant::now();
        loop {
            cx.background_executor()
                .timer(std::time::Duration::from_millis(100))
                .await;
            if cx
                .update(|w, c| {
                    let view = this.upgrade().unwrap();
                    let s = view.read(c);
                    if s.first_catalog || s.reading.is_some() {
                        return false;
                    }
                    assert_eq!(s.page, Page::Saves);
                    assert!(!s.error, "{}", s.message);
                    if verify_overwrite && captured && s.profile().running() {
                        assert_eq!(s.selection, slot, "Selection lost during overwrite");
                        let version = s.selected().s("version_key");
                        assert!(
                            !version.is_empty(),
                            "Incomplete slot replaced valid content"
                        );
                        if !updated && version != initial_version && !s.artwork.loading() {
                            updated = true;
                            eprintln!(
                                "{} ms · Same slot, updated version and artwork",
                                start.elapsed().as_millis()
                            );
                            capture(w, "updated-saves");
                        }
                    }
                    let label = state(s.profile()).0;
                    if last != label {
                        eprintln!(
                            "{} ms · {} · {} slots",
                            start.elapsed().as_millis(),
                            label,
                            s.rows().len()
                        );
                        last = label.into();
                    }
                    if s.profile()["session"].n("pid") != 0
                        && !s.rows().is_empty()
                        && !s.artwork.loading()
                    {
                        if !observed {
                            slot = s.selection.clone();
                            assert!(!slot.is_empty());
                            observed = true;
                            key(w, c, "f5");
                        } else if !captured {
                            assert_eq!(s.selection, slot);
                            assert!(!s.selected().s("version_key").is_empty());
                            initial_version = s.selected().s("version_key").to_owned();
                            capture(w, "running-saves");
                            captured = true;
                        }
                    } else if captured && !s.profile().running() {
                        assert!(!verify_overwrite || updated, "No live overwrite observed");
                        assert_eq!(s.selection, slot);
                        c.quit();
                        return true;
                    }
                    false
                })
                .unwrap()
            {
                break;
            }
            assert!(
                start.elapsed().as_secs() < 105,
                "Expected a session start, readable save and stop"
            );
        }
    })
    .detach();
}

fn switched_catalog(
    entity: Entity<Desktop>,
    index: usize,
    previous: (String, String, Value),
    w: &mut Window,
) {
    w.on_next_frame(move |w, c| {
        let s = entity.read(c);
        assert!(!s.error, "{}", s.message);
        let tag = std::env::var("GATEKIT_PREVIEW_SWITCH").unwrap();
        assert_eq!(
            i18n::locale() == tag,
            s.selected().s("description") != previous.1
        );
        if s.reading.is_some() || s.artwork.loading() {
            switched_catalog(entity, index, previous, w);
            return;
        }
        let (id, description, priorities) = previous;
        assert_eq!(s.selection, id);
        assert_eq!(s.content["priorities"], priorities);
        assert!(!s.selected().s("description").is_empty());
        assert_ne!(s.selected().s("description"), description);
        eprintln!("Translated card changed in place for {id}, selection and order preserved");
        w.draw(c).clear(c);
        capture(w, "library-switched");
        entity.update(c, |s, cx| s.act(Action::Page(Page::TABS[index + 1]), w, cx));
        library(entity, index + 1, 0, w);
    });
    w.refresh();
}

fn library(entity: Entity<Desktop>, index: usize, frames: usize, w: &mut Window) {
    w.on_next_frame(move |w, c| {
        let s = entity.read(c);
        assert!(!s.error, "{}", s.message);
        assert!(s.detail.s("error").is_empty(), "{}", s.detail.s("error"));
        if s.page == Page::Mods
            && let Ok(target) = std::env::var("GATEKIT_PREVIEW_MOD")
            && s.selection != target
            && s.rows().iter().any(|r| r.s("id") == target)
        {
            entity.update(c, |s, cx| s.act(Action::Select(target), w, cx));
            library(entity, index, 0, w);
            return;
        }
        let detail = s.page == Page::Logs && !s.selection.is_empty();
        let unresolved = s.content.is_null()
            || (detail && s.detail.is_null())
            || s.artwork.loading()
            || s.page == Page::Overview && s.info.is_null();
        let paths = [s.detail.s("path"), s.selected().s("image")].map(String::from);
        let loading = paths.iter().filter(|p| !p.is_empty()).any(|path| {
            let ImageSource::Resource(resource) = ImageSource::from(PathBuf::from(path)) else {
                unreachable!()
            };
            match c.fetch_asset::<ImgResourceLoader>(&resource) {
                Some(result) => {
                    result.unwrap();
                    false
                }
                None => true,
            }
        });
        if unresolved || loading {
            library(entity, index, 0, w);
        } else if frames < 3 {
            if frames == 0 && entity.read(c).page == Page::Overview {
                metric("dashboard");
            }
            library(entity, index, frames + 1, w);
        } else {
            let s = entity.read(c);
            assert_eq!(s.page, Page::TABS[index]);
            eprintln!("{} · {} rows", s.page.title(), s.rows().len());
            if incident() {
                assert!(
                    !s.detail.s("text").is_empty(),
                    "Expected an incident report"
                );
                capture(w, "incident");
                c.quit();
                return;
            }
            capture(w, &format!("library-{:?}", s.page).to_lowercase());
            if s.page == Page::Mods
                && let Ok(tag) = std::env::var("GATEKIT_PREVIEW_SWITCH")
            {
                let previous = (
                    s.selection.clone(),
                    s.selected().s("description").to_owned(),
                    s.content["priorities"].clone(),
                );
                assert_eq!(s.selection, std::env::var("GATEKIT_PREVIEW_MOD").unwrap());
                entity.update(c, |s, cx| {
                    s.act(
                        Action::Manager(preferences::Setting::Language(tag.clone())),
                        w,
                        cx,
                    )
                });
                assert_ne!(i18n::locale(), tag);
                assert_ne!(Page::Mods.title(), "nav.mods");
                switched_catalog(entity, index, previous, w);
                return;
            }
            if let Some(&page) = Page::TABS.get(index + 1) {
                entity.update(c, |s, cx| s.act(Action::Page(page), w, cx));
                library(entity, index + 1, 0, w)
            } else {
                c.quit();
            }
        }
    });
    w.refresh()
}

fn live(entity: Entity<Desktop>, step: usize, w: &mut Window) {
    w.on_next_frame(move |w, c| {
        if step == 12 {
            for p in &entity.read(c).profiles {
                eprintln!(
                    "{}  {}  PID {} · {}",
                    p.s("name"),
                    state(p).0,
                    p["session"].n("pid"),
                    renderer(p)
                );
            }
            capture(w, "live");
            entity.update(c, |s, cx| s.act(Action::Composition, w, cx));
        } else if step == 14 {
            capture(w, "live-composition");
            entity.update(c, |s, cx| {
                s.overlay = Overlay::None;
                s.page = Page::Profile;
                s.content = s.info.clone();
                cx.notify()
            });
        } else if step == 16 {
            capture(w, "live-settings");
            c.quit();
            return;
        }
        live(entity, step + 1, w);
    });
    w.refresh()
}

fn fixture(s: &mut Desktop, page: Page) {
    s.page = page;
    s.info = json!({"changes":["Game/bin/NativeMods · imported bundle"],"usage":{"allocated_bytes":728922113,"retention":{"sessions":20,"mib":1024}},"overlay":"Not detected","source":"Games/Baldur’s Gate 3"});
    s.content = match page {
        Page::Overview | Page::Saves => {
            let saves=(0..1000).map(|i|{
                json!({"slot":format!("Slot-{i}"),"name":if i==0{"Last Light Inn".to_owned()}else{format!("Quicksave {i}")},
                    "date":"2026-12-16T18:54:22Z","kind":if i==0{"manual"}else{"quick"},"location":"Shadow-Cursed Lands","character":"Tav","level":8,"campaign":if i%2==0{"campaign-a"}else{"campaign-b"},
                    "play_time":"42:05:01","bytes":29123761,"modules":[{"name":"Shared","version":"4.7.0","status":"base"}]})
            }).collect::<Vec<_>>();
            json!({"saves":saves,"campaigns":[{"id":"campaign-a","name":"Tav","slots":["Slot-0"]},{"id":"campaign-b","name":"Tav","slots":["Slot-1"]}]})
        }
        Page::Mods => {
            let mods=(0..2000).map(|i| {
                let name=match i{0=>"Inventory layouts".into(),1=>"Camp supplies".into(),2=>"Dye collection".into(),_=>format!("Local bundle {i}")};
                json!({"id":format!("local-{i}"),"name":name,"path":format!("Mods/{name}.pak"),"kind":"PAK","enabled":i<3,
                    "modules":[{"uuid":format!("module-{i}"),"name":name,"version":"1.3.0.0","author":"Example","enabled":i<3}]})
            }).collect::<Vec<_>>();
            json!({"mods":mods,"priorities":["bg3:module-0","gatekit:inventory-labels","bg3:module-1","bg3:module-2","gatekit:encounters"],
                "translations":["gatekit:encounters"],"conflicts":[
                {"key":"Equipment / Inventory","status":"override","kind":"translation","reason_code":"last_translation","source":"gatekit:inventory-labels","history":[
                    {"source":"bg3:module-0","position":1,"operation":"Replace","value":"Items"},
                    {"source":"gatekit:inventory-labels","position":2,"operation":"Replace","value":"Equipment"}
                ]}],"packages":[
                {"title":"Inventory Labels","id":"inventory-labels","version":"1.2.0","author":"Example","enabled":true,"active":true,"managed":true,
                "position":1,"description":"Customize inventory labels.","path":"GateKitMods/inventory-labels"},
                {"title":"Encounter tools","id":"encounters","version":"0.6.2","author":"Example","enabled":false,"active":false}
            ]})
        }
        Page::Logs => {
            json!({"incidents":[{"id":"case-1","session":"session-1","kind":"crash","summary":"Game crash 0xC0000005",
            "renderer":"Vulkan","pid":8742,"age_ms":136,"reported_unix_ms":1797464820000u64,"folder":"GateKit/Incidents/case-1"}]})
        }
        Page::Tools => {
            s.checks.insert(
                args(&["tools", "update"]),
                json!({"available":true,"version":"0.2.0"}),
            );
            json!({"installed":true,"ready":true,"path":"GateKit/Tools","bytes":911343872,"version":"0.1.0","repository":"https://github.com/example/tools"})
        }
        Page::App => {
            s.network_service = json!({"service":"running","offer":false});
            json!({"home":"GateKit","version":"0.1.0"})
        }
        Page::Profile => {
            s.info["id"] = json!(s.profile_id);
            s.info["network_status"] = json!({
                "requested":{"lan":true,"internet":false},
                "authorized":{"lan":false,"internet":false},
                "service":"running","ready":false,"present":true,
                "diagnostic":"Network policy is incomplete. Repair the profile network settings."
            });
            s.info.clone()
        }
    };
    if page == Page::Mods {
        model::module_rows(&mut s.content);
    }
    s.selection = s
        .rows()
        .first()
        .map(|v| v.s(page.key()).to_owned())
        .unwrap_or_default();
    s.detail = if page == Page::Logs {
        json!({"text":"Exception 0xc0000005\nLast phase  ·  LoadLevel\nNo matching game dump."})
    } else {
        Value::Null
    };
}

fn capture(w: &Window, name: &str) {
    let root =
        PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../target/gatekit-ui-tests/unified");
    std::fs::create_dir_all(&root).unwrap();
    let pixels = w.render_to_image().expect("GPUI window readback");
    let path = root.join(format!("{name}.png"));
    pixels.save(&path).unwrap();
    eprintln!(
        "{name}  {}×{}  scale {}",
        pixels.width(),
        pixels.height(),
        w.scale_factor()
    )
}
fn key(w: &mut Window, cx: &mut App, k: &'static str) {
    w.dispatch_keystroke(Keystroke::parse(k).unwrap(), cx);
}
fn type_text(w: &mut Window, cx: &mut App, text: String) {
    let mut k = Keystroke::parse("a").unwrap();
    k.key_char = Some(text);
    assert!(w.dispatch_keystroke(k, cx));
}
fn dpi_change(dpi: u32) {
    // Messages carrying pointers must be synchronous. Send from a worker so
    // the native event loop processes the resize outside the current draw.
    let bounds = RECT {
        left: 50,
        top: 50,
        right: 50 + 1050 * dpi as i32 / 96,
        bottom: 50 + 700 * dpi as i32 / 96,
    };
    let title = format!("GateKit test {}\0", std::process::id())
        .encode_utf16()
        .collect::<Vec<_>>();
    unsafe {
        let hwnd = FindWindowW(std::ptr::null(), title.as_ptr());
        let mut owner = 0;
        GetWindowThreadProcessId(hwnd, &mut owner);
        assert_eq!(owner, std::process::id());
        let handle = hwnd as usize;
        std::thread::spawn(move || {
            SendMessageW(
                handle as _,
                WM_DPICHANGED,
                (dpi | (dpi << 16)) as usize,
                (&bounds as *const RECT) as isize,
            );
        });
    }
}

fn verify_commands(s: &Desktop, cx: &mut Context<Desktop>) {
    use Form::*;
    let check = |command: Vec<String>| {
        gatekit_manager::validate(command.clone()).unwrap_or_else(|e| panic!("{command:?}: {e}"));
    };
    let action = |command: Action| match command {
        Action::Run(cmd) => check(cmd),
        Action::Confirm(_, _, commands) | Action::Batch(commands) => {
            commands.into_iter().for_each(check)
        }
        _ => {}
    };
    check(s.page.command(s.root(), &i18n::locale()));
    let forms: &[Form] = match s.page {
        Page::Overview => &[Create, Attach, Clone, Rename, Move, Organize, Icon, Launch],
        Page::Profile => &[Startup, Retention, ImportSettings],
        Page::Mods => &[Install, InstallPackage, PackageSource, PackageLocal],
        Page::Saves => &[SaveImport, SaveExport],
        Page::Tools => &[ToolsInstall, ToolsRepair, ToolsZip],
        Page::App => &[Repository, Game, ManagerZip],
        Page::Logs => &[],
    };
    for &form in forms {
        let mut dialog = actions::Dialog::new(form, s, cx);
        if !matches!(form, Launch | Startup | Retention) {
            dialog.inputs[0]
                .field
                .update(cx, |f, c| f.set("Test Ω".into(), c));
        }
        dialog.commands(s, cx).unwrap().into_iter().for_each(check);
        if matches!(form, Launch | Startup | Create | Clone | Organize) {
            for (_, value) in &mut dialog.flags {
                *value = !*value
            }
            if matches!(form, Launch) {
                dialog.flags[3].1 = false
            }
            dialog.commands(s, cx).unwrap().into_iter().for_each(check);
        }
    }
    if matches!(s.page, Page::Mods) {
        action(s.toggle_mods(false));
        action(s.toggle_mods(true));
        action(s.remove_mods());
    }
    if s.page == Page::Saves {
        action(s.delete_saves(true));
        action(s.delete_saves(false));
    }
    if !s.page.global() {
        for menu in [Menu::Profile, Menu::Folder, Menu::Item] {
            for (_, item) in s.menu_items(menu) {
                action(item)
            }
        }
    }
}

fn advance(entity: Entity<Desktop>, step: usize, w: &mut Window, c: &mut App) {
    let pages = [
        Page::Overview,
        Page::Mods,
        Page::Mods,
        Page::Saves,
        Page::Logs,
        Page::Profile,
        Page::Tools,
        Page::App,
    ];
    if step < pages.len() {
        let page = pages[step];
        assert_eq!(entity.read(c).page, page);
        if step == 2 {
            capture(w, "translations");
            entity.update(c, |s, cx| {
                s.act(Action::Filter(ModFilter::Conflicts), w, cx);
                assert_eq!(s.visible(cx), vec![0, 1]);
                assert_eq!(s.selected().n("position"), 1);
            });
            w.draw(c).clear(c);
            capture(w, "conflicts");
        } else {
            capture(w, &format!("{page:?}").to_lowercase());
        }
        if step == 0 {
            entity.update(c, |s, _| {
                s.network_service = json!({"service":"absent","offer":true});
            });
            w.draw(c).clear(c);
            capture(w, "network-offer");
            entity.update(c, |s, _| {
                s.network_service = json!({"service":"absent","offer":false});
            });
        } else if page == Page::Profile {
            w.dispatch_event(
                ScrollEvent {
                    position: point(px(540.), px(410.)),
                    delta: ScrollDelta::Pixels(point(px(0.), px(-350.))),
                    ..Default::default()
                }
                .to_platform_input(),
                c,
            );
            w.draw(c).clear(c);
            capture(w, "network-profile");
            entity.update(c, |s, cx| {
                s.info["network_status"] = json!({
                    "requested":{"lan":false,"internet":true},
                    "authorized":{"lan":false,"internet":true},
                    "active":{"lan":true,"internet":false,"diagnostic":null},
                    "service":"running","ready":true,"restart_required":true
                });
                cx.notify();
            });
            w.draw(c).clear(c);
            capture(w, "network-active");
            entity.update(c, |s, cx| {
                s.info["network_status"] = json!({
                    "requested":{"lan":false,"internet":false},
                    "authorized":{"lan":false,"internet":false},
                    "preferences_invalid":true,"service":"running","ready":false,
                    "diagnostic":"Cannot read network settings. Disable networking to preserve the damaged file and reset the selection."
                });
                cx.notify();
            });
            w.draw(c).clear(c);
            capture(w, "network-invalid");
        } else if page == Page::App {
            entity.update(c, |s, cx| {
                s.network_service = json!({"service":"damaged","offer":false});
                cx.notify();
            });
            w.draw(c).clear(c);
            capture(w, "network-damaged");
        }
        entity.update(c, |s, cx| {
            verify_commands(s, cx);
            if page == Page::Saves {
                assert_eq!(s.library_positions(cx).len(), 1002);
                assert_eq!(s.visible(cx).len(), 1000);
                let quick = i18n::field("quick");
                s.filter.update(cx, |f, cx| f.set(quick, cx));
                assert_eq!(s.visible(cx).len(), 999);
                s.filter.update(cx, |f, cx| f.set(String::new(), cx));
                s.toggle_campaign("campaign-a", cx);
                assert_eq!(s.visible(cx).len(), 500);
                s.filter.update(cx, |f, cx| f.set("Last Light".into(), cx));
                assert_eq!(s.visible(cx), vec![0]);
                assert!(s.campaign_collapsed("campaign-a"));
                s.filter.update(cx, |f, cx| f.set(String::new(), cx));
                s.toggle_campaign("campaign-a", cx);
            }
            if let Some(next) = pages.get(step + 1) {
                s.act(Action::Page(*next), w, cx);
                fixture(s, *next);
                if step == 1 {
                    s.act(Action::Filter(ModFilter::Bg3), w, cx);
                    assert_eq!(s.visible(cx).len(), 2000);
                    s.act(Action::Filter(ModFilter::GateKit), w, cx);
                    assert_eq!(s.visible(cx), vec![1, 4]);
                    assert_eq!(s.selected().n("position"), 2);
                    s.act(Action::Filter(ModFilter::Translations), w, cx);
                    assert_eq!(s.visible(cx), vec![4]);
                    assert_eq!(s.selected().n("position"), 5);
                    assert!(!s.sortable_mod(s.selected(), cx));
                }
            } else {
                s.act(Action::Page(Page::Overview), w, cx);
                fixture(s, Page::Overview);
                s.act(Action::Form(Form::Create), w, cx);
            }
        });
    } else {
        match step {
            8 => {
                capture(w, "create");
                let Overlay::Form(dialog) = &entity.read(c).overlay else {
                    panic!()
                };
                let field = dialog.inputs[0].field.clone();
                let text = format!("{}Новый профиль 🧪", "Длинное имя ".repeat(75));
                type_text(w, c, text.clone());
                assert_eq!(field.read(c).text, text);
                key(w, c, "backspace");
                assert_eq!(field.read(c).text, text.trim_end_matches('🧪'));
                key(w, c, "ctrl-a");
                key(w, c, "backspace");
                key(w, c, "enter");
                assert!(entity.read(c).error);
                key(w, c, "tab");
                assert!(!field.read(c).focus.is_focused(w));
                for key_name in ["tab", "shift-tab"] {
                    for _ in 0..12 {
                        key(w, c, key_name);
                        assert!(entity.read(c).dialog_focus.contains_focused(w, c));
                    }
                }
                w.resize(size(px(890.), px(552.)));
            }
            9 => {
                assert_eq!(w.viewport_size(), size(px(890.), px(552.)));
                capture(w, "validation");
                key(w, c, "escape");
                assert!(matches!(entity.read(c).overlay, Overlay::None));
                key(w, c, "ctrl-3");
                assert_eq!(entity.read(c).page, Page::Mods);
                entity.update(c, |s, cx| {
                    fixture(s, Page::Mods);
                    assert_eq!(s.visible(cx).len(), 2002);
                    cx.on_next_frame(w, |s, _, cx| {
                        s.items_scroll.scroll_to_item(1900, ScrollStrategy::Top);
                        cx.notify();
                    });
                    cx.notify()
                });
            }
            10 => {
                capture(w, "large-list");
                entity.update(c, |s, cx| {
                    let scroll = s.items_scroll.0.borrow();
                    let old = scroll.base_handle.offset().y;
                    let height = scroll.last_item_size.unwrap().item.height;
                    drop(scroll);
                    let mut updated = s.content.clone();
                    let selected = s.selection.clone();
                    s.marked.insert(selected.clone());
                    let rows = updated[s.page.list_key()].as_array_mut().unwrap();
                    let mut new = rows[0].clone();
                    new["id"] = "inserted".into();
                    rows.insert(0, new);
                    s.apply_page(updated, cx);
                    assert_eq!(s.selection, selected);
                    assert!(s.marked.remove(&selected));
                    assert_eq!(
                        s.items_scroll.0.borrow().base_handle.offset().y,
                        old - height
                    );
                });
                assert!(
                    entity
                        .read(c)
                        .items_scroll
                        .0
                        .borrow()
                        .base_handle
                        .offset()
                        .y
                        < px(-85_000.)
                );
                let position = point(px(410.), px(340.));
                let paths = ExternalPaths([PathBuf::from("Мод 🧪.pak")].into_iter().collect());
                w.dispatch_event(
                    FileDropEvent::Entered { position, paths }.to_platform_input(),
                    c,
                );
                w.dispatch_event(FileDropEvent::Pending { position }.to_platform_input(), c);
                w.dispatch_event(FileDropEvent::Submit { position }.to_platform_input(), c);
                w.dispatch_event(FileDropEvent::Ended.to_platform_input(), c);
                let Overlay::Confirm(_, _, cmds) = &entity.read(c).overlay else {
                    panic!("Expected file drop confirmation")
                };
                assert_eq!(cmds[0][2], "Мод 🧪.pak");
            }
            11 => {
                capture(w, "drop");
                key(w, c, "escape");
                entity.update(c, |s, cx| {
                    s.busy = Some(jobs::Job {
                        transition: None,
                        label: tr("phase.package"),
                        cancel: Arc::default(),
                    });
                    cx.notify()
                })
            }
            12 => {
                capture(w, "progress");
                key(w, c, "escape");
                assert!(entity.read(c).busy.as_ref().unwrap().cancel.is_cancelled());
                entity.update(c, |s, cx| {
                    s.busy = None;
                    cx.notify()
                });
                let s = entity.read(c);
                let ix = s
                    .sidebar
                    .rows
                    .iter()
                    .position(|r| *r == sidebar::Row::Profile(2))
                    .unwrap();
                let position = s.profiles_scroll.bounds_for_item(ix).unwrap().center();
                w.dispatch_event(
                    MouseDownEvent {
                        position,
                        button: MouseButton::Right,
                        click_count: 1,
                        ..Default::default()
                    }
                    .to_platform_input(),
                    c,
                );
                assert_eq!(entity.read(c).profile_id, "profile-2");
                assert!(matches!(
                    entity.read(c).overlay,
                    Overlay::Menu(Menu::Profile, _)
                ));
                entity.update(c, |s, cx| {
                    fixture(s, Page::Overview);
                    cx.notify()
                });
            }
            13 => {
                capture(w, "context");
                key(w, c, "escape");
                dpi_change(96);
            }
            14 => {
                capture(w, "dpi-100");
                assert_eq!(w.scale_factor(), 1.);
                entity.update(c, |s, cx| {
                    s.profiles[2]["session"] = json!({"state":"starting"});
                    s.profiles[1]["session"] = json!({"state":"stopping","pid":1201});
                    s.rebuild_sidebar(false, cx);
                    cx.notify();
                });
            }
            15 => {
                capture(w, "starting");
                entity.update(c, |s, cx| {
                    assert_eq!(state(s.profile()).0, "state.starting");
                    s.act(Action::Profile("profile-1".into()), w, cx);
                    fixture(s, Page::Overview);
                });
            }
            16 => {
                capture(w, "stopping");
                assert_eq!(state(entity.read(c).profile()).0, "state.stopping");
                entity.update(c, |s, cx| {
                    s.act(Action::Profile("profile-0".into()), w, cx);
                    fixture(s, Page::Profile);
                    s.act(Action::Renderer(false), w, cx);
                });
                dpi_change(120);
            }
            17 => {
                assert_eq!(w.scale_factor(), 1.25);
                capture(w, "dpi-125");
                key(w, c, "escape");
                entity.update(c, |s, cx| {
                    s.act(Action::Form(Form::Launch), w, cx);
                    s.act(Action::Renderer(false), w, cx);
                });
                dpi_change(144);
            }
            18 => {
                assert_eq!(w.scale_factor(), 1.50);
                capture(w, "dpi-150");
                key(w, c, "down");
                key(w, c, "enter");
                let Overlay::Form(dialog) = &entity.read(c).overlay else {
                    panic!("Renderer closed its parent dialog")
                };
                assert!(dialog.flags[1].1);
                key(w, c, "escape");
                entity.update(c, |s, cx| {
                    s.sidebar.layout.collapsed.insert("Research".into());
                    s.rebuild_sidebar(true, cx);
                    cx.notify()
                });
                dpi_change(192);
            }
            19 => {
                assert_eq!(w.scale_factor(), 2.);
                capture(w, "dpi-200");
                entity.update(c, |s, cx| {
                    s.sidebar.layout.collapsed.clear();
                    let last = &mut s.profiles[1999];
                    last["name"] = json!(
                        "Длинное название Ω · Испытание на Перекрёстке теней с очень длинным названием"
                    );
                    last["session"] = json!({"state":"running","renderer":"vulkan","pid":8910});
                    s.search.update(cx, |f, cx| f.set("Tactician".into(), cx));
                });
            }
            20 => {
                entity.update(c, |s, cx| {
                    assert_eq!(s.profiles_visible(cx), [1]);
                    assert!(s.sidebar.active.contains(&1999));
                    s.act(Action::Jump("profile-1999".into()), w, cx);
                    fixture(s, Page::Overview);
                });
            }
            21 => {
                let s = entity.read(c);
                assert_eq!(s.profile_id, "profile-1999");
                assert!(s.search.read(c).text.is_empty());
                let row = s
                    .sidebar
                    .rows
                    .iter()
                    .position(|r| *r == sidebar::Row::Profile(1999))
                    .unwrap();
                assert!(row > 1900);
                assert!(s.profiles_scroll.bounds_for_item(row).is_some());
                capture(w, "long-name");
                entity.update(c, |s, cx| {
                    s.act(Action::Profile("profile-0".into()), w, cx);
                    s.act(Action::Page(Page::Saves), w, cx);
                    fixture(s, Page::Saves);
                    assert_eq!(s.visible(cx).len(), 1000);
                    cx.on_next_frame(w, |s, _, cx| {
                        s.items_scroll.scroll_to_item(970, ScrollStrategy::Top);
                        cx.notify();
                    });
                });
            }
            22 => {
                let s = entity.read(c);
                assert!(s.items_scroll.0.borrow().base_handle.offset().y < px(-42000.));
                capture(w, "large-saves");
                eprintln!(
                    "GPUI exercise passed with synthetic profiles, keyboard, resize, drag, cancellation and DPI message."
                );
                c.quit();
                return;
            }
            _ => unreachable!(),
        }
    }
    w.on_next_frame(move |w, _| {
        w.on_next_frame(move |w, c| advance(entity, step + 1, w, c));
        w.refresh()
    });
    w.refresh();
}
