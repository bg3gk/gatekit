//! Exercise GPUI hit testing and verify the exact commands, with submissions disabled.
use super::*;

pub fn requested() -> bool {
    std::env::var("GATEKIT_PREVIEW").as_deref() == Ok("drag")
}

pub fn begin(
    entity: Entity<Desktop>,
    view: &mut Desktop,
    w: &mut Window,
    cx: &mut Context<Desktop>,
) {
    fixture(view, Page::Mods);
    view.sidebar.animate = false;
    let root = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../manager/assets")
        .canonicalize()
        .unwrap();
    view.profiles[0]["root"] = json!(root);
    view.content["mods"][0]["artwork"] = json!({"path":root.join("logo.png")});
    cx.notify();
    next(entity, 0, w);
}

fn next(entity: Entity<Desktop>, step: usize, w: &mut Window) {
    w.on_next_frame(move |w, _| {
        w.on_next_frame(move |w, c| advance(entity, step, w, c));
        w.refresh();
    });
    w.refresh();
}

fn motion(pos: Point<Pixels>, pressed: bool, w: &mut Window, c: &mut App) {
    w.dispatch_event(
        MouseMoveEvent {
            position: pos,
            pressed_button: pressed.then_some(MouseButton::Left),
            ..Default::default()
        }
        .to_platform_input(),
        c,
    );
}

fn start(from: Point<Pixels>, to: Point<Pixels>, w: &mut Window, c: &mut App) {
    assert!(!c.has_active_drag());
    motion(from, false, w, c);
    w.dispatch_event(
        MouseDownEvent {
            position: from,
            button: MouseButton::Left,
            click_count: 1,
            ..Default::default()
        }
        .to_platform_input(),
        c,
    );
    motion(from + point(px(9.), px(0.)), true, w, c);
    assert!(c.has_active_drag(), "No drag at {from:?}");
    motion(to, true, w, c);
}

fn release(w: &mut Window, c: &mut App) {
    w.dispatch_event(
        MouseUpEvent {
            position: w.mouse_position(),
            button: MouseButton::Left,
            click_count: 1,
            ..Default::default()
        }
        .to_platform_input(),
        c,
    );
    assert!(!c.has_active_drag());
}

fn click(position: Point<Pixels>, control: bool, w: &mut Window, c: &mut App) {
    let modifiers = Modifiers {
        control,
        ..Default::default()
    };
    motion(position, false, w, c);
    w.dispatch_event(
        MouseDownEvent {
            position,
            modifiers,
            button: MouseButton::Left,
            click_count: 1,
            ..Default::default()
        }
        .to_platform_input(),
        c,
    );
    w.dispatch_event(
        MouseUpEvent {
            position,
            modifiers,
            button: MouseButton::Left,
            click_count: 1,
        }
        .to_platform_input(),
        c,
    );
}

fn command(entity: &Entity<Desktop>, c: &mut App) -> Vec<String> {
    entity.update(c, |s, cx| {
        let message = std::mem::take(&mut s.message);
        let command = serde_json::from_str(&message)
            .unwrap_or_else(|e| panic!("Unexpected submission {message:?}. {e}"));
        cx.notify();
        command
    })
}

fn advance(entity: Entity<Desktop>, step: usize, w: &mut Window, c: &mut App) {
    let s = entity.read(c);
    let handle = s.items_scroll.0.borrow().base_handle.clone();
    let bounds = handle.bounds();
    let item = |row: usize, offset: f32| {
        point(
            bounds.center().x,
            bounds.top() + unit(50. * row as f32 + offset),
        )
    };
    let side = s.profiles_scroll.clone();
    let sidebar = |ix| side.bounds_for_item(ix).unwrap().center();
    match step {
        0 => {
            if s.artwork.loading() {
                next(entity, step, w);
                return;
            }
            assert!(entity.update(c, |s, cx| s.row_artwork(0, cx)).is_some());
            start(item(0, 25.), item(2, 36.), w, c);
        }
        1 => {
            capture(w, "drag-module");
            release(w, c);
            let cmd = command(&entity, c);
            assert_eq!(&cmd[..2], ["content", "order"]);
            gatekit_manager::validate(cmd.clone()).unwrap();
            let expected = cmd.iter().position(|arg| arg == "--expected").unwrap();
            assert_eq!(
                serde_json::from_str::<Value>(&cmd[expected + 1]).unwrap(),
                entity.read(c).content["priorities"]
            );
            assert!(cmd.ends_with(&args(&[
                "gatekit:inventory-labels",
                "bg3:module-1",
                "bg3:module-0",
                "bg3:module-2",
                "gatekit:encounters"
            ])));
            start(item(2, 25.), item(0, 10.), w, c);
        }
        2 => {
            release(w, c);
            assert!(command(&entity, c).ends_with(&args(&[
                "bg3:module-1",
                "bg3:module-0",
                "gatekit:inventory-labels",
                "bg3:module-2",
                "gatekit:encounters"
            ])));
            start(item(1, 25.), item(2, 40.), w, c);
            key(w, c, "escape");
            assert!(!c.has_active_drag());
            release(w, c);
            assert!(entity.read(c).message.is_empty());
            start(
                item(0, 25.),
                point(bounds.center().x, bounds.bottom() - px(4.)),
                w,
                c,
            );
        }
        3 => {
            assert!(handle.offset().y < px(-1.), "Autoscroll did not advance");
            key(w, c, "escape");
            release(w, c);
            entity.update(c, |s, cx| {
                s.act(Action::Page(Page::Mods), w, cx);
                fixture(s, Page::Mods);
                s.artwork.clear(cx);
                let logo = PathBuf::from(s.root()).join("logo.png");
                s.content["mods"][0]["artwork"] = json!({"path":logo});
                s.content["mods"][1]["icon"] = json!(logo);
                cx.notify();
            });
        }
        4 => {
            if s.artwork.loading() {
                next(entity, step, w);
                return;
            }
            assert!(entity.update(c, |s, cx| s.row_artwork(0, cx)).is_some());
            start(item(0, 25.), item(1, 36.), w, c);
        }
        5 => {
            capture(w, "drag-package");
            release(w, c);
            let cmd = command(&entity, c);
            assert_eq!(&cmd[..2], ["content", "order"]);
            gatekit_manager::validate(cmd.clone()).unwrap();
            let expected = cmd.iter().position(|arg| arg == "--expected").unwrap();
            assert_eq!(
                serde_json::from_str::<Value>(&cmd[expected + 1]).unwrap(),
                entity.read(c).content["priorities"]
            );
            assert!(cmd.ends_with(&args(&[
                "gatekit:inventory-labels",
                "bg3:module-0",
                "bg3:module-1",
                "bg3:module-2",
                "gatekit:encounters"
            ])));
            key(w, c, "alt-down");
            assert_eq!(command(&entity, c), cmd);
            start(sidebar(1), sidebar(3), w, c);
        }
        6 => {
            release(w, c);
            let cmd = command(&entity, c);
            assert!(
                cmd.windows(3)
                    .any(|w| w == ["move", "profile-0", "@Development"])
            );
            start(sidebar(0), sidebar(3) + point(px(0.), px(6.)), w, c);
        }
        7 => {
            capture(w, "drag-category");
            release(w, c);
            let cmd = command(&entity, c);
            assert!(cmd.ends_with(&args(&["move", "@Campaigns", "@Development", "--after"])));
            let viewport = side.viewport_bounds();
            start(
                sidebar(1),
                point(viewport.center().x, viewport.bottom() - px(4.)),
                w,
                c,
            );
        }
        8 => {
            assert!(
                side.scroll_px_offset_for_scrollbar().y != px(0.),
                "Profile autoscroll did not advance"
            );
            key(w, c, "escape");
            release(w, c);
            side.scroll_to(ListOffset {
                item_ix: 0,
                offset_in_item: px(0.),
            });
        }
        9 => {
            start(sidebar(1), sidebar(3), w, c);
            entity.update(c, |s, cx| {
                s.sidebar.revision += 1;
                cx.notify();
            });
        }
        10 => {
            release(w, c);
            assert!(
                entity.read(c).message.is_empty(),
                "Stale profile move committed"
            );
            start(item(0, 25.), item(1, 36.), w, c);
            entity.update(c, |s, cx| {
                s.request.cancel();
                s.request = Arc::default();
                cx.notify();
            });
        }
        11 => {
            release(w, c);
            assert!(
                entity.read(c).message.is_empty(),
                "Stale package move committed"
            );
            let position = item(0, 25.);
            let paths = ExternalPaths([PathBuf::from("Local mod.zip")].into_iter().collect());
            w.dispatch_event(
                FileDropEvent::Entered { position, paths }.to_platform_input(),
                c,
            );
        }
        12 => {
            w.dispatch_event(
                FileDropEvent::Submit {
                    position: item(0, 25.),
                }
                .to_platform_input(),
                c,
            );
            let Overlay::Confirm(_, _, commands) = &entity.read(c).overlay else {
                panic!("A file drop on a sortable row must open installation");
            };
            assert_eq!(&commands[0][..3], ["mods", "install", "Local mod.zip"]);
            key(w, c, "escape");
        }
        13 => {
            click(
                point(bounds.left() + unit(40.), item(0, 25.).y),
                false,
                w,
                c,
            );
            let cmd = command(&entity, c);
            assert_eq!(&cmd[..2], ["mods", "disable"]);
            assert_eq!(cmd.last().unwrap(), "local-0/module-0");
            click(item(0, 25.), true, w, c);
            assert_eq!(entity.read(c).marked.len(), 1);
        }
        14 => {
            click(
                point(bounds.left() + unit(40.), item(1, 25.).y),
                false,
                w,
                c,
            );
            assert_eq!(entity.read(c).marked.len(), 2);
            entity.update(c, |s, cx| {
                s.act(Action::ToggleMods(false), w, cx);
                s.marked.clear();
                s.filter.update(cx, |f, cx| f.set("module-1".into(), cx));
            });
            let cmd = command(&entity, c);
            assert_eq!(&cmd[..2], ["mods", "disable"]);
            assert!(cmd.ends_with(&args(&["local-0/module-0"])));
        }
        15 => {
            assert!(s.visible(c).len() >= 2);
            assert!(s.adjacent_mod(false, c).is_none(), "Filtered move allowed");
            key(w, c, "alt-up");
            assert!(entity.read(c).message.is_empty());
            eprintln!("GPUI drag exercise passed for profiles, categories, modules and packages");
            c.quit();
            return;
        }
        _ => unreachable!(),
    }
    next(entity, step + 1, w);
}
